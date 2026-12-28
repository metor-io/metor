//! Asks z3 whether something can be false.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use super::semantics::Prim;
use super::terms::{Function, Node, Sort, Term, Terms};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Holds,
    /// There are values for which it does not. If an operation on floats is
    /// involved, they may not be values that it has.
    Fails,
    Unknown,
}

/// How long z3 may take for each question, in milliseconds. The first try
/// takes multiplication and division to be any function.
const FIRST: u32 = 2_000;
const SECOND: u32 = if cfg!(test) { 1_000 } else { 20_000 };
/// Extra wall-clock grace period beyond z3's internal timeout before killing
/// a stuck process.
const WALL_GRACE_MS: u64 = 5_000;

/// A running z3 subprocess and a cache of its answers.
#[derive(Default)]
pub(super) struct Solver {
    process: Option<(Child, ChildStdin, Receiver<std::io::Result<String>>)>,
    answers: HashMap<String, Answer>,
    /// How many questions there were.
    asked: u64,
    /// What to run instead of z3.
    #[cfg(test)]
    stand_in: Option<String>,
}

impl Drop for Solver {
    fn drop(&mut self) {
        self.reset_process();
    }
}

impl Solver {
    /// Whether `claim` is true whatever the symbols in it are.
    ///
    /// # Errors
    ///
    /// Returns why z3 could not be asked.
    pub(super) fn holds(&mut self, terms: &Terms, claim: Term) -> Result<Answer, String> {
        if let Some(value) = terms.value(claim) {
            return Ok(if value == 1 {
                Answer::Holds
            } else {
                Answer::Fails
            });
        }
        let (text, exact) = write(terms, claim, false);
        let first = self.ask(text, FIRST)?;
        if first == Answer::Holds || exact {
            return Ok(first);
        }
        let (text, _) = write(terms, claim, true);
        self.ask(text, SECOND)
    }

    fn reset_process(&mut self) {
        if let Some((mut child, stdin, _rx)) = self.process.take() {
            drop(stdin);
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn command(&self) -> Command {
        #[cfg(test)]
        if let Some(script) = &self.stand_in {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            return command;
        }
        let z3 = std::env::var("METOR_Z3").unwrap_or_else(|_| "z3".into());
        let mut command = Command::new(z3);
        command.args(["-in", "-smt2"]);
        command
    }

    fn ask(&mut self, text: String, time: u32) -> Result<Answer, String> {
        if let Some(answer) = self.answers.get(&text) {
            return Ok(*answer);
        }
        if self.process.is_none() {
            let mut command = self.command();
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut child = command
                .spawn()
                .map_err(|why| format!("failed to launch z3: {why}"))?;
            let input = child.stdin.take().expect("stdin is piped");
            let stdout = child.stdout.take().expect("stdout is piped");
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx.send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err));
                            break;
                        }
                    }
                }
            });
            self.process = Some((child, input, rx));
        }
        // An answer counts only with its question's number right after it, so
        // that one to another question is never taken for it.
        self.asked += 1;
        let number = format!("asked {}", self.asked);
        let script = format!(
            "(reset)(set-option :timeout {time})\n{text}(check-sat)\n(echo \"{number}\")\n"
        );
        let deadline = Duration::from_millis(u64::from(time) + WALL_GRACE_MS);
        let reply = {
            let (_, input, rx) = self.process.as_mut().expect("z3 process started");
            let write_res = input
                .write_all(script.as_bytes())
                .and_then(|()| input.flush());
            match write_res {
                Ok(()) => {
                    let line = || match rx.recv_timeout(deadline) {
                        Ok(Ok(line)) => Ok(Some(line)),
                        Ok(Err(why)) => Err(format!("z3 read failed: {why}")),
                        Err(RecvTimeoutError::Timeout) => Ok(None),
                        Err(RecvTimeoutError::Disconnected) => Err("z3 exited unexpectedly".into()),
                    };
                    match line() {
                        Ok(Some(answer)) => match line() {
                            Ok(Some(end)) if end.trim() == number => Ok(Some(answer)),
                            Ok(Some(end)) => Err(format!(
                                "unexpected z3 response: `{}`, then `{}`",
                                answer.trim(),
                                end.trim()
                            )),
                            other => other,
                        },
                        other => other,
                    }
                }
                Err(why) => Err(format!("z3 write failed: {why}")),
            }
        };
        let line = match reply {
            Ok(Some(line)) => line,
            Ok(None) => {
                // z3 hung past the wall-clock deadline; kill it so the next
                // query starts with a clean process.
                self.reset_process();
                self.answers.insert(text, Answer::Unknown);
                return Ok(Answer::Unknown);
            }
            Err(err) => {
                // Kill and discard the process so no unread output can leak
                // into a subsequent query.
                self.reset_process();
                return Err(err);
            }
        };
        let answer = match line.trim() {
            "unsat" => Answer::Holds,
            "sat" => Answer::Fails,
            "unknown" | "timeout" => Answer::Unknown,
            other => {
                self.reset_process();
                return Err(format!("unexpected z3 response: `{other}`"));
            }
        };
        self.answers.insert(text, answer);
        Ok(answer)
    }
}

/// Writes that `claim` is false. Also returns whether this says all there is
/// to know about each operation, apart from those on floats.
fn write(terms: &Terms, claim: Term, exact: bool) -> (String, bool) {
    let mut writer = Writer {
        terms,
        exact,
        is_exact: true,
        names: HashMap::new(),
        declared: BTreeSet::new(),
        body: String::new(),
    };
    let claim = writer.term(claim);
    let mut text = String::from("(declare-sort Memory 0)\n");
    for line in &writer.declared {
        text += line;
        text.push('\n');
    }
    text += &writer.body;
    writeln!(text, "(assert (= {claim} #b0))").expect("to a string");
    (text, writer.is_exact)
}

struct Writer<'a> {
    terms: &'a Terms,
    exact: bool,
    is_exact: bool,
    names: HashMap<Term, String>,
    declared: BTreeSet<String>,
    body: String,
}

/// Encodes an arbitrary string as a valid SMT-LIB2 quoted symbol (`|...|`),
/// escaping `|`, `\`, and control characters so symbol names cannot break out.
fn smt_quote(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('|');
    for byte in raw.bytes() {
        if matches!(byte, b'|' | b'\\' | b'"' | b'%' | 0..=0x1f | 0x7f..) {
            let _ = write!(out, "%{byte:02x}");
        } else {
            out.push(byte as char);
        }
    }
    out.push('|');
    out
}

fn sort(sort: Sort) -> String {
    match sort {
        Sort::Bits(bits) => format!("(_ BitVec {bits})"),
        Sort::Memory => "Memory".into(),
    }
}

impl Writer<'_> {
    fn term(&mut self, root: Term) -> String {
        // Terms can be nested deeply, so this does not recur.
        let mut stack = vec![(root, false)];
        while let Some((term, ready)) = stack.pop() {
            if self.names.contains_key(&term) {
                continue;
            }
            if ready {
                self.define(term);
                continue;
            }
            stack.push((term, true));
            if let Node::Apply(_, args) = self.terms.node(term) {
                stack.extend(args.iter().map(|arg| (*arg, false)));
            }
        }
        self.names[&root].clone()
    }

    fn define(&mut self, term: Term) {
        let own = sort(self.terms.sort(term));
        // Names count from 0 in each question, so that equal ones are known.
        let name = format!("t{}", self.names.len());
        let value = match self.terms.node(term) {
            Node::Constant(bits, value) => format!("(_ bv{value} {bits})"),
            Node::Symbol(symbol, _) => {
                // Apart from our own names, and from those of functions.
                let sym = smt_quote(&format!("symbol {symbol}"));
                self.declared.insert(format!("(declare-const {sym} {own})"));
                sym
            }
            Node::Apply(function, args) => {
                let names: Vec<_> = args.iter().map(|arg| self.names[arg].clone()).collect();
                let known = match function {
                    Function::Prim(prim) => self.prim(*prim, args, &names),
                    _ => None,
                };
                match known {
                    Some(value) => value,
                    None => {
                        let sorts = args.iter().map(|arg| sort(self.terms.sort(*arg)));
                        let sorts = sorts.collect::<Vec<_>>().join(" ");
                        // The same operation can take several widths.
                        let raw_name = format!("function {function:?} {own}/{sorts}");
                        let function = smt_quote(&raw_name);
                        self.declared
                            .insert(format!("(declare-fun {function} ({sorts}) {own})"));
                        format!("({function} {})", names.join(" "))
                    }
                }
            }
        };
        writeln!(self.body, "(define-fun {name} () {own} {value})").expect("to a string");
        self.axiom(term, &name);
        self.names.insert(term, name);
    }

    fn prim(&mut self, prim: Prim, args: &[Term], names: &[String]) -> Option<String> {
        let truth = |test: String| format!("(ite {test} #b1 #b0)");
        let all = names.join(" ");
        let hard = match prim {
            Prim::Add => return Some(format!("(bvadd {all})")),
            Prim::Sub => return Some(format!("(bvsub {all})")),
            Prim::And => return Some(format!("(bvand {all})")),
            Prim::Or => return Some(format!("(bvor {all})")),
            Prim::Xor => return Some(format!("(bvxor {all})")),
            Prim::Shl => return Some(format!("(bvshl {all})")),
            Prim::LShr => return Some(format!("(bvlshr {all})")),
            Prim::AShr => return Some(format!("(bvashr {all})")),
            Prim::Eq => return Some(truth(format!("(= {all})"))),
            Prim::ULt => return Some(truth(format!("(bvult {all})"))),
            Prim::SLt => return Some(truth(format!("(bvslt {all})"))),
            Prim::Select => {
                let [test, a, b] = names else { return None };
                return Some(format!("(ite (= {test} #b1) {a} {b})"));
            }
            Prim::Trunc(to) => return Some(format!("((_ extract {} 0) {all})", to - 1)),
            Prim::ZExt(to) | Prim::SExt(to) => {
                let more = to - self.terms.bits(args[0]);
                let how = if let Prim::ZExt(_) = prim {
                    "zero"
                } else {
                    "sign"
                };
                return Some(format!("((_ {how}_extend {more}) {all})"));
            }
            Prim::Mul => "bvmul",
            Prim::UDiv => "bvudiv",
            Prim::URem => "bvurem",
            Prim::SDiv => "bvsdiv",
            Prim::SRem => "bvsrem",
            // Floats: any function, but the same one everywhere.
            _ => return None,
        };
        if !self.exact {
            self.is_exact = false;
            return None;
        }
        Some(format!("({hard} {all})"))
    }

    /// Says a little about an operation that may be any function.
    fn axiom(&mut self, term: Term, name: &str) {
        let Node::Apply(Function::Prim(prim), args) = self.terms.node(term) else {
            return;
        };
        let bits = match self.terms.sort(term) {
            Sort::Bits(bits) if !self.exact => bits,
            _ => return,
        };
        let by_one = match prim {
            Prim::UDiv | Prim::SDiv => self.names[&args[0]].clone(),
            Prim::URem | Prim::SRem => format!("(_ bv0 {bits})"),
            _ => return,
        };
        let by = &self.names[&args[1]];
        let fact = format!("(assert (=> (= {by} (_ bv1 {bits})) (= {name} {by_one})))\n");
        self.body += &fact;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks a shell script that stands in for z3.
    fn ask(script: &str) -> (Solver, Result<Answer, String>) {
        let mut solver = Solver::default();
        solver.stand_in = Some(script.into());
        let answer = solver.ask("(assert true)\n".into(), 100);
        (solver, answer)
    }

    /// Says `$answer` to each question, and then the question's number.
    const PROPER: &str = r#"while read -r line; do case "$line" in
        '(echo "'*) n="${line#*\"}"; echo "$answer"; echo "${n%\"*}";;
    esac; done"#;

    #[test]
    fn a_proper_answer_is_kept() {
        for (says, means) in [
            ("unsat", Answer::Holds),
            ("sat", Answer::Fails),
            ("unknown", Answer::Unknown),
        ] {
            let (mut solver, answer) = ask(&format!("answer={says}; {PROPER}"));
            assert_eq!(answer, Ok(means));
            assert_eq!(solver.ask("(assert false)\n".into(), 100), Ok(means));
            assert_eq!((solver.asked, solver.answers.len()), (2, 2));
            assert_eq!(solver.ask("(assert false)\n".into(), 100), Ok(means));
            assert_eq!(solver.asked, 2);
        }
    }

    /// None of these is a proof, and none is remembered. The next question
    /// gets a new process.
    #[test]
    fn a_broken_z3_proves_nothing() {
        let proper = format!("answer=unsat; {PROPER}");
        for script in [
            "exit 1",
            "read -r line; exit 0",
            "read -r line; echo unsat",
            "read -r line; echo unsat; echo unsat; cat > /dev/null",
            "read -r line; echo unsat; echo asked 7; cat > /dev/null",
            r#"read -r line; echo '(error "line 1")'; echo asked 1; cat > /dev/null"#,
            r#"read -r line; echo '(error "line 1")'; echo unsat; cat > /dev/null"#,
            r"read -r line; printf 'unsat\377\n'; cat > /dev/null",
            "read -r line; echo; echo asked 1; cat > /dev/null",
        ] {
            let (mut solver, answer) = ask(script);
            assert!(answer.is_err(), "{script}: {answer:?}");
            assert!(solver.process.is_none() && solver.answers.is_empty());
            solver.stand_in = Some(proper.clone());
            let answer = solver.ask("(assert true)\n".into(), 100);
            assert_eq!(answer, Ok(Answer::Holds), "after {script}");
        }
    }

    #[test]
    fn a_stuck_z3_is_stopped() {
        for script in ["exec sleep 600", "echo unsat; exec sleep 600"] {
            let (solver, answer) = ask(script);
            assert_eq!(answer, Ok(Answer::Unknown));
            assert!(solver.process.is_none());
        }
    }

    /// Names come from programs and from LLVM, and could say anything.
    #[test]
    fn names_stay_apart_and_inside_their_quotes() {
        let names = [
            "a",
            "a|b",
            "a%7cb",
            "|",
            "%",
            "\\",
            "\"",
            "a b",
            "a\nb",
            "a;b",
            "é",
            "",
            "t0",
            "true",
            "|) (assert false) (declare-const |x",
            "x| () Bool) (check-sat) (echo \"asked 1\") (declare-const |y",
        ];
        let quoted: BTreeSet<_> = names.iter().map(|name| smt_quote(name)).collect();
        assert_eq!(quoted.len(), names.len());
        let mut solver = Solver::default();
        for (i, a) in names.iter().enumerate() {
            let b = names[(i + 1) % names.len()];
            let mut terms = Terms::default();
            let (x, y) = (
                terms.symbol(*a, Sort::Bits(8)),
                terms.symbol(b, Sort::Bits(8)),
            );
            let claim = terms.equal(x, y);
            let answer = solver.holds(&terms, claim);
            assert_eq!(answer, Ok(Answer::Fails), "{a:?} and {b:?}");
            // (x & y) + (x | y) = x + y, which only z3 knows.
            let (and, or) = (
                terms.prim(Prim::And, &[x, y]),
                terms.prim(Prim::Or, &[x, y]),
            );
            let (left, right) = (
                terms.prim(Prim::Add, &[and, or]),
                terms.prim(Prim::Add, &[x, y]),
            );
            let claim = terms.equal(left, right);
            let answer = solver.holds(&terms, claim);
            assert_eq!(answer, Ok(Answer::Holds), "{a:?} and {b:?}");
        }
    }
}
