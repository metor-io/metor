//! Asks z3 whether something can be false.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use super::semantics::Prim;
use super::terms::{Function, Node, Sort, Term, Terms};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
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

/// A z3 that is running, and what it has said.
#[derive(Default)]
pub struct Solver {
    process: Option<(Child, ChildStdin, BufReader<ChildStdout>)>,
    known: HashMap<String, Answer>,
}

impl Drop for Solver {
    fn drop(&mut self) {
        if let Some((mut child, ..)) = self.process.take() {
            // It is ours, and has nothing to save.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Solver {
    /// Whether `claim` is true whatever the symbols in it are.
    ///
    /// # Errors
    ///
    /// Returns why z3 could not be asked.
    pub fn holds(&mut self, terms: &Terms, claim: Term) -> Result<Answer, String> {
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

    fn ask(&mut self, text: String, time: u32) -> Result<Answer, String> {
        if let Some(answer) = self.known.get(&text) {
            return Ok(*answer);
        }
        if self.process.is_none() {
            let z3 = std::env::var("METOR_Z3").unwrap_or_else(|_| "z3".into());
            let mut command = Command::new(z3);
            command.args(["-in", "-smt2"]);
            command.stdin(Stdio::piped()).stdout(Stdio::piped());
            let mut child = command
                .spawn()
                .map_err(|why| format!("z3 does not run: {why}"))?;
            let input = child.stdin.take().expect("it is piped");
            let output = BufReader::new(child.stdout.take().expect("it is piped"));
            self.process = Some((child, input, output));
        }
        let (_, input, output) = self.process.as_mut().expect("it was just started");
        let failed = |why: std::io::Error| format!("z3 stopped: {why}");
        let script = format!("(reset)(set-option :timeout {time})\n{text}(check-sat)\n");
        input.write_all(script.as_bytes()).map_err(failed)?;
        input.flush().map_err(failed)?;
        let mut line = String::new();
        output.read_line(&mut line).map_err(failed)?;
        let answer = match line.trim() {
            "unsat" => Answer::Holds,
            "sat" => Answer::Fails,
            "unknown" | "timeout" => Answer::Unknown,
            other => return Err(format!("z3 says `{other}`")),
        };
        self.known.insert(text, answer);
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
                self.declared
                    .insert(format!("(declare-const |{symbol}| {own})"));
                format!("|{symbol}|")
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
                        let function = format!("|{function:?} {own}|").replace('"', "'");
                        let sorts = args.iter().map(|arg| sort(self.terms.sort(*arg)));
                        let sorts = sorts.collect::<Vec<_>>().join(" ");
                        // The same operation can take several widths.
                        let function = format!("{}/{sorts}|", function.trim_end_matches('|'));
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
