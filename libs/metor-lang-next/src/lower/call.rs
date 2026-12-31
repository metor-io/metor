//! Lowers calls, which take a scalar as it is and a pointer to all else.

use super::{
    Borrow, Call, Expr, ExprKind, Home, Instance, LocalId, Lower, M, Mode, Place, Span, Stmt, Ty,
    address, signature, tag_offset, tree,
};

impl<'db> Lower<'db> {
    /// Calls `callee`, which leaves its result, if it has one, in the register
    /// `to`, or in memory at `out`, which has nothing in it.
    pub(super) fn call(
        &mut self,
        to: Option<LocalId>,
        out: Option<(Place<'db>, Ty<'db>)>,
        callee: Instance<'db>,
        args: &[(usize, tree::Expr<'db>)],
        span: Span,
    ) {
        let def = callee.def(self.db);
        let sig = signature(self.db, def);
        self.calls.push(Call { callee, span });
        let mut passed = Vec::with_capacity(args.len() + 1);
        // What it changes is lent last, so that other arguments can read it.
        let mut changed = Vec::new();
        let moves = args
            .iter()
            .any(|(_, arg)| matches!(arg.kind, ExprKind::Move(_)));
        let can_change = sig.can_change() || moves;
        for (i, (param, arg)) in args.iter().enumerate() {
            let mut after = args[i + 1..].iter();
            let matters = can_change || after.any(|(_, arg)| arg.has_effect(self.db));
            let slot = param + 1;
            let mode = sig.params[*param].mode;
            if arg.ty.is_scalar() && mode != Mode::Change {
                let value = self.scalar(arg);
                let mut after = args[i + 1..].iter();
                // One in memory is lent before the call, and this is read before that.
                let is_early = can_change
                    || after.any(|(_, arg)| !arg.ty.is_scalar() || arg.has_call(self.db));
                passed.push((slot, self.keep(value, is_early)));
                continue;
            }
            let pointer = self.local(Home::Pointer);
            let how = match (mode, &arg.kind) {
                (Mode::Change, _) => {
                    let place = self.place(arg);
                    changed.push((pointer, place, arg.ty, arg.span));
                    None
                }
                // It copies this itself if it changes it.
                (Mode::Own, ExprKind::Copy(from) | ExprKind::Move(from))
                    if arg.ty.is_copy(self.db) && !self.is_nullable(from) =>
                {
                    let mut place = self.place(from);
                    if matters && from.is_place(self.db) {
                        place = self.snapshot(place, arg.ty, arg.span);
                    }
                    self.point(pointer, place, arg.ty, Borrow::Read, arg.span);
                    None
                }
                (Mode::Own, ExprKind::Move(place)) => {
                    let name = def.name(self.db).as_str();
                    let name = name.split_once('.').map_or(name, |(_, method)| method);
                    self.borrow(pointer, place, Borrow::Take(name.into()));
                    None
                }
                (Mode::Own, _) => Some(Borrow::Change),
                _ => Some(Borrow::Read),
            };
            match (how, arg.ty) {
                (None, _) => {}
                (Some(Borrow::Read), Ty::Option(_)) => self.optional(pointer, arg),
                (Some(how), _) => self.borrow(pointer, arg, how),
            }
            passed.push((slot, address(Place::local(pointer), arg.span)));
        }
        for (pointer, place, ty, span) in changed {
            self.point(pointer, place, ty, Borrow::Change, span);
        }
        if let Some((out, ty)) = out {
            let pointer = self.local(Home::Pointer);
            self.point(pointer, out, ty, Borrow::Change, span);
            passed.push((0, address(Place::local(pointer), span)));
        }
        passed.sort_by_key(|(slot, _)| *slot);
        let mut args: Vec<_> = passed.into_iter().map(|(_, arg)| arg).collect();
        if sig.external.is_some() {
            args.extend(callee.constants(self.db).map(|constant| {
                let kind = match constant.ty(self.db) {
                    Ty::Bool => M::Bool(constant.value(self.db) != 0),
                    _ => M::Int(constant.value(self.db)),
                };
                Expr::new(self.scalar_of(constant.ty(self.db)), kind)
            }));
        }
        self.out.push(Stmt::Call {
            to,
            callee,
            args,
            span,
        });
    }

    /// Points `to` to what is in an optional argument, or to nothing.
    pub(super) fn optional(&mut self, to: LocalId, arg: &tree::Expr<'db>) {
        let inner = arg.ty.payload(self.db);
        let (place, there) = match &arg.kind {
            ExprKind::None => return self.out.push(Stmt::Null(to)),
            ExprKind::Wrap(inner) => (self.place_of_any(inner), None),
            _ => match self.nullable(arg) {
                Some(pointer) => {
                    let there = Expr::bool(M::NotNull(pointer));
                    (Place::local(pointer), Some(there))
                }
                None => {
                    let place = self.place(arg);
                    let tag = place.clone().skip(tag_offset(self.db, arg.ty));
                    let there = Expr::bool(M::Load(tag, arg.span));
                    (place, Some(there))
                }
            },
        };
        let ((), then) = self.aside(|l| l.point(to, place, inner, Borrow::Read, arg.span));
        match there {
            None => self.out.extend(then),
            Some(test) => self.out.push(Stmt::If {
                test,
                then,
                or_else: vec![Stmt::Null(to)],
            }),
        }
    }

    /// Where `e` is in memory. A scalar in a register is copied there.
    fn place_of_any(&mut self, e: &tree::Expr<'db>) -> Place<'db> {
        if e.ty.is_scalar() {
            let to = self.memory(e.ty);
            self.fill(e, to.clone());
            return to;
        }
        self.place(e)
    }
}
