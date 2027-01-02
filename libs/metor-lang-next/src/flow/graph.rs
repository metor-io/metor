//! Makes a function a graph of what it does that matters to the borrow checker.

use ruff_python_ast::name::Name;
use salsa::Database;
use smallvec::{SmallVec, smallvec};

use crate::db::Def;
use crate::mir::{Borrow, Expr, ExprKind, Function, Home, LocalId, Place, Stmt};
use crate::syntax::Span;
use crate::types::{Instance, Mode, Param, Signature, Ty, declared, type_params};

/// The nodes of a function, in the order of its source. The first is where it
/// starts, and the last is where it ends if it does not return before.
pub(super) fn graph<'a, 'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    function: &'a Function<'db>,
) -> Vec<Node<'a, 'db>> {
    let mut graph = Graph {
        db,
        function,
        nodes: Vec::new(),
        heads: Nodes::new(),
        loops: Vec::new(),
    };
    graph.push(Action::Start);
    graph.block(&function.body);
    graph.push(Action::End(None, def.name_span(db)));
    graph.nodes
}

/// What a statement does that matters here.
pub(super) enum Action<'a, 'db> {
    Start,
    /// Only joins other paths.
    Join,
    Read(&'a Place<'db>, Span),
    /// Changes a part of what is there.
    Write(&'a Place<'db>, Span),
    /// Replaces all that is there.
    Replace(&'a Place<'db>, Span),
    /// Takes the value out of the place, to give it to something else.
    Move(&'a Place<'db>, Moved, Span),
    /// Points the local to the place.
    Borrow(LocalId, &'a Place<'db>, &'a Borrow, Span),
    /// Uses a pointer itself.
    Use(LocalId, Span),
    /// Points the local to nothing, or to what a call could have found in these.
    Point(LocalId, SmallVec<[Lent; 2]>),
    /// Points the local to what the slice at the place views.
    Open(LocalId, &'a Place<'db>, Span),
    /// Puts slices in a place. They can be `only_params`: what is in a `T`, which
    /// is as it was before the call, since nothing here can make a `T`.
    Give {
        to: &'a Place<'db>,
        from: Source<'a, 'db>,
        only_params: bool,
        span: Span,
    },
    /// Returns, perhaps with a pointer.
    End(Option<LocalId>, Span),
}

/// What slices that are put somewhere borrow.
pub(super) enum Source<'a, 'db> {
    /// Whatever those do that are at a place.
    Place(&'a Place<'db>),
    /// What a pointer does.
    Pointer(LocalId),
    /// What a call could have made them of.
    Call(SmallVec<[Lent; 2]>),
}

/// An argument that the result of a call can borrow, or that another argument can
/// after it.
pub(super) struct Lent {
    pub(super) pointer: LocalId,
    /// Whether that can be in, or view, what the pointer points to.
    pub(super) itself: bool,
    /// Whether that can be in, or view, what slices in there do. If not, there can
    /// still be such slices in it.
    pub(super) viewed: bool,
}

/// Where a value went.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Moved {
    Var(Name),
    Call(Name),
    Other,
}

/// Places in [`Graph::nodes`]. Most nodes have one or two after them.
pub(super) type Nodes = SmallVec<[usize; 2]>;

pub(super) struct Node<'a, 'db> {
    pub(super) action: Action<'a, 'db>,
    pub(super) next: Nodes,
}

struct Graph<'a, 'db> {
    db: &'db dyn Database,
    function: &'a Function<'db>,
    nodes: Vec<Node<'a, 'db>>,
    /// Where control flow is now, which is what the next node follows. After an
    /// `if` that can be many nodes, and after a `return` there are none.
    heads: Nodes,
    /// The loops around this, from the outside in.
    loops: Vec<OpenLoop>,
}

/// A loop whose body is being added.
struct OpenLoop {
    /// The node that each round starts from.
    start: usize,
    /// The heads at each `break`, which what comes after the loop follows.
    breaks: Nodes,
}

impl<'a, 'db> Graph<'a, 'db> {
    fn push(&mut self, action: Action<'a, 'db>) -> usize {
        let node = self.nodes.len();
        self.nodes.push(Node {
            action,
            next: Nodes::new(),
        });
        for head in std::mem::replace(&mut self.heads, smallvec![node]) {
            self.nodes[head].next.push(node);
        }
        node
    }

    fn block(&mut self, stmts: &'a [Stmt<'db>]) {
        for stmt in stmts {
            self.stmt(stmt);
        }
    }

    fn stmt(&mut self, stmt: &'a Stmt<'db>) {
        match stmt {
            Stmt::Set(to, value, span) => {
                self.expr(value);
                let in_register = matches!(self.function.locals[to.local].home, Home::Register(_));
                self.push(match in_register || !to.fields.is_empty() {
                    true => Action::Replace(to, *span),
                    false => Action::Write(to, *span),
                });
                if let ExprKind::Pointer(place, _) = &value.kind {
                    self.push(Action::Give {
                        to,
                        from: Source::Pointer(place.local),
                        only_params: false,
                        span: *span,
                    });
                }
            }
            Stmt::New(to, _, span) => _ = self.push(Action::Replace(to, *span)),
            Stmt::Copy {
                to,
                from,
                ty,
                count,
                takes,
                span,
                ..
            } => {
                // What an `xs[a:b] = ys` views cannot be a part of `xs`, as for a call.
                if count.is_some() {
                    self.push(Action::Write(to, *span));
                }
                let name = self.function.locals[to.local].name.clone();
                self.push(match name.filter(|_| to.fields.is_empty()) {
                    _ if !takes => Action::Read(from, *span),
                    Some(name) => Action::Move(from, Moved::Var(name), *span),
                    None => Action::Move(from, Moved::Other, *span),
                });
                if count.is_none() {
                    self.push(Action::Write(to, *span));
                }
                if ty.can_borrow(self.db) {
                    self.push(Action::Give {
                        to,
                        from: Source::Place(from),
                        only_params: !ty.has_slice(self.db),
                        span: *span,
                    });
                }
            }
            Stmt::Borrow {
                to,
                place,
                how,
                span,
                ..
            } => _ = self.push(Action::Borrow(*to, place, how, *span)),
            Stmt::Open(to, from, span) => _ = self.push(Action::Open(*to, from, *span)),
            Stmt::Check(test) => self.expr(test),
            Stmt::Null(to) => _ = self.push(Action::Point(*to, SmallVec::new())),
            Stmt::Call {
                to,
                callee,
                args,
                span,
            } => {
                // Every pointer is in use until the call, so those come last.
                for value in args.iter().filter(|arg| !arg.is_pointer()) {
                    self.expr(value);
                }
                for pointer in args.iter().filter(|arg| arg.is_pointer()) {
                    self.expr(pointer);
                }
                self.lend(*to, *callee, args, *span);
            }
            Stmt::If {
                test,
                then,
                or_else,
            } => {
                self.expr(test);
                self.fork(|graph| graph.block(then), |graph| graph.block(or_else));
            }
            Stmt::Loop(body) => {
                let start = self.join();
                self.loops.push(OpenLoop {
                    start,
                    breaks: Nodes::new(),
                });
                self.block(body);
                self.go_to(start);
                let done = self.loops.pop().expect("it was pushed above");
                self.heads = done.breaks;
                self.join();
            }
            Stmt::Break(out) => {
                let heads = std::mem::take(&mut self.heads);
                let around = self.loops.iter_mut().nth_back(*out as usize);
                let around = around.expect("a `break` is in a loop");
                around.breaks.extend(heads);
            }
            Stmt::Continue(out) => {
                let around = self.loops.iter().nth_back(*out as usize);
                let around = around.expect("a `continue` is in a loop");
                self.go_to(around.start);
            }
            Stmt::Return(value, span) => {
                let mut pointer = None;
                if let Some(value) = value {
                    self.expr(value);
                    if let ExprKind::Pointer(place, _) = &value.kind {
                        pointer = Some(place.local);
                    }
                }
                self.push(Action::End(pointer, *span));
                self.heads.clear();
            }
        }
    }

    /// Adds what the result of a call borrows, and what it could have put in the
    /// arguments that it can change. This goes only by the types that the callee
    /// declares, in which a `T` is a `T`: it cannot look into one, or make one.
    fn lend(
        &mut self,
        to: Option<LocalId>,
        callee: Instance<'db>,
        args: &'a [Expr<'db>],
        span: Span,
    ) {
        let sig = &*declared(self.db, callee);
        // If the result is in memory, the first argument says where that goes. An
        // `__init__` has that instead of a `self`.
        let first = args.len() - sig.params.len();
        let args = args.iter().map(|arg| match &arg.kind {
            ExprKind::Pointer(place, _) => Some(place.local),
            _ => None,
        });
        let args: SmallVec<[_; 4]> = args.collect();
        let params = sig.params.iter().zip(args[first..].iter().copied());
        if let Some(to) = to {
            if self.function.locals[to].is_pointer() {
                let lent = params
                    .clone()
                    .filter_map(|(param, arg)| self.lent(callee, sig, sig.returns, param, arg?));
                self.push(Action::Point(to, lent.collect()));
            }
        } else if let Some(Some(out)) = args.first() {
            let made = |sig: &Signature<'db>| match sig.params.first() {
                Some(param) if param.mode == Mode::Init => param.ty,
                _ => sig.returns,
            };
            let real = made(&callee.signature(self.db));
            let made = made(sig);
            let lent = params
                .clone()
                .filter_map(|(param, arg)| self.lent(callee, sig, made, param, arg?));
            let lent = lent.collect();
            if real.can_borrow(self.db) {
                self.give(*out, lent, !real.has_slice(self.db), span);
            }
        }
        for (param, pointer) in params.clone() {
            let Some(pointer) = pointer.filter(|_| param.mode == Mode::Change) else {
                continue;
            };
            let others = params.clone().filter_map(|(other, arg)| {
                let is_source = other != param && self.shares(callee, param.ty, other.ty);
                Some(Lent {
                    pointer: arg.filter(|_| is_source)?,
                    itself: false,
                    viewed: true,
                })
            });
            let others: SmallVec<[_; 2]> = others.collect();
            if !others.is_empty() {
                let types = callee.types(self.db).iter();
                let only_params = !types.clone().any(|ty| ty.has_slice(self.db));
                self.give(pointer, others, only_params, span);
            }
        }
    }

    /// What a result of the type `made` can borrow of an argument, if anything. Both
    /// types are as the callee declares them.
    fn lent(
        &self,
        callee: Instance<'db>,
        sig: &Signature<'db>,
        made: Ty<'db>,
        param: &Param<'db>,
        pointer: LocalId,
    ) -> Option<Lent> {
        let (itself, viewed, through) = match sig.lends {
            _ if param.mode == Mode::Init => return None,
            None => {
                let is_any = made.has_slice(self.db) && param.ty.is_open(self.db);
                let through = made.has_slice(self.db) && param.ty.has_slice(self.db);
                let itself = is_any && param.mode != Mode::Own || can_view(self.db, made, param);
                (itself, true, through || is_any)
            }
            Some(Mode::Read) => {
                let made = made.payload(self.db);
                let mut types = param.ty.viewed(self.db).into_iter();
                let is_any = made.is_open(self.db) || param.ty.is_open(self.db);
                let viewed = is_any || types.any(|ty| ty.contains(self.db, made));
                let is_in = is_any || param.ty.contains(self.db, made);
                let is_in = is_in && param.mode != Mode::Own;
                (is_in, viewed, viewed)
            }
            // Nothing changes what a slice views.
            Some(_) => (param.mode == Mode::Change, false, false),
        };
        let is_source = itself || through || self.shares(callee, made, param.ty);
        is_source.then_some(Lent {
            pointer,
            itself,
            viewed,
        })
    }

    /// Whether two types that a callee declares have a `T` in common that borrows
    /// something in this call.
    fn shares(&self, callee: Instance<'db>, a: Ty<'db>, b: Ty<'db>) -> bool {
        // What a protocol says of its `T` is about what its class has in it.
        if a.is_open(self.db) || b.is_open(self.db) {
            return a.can_borrow(self.db) && b.can_borrow(self.db);
        }
        let params = type_params(self.db, callee.def(self.db)).iter();
        params.zip(callee.types(self.db)).any(|(param, ty)| {
            ty.can_borrow(self.db) && a.mentions(self.db, *param) && b.mentions(self.db, *param)
        })
    }

    /// Adds that what a pointer was borrowed from now has slices of these.
    fn give(&mut self, pointer: LocalId, from: SmallVec<[Lent; 2]>, only_params: bool, span: Span) {
        let mut borrows = self
            .nodes
            .iter()
            .rev()
            .filter_map(|node| match node.action {
                Action::Borrow(to, place, ..) if to == pointer => Some(place),
                _ => None,
            });
        let to = borrows.next().expect("it was lent for this call");
        self.push(Action::Give {
            to,
            from: Source::Call(from),
            only_params,
            span,
        });
    }

    /// Adds two paths, of which one runs.
    fn fork(&mut self, then: impl FnOnce(&mut Self), or_else: impl FnOnce(&mut Self)) {
        let fork = self.heads.clone();
        then(self);
        let after = std::mem::replace(&mut self.heads, fork);
        or_else(self);
        self.heads.extend(after);
        if self.heads.len() > 2 {
            self.join();
        }
    }

    /// Adds a node for what comes from many. If nothing gets there, that stays
    /// so.
    fn join(&mut self) -> usize {
        let dead = self.heads.is_empty();
        let node = self.push(Action::Join);
        if dead {
            self.heads.clear();
        }
        node
    }

    fn go_to(&mut self, node: usize) {
        for head in std::mem::take(&mut self.heads) {
            self.nodes[head].next.push(node);
        }
    }

    fn expr(&mut self, e: &'a Expr<'db>) {
        match &e.kind {
            ExprKind::Load(place, span) => _ = self.push(Action::Read(place, *span)),
            ExprKind::Pointer(place, span) => _ = self.push(Action::Use(place.local, *span)),
            ExprKind::If(parts) => {
                let [test, then, or_else] = &**parts;
                self.expr(test);
                self.fork(|graph| graph.expr(then), |graph| graph.expr(or_else));
            }
            _ => {
                for part in e.parts() {
                    self.expr(part);
                }
            }
        }
    }
}

/// Whether something that a call `made` can have a slice of an argument, rather
/// than only of what is behind one.
fn can_view<'db>(db: &'db dyn Database, made: Ty<'db>, param: &Param<'db>) -> bool {
    if param.mode == Mode::Own {
        return false;
    }
    let contents = param.ty.contents(db).into_iter();
    let arrays = contents.filter_map(|ty| match ty {
        // A slice of what is in each can be made too.
        Ty::Array(array) => Some(array.of(db).once_set(db)),
        _ => None,
    });
    let arrays: SmallVec<[_; 4]> = arrays.collect();
    made.contents(db).iter().any(|ty| match ty {
        Ty::Slice(slice) => arrays.contains(&slice.of(db).once_set(db)),
        _ => false,
    })
}

impl<'db> Action<'_, 'db> {
    /// The place that it is about.
    pub(super) fn place(&self) -> Option<&Place<'db>> {
        match self {
            Action::Read(place, _)
            | Action::Write(place, _)
            | Action::Replace(place, _)
            | Action::Move(place, ..)
            | Action::Open(_, place, _)
            | Action::Borrow(_, place, ..) => Some(place),
            _ => None,
        }
    }

    /// The pointer that it sets, or the variable that it empties.
    pub(super) fn sets(&self, function: &Function<'db>) -> Option<LocalId> {
        match self {
            Action::Borrow(to, ..) | Action::Point(to, _) | Action::Open(to, ..) => Some(*to),
            Action::Replace(place, _) if place.fields.is_empty() => {
                Some(place.local).filter(|local| function.locals[*local].is_own())
            }
            _ => None,
        }
    }
}
