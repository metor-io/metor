//! Puts the bodies of small functions where they are called, for every backend.
//!
//! This is after [`flow`](crate::flow), so it changes neither which programs are
//! right nor what the errors say. A function is put in place if it is small, returns
//! only at its end, and no call in it stays one, unless that is of an extern.

use salsa::Database;

use crate::lower::lower;
use crate::mir::{Call, Expr, ExprKind, Function, Home, Local, LocalId, Place, Stmt};
use crate::syntax::Span;
use crate::types::{Instance, signature};
use crate::unroll::{size, unroll};

/// The most statements and expressions in a function that is put in place. It has
/// room for the product of two quaternions, or the index of a `FixedList`.
const MAX_SIZE: usize = 80;

/// A function as the backends compile it.
#[salsa::tracked]
pub fn inlined<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Option<Function<'db>> {
    let function = lower(db, instance).as_ref()?;
    Some(inline(db, function))
}

/// Puts small functions in place of the calls in `function`, and then writes out its
/// short loops, of which there are more then.
pub(crate) fn inline<'db>(db: &'db dyn Database, function: &Function<'db>) -> Function<'db> {
    let mut inliner = Inliner {
        db,
        locals: function.locals.clone(),
        shared: Vec::new(),
        calls: Vec::new(),
    };
    let mut body = inliner.block(&function.body);
    build_result(&mut body, &inliner.locals);
    let mut function = Function {
        locals: inliner.locals,
        params: function.params,
        result: function.result,
        init: function.init,
        body,
        calls: inliner.calls,
    };
    unroll(&mut function);
    function
}

/// What to put in place of a call of this, unless it has to stay a call. Callers
/// depend on nothing else in the body, so few change if a large one does.
#[salsa::tracked(cycle_result = leads_back)]
fn small<'db>(db: &'db dyn Database, callee: Instance<'db>) -> Option<Function<'db>> {
    if signature(db, callee.def(db)).external.is_some() {
        return None;
    }
    let function = lower(db, callee).as_ref()?;
    let returns_early = match function.body.split_last() {
        Some((Stmt::Return(..), before)) => has_return(before),
        _ => has_return(&function.body),
    };
    if returns_early || size(&function.body) > MAX_SIZE {
        return None;
    }
    let function = inline(db, function);
    let mut calls = function.calls.iter();
    let is_extern = |call: &Call<'db>| signature(db, call.callee.def(db)).external.is_some();
    let is_small = calls.all(is_extern) && size(&function.body) <= MAX_SIZE;
    is_small.then_some(function)
}

/// A function that can call itself has to stay a call.
fn leads_back<'db>(_: &'db dyn Database, _: salsa::Id, _: Instance<'db>) -> Option<Function<'db>> {
    None
}

/// If a function builds a variable, only to copy that to its result at the end, this
/// makes it build the result.
fn build_result(body: &mut Vec<Stmt<'_>>, locals: &[Local]) {
    let [
        before @ ..,
        Stmt::Copy { to, from, .. },
        Stmt::Return(None, _),
    ] = &body[..]
    else {
        return;
    };
    let is_whole = |place: &Place<'_>| place.fields.is_empty() && place.offset == 0;
    let (result, built) = (to.local, from.local);
    let is_own = matches!(locals[built].home, Home::Memory(_));
    // The pointer to the result comes first, if there is one. A parameter has a name.
    let is_result = result == 0 && locals[0].name.is_none();
    if !is_result || !is_whole(to) || !is_whole(from) || !is_own || uses(before, result) {
        return;
    }
    let mut homes: Vec<_> = (0..locals.len()).collect();
    homes[built] = result;
    body.truncate(body.len() - 2);
    renumber(body, &homes);
}

/// Whether a place in `stmts` is in this local.
fn uses(stmts: &[Stmt<'_>], local: LocalId) -> bool {
    fn in_expr(e: &Expr<'_>, local: LocalId) -> bool {
        let here = match &e.kind {
            ExprKind::Load(place, _) | ExprKind::Pointer(place, _) => place.local == local,
            _ => false,
        };
        here || e.parts().into_iter().any(|part| in_expr(part, local))
    }
    stmts.iter().any(|stmt| {
        stmt.places().iter().any(|place| place.local == local)
            || stmt.exprs().iter().any(|e| in_expr(e, local))
            || stmt.blocks().into_iter().any(|inner| uses(inner, local))
    })
}

fn has_return(stmts: &[Stmt<'_>]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Return(..) => true,
        _ => stmt.blocks().into_iter().any(has_return),
    })
}

struct Inliner<'db> {
    db: &'db dyn Database,
    /// Those of the function, and then those of what is put in it.
    locals: Vec<Local>,
    /// Those of what is put in it. Only one such body runs at a time, so all of them
    /// share these, and the frame stays small.
    shared: Vec<LocalId>,
    /// The calls that stay.
    calls: Vec<Call<'db>>,
}

impl<'db> Inliner<'db> {
    fn block(&mut self, stmts: &[Stmt<'db>]) -> Vec<Stmt<'db>> {
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            out.push(match stmt {
                Stmt::Call {
                    to,
                    callee,
                    args,
                    span,
                } => {
                    if let Some(function) = small(self.db, *callee) {
                        self.put(function, *to, args, &mut out);
                        continue;
                    }
                    self.calls.push(Call {
                        callee: *callee,
                        span: *span,
                    });
                    stmt.clone()
                }
                Stmt::If {
                    test,
                    then,
                    or_else,
                } => Stmt::If {
                    test: test.clone(),
                    then: self.block(then),
                    or_else: self.block(or_else),
                },
                Stmt::Loop(body) => Stmt::Loop(self.block(body)),
                _ => stmt.clone(),
            });
        }
        out
    }

    /// Adds the body of `function` to `out`, which leaves its result in `to`.
    fn put(
        &mut self,
        function: &Function<'db>,
        to: Option<LocalId>,
        args: &[Expr<'db>],
        out: &mut Vec<Stmt<'db>>,
    ) {
        let lent = match function.body.last() {
            Some(Stmt::Return(Some(value), _)) => pointer(value),
            _ => None,
        };
        let result = match function.body.last() {
            Some(Stmt::Return(Some(value), _)) => register(value, &function.locals),
            _ => None,
        };
        // An argument would change too early if the result goes there.
        let mut read = args.iter().map(|arg| register(arg, &self.locals));
        let result = result.filter(|_| !read.any(|arg| arg == to));
        // Which local of this function each of the other's is.
        let mut locals = Vec::with_capacity(function.locals.len());
        for (i, local) in function.locals.iter().enumerate() {
            // A call has pointers of its own, for its arguments and for a result that
            // is lent. So those can stand for the other's. So can a register that the
            // other only reads, and the one that its result goes in.
            let same = match args.get(i) {
                Some(arg) => pointer(arg)
                    .or_else(|| register(arg, &self.locals).filter(|_| !sets(&function.body, i))),
                None => to.filter(|_| lent == Some(i) || result == Some(i)),
            };
            locals.push(same.unwrap_or_else(|| self.share(local, &locals)));
        }
        for (arg, local) in args.iter().zip(&locals) {
            if !arg.is_pointer() && register(arg, &self.locals) != Some(*local) {
                let to = Place::local(*local);
                out.push(Stmt::Set(to, arg.clone(), Span::default()));
            }
        }
        self.calls.extend_from_slice(&function.calls);
        let mut body = function.body.clone();
        renumber(&mut body, &locals);
        let end = body.pop_if(|stmt| matches!(stmt, Stmt::Return(..)));
        out.append(&mut body);
        if let (Some(Stmt::Return(Some(value), span)), Some(to), None) = (end, to, lent)
            && register(&value, &self.locals) != Some(to)
        {
            out.push(Stmt::Set(Place::local(to), value, span));
        }
    }

    /// Finds a local like `local` that is not one of `taken`, or adds one.
    fn share(&mut self, local: &Local, taken: &[LocalId]) -> LocalId {
        for id in &self.shared {
            if self.locals[*id].home == local.home && !taken.contains(id) {
                return *id;
            }
        }
        let id = self.locals.len();
        self.locals.push(local.clone());
        self.shared.push(id);
        id
    }
}

/// The local that a pointer is, if this is one.
fn pointer(e: &Expr<'_>) -> Option<LocalId> {
    match &e.kind {
        ExprKind::Pointer(place, _) => {
            debug_assert!(place.offset == 0 && place.indices.is_empty());
            Some(place.local)
        }
        _ => None,
    }
}

/// The register that this only reads, if it is no more than that.
fn register(e: &Expr<'_>, locals: &[Local]) -> Option<LocalId> {
    match &e.kind {
        ExprKind::Load(place, _) if matches!(locals[place.local].home, Home::Register(_)) => {
            Some(place.local)
        }
        _ => None,
    }
}

/// Whether `stmts` put something else in this local.
fn sets(stmts: &[Stmt<'_>], local: LocalId) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Set(to, ..) => to.local == local,
        Stmt::Call { to, .. } => *to == Some(local),
        _ => stmt.blocks().into_iter().any(|inner| sets(inner, local)),
    })
}

/// Makes each local in `stmts` the one that `locals` has for it.
fn renumber(stmts: &mut [Stmt<'_>], locals: &[LocalId]) {
    for stmt in stmts {
        match stmt {
            Stmt::Set(to, value, _) => {
                renumber_place(to, locals);
                renumber_expr(value, locals);
            }
            Stmt::New(place, ..) => renumber_place(place, locals),
            Stmt::Copy {
                to, from, count, ..
            } => {
                renumber_place(to, locals);
                renumber_place(from, locals);
                if let Some(count) = count {
                    *count = locals[*count];
                }
            }
            Stmt::Borrow { to, place, .. } | Stmt::Open(to, place, _) => {
                *to = locals[*to];
                renumber_place(place, locals);
            }
            Stmt::Check(value) | Stmt::Return(Some(value), _) => renumber_expr(value, locals),
            Stmt::Null(to) => *to = locals[*to],
            Stmt::Call { to, args, .. } => {
                if let Some(to) = to {
                    *to = locals[*to];
                }
                for arg in args {
                    renumber_expr(arg, locals);
                }
            }
            Stmt::If {
                test,
                then,
                or_else,
            } => {
                renumber_expr(test, locals);
                renumber(then, locals);
                renumber(or_else, locals);
            }
            Stmt::Loop(body) => renumber(body, locals),
            Stmt::Break(_) | Stmt::Continue(_) | Stmt::Return(None, _) => {}
        }
    }
}

fn renumber_expr(e: &mut Expr<'_>, locals: &[LocalId]) {
    match &mut e.kind {
        ExprKind::Load(place, _) | ExprKind::Pointer(place, _) => renumber_place(place, locals),
        ExprKind::NotNull(local) => *local = locals[*local],
        _ => {}
    }
    for part in e.parts_mut() {
        renumber_expr(part, locals);
    }
}

fn renumber_place(place: &mut Place<'_>, locals: &[LocalId]) {
    place.local = locals[place.local];
    for (index, _) in &mut place.indices {
        *index = locals[*index];
    }
}
