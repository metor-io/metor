//! Checks what depends on the order that things run in: that a value is there
//! wherever it is used, that nothing changes or reads what is lent for as long
//! as it is, and that a function returns what it says.
//!
//! This is a small version of what Rust does. A function becomes a graph of
//! [`Action`]s. Going back through it finds where each pointer is used later.
//! Going forward finds what each pointer borrows, and what has no value. An
//! action is wrong if it touches what a pointer borrows that is used later.
//!
//! A variable that has a slice in it borrows as a pointer does. What is [`Held`]
//! is known for all of it, and not for each part.

mod graph;

use std::collections::{BTreeMap, BTreeSet};

use salsa::Database;

use self::graph::{Action, Lent, Moved, Node, Nodes, Source, graph};
use crate::db::Def;
use crate::mir::{Borrow, Function, Local, LocalId, Place};
use crate::syntax::{Error, Span};
use crate::types::{Ty, class, signature};

/// Finds what is wrong with a function.
pub(crate) fn flow_errors<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    function: &Function<'db>,
) -> Vec<Error> {
    let nodes = graph(db, def, function);
    let opened = nodes.iter().filter_map(|node| match node.action {
        Action::Open(to, ..) => Some(to),
        _ => None,
    });
    let flow = Flow {
        opened: opened.collect(),
        db,
        def,
        function,
        live: live(function, &nodes),
        nodes,
        errors: BTreeMap::new(),
    };
    flow.run()
}

/// Finds which locals that borrow are used after each node.
fn live<'db>(function: &Function<'db>, nodes: &[Node<'_, 'db>]) -> Vec<BTreeSet<LocalId>> {
    let mut after = vec![BTreeSet::new(); nodes.len()];
    if !function.locals.iter().any(Local::borrows) {
        return after;
    }
    let mut before = vec![Nodes::new(); nodes.len()];
    for (i, node) in nodes.iter().enumerate() {
        for next in &node.next {
            before[*next].push(i);
        }
    }
    let mut waiting: BTreeSet<usize> = (0..nodes.len()).collect();
    while let Some(i) = waiting.pop_last() {
        let action = &nodes[i].action;
        let mut live: BTreeSet<LocalId> = after[i].clone();
        if let Some(set) = action.sets(function) {
            live.remove(&set);
        }
        let place = match action {
            Action::Give {
                from: Source::Place(place),
                ..
            } => Some(*place),
            _ => action.place(),
        };
        let place = place.filter(|place| function.locals[place.local].borrows());
        if let Some(place) = place
            && action.sets(function) != Some(place.local)
        {
            live.insert(place.local);
        }
        // What may go in there depends on what it borrows.
        if let Action::Give { to, .. } = action
            && function.locals[to.local].is_pointer()
        {
            live.insert(to.local);
        }
        match action {
            Action::Use(local, _) | Action::End(Some(local), _) => _ = live.insert(*local),
            Action::Point(_, from) => live.extend(from.iter().map(|lent| lent.pointer)),
            Action::Give { from, .. } => match from {
                Source::Place(_) => {}
                Source::Pointer(from) => _ = live.insert(*from),
                Source::Call(from) => live.extend(from.iter().map(|lent| lent.pointer)),
            },
            // Whoever made it uses what an `__init__` put in it.
            Action::End(None, _) if function.init.is_some() => _ = live.insert(0),
            _ => {}
        }
        for &previous in &before[i] {
            let known = after[previous].len();
            after[previous].extend(&live);
            if after[previous].len() > known {
                waiting.insert(previous);
            }
        }
    }
    after
}

/// Why a local, or a field of `self` in an `__init__`, has no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Gone {
    Unset,
    /// The node that moved it.
    Moved(usize),
}

/// Something that is lent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Loan {
    /// By the [`Action::Borrow`] at this node.
    Here(usize),
    /// To what this parameter had in it before the call.
    Before(LocalId),
}

/// What a pointer or a variable borrows.
#[derive(Clone, Debug, Default, PartialEq)]
struct Held {
    /// What the pointer points to, or the slices in the variable view.
    near: BTreeSet<Loan>,
    /// What slices that are in there view, however far that goes.
    far: BTreeSet<Loan>,
}

impl Held {
    fn all(&self) -> impl Iterator<Item = &Loan> {
        self.near.iter().chain(&self.far)
    }

    /// Forgets what this function lent.
    fn keep_before(&mut self) {
        for loans in [&mut self.near, &mut self.far] {
            loans.retain(|loan| matches!(loan, Loan::Before(_)));
        }
    }

    /// Adds what another does, and says whether any of it is new.
    fn add(&mut self, other: &Held) -> bool {
        let before = self.near.len() + self.far.len();
        self.near.extend(&other.near);
        self.far.extend(&other.far);
        self.near.len() + self.far.len() > before
    }
}

/// What is known before a node, however it was reached.
#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    gone: BTreeMap<(LocalId, Option<usize>), Gone>,
    /// What each local that borrows could.
    holds: BTreeMap<LocalId, Held>,
}

impl State {
    /// Adds what is known on another path, and says whether that is new.
    fn join(&mut self, other: &State) -> bool {
        let mut changed = false;
        for (local, gone) in &other.gone {
            changed |= !self.gone.contains_key(local);
            self.gone.entry(*local).or_insert(*gone);
        }
        for (local, held) in &other.holds {
            changed |= self.holds.entry(*local).or_default().add(held);
        }
        changed
    }
}

struct Flow<'a, 'db> {
    db: &'db dyn Database,
    def: Def<'db>,
    function: &'a Function<'db>,
    nodes: Vec<Node<'a, 'db>>,
    /// The locals that borrow and are used after each node.
    live: Vec<BTreeSet<LocalId>>,
    /// The pointers into what a slice views.
    opened: BTreeSet<LocalId>,
    /// At most one for each node.
    errors: BTreeMap<usize, Error>,
}

/// How an action uses a place.
#[derive(Clone, Copy, PartialEq)]
enum Access {
    Read,
    Change,
}

impl<'db> Flow<'_, 'db> {
    fn run(mut self) -> Vec<Error> {
        let mut states: Vec<Option<State>> = vec![None; self.nodes.len()];
        states[0] = Some(self.start());
        let mut waiting = BTreeSet::from([0]);
        while let Some(i) = waiting.pop_first() {
            let mut state = states[i].clone().expect("only what is reached waits");
            self.step(i, &mut state);
            let (last, others) = match self.nodes[i].next.split_last() {
                Some(split) => split,
                None => continue,
            };
            for next in others {
                if reach(&mut states[*next], state.clone()) {
                    waiting.insert(*next);
                }
            }
            if reach(&mut states[*last], state) {
                waiting.insert(*last);
            }
        }
        // One loan or move can make many things wrong, but the first says it all.
        let mut errors: Vec<Error> = Vec::new();
        for error in self.errors.into_values() {
            if !errors.iter().any(|other| other.has_cause_of(&error)) {
                errors.push(error);
            }
        }
        errors
    }

    fn start(&self) -> State {
        let mut state = State::default();
        let locals = self.function.locals.iter().enumerate();
        for (local, _) in locals
            .clone()
            .skip(self.function.params)
            .filter(|(_, local)| local.name.is_some())
        {
            state.gone.insert((local, None), Gone::Unset);
        }
        let params = locals.take(self.function.params);
        for (local, _) in params.filter(|(_, local)| local.has_slice && local.name.is_some()) {
            let far = BTreeSet::from([Loan::Before(local)]);
            let near = BTreeSet::new();
            state.holds.insert(local, Held { near, far });
        }
        if let Some(of) = self.function.init {
            state.holds.remove(&0);
            for field in 0..class(self.db, of.def(self.db)).fields.len() {
                state.gone.insert((0, Some(field)), Gone::Unset);
            }
        }
        state
    }

    fn error(&mut self, node: usize, error: Error) {
        self.errors.entry(node).or_insert(error);
    }

    /// Checks a node, and changes `state` to what is known after it.
    fn step(&mut self, node: usize, state: &mut State) {
        let error = match &self.nodes[node].action {
            Action::Start | Action::Join => None,
            Action::Read(place, span) => self
                .check_there(state, place, *span)
                .or_else(|| self.check_free(node, state, place, Access::Read, *span)),
            Action::Write(place, span) => self
                .check_there(state, place, *span)
                .or_else(|| self.check_free(node, state, place, Access::Change, *span)),
            Action::Replace(place, span) => {
                let free = self.check_free(node, state, place, Access::Change, *span);
                let part = match place.fields[..] {
                    [] => None,
                    [(_, Some(field))] => Some(field),
                    _ => Some(usize::MAX),
                };
                let there = match part {
                    // This replaces what it points to, if it does.
                    None if !self.function.locals[place.local].is_own() => {
                        let error = self.check_there(state, place, *span);
                        state.gone.remove(&(place.local, None));
                        error
                    }
                    // All of its fields go with it, and what it borrows.
                    None => {
                        state.gone.retain(|(local, _), _| *local != place.local);
                        state.holds.remove(&place.local);
                        None
                    }
                    Some(field) if state.gone.contains_key(&(place.local, Some(field))) => {
                        state.gone.remove(&(place.local, Some(field)));
                        None
                    }
                    Some(_) => self.check_there(state, place, *span),
                };
                there.or(free)
            }
            Action::Move(place, _, span) => {
                let error = self
                    .check_there(state, place, *span)
                    .or_else(|| self.check_free(node, state, place, Access::Change, *span));
                self.take(node, state, place);
                error
            }
            Action::Borrow(to, place, how, span) => {
                let access = match how {
                    Borrow::Read => Access::Read,
                    _ => Access::Change,
                };
                let error = self
                    .check_there(state, place, *span)
                    .or_else(|| self.check_free(node, state, place, access, *span));
                let inside = self.inside(state, place);
                let mut held = Held {
                    near: BTreeSet::new(),
                    far: inside.all().copied().collect(),
                };
                if let Borrow::Take(_) = how {
                    self.take(node, state, place);
                } else {
                    let is_pointer = self.function.locals[place.local].is_pointer();
                    if let Some(through) = state.holds.get(&place.local).filter(|_| is_pointer) {
                        // What is borrowed through a pointer is still lent to it.
                        held.near.extend(&through.near);
                    }
                    // Nothing can change what a slice views, so that is only lent
                    // to the slice.
                    if !self.opened.contains(&place.local) {
                        held.near.insert(Loan::Here(node));
                    }
                }
                state.holds.insert(*to, held);
                state.gone.remove(&(*to, None));
                error
            }
            Action::Use(local, span) => self.check_there(state, &Place::local(*local), *span),
            Action::Point(to, from) => {
                state.holds.insert(*to, called(state, from));
                state.gone.remove(&(*to, None));
                None
            }
            Action::Open(to, place, span) => {
                let error = self
                    .check_there(state, place, *span)
                    .or_else(|| self.check_free(node, state, place, Access::Read, *span));
                state.holds.insert(*to, self.inside(state, place));
                error
            }
            Action::Give {
                to,
                from,
                only_params,
                span,
            } => {
                let mut held = self.source(state, from);
                if *only_params {
                    held.keep_before();
                }
                self.give(state, to, held, *only_params, *span)
            }
            Action::End(pointer, span) => match pointer {
                Some(pointer) => self.check_outlives(&state.holds[pointer], *span),
                None => self.check_end(node, state),
            },
        };
        // Nothing used later can depend on those that are not.
        let live = &self.live[node];
        state.holds.retain(|local, _| live.contains(local));
        if let Some(error) = error {
            self.error(node, error);
        }
    }

    /// What the slices in a place could borrow.
    fn inside(&self, state: &State, place: &Place<'db>) -> Held {
        let Some(held) = state.holds.get(&place.local) else {
            return Held::default();
        };
        match self.function.locals[place.local].is_pointer() {
            true => Held {
                near: held.far.clone(),
                far: held.far.clone(),
            },
            false => held.clone(),
        }
    }

    fn source(&self, state: &State, source: &Source<'_, 'db>) -> Held {
        match source {
            Source::Place(place) => self.inside(state, place),
            Source::Pointer(local) => state.holds.get(local).cloned().unwrap_or_default(),
            Source::Call(all) => called(state, all),
        }
    }

    /// Puts slices that borrow this in a place.
    fn give(
        &self,
        state: &mut State,
        to: &Place<'db>,
        held: Held,
        only_params: bool,
        span: Span,
    ) -> Option<Error> {
        let local = &self.function.locals[to.local];
        let known = state.holds.entry(to.local).or_default();
        if !local.is_pointer() {
            known.add(&held);
            return None;
        }
        if local.is_own() {
            known.far.extend(held.all());
            return None;
        }
        // What this function makes, a caller knows to borrow the arguments.
        let is_result = to.local < self.function.params && local.name.is_none();
        if is_result || to.local == 0 && self.function.init.is_some() {
            known.far.extend(held.all());
            return self.check_outlives(&held, span);
        }
        // Whoever calls this knows that a `T` can go wherever there is one.
        if only_params {
            known.far.extend(held.all());
            return None;
        }
        // Nor could anyone know of anything else that it did not borrow.
        let new = held.all().find(|loan| !known.far.contains(loan))?;
        let new = match new {
            Loan::Before(local) => self.name(&Place::local(*local)),
            Loan::Here(node) => match self.nodes[*node].action.place() {
                Some(place) => self.name(place),
                None => unreachable!("only a borrow is held"),
            },
        };
        let name = self.name(&Place::local(to.local));
        let message = match to.local < self.function.params {
            true => format!("a caller could not know that {name} now borrows {new}"),
            false => format!("{name} can only hold what it borrows already, and not {new}"),
        };
        Some(Error::new(span, message))
    }

    fn take(&self, node: usize, state: &mut State, place: &Place<'db>) {
        if self.function.locals[place.local].name.is_some() {
            state.gone.insert((place.local, None), Gone::Moved(node));
        }
    }

    /// The name of what source would call a place.
    fn name(&self, place: &Place<'db>) -> String {
        match place.show(self.db, &self.function.locals) {
            Some(name) => format!("`{name}`"),
            // Such as what a `with` entered, which its end uses.
            None if self.function.locals[place.local].is_pointer() => "what is lent here".into(),
            None => "a value built here".into(),
        }
    }

    /// Checks that a place has a value.
    fn check_there(&self, state: &State, place: &Place<'db>, span: Span) -> Option<Error> {
        if let Some(gone) = state.gone.get(&(place.local, None)) {
            let name = self.function.locals[place.local].name.as_ref();
            let name = name.expect("a temporary is set before it is used");
            let Gone::Moved(node) = gone else {
                return Some(Error::new(
                    span,
                    format!("`{name}` may not have a value here"),
                ));
            };
            let (moved, at) = match &self.nodes[*node].action {
                Action::Move(_, moved, at) => (moved.clone(), *at),
                Action::Borrow(_, _, Borrow::Take(callee), at) => {
                    (Moved::Call(callee.clone()), *at)
                }
                _ => unreachable!("only these move a value"),
            };
            let message = match moved {
                Moved::Var(to) => {
                    format!("`{name}` was moved to `{to}`; use `{to}`, or write `copy({name})`")
                }
                Moved::Call(to) => format!(
                    "`{to}` took ownership of `{name}`; \
                     declare it a `ref[..]` there to only read it, or pass `copy({name})`"
                ),
                Moved::Other => {
                    format!("`{name}` was already moved; write `copy({name})` where it was")
                }
            };
            return Some(label(Error::new(span, message), at, "it was moved here"));
        }
        // Only the `self` of an `__init__` is there without its fields.
        let mut fields = state.gone.range((place.local, Some(0))..);
        let ((local, Some(field)), _) = (match place.fields.first() {
            Some((_, field)) => state.gone.get_key_value(&(place.local, *field)),
            None => fields.next(),
        })?
        else {
            return None;
        };
        if *local != place.local {
            return None;
        }
        let of = self.function.init.expect("only an `__init__` has these");
        let part = Place::local(place.local).field(self.db, Ty::Class(of), *field);
        let message = format!("{} is not set yet", self.name(&part));
        Some(Error::new(span, message))
    }

    /// Checks that nothing that is used later borrows a place, or that both only
    /// read it.
    fn check_free(
        &self,
        node: usize,
        state: &State,
        place: &Place<'db>,
        access: Access,
        span: Span,
    ) -> Option<Error> {
        let set = self.nodes[node].action.sets(self.function);
        let later = self.live[node]
            .iter()
            .filter(|pointer| set != Some(**pointer));
        for pointer in later {
            for loan in state.holds.get(pointer).into_iter().flat_map(Held::all) {
                let &Loan::Here(loan) = loan else {
                    continue;
                };
                let Action::Borrow(_, lent, how, at) = &self.nodes[loan].action else {
                    unreachable!("only a borrow is held");
                };
                let both_read = access == Access::Read && **how == Borrow::Read;
                if both_read || !lent.overlaps(place) {
                    continue;
                }
                let lent = self.name(lent);
                let message = match &self.function.locals[*pointer].name {
                    Some(name) => format!("`{name}` still borrows {lent}"),
                    None => format!("{lent} is already borrowed"),
                };
                return Some(label(Error::new(span, message), *at, "it was lent here"));
            }
        }
        None
    }

    /// Checks that what a function lends is there after it returns.
    fn check_outlives(&self, held: &Held, span: Span) -> Option<Error> {
        for loan in held.all() {
            let Loan::Here(loan) = loan else {
                continue;
            };
            let Action::Borrow(_, lent, ..) = &self.nodes[*loan].action else {
                unreachable!("only a borrow is held");
            };
            let local = &self.function.locals[lent.local];
            // What an `__init__` makes moves to where its caller wants it.
            if lent.local == 0 && self.function.init.is_some() {
                let part = self.name(lent);
                let message = format!("`self` cannot borrow {part}, which is a part of it");
                return Some(Error::new(span, message));
            }
            // One that borrows something else holds the loan of that too.
            if !local.is_own() {
                continue;
            }
            let message = match &local.name {
                Some(name) => format!("`{name}` does not outlive this call"),
                None => "this borrows a value that does not outlive the call".into(),
            };
            return Some(Error::new(span, message));
        }
        None
    }

    /// Checks what has to be so when a function ends.
    fn check_end(&self, node: usize, state: &State) -> Option<Error> {
        let at = self.def.name_span(self.db);
        let sig = signature(self.db, self.def);
        let is_last = node == self.nodes.len() - 1;
        if is_last && sig.returns != Ty::None {
            let returns = sig.returns.show(self.db);
            return Some(Error::new(
                at,
                format!("not every path returns a `{returns}`"),
            ));
        }
        self.function.init?;
        self.check_there(state, &Place::local(0), at)
    }
}

/// What the result of a call borrows, if it is made of these arguments.
fn called(state: &State, all: &[Lent]) -> Held {
    let mut held = Held::default();
    for lent in all {
        let Some(from) = state.holds.get(&lent.pointer) else {
            continue;
        };
        if lent.itself {
            held.near.extend(&from.near);
        }
        if lent.viewed {
            held.near.extend(&from.far);
        }
        held.far.extend(&from.far);
    }
    held
}

/// Adds a way to get to a node, and says whether that is news to it.
fn reach(known: &mut Option<State>, state: State) -> bool {
    match known {
        Some(known) => known.join(&state),
        None => {
            *known = Some(state);
            true
        }
    }
}

fn label(mut error: Error, at: Span, text: &str) -> Error {
    if at != error.span {
        error.labels.push((at, text.into()));
    }
    error
}
