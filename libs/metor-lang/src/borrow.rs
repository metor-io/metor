//! Checks that nothing is used after it moves, or changed while it is lent.
//!
//! Lowering records what a function does to each of its variables, in order.
//! This turns the record into a control-flow graph and runs two analyses: which
//! views may still be used, going backward, and which loans each one holds and
//! what has moved, going forward. A loan matters only while a view that holds
//! it may still be used, so there are no lifetimes to write or infer.
//!
//! It tracks fields but not elements: lending `xs[0]` lends `xs`.

use std::collections::{BTreeMap, BTreeSet};

use salsa::Database;

use crate::syntax::{Error, Span};
use crate::types::{Ty, class};

/// A variable, or a value that has no name.
pub(crate) struct Root<'db> {
    pub label: Label,
    pub ty: Ty<'db>,
    pub kind: RootKind,
    /// Whether it holds loans: a view, or something that has one inside.
    pub holds: bool,
    /// For what looks at something that borrows, a root with only the loans of
    /// that, and not the one of what it is in. What is read from a view of a
    /// list of text borrows the text, and not the list.
    pub inner: Option<u32>,
}

#[derive(Clone)]
pub(crate) enum Label {
    Var(String),
    /// What a `for` loop goes over.
    Loop,
    /// What a `with` entered, until it leaves it.
    With,
    /// An argument, until its call.
    Argument,
    /// A value built here.
    Temp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootKind {
    /// Lives in this function, and ends with it.
    Owned,
    /// Belongs to a caller.
    Borrowed,
    /// Holds loans. What it looks at belongs to someone else.
    View,
}

/// A root, or a field inside one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Path {
    pub root: u32,
    pub fields: Vec<u32>,
}

impl Path {
    pub(crate) fn root(root: u32) -> Self {
        Path {
            root,
            fields: Vec::new(),
        }
    }

    pub(crate) fn field(mut self, field: usize) -> Self {
        self.fields.push(field as u32);
        self
    }

    fn overlaps(&self, other: &Path) -> bool {
        let len = self.fields.len().min(other.fields.len());
        self.root == other.root && self.fields[..len] == other.fields[..len]
    }
}

/// Where a value went.
#[derive(Clone, Debug)]
pub(crate) enum Moved {
    Var(String),
    Call(String),
    Other,
}

pub(crate) enum Event {
    Read(Path, Span),
    /// Changes part of something.
    Change(Path, Span),
    /// Replaces the whole of a root, even one that moved.
    Write(u32, Span),
    Move(u32, Moved, Span),
    /// Makes `0`, which can hold loans, hold none.
    View(u32),
    /// Lends `path` to the view `holder`.
    Lend {
        holder: u32,
        path: Path,
        mutable: bool,
        span: Span,
    },
    /// Gives `holder` the loans `from` has too.
    Join {
        holder: u32,
        from: u32,
    },
    /// Makes `0`, a parameter, hold what its caller lent it.
    Given(u32),
    /// Lets what `0` borrows outlive this call.
    Give(u32, Span),
    /// Puts what borrows as `from` does in `holder`, which a caller has. The
    /// caller only knows of what `holder` borrowed before.
    Keep {
        holder: u32,
        from: u32,
        span: Span,
    },
    If(Vec<Event>, Vec<Event>),
    Loop(Vec<Event>),
    Break,
    Continue,
    Return,
}

enum Loan<'a> {
    Lent {
        path: &'a Path,
        mutable: bool,
    },
    /// Whatever the caller lent to this parameter.
    Given(u32),
}

#[derive(Default)]
struct Block<'a> {
    /// Each event, and the loan it makes.
    events: Vec<(&'a Event, Option<usize>)>,
    next: Vec<usize>,
}

#[derive(Default)]
struct Graph<'a> {
    blocks: Vec<Block<'a>>,
    loans: Vec<Loan<'a>>,
}

impl<'a> Graph<'a> {
    fn block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }

    fn edge(&mut self, from: Option<usize>, to: usize) {
        if let Some(from) = from {
            self.blocks[from].next.push(to);
        }
    }

    /// Adds `events` after the block `at`, returning the block they end in.
    /// Nothing runs after a `return`, `break`, or `continue`.
    fn add(
        &mut self,
        events: &'a [Event],
        mut at: Option<usize>,
        around: Option<(usize, usize)>,
    ) -> Option<usize> {
        for event in events {
            let here = at?;
            match event {
                Event::If(then, orelse) => {
                    let (a, b) = (self.block(), self.block());
                    self.edge(at, a);
                    self.edge(at, b);
                    let ends = [
                        self.add(then, Some(a), around),
                        self.add(orelse, Some(b), around),
                    ];
                    at = ends.iter().any(Option::is_some).then(|| self.block());
                    if let Some(after) = at {
                        ends.into_iter().for_each(|end| self.edge(end, after));
                    }
                }
                Event::Loop(body) => {
                    let (head, exit) = (self.block(), self.block());
                    self.edge(at, head);
                    let end = self.add(body, Some(head), Some((head, exit)));
                    self.edge(end, head);
                    at = Some(exit);
                }
                Event::Break | Event::Continue => {
                    if let Some((head, exit)) = around {
                        let to = if let Event::Break = event { exit } else { head };
                        self.edge(at, to);
                    }
                    at = None;
                }
                Event::Return => at = None,
                Event::Lend { path, mutable, .. } => {
                    self.loans.push(Loan::Lent {
                        path,
                        mutable: *mutable,
                    });
                    let loan = Some(self.loans.len() - 1);
                    self.blocks[here].events.push((event, loan));
                }
                Event::Given(param) => {
                    self.loans.push(Loan::Given(*param));
                    let loan = Some(self.loans.len() - 1);
                    self.blocks[here].events.push((event, loan));
                }
                _ => self.blocks[here].events.push((event, None)),
            }
        }
        at
    }
}

type Live = BTreeSet<u32>;

/// What holds at a point, on some path to it.
#[derive(Clone, Default)]
struct State<'a> {
    loans: BTreeMap<u32, BTreeSet<usize>>,
    moved: BTreeMap<u32, &'a Moved>,
}

impl State<'_> {
    /// Adds what `other` has, returning whether that was anything new.
    fn join(&mut self, other: &Self) -> bool {
        let mut changed = false;
        for (holder, loans) in &other.loans {
            let mine = self.loans.entry(*holder).or_default();
            let before = mine.len();
            mine.extend(loans);
            changed |= mine.len() != before;
        }
        for (root, moved) in &other.moved {
            changed |= !self.moved.contains_key(root);
            self.moved.entry(*root).or_insert(*moved);
        }
        changed
    }
}

pub(crate) struct Checker<'a, 'db> {
    pub db: &'db dyn Database,
    pub roots: &'a [Root<'db>],
}

impl<'db> Checker<'_, 'db> {
    /// Reports what `events` do wrong.
    pub(crate) fn check(&self, events: &[Event]) -> Vec<Error> {
        let mut graph = Graph::default();
        let entry = graph.block();
        graph.add(events, Some(entry), None);
        let matters = |(event, _): &(&Event, _)| {
            use Event::{Give, Keep, Lend, Move};
            matches!(event, Lend { .. } | Move(..) | Give(..) | Keep { .. })
        };
        let mut blocks = graph.blocks.iter();
        if !blocks.any(|block| block.events.iter().any(matters)) {
            return Vec::new();
        }

        let mut live_in = vec![Live::new(); graph.blocks.len()];
        let live_out = |live_in: &[Live], block: usize| {
            let next = graph.blocks[block].next.iter();
            next.flat_map(|next| &live_in[*next]).copied().collect()
        };
        let mut changed = true;
        while changed {
            changed = false;
            for block in (0..graph.blocks.len()).rev() {
                let mut live = live_out(&live_in, block);
                for (event, _) in graph.blocks[block].events.iter().rev() {
                    self.live_before(event, &mut live);
                }
                if live != live_in[block] {
                    live_in[block] = live;
                    changed = true;
                }
            }
        }

        let mut states: Vec<Option<State>> = vec![None; graph.blocks.len()];
        states[entry] = Some(State::default());
        // Process blocks in topological index order (`BTreeSet::pop_first`) so
        // acyclic branches converge in a single pass rather than O(n^3).
        let mut work = BTreeSet::from([entry]);
        while let Some(block) = work.pop_first() {
            let mut state = states[block].clone().expect("queued with a state");
            for (event, loan) in &graph.blocks[block].events {
                step(&mut state, event, *loan);
            }
            for &next in &graph.blocks[block].next {
                // Drop loans held only by views dead on entry to `next`.
                let live = &live_in[next];
                let mut outgoing = state.clone();
                outgoing.loans.retain(|holder, _| live.contains(holder));
                let changed = match &mut states[next] {
                    Some(before) => before.join(&outgoing),
                    none => {
                        *none = Some(outgoing);
                        true
                    }
                };
                if changed {
                    work.insert(next);
                }
            }
        }

        let mut errors = Vec::new();
        for (block, state) in states.into_iter().enumerate() {
            // Without a state, nothing reaches the block.
            let Some(mut state) = state else { continue };
            let events = &graph.blocks[block].events;
            let mut live: Live = live_out(&live_in, block);
            let mut after = Vec::with_capacity(events.len());
            for (event, _) in events.iter().rev() {
                after.push(live.clone());
                self.live_before(event, &mut live);
            }
            for ((event, loan), live) in events.iter().zip(after.iter().rev()) {
                if let Some(error) = self.error(&graph.loans, &state, live, event) {
                    errors.push(error);
                }
                step(&mut state, event, *loan);
            }
        }
        // A block can be reached with one mistake along many paths.
        errors.sort_by_key(|error: &Error| (error.span.start, error.span.end));
        errors.dedup();
        errors
    }

    /// Turns the views live after `event` into those live before it.
    fn live_before(&self, event: &Event, live: &mut Live) {
        let used = match event {
            Event::View(holder) => {
                live.remove(holder);
                return;
            }
            Event::Read(path, _) | Event::Change(path, _) | Event::Lend { path, .. } => path.root,
            // Useful only if the view it goes to is.
            Event::Join { holder, from } if live.contains(holder) => *from,
            Event::Give(view, _) | Event::Keep { from: view, .. } => *view,
            _ => return,
        };
        if self.roots[used as usize].holds {
            live.insert(used);
        }
    }

    fn error(&self, loans: &[Loan], state: &State, live: &Live, event: &Event) -> Option<Error> {
        let whole;
        let (path, writes, holder, span) = match event {
            Event::Read(path, span) => (path, false, None, *span),
            Event::Change(path, span) => (path, true, None, *span),
            Event::Write(root, span) | Event::Move(root, _, span) => {
                whole = Path::root(*root);
                (&whole, true, None, *span)
            }
            Event::Lend {
                holder,
                path,
                mutable,
                span,
            } => (path, *mutable, Some(holder), *span),
            Event::Give(view, span) => {
                let held = state.loans.get(view)?;
                let mut roots = held.iter().filter_map(|loan| match loans[*loan] {
                    Loan::Lent { path, .. } => Some(path.root),
                    Loan::Given(_) => None,
                });
                let root = roots.find(|root| self.kind(*root) == RootKind::Owned)?;
                let message = match &self.roots[root as usize].label {
                    Label::Var(name) => format!("`{name}` does not outlive this call"),
                    _ => "this borrows a value that does not outlive the call".into(),
                };
                return Some(Error {
                    span: *span,
                    message,
                });
            }
            Event::Keep { holder, from, span } => {
                // A local that is a borrow knows what the original borrowed.
                let inner = self.roots[*holder as usize].inner;
                let known = inner.and_then(|inner| state.loans.get(&inner));
                let mut held = state.loans.get(from)?.iter();
                let new = held.find(|loan| match &loans[**loan] {
                    Loan::Given(root) if root == holder => false,
                    _ => !known.is_some_and(|known| known.contains(loan)),
                })?;
                let new = &loans[*new];
                let lent = match new {
                    Loan::Lent { path, .. } => self.display(path),
                    Loan::Given(root) => self.display(&Path::root(*root)),
                };
                let name = self.display(&Path::root(*holder));
                let message = match self.kind(*holder) {
                    RootKind::View => {
                        format!("{name} is a borrow, so it cannot be made to borrow {lent}")
                    }
                    _ => format!("a caller could not know that {name} now borrows {lent}"),
                };
                return Some(Error {
                    span: *span,
                    message,
                });
            }
            _ => return None,
        };
        let error = |message| Some(Error { span, message });
        if let Some(moved) = state.moved.get(&path.root)
            && !matches!(event, Event::Write(..))
        {
            let Label::Var(name) = &self.roots[path.root as usize].label else {
                return None;
            };
            return error(match moved {
                Moved::Var(to) => {
                    format!("`{name}` was moved to `{to}`; use `{to}`, or write `copy({name})`")
                }
                Moved::Call(to) => format!("`{to}` took ownership of `{name}`"),
                Moved::Other => {
                    format!("`{name}` was already moved; write `copy({name})` where it was")
                }
            });
        }
        for (view, held) in &state.loans {
            if !live.contains(view) || holder == Some(view) {
                continue;
            }
            for loan in held {
                let Loan::Lent {
                    path: lent,
                    mutable,
                } = &loans[*loan]
                else {
                    continue;
                };
                if (writes || *mutable) && lent.overlaps(path) {
                    let lent = self.display(lent);
                    return error(match &self.roots[*view as usize].label {
                        Label::Var(name) => format!("`{name}` still borrows {lent}"),
                        Label::Loop => format!("the loop borrows {lent}"),
                        Label::With => format!("the `with` borrows {lent}"),
                        Label::Temp if self.is_entered(path) => {
                            "this still borrows what the `with` entered, and `__exit__` changes that"
                                .into()
                        }
                        Label::Argument | Label::Temp => {
                            format!("this call already borrows {lent}")
                        }
                    });
                }
            }
        }
        None
    }

    fn is_entered(&self, path: &Path) -> bool {
        matches!(self.roots[path.root as usize].label, Label::With)
    }

    fn kind(&self, root: u32) -> RootKind {
        self.roots[root as usize].kind
    }

    /// Writes `path` as the source would, in backticks.
    fn display(&self, path: &Path) -> String {
        let root = &self.roots[path.root as usize];
        let mut text = match &root.label {
            Label::Var(name) => name.clone(),
            Label::With => return "what the `with` entered".into(),
            _ => return "a value built here".into(),
        };
        let mut ty = root.ty.clone();
        for field in &path.fields {
            if let Ty::Option(inner) = ty {
                ty = *inner;
            }
            let Ty::Struct(def) = ty else { break };
            let Some(field) = class(self.db, def).fields.get(*field as usize) else {
                break;
            };
            text.push('.');
            text.push_str(&field.name);
            ty = field.ty.clone();
        }
        format!("`{text}`")
    }
}

fn step<'a>(state: &mut State<'a>, event: &'a Event, loan: Option<usize>) {
    match event {
        Event::Write(root, _) => {
            state.moved.remove(root);
        }
        Event::Move(root, to, _) => {
            state.moved.entry(*root).or_insert(to);
        }
        Event::View(holder) => {
            state.loans.remove(holder);
        }
        Event::Lend { holder, path, .. } => {
            // Lending from a view lends what it looks at.
            let inherited = state.loans.get(&path.root).cloned().unwrap_or_default();
            let held = state.loans.entry(*holder).or_default();
            held.extend(inherited);
            held.extend(loan);
        }
        Event::Given(param) => {
            state.loans.entry(*param).or_default().extend(loan);
        }
        Event::Join { holder, from } => {
            let more = state.loans.get(from).cloned().unwrap_or_default();
            state.loans.entry(*holder).or_default().extend(more);
        }
        _ => {}
    }
}
