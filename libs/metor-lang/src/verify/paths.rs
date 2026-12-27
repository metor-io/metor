//! Runs a program on terms, along all of its paths at once.
//!
//! A path that forks is run twice, and where the two meet again they become
//! one, whose values choose between theirs. A loop cannot be run until it ends,
//! so its head starts over with values that could be anything: what then holds
//! of one iteration holds of all. What follows a loop goes on from that head,
//! so there is one state for each head that a statement can be reached from.

use std::collections::{BTreeMap, HashMap};

use super::semantics::{self, ADDRESS, Done, Eval, Leave, Machine, Prim, To, width};
use super::terms::{Effect, Function as F, Sort, Term, Terms};
use crate::manifest::RAN;
use crate::mir::{Arg, Callee, Function, Local, Note, Scalar, Site, Stmt};
use crate::types::Int;

/// Symbolic execution state at a program point.
#[derive(Clone, Debug)]
pub(super) struct State {
    /// Origin point: 0 for function entry, or the enclosing loop number.
    pub from: u32,
    /// Path predicates that must hold to reach this point from `from`.
    pub path: Vec<Term>,
    pub memory: Term,
    /// One term per local; memory locals hold their address symbol.
    pub locals: Vec<Term>,
    /// Value written to the caller's `out` pointer (used by LLVM IR verification).
    pub out: Option<Term>,
}

impl State {
    /// Goes on only if `test` is true. Returns whether it can be.
    pub(super) fn assume(&mut self, terms: &Terms, test: Term) -> bool {
        match terms.value(test) {
            Some(value) => value != 0,
            None => {
                self.path.push(test);
                true
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum End {
    Return {
        status: Term,
        /// A scalar result as its bytes in memory, if this knows of one.
        out: Option<Term>,
    },
    /// Reaches a loop's head.
    Loop(u32),
    /// No sound program gets here.
    Never,
}

/// How a stretch of execution ends.
#[derive(Clone, Debug)]
pub(super) struct Exit {
    pub state: State,
    pub end: End,
}

/// A read of so many bits. One that has no effect on anything can still fail.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Read {
    pub from: u32,
    pub path: Vec<Term>,
    pub memory: Term,
    pub at: Term,
    /// The term for what is read.
    pub value: Term,
}

/// All that a function does.
#[derive(Debug, Default)]
pub(super) struct Behavior {
    pub exits: Vec<Exit>,
    pub reads: Vec<Read>,
}

/// Merges the states that started from the same place. The result does not
/// depend on their order.
pub(super) fn merge(terms: &mut Terms, states: Vec<State>) -> Vec<State> {
    let mut groups: BTreeMap<u32, Vec<State>> = BTreeMap::new();
    for state in states {
        groups.entry(state.from).or_default().push(state);
    }
    let groups = groups.into_values();
    groups.map(|states| join(terms, states, 0)).collect()
}

/// Merges states whose paths are identical up to index `at`.
fn join(terms: &mut Terms, mut states: Vec<State>, mut at: usize) -> State {
    if states.len() == 1 {
        return states.remove(0);
    }
    states.sort_by(|a, b| a.path.cmp(&b.path));
    while states
        .iter()
        .all(|state| state.path.get(at).is_some() && state.path.get(at) == states[0].path.get(at))
    {
        at += 1;
    }
    let (a, b, test, open) = if states[0].path.get(at).is_none() {
        // One state's path is a prefix of (or equal to) the rest.
        let first = states.remove(0);
        let rest = join(terms, states, at);
        let cond = terms.truth(true);
        (first, rest, cond, cond)
    } else {
        let first = states[0].path[at];
        let others = states.partition_point(|state| state.path.get(at) == Some(&first));
        let rest = states.split_off(others);
        let opposite = terms.not(first);
        let splits = rest
            .iter()
            .all(|state| state.path.get(at) == Some(&opposite));
        let (a, b) = (join(terms, states, at), join(terms, rest, at));
        let (test, open) = if splits {
            let (yes, no) = (terms.all(&a.path[at + 1..]), terms.all(&b.path[at + 1..]));
            (first, terms.select(first, yes, no))
        } else {
            let (yes, no) = (terms.all(&a.path[at..]), terms.all(&b.path[at..]));
            (yes, terms.prim(Prim::Or, &[yes, no]))
        };
        (a, b, test, open)
    };
    let mut path = a.path[..at].to_vec();
    if terms.value(open) != Some(1) {
        path.push(open);
    }
    assert_eq!(
        a.locals.len(),
        b.locals.len(),
        "merged states must have equal local counts"
    );
    let locals = a
        .locals
        .iter()
        .zip(&b.locals)
        .map(|(a, b)| terms.select(test, *a, *b))
        .collect();
    let out = match (a.out, b.out) {
        (Some(x), Some(y)) => Some(terms.select(test, x, y)),
        (Some(x), None) => {
            let unset = terms.symbol("no result", terms.sort(x));
            Some(terms.select(test, x, unset))
        }
        (None, Some(y)) => {
            let unset = terms.symbol("no result", terms.sort(y));
            Some(terms.select(test, unset, y))
        }
        (None, None) => None,
    };
    State {
        from: a.from,
        path,
        memory: terms.select(test, a.memory, b.memory),
        locals,
        out,
    }
}

/// The address of a local in memory.
pub(super) fn slot(terms: &mut Terms, local: usize) -> Term {
    terms.symbol(format!("local{local}"), Sort::Bits(ADDRESS))
}

/// The state that a function or a loop starts with.
pub(super) fn start(terms: &mut Terms, function: &Function<'_>, from: u32) -> State {
    let mut locals = Vec::with_capacity(function.locals.len());
    for (i, local) in function.locals.iter().enumerate() {
        let bits = match local {
            Local::Memory { .. } => {
                locals.push(slot(terms, i));
                continue;
            }
            Local::Scalar(scalar) => width(*scalar),
            Local::Pointer => ADDRESS,
        };
        locals.push(if from != 0 {
            terms.symbol(format!("loop{from}.{i}"), Sort::Bits(bits))
        } else if i < function.params {
            terms.symbol(format!("param{i}"), Sort::Bits(bits))
        } else {
            terms.constant(bits, 0)
        });
    }
    State {
        from,
        path: Vec::new(),
        memory: terms.symbol(format!("memory{from}"), Sort::Memory),
        locals,
        out: None,
    }
}

/// Names a library's function by its library, its index there, its arguments,
/// and its result.
type External<'a> = dyn Fn(u32, u32, &[Scalar], Option<Scalar>) -> String + 'a;

/// What a function's MIR is called and counted by elsewhere.
pub(super) struct CalleeNames<'a, 'db> {
    /// The LLVM function of each that is called.
    pub functions: &'a HashMap<Callee<'db>, String>,
    /// What an external function is called, and how C passes its arguments and
    /// returns its result.
    pub external: &'a External<'a>,
    /// The number of the function's first log site.
    pub first_site: u64,
}

/// Works out what MIR does.
pub(super) fn walk<'db>(
    terms: &mut Terms,
    function: &Function<'db>,
    names: &CalleeNames<'_, 'db>,
    is_step: bool,
) -> Result<Behavior, String> {
    let mut walk = Walk {
        state: start(terms, function, 0),
        terms,
        function,
        names,
        is_step,
        others: Vec::new(),
        behavior: Behavior::default(),
        loops: HashMap::new(),
        sites: HashMap::new(),
        entered: Vec::new(),
        within: Vec::new(),
        breaks: Vec::new(),
    };
    walk.number_loops_and_sites(&function.body)?;
    if walk.block(&function.body).is_ok() {
        let last = [walk.state.clone()].into_iter().chain(walk.others.clone());
        for state in last {
            let end = if function.result.is_some() {
                End::Never
            } else {
                End::Return {
                    status: walk.terms.constant(32, RAN as u64),
                    out: None,
                }
            };
            walk.behavior.exits.push(Exit { state, end });
        }
    }
    Ok(walk.behavior)
}

/// Every path has ended.
pub(super) struct Dead;

struct Walk<'a, 'db> {
    terms: &'a mut Terms,
    function: &'a Function<'db>,
    names: &'a CalleeNames<'a, 'db>,
    is_step: bool,
    state: State,
    /// States from elsewhere that are at the same place.
    others: Vec<State>,
    behavior: Behavior,
    /// The number of each loop, by where its body is.
    loops: HashMap<*const Stmt<'db>, u32>,
    sites: HashMap<*const Site, u64>,
    /// Whether each loop's body has been run.
    entered: Vec<bool>,
    /// The loops this is in.
    within: Vec<u32>,
    /// The states that left each of those.
    breaks: Vec<Vec<State>>,
}

impl<'db> Walk<'_, 'db> {
    /// Numbers loops and log sites in source order.
    fn number_loops_and_sites(&mut self, stmts: &[Stmt<'db>]) -> Result<(), String> {
        for stmt in stmts {
            match stmt {
                Stmt::Loop(body) if body.is_empty() => {
                    return Err("a loop does nothing".into());
                }
                Stmt::Loop(body) => {
                    self.entered.push(false);
                    let number = self.entered.len() as u32;
                    self.loops.insert(body.as_ptr(), number);
                    self.number_loops_and_sites(body)?;
                }
                Stmt::If { then, orelse, .. } => {
                    self.number_loops_and_sites(then)?;
                    self.number_loops_and_sites(orelse)?;
                }
                Stmt::Call { args, .. } => {
                    for arg in args {
                        if let Arg::Site(site) = arg {
                            let next = self.names.first_site + self.sites.len() as u64;
                            self.sites.insert(site, next);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn exit(&mut self, state: State, end: End) {
        self.behavior.exits.push(Exit { state, end });
    }

    fn at_loop(&mut self, number: u32) {
        let state = self.state.clone();
        self.exit(state, End::Loop(number));
    }

    /// Goes on from all of these.
    fn resume(&mut self, states: Vec<State>) -> Result<(), Dead> {
        let mut states = merge(self.terms, states).into_iter();
        self.state = states.next().ok_or(Dead)?;
        self.others = states.collect();
        Ok(())
    }
}

/// The address of a constant, which its bytes identify.
pub(super) fn data(terms: &mut Terms, bytes: &[u8]) -> Term {
    terms.symbol(format!("data{bytes:?}"), Sort::Bits(ADDRESS))
}

impl<'db> Machine<'db> for Walk<'_, 'db> {
    type Value = Term;
    type Halt = Dead;

    fn kind(&self, local: u32) -> Local {
        self.function.locals[local as usize]
    }

    fn constant(&mut self, bits: u32, value: u64) -> Term {
        self.terms.constant(bits, value)
    }

    fn prim(&mut self, prim: Prim, args: &[Term]) -> Term {
        self.terms.prim(prim, args)
    }

    fn get(&mut self, local: u32) -> Eval<'db, Self> {
        Ok(self.state.locals[local as usize])
    }

    fn set(&mut self, local: u32, value: Term) {
        self.state.locals[local as usize] = value;
    }

    fn slot(&mut self, local: u32) -> Term {
        self.state.locals[local as usize]
    }

    fn offset(&mut self, address: Term, by: Term) -> Term {
        self.terms.prim(Prim::Add, &[address, by])
    }

    fn read(&mut self, at: &Term, ty: Scalar) -> Eval<'db, Self> {
        let value = self.terms.load(width(ty).max(8), self.state.memory, *at);
        self.behavior.reads.push(Read {
            from: self.state.from,
            path: self.state.path.clone(),
            memory: self.state.memory,
            at: *at,
            value,
        });
        Ok(value)
    }

    fn write(&mut self, at: &Term, _: Scalar, value: Term) -> Done<'db, Self> {
        let args = vec![self.state.memory, *at, value];
        self.state.memory = self.terms.change(F::Store, args);
        Ok(())
    }

    fn copy(&mut self, to: &Term, from: &Term, size: u32) -> Done<'db, Self> {
        let size = self.terms.constant(ADDRESS, size.into());
        self.shift(to, from, &size)
    }

    fn shift(&mut self, to: &Term, from: &Term, size: &Term) -> Done<'db, Self> {
        let args = vec![self.state.memory, *to, *from, *size];
        self.state.memory = self.terms.change(F::Move, args);
        Ok(())
    }

    fn zero(&mut self, at: &Term, size: u32) -> Done<'db, Self> {
        let size = self.terms.constant(ADDRESS, size.into());
        let args = vec![self.state.memory, *at, size];
        self.state.memory = self.terms.change(F::Zero, args);
        Ok(())
    }

    fn require(&mut self, test: &Term, status: i32) -> Done<'db, Self> {
        let status = self.terms.constant(32, u64::from(status.cast_unsigned()));
        let mut stopped = self.state.clone();
        let fails = self.terms.not(*test);
        if stopped.assume(self.terms, fails) {
            self.exit(stopped, End::Return { status, out: None });
        }
        if !self.state.assume(self.terms, *test) {
            return Err(Dead);
        }
        Ok(())
    }

    fn choose(
        &mut self,
        test: Term,
        then: impl FnOnce(&mut Self) -> Eval<'db, Self>,
        orelse: impl FnOnce(&mut Self) -> Eval<'db, Self>,
    ) -> Eval<'db, Self> {
        let before = self.state.clone();
        let mut states = Vec::new();
        // The value travels as one more local, so that it is merged too.
        if self.state.assume(self.terms, test)
            && let Ok(value) = then(self)
        {
            self.state.locals.push(value);
            states.push(self.state.clone());
        }
        self.state = before;
        let test = self.terms.not(test);
        if self.state.assume(self.terms, test)
            && let Ok(value) = orelse(self)
        {
            self.state.locals.push(value);
            states.push(self.state.clone());
        }
        self.resume(states)?;
        Ok(self.state.locals.pop().expect("both pushed one"))
    }

    fn site(&mut self, site: &Site) -> Term {
        let number = self.sites[&std::ptr::from_ref(site)];
        self.terms.constant(32, number)
    }

    fn data(&mut self, bytes: &[u8]) -> Term {
        data(self.terms, bytes)
    }

    fn log(&mut self) -> Term {
        self.terms.symbol("log", Sort::Bits(ADDRESS))
    }

    fn call(
        &mut self,
        to: To<Term>,
        callee: Callee<'db>,
        args: Vec<(Term, Scalar)>,
    ) -> Done<'db, Self> {
        let result = match to {
            To::Local(to) => match self.function.locals[to as usize] {
                Local::Scalar(scalar) => Some((to, scalar)),
                _ => None,
            },
            _ => None,
        };
        let types: Vec<_> = args.iter().map(|(_, ty)| *ty).collect();
        let mut values = vec![self.state.memory];
        let mut all = Vec::new();
        if let To::Address(to) = to {
            values.push(to);
            all.push(Scalar::Address);
        }
        all.extend(types);
        values.extend(args.iter().map(|(value, _)| *value));
        let name = match callee {
            Callee::External { library, function } => {
                // C's `size_t` is as wide as an address.
                let skip = values.len() - args.len();
                for (value, (_, ty)) in values[skip..].iter_mut().zip(&args) {
                    if *ty == Scalar::Int(Int::Usize) {
                        *value = self.terms.prim(Prim::ZExt(ADDRESS), &[*value]);
                    }
                }
                let result = result.map(|(_, scalar)| scalar);
                (self.names.external)(library, function, &all, result)
            }
            callee => self.names.functions[&callee].clone(),
        };
        self.state.memory = self.terms.call(&name, Effect::Memory, &values);
        if !matches!(callee, Callee::External { .. }) {
            let status = self.terms.call(&name, Effect::Status, &values);
            let ran = self.terms.constant(32, RAN as u64);
            let ran = self.terms.equal(status, ran);
            let mut stopped = self.state.clone();
            let fails = self.terms.not(ran);
            stopped.assume(self.terms, fails);
            self.exit(stopped, End::Return { status, out: None });
            self.state.assume(self.terms, ran);
        }
        if let Some((to, scalar)) = result {
            let external = matches!(callee, Callee::External { .. });
            let value = result_of(self.terms, &name, scalar, external, &values);
            self.set(to, value);
        }
        Ok(())
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) -> Done<'db, Self> {
        let mut states = vec![self.state.clone()];
        for stmt in stmts {
            let mut next = Vec::new();
            for state in states {
                self.state = state;
                self.others.clear();
                if semantics::stmt(self, stmt).is_ok() {
                    next.push(self.state.clone());
                    next.append(&mut self.others);
                }
            }
            states = merge(self.terms, next);
        }
        self.resume(states)
    }

    fn branch(&mut self, test: Term, then: &[Stmt<'db>], orelse: &[Stmt<'db>]) -> Done<'db, Self> {
        let before = self.state.clone();
        let mut after = Vec::new();
        let fails = self.terms.not(test);
        for (test, stmts) in [(test, then), (fails, orelse)] {
            self.state = before.clone();
            if self.state.assume(self.terms, test) && self.block(stmts).is_ok() {
                after.push(self.state.clone());
                after.append(&mut self.others);
            }
        }
        self.resume(after)
    }

    fn repeat(&mut self, body: &[Stmt<'db>]) -> Done<'db, Self> {
        let number = self.loops[&body.as_ptr()];
        self.at_loop(number);
        // From elsewhere, it does what it was seen to do.
        if std::mem::replace(&mut self.entered[number as usize - 1], true) {
            return Err(Dead);
        }
        self.state = start(self.terms, self.function, number);
        self.within.push(number);
        self.breaks.push(Vec::new());
        if self.block(body).is_ok() {
            self.at_loop(number);
            for state in std::mem::take(&mut self.others) {
                self.exit(state, End::Loop(number));
            }
        }
        self.within.pop();
        let after = self.breaks.pop().expect("pushed above");
        self.resume(after)
    }

    fn leave(&mut self, how: Leave<Term>) -> Done<'db, Self> {
        let state = self.state.clone();
        match how {
            Leave::Break => self.breaks.last_mut().expect("in a loop").push(state),
            Leave::Continue => {
                let number = *self.within.last().expect("in a loop");
                self.exit(state, End::Loop(number));
            }
            Leave::Return(value) => {
                let ran = self.terms.constant(32, RAN as u64);
                let end = match value {
                    Some(status) if self.is_step => End::Return { status, out: None },
                    value => End::Return {
                        status: ran,
                        out: value.map(|value| stored(self.terms, value)),
                    },
                };
                self.exit(state, end);
            }
        }
        Err(Dead)
    }

    fn note(&mut self, _: &Note) -> Done<'db, Self> {
        Ok(())
    }
}

/// What a call returns.
fn result_of(
    terms: &mut Terms,
    name: &str,
    scalar: Scalar,
    external: bool,
    values: &[Term],
) -> Term {
    if external && scalar == Scalar::Int(Int::Usize) {
        let result = terms.call(name, Effect::Result(ADDRESS), values);
        return terms.prim(Prim::Trunc(width(scalar)), &[result]);
    }
    terms.call(name, Effect::Result(width(scalar)), values)
}

/// A scalar as it is in memory, where a `bool` takes a byte.
pub(super) fn stored(terms: &mut Terms, value: Term) -> Term {
    match terms.sort(value) {
        Sort::Bits(1) => terms.prim(Prim::ZExt(8), &[value]),
        _ => value,
    }
}
