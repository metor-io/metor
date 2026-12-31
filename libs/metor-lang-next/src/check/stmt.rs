//! Checks statements, and what is known after them.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;

use super::{Checker, Expr, ExprKind, Mode, Ty, Var, VarId, VarKind};
use crate::syntax::{Span, is_empty, is_none_test, name_of};
use crate::tree::Stmt;

impl<'db> Checker<'db> {
    pub(super) fn block(&mut self, stmts: &[ast::Stmt]) -> Vec<Stmt<'db>> {
        let mut out = Vec::new();
        for stmt in stmts {
            self.stmt(stmt, &mut out);
        }
        out
    }

    fn stmt(&mut self, stmt: &ast::Stmt, out: &mut Vec<Stmt<'db>>) {
        let span = stmt.range();
        let stmt = match stmt {
            _ if is_empty(stmt) => return,
            ast::Stmt::Assign(a) => {
                match &a.targets[..] {
                    [ast::Expr::Tuple(targets)] => self.unpack(&targets.elts, &a.value, out),
                    [target] => out.extend(self.assign(target, None, &a.value)),
                    _ => _ = self.error(span, "assign to one target at a time"),
                }
                return;
            }
            ast::Stmt::AnnAssign(a) => {
                match (&*a.target, &a.value) {
                    (_, Some(value)) => {
                        out.extend(self.assign(&a.target, Some(&a.annotation), value));
                    }
                    // As in Python, declaring it again changes nothing.
                    (ast::Expr::Name(name), None) => {
                        let ty = self.ty(&a.annotation);
                        self.declare(&name.id, name.range, ty);
                    }
                    _ => _ = self.error(a.target.range(), "only a local can be given a type here"),
                }
                return;
            }
            ast::Stmt::AugAssign(a) => {
                let mut left = self.expr(&a.target);
                if let ast::Expr::FString(e) = &*a.value
                    && self.is_stored_text(left.ty)
                {
                    if e.value.elements().any(|part| part.is_interpolation()) {
                        self.hold_indices(&mut left, out);
                    }
                    out.push(Stmt::Eval(self.add_format(left, e, span)));
                    return;
                }
                let right = self.expr(&a.value);
                if let Some(name) = name_of(&a.target)
                    && self.var(name).is_none()
                {
                    if left.ty != Ty::Error {
                        self.error(left.span, format!("`{name}` is a constant"));
                    }
                    return;
                }
                if right.has_effect(self.db) {
                    self.hold_indices(&mut left, out);
                }
                if a.op == ast::Operator::Add && self.is_stored_text(left.ty) {
                    out.push(self.add_text(left, right, span));
                    return;
                }
                let value = self.binary(a.op, left.clone(), right, span);
                out.extend(match name_of(&a.target) {
                    Some(name) => self.set(name, a.target.range(), value),
                    None => self.set_place(left, |_, _| value),
                });
                return;
            }
            ast::Stmt::Expr(e) => Stmt::Eval(self.expr(&e.value)),
            ast::Stmt::Return(r) => {
                let mut value = self.returned(span, r.value.as_deref());
                if !self.entered.is_empty() {
                    value = self.return_from_with(value, span, out);
                    self.known.reachable = false;
                    return out.push(Stmt::Return(value));
                }
                self.known.reachable = false;
                Stmt::Return(value)
            }
            ast::Stmt::If(s) => self.stmt_if(&s.test, &s.body, &s.elif_else_clauses),
            ast::Stmt::While(s) => self.stmt_while(s),
            ast::Stmt::Match(m) => return self.stmt_match(m, out),
            ast::Stmt::For(s) if !s.is_async => {
                return self.stmt_for(s, out);
            }
            ast::Stmt::Break(_) | ast::Stmt::Continue(_) if self.loops.is_empty() => {
                self.error(span, "not inside a loop");
                return;
            }
            ast::Stmt::With(s) if !s.is_async => {
                return self.stmt_with(&s.items, &s.body, out);
            }
            ast::Stmt::Break(_) => {
                self.leave(self.loops.len(), span, out);
                let known = std::mem::take(&mut self.known);
                self.leave_loop(known);
                Stmt::Break
            }
            ast::Stmt::Continue(_) => {
                self.leave(self.loops.len(), span, out);
                self.known.reachable = false;
                Stmt::Continue
            }
            ast::Stmt::Raise(_) | ast::Stmt::Try(_) => {
                self.error(span, "there are no exceptions; return a union instead");
                return;
            }
            _ => {
                self.error(span, "this statement is not in metor-lang-next yet");
                return;
            }
        };
        out.push(stmt);
    }

    fn stmt_if(
        &mut self,
        test: &ast::Expr,
        then: &[ast::Stmt],
        clauses: &[ast::ElifElseClause],
    ) -> Stmt<'db> {
        let checked = self.expect(test, Ty::Bool);
        let before = self.known.clone();
        self.assume(test, true);
        let then = self.block(then);
        let after_then = std::mem::replace(&mut self.known, before);
        self.assume(test, false);
        let or_else = match clauses.split_first() {
            None => Vec::new(),
            Some((clause, rest)) => match &clause.test {
                Some(test) => vec![self.stmt_if(test, &clause.body, rest)],
                None => self.block(&clause.body),
            },
        };
        let after_else = std::mem::take(&mut self.known);
        self.known = after_then.join(after_else);
        Stmt::If {
            test: checked,
            then,
            or_else,
        }
    }

    /// Learns from `test`, which is `truth`.
    pub(super) fn assume(&mut self, test: &ast::Expr, truth: bool) {
        match test {
            ast::Expr::Compare(c) => {
                if let Some(test) = is_none_test(c)
                    && test.negated == truth
                    && let Some(var) = name_of(test.value).and_then(|name| self.var(name))
                {
                    self.known.present.insert(var);
                }
            }
            ast::Expr::UnaryOp(e) if e.op == ast::UnaryOp::Not => self.assume(&e.operand, !truth),
            // All of an `and` hold if it does, and none of an `or` if it does
            // not.
            ast::Expr::BoolOp(e) if truth == (e.op == ast::BoolOp::And) => {
                for value in &e.values {
                    self.assume(value, truth);
                }
            }
            _ => {}
        }
    }

    fn returned(&mut self, span: Span, value: Option<&ast::Expr>) -> Option<Expr<'db>> {
        let returns = self.returns;
        let Some(value) = value else {
            return match returns {
                Ty::None => None,
                Ty::Option(_) => Some(Expr::new(returns, span, ExprKind::None)),
                _ => Some(self.mismatch(returns, &Expr::new(Ty::None, span, ExprKind::None))),
            };
        };
        let Some(mode) = self.lends else {
            return Some(self.expect(value, returns));
        };
        let mut place = self.expr(value);
        if let Ty::Option(_) = returns {
            place = self.fit(place, returns, false);
        } else if self.unify(returns, place.ty, value.range()).is_none() {
            return Some(self.mismatch(returns, &place));
        }
        let is_place = match &place.kind {
            ExprKind::Error => return Some(place),
            ExprKind::None => true,
            ExprKind::Wrap(inner) => inner.is_place(self.db),
            _ => place.is_place(self.db),
        };
        if !is_place {
            let message = "this lends its result, so return something that has a name";
            return Some(self.error(value.range(), message));
        }
        if mode == Mode::Read {
            return Some(place);
        }
        match self.changeable(place) {
            Err(reason) => Some(self.error(value.range(), reason)),
            Ok(place) => {
                self.lend(&place);
                Some(place)
            }
        }
    }

    fn assign(
        &mut self,
        target: &ast::Expr,
        ty: Option<&ast::Expr>,
        value: &ast::Expr,
    ) -> Option<Stmt<'db>> {
        let Some(name) = name_of(target) else {
            if ty.is_some() {
                self.error(target.range(), "only a local can be given a type here");
                return None;
            }
            let place = self.expr(target);
            return self.set_place(place, |checker, ty| checker.expect(value, ty));
        };
        let ty = ty.map(|ty| self.ty(ty));
        if let ast::Expr::Call(call) = value {
            for (func, mode) in [("borrow", Mode::Read), ("borrow_mut", Mode::Change)] {
                if self.is_builtin(&call.func, func) {
                    return self.borrow((name, target.range()), ty, call, (func, mode));
                }
            }
            if self.memory.is_some() && self.is_builtin(&call.func, "keep") {
                self.keep((name, target.range()), ty, call);
                return None;
            }
        }
        let known = self.var(name).map(|var| self.vars[var].ty);
        // It is checked before the name is there, because it may use what the
        // name stood for until now.
        let value = match ty.or(known) {
            Some(ty) => self.expect(value, ty),
            None => {
                let value = self.expr(value);
                self.take(value)
            }
        };
        if let Some(ty) = ty {
            let var = self.declare(name, target.range(), ty);
            if self.known_ty(self.vars[var].ty) != ty {
                // That is reported already.
                return None;
            }
        }
        self.set(name, target.range(), value)
    }

    /// Checks `a, b = value`. All of the value is worked out before anything is
    /// assigned, so `a, b = b, a` swaps them.
    fn unpack(&mut self, targets: &[ast::Expr], value: &ast::Expr, out: &mut Vec<Stmt<'db>>) {
        // The parts of a literal are never together in memory.
        if let ast::Expr::Tuple(values) = value
            && values.elts.len() == targets.len()
        {
            let mut parts = Vec::with_capacity(targets.len());
            for value in &values.elts {
                let part = self.expr(value);
                parts.push(self.hold(part, out));
            }
            for (target, part) in targets.iter().zip(parts) {
                self.assign_part(target, part, out);
            }
            return;
        }
        let all = self.expr(value);
        let all = self.hold(all, out);
        self.assign_parts(targets, all, out);
    }

    /// Puts a value in a variable without a name, unless it is only a literal.
    pub(super) fn hold(&mut self, value: Expr<'db>, out: &mut Vec<Stmt<'db>>) -> Expr<'db> {
        use ExprKind::{Bool, Error, Float, FromEnd, Int, None};
        if let Int(_) | Float(_) | Bool(_) | FromEnd(_) | None | Error = value.kind {
            return value;
        }
        let value = self.take(value);
        let (ty, span) = (value.ty, value.span);
        if matches!(ty, Ty::None | Ty::Error) {
            return value;
        }
        let var = self.new_var(Option::None, ty, VarKind::Local);
        let place = Expr::new(ty, span, ExprKind::Var(var));
        out.push(Stmt::Set(place.clone(), value));
        place
    }

    /// Works out the indices in a place now, so that it stays the same one while
    /// `xs[i] += value` works out the value.
    fn hold_indices(&mut self, place: &mut Expr<'db>, out: &mut Vec<Stmt<'db>>) {
        match &mut place.kind {
            ExprKind::Field(base, _) | ExprKind::Inside(base) => self.hold_indices(base, out),
            ExprKind::Call(..) => {
                if let Some([(_, xs), (_, key)]) = self.parts_of_index(place) {
                    self.hold_indices(xs, out);
                    // Nothing changes one that is lent before it is used again.
                    if key.ty.is_scalar() {
                        *key = self.hold(key.clone(), out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Assigns each part of `all`, which nothing else uses.
    fn assign_parts(&mut self, targets: &[ast::Expr], all: Expr<'db>, out: &mut Vec<Stmt<'db>>) {
        let (ty, span) = (self.known_ty(all.ty), all.span);
        let types = match ty {
            Ty::Error => return,
            Ty::Tuple(of) if of.all(self.db).len() == targets.len() => of.all(self.db),
            ty => {
                let (ty, len) = (ty.show(self.db), targets.len());
                self.error(span, format!("a `{ty}` does not unpack into {len} parts"));
                return;
            }
        };
        for (i, (target, ty)) in targets.iter().zip(types).enumerate() {
            let part = Expr::new(*ty, span, ExprKind::Field(Box::new(all.clone()), i));
            self.assign_part(target, part, out);
        }
    }

    pub(super) fn assign_part(
        &mut self,
        target: &ast::Expr,
        part: Expr<'db>,
        out: &mut Vec<Stmt<'db>>,
    ) {
        if let ast::Expr::Tuple(targets) = target {
            return self.assign_parts(&targets.elts, part, out);
        }
        let (ty, span) = (part.ty, part.span);
        // Each part is used once, so one that is not `Copy` can be moved out.
        let part = match ty {
            Ty::None | Ty::Error => part,
            ty if ty.is_scalar() => part,
            ty if ty.is_copy(self.db) => Expr::new(ty, span, ExprKind::Copy(Box::new(part))),
            ty => Expr::new(ty, span, ExprKind::Move(Box::new(part))),
        };
        out.extend(match name_of(target) {
            Some(name) => self.set(name, target.range(), part),
            None => {
                let place = self.expr(target);
                self.set_place(place, |_, _| part)
            }
        });
    }

    /// Assigns to a field.
    fn set_place(
        &mut self,
        place: Expr<'db>,
        value: impl FnOnce(&mut Self, Ty<'db>) -> Expr<'db>,
    ) -> Option<Stmt<'db>> {
        if place.ty == Ty::Error {
            return None;
        }
        let reason = if place.has_effect(self.db) {
            // Python would call it after it worked out the value.
            Some(match place.is_place(self.db) {
                true => "call this first, as in `x = borrow_mut(..)`".into(),
                false => "call this first, in its own statement".into(),
            })
        } else if matches!(&place.kind, ExprKind::Field(of, _) if matches!(of.ty, Ty::Tuple(_))) {
            Some("a tuple cannot be changed; make another".into())
        } else {
            None
        };
        let span = place.span;
        if reason.is_none() && place.is_range(self.db) {
            return self.set_range(place, value);
        }
        let place = match reason.map_or_else(|| self.changeable(place), Err) {
            Ok(place) => place,
            Err(reason) => {
                self.error(span, reason);
                return None;
            }
        };
        if let ExprKind::Var(var) = place.root().kind {
            self.vars[var].is_set = true;
        }
        let value = value(self, place.ty);
        let value = self.fit(value, place.ty, true);
        Some(Stmt::Set(place, value))
    }

    /// Assigns to a variable, which this makes if there is none of that name. If it
    /// stands for something else, as a `mut` parameter does, this replaces that.
    pub(super) fn set(&mut self, name: &str, span: Span, value: Expr<'db>) -> Option<Stmt<'db>> {
        if let Some(var) = self.var(name) {
            let place = self.whole_variable(var, span);
            if self.fixed(&place).is_some() {
                self.error(span, format!("`{name}` is fixed when this signal starts"));
                return None;
            }
            let message = match self.vars[var].kind {
                VarKind::Param(Mode::Init) => Some("is what this makes; assign to its fields"),
                VarKind::Param(Mode::Read) | VarKind::Borrow(Mode::Read) => {
                    Some("is a read-only borrow; assign to a new name")
                }
                VarKind::Local | VarKind::Param(_) | VarKind::Borrow(_) => None,
                VarKind::Element => Some("stands for an element of a `for`; use a new name"),
            };
            if let Some(message) = message {
                self.error(span, format!("`{name}` {message}"));
                return None;
            }
        }
        let var = match self.var(name) {
            Some(var) => var,
            None => self.declare(name, span, value.ty),
        };
        let ty = self.vars[var].ty;
        if ty == Ty::Error || value.ty == Ty::Error {
            self.broken = true;
            return None;
        }
        let value = self.fit(value, ty, true);
        self.known.copied.remove(&var);
        self.vars[var].is_set = true;
        if matches!(ty, Ty::Option(_)) && is_wrapped(&value) {
            self.known.present.insert(var);
        } else {
            self.known.present.remove(&var);
        }
        Some(Stmt::Set(self.whole_variable(var, span), value))
    }

    /// Whether a `for` or a `case` can give this name a value. That should not
    /// change what the name stands for.
    pub(super) fn can_name(&mut self, name: &str, span: Span) -> bool {
        let is_other = self.var(name).is_some_and(|var| {
            let kind = self.vars[var].kind;
            self.remembered(var).is_some()
                || matches!(kind, VarKind::Param(Mode::Change) | VarKind::Borrow(_))
        });
        if !is_other {
            return true;
        }
        let message = format!("`{name}` stands for something else already; use a new name");
        self.error(span, message);
        false
    }

    /// Notes that a place is lent to what can change it.
    pub(super) fn lend(&mut self, place: &Expr<'db>) {
        if let ExprKind::Var(var) = place.root().kind {
            self.vars[var].is_lent = true;
        }
    }

    /// Finds the variable `name`, or makes it. It has to be a `ty`.
    pub(super) fn declare(&mut self, name: &str, span: Span, mut ty: Ty<'db>) -> VarId {
        if ty == Ty::None {
            self.error(span, format!("`{name}` needs a type, as in `T | None`"));
            ty = Ty::Error;
        }
        let Some(var) = self.var(name) else {
            let ty = self.variable_ty(ty, span);
            return self.new_var(Some(name.into()), ty, VarKind::Local);
        };
        let known = self.known_ty(self.vars[var].ty);
        if known != Ty::Error && ty != Ty::Error && self.unify(known, ty, span).is_none() {
            let known = known.show(self.db);
            self.error(span, format!("`{name}` is already a `{known}`"));
        }
        var
    }

    pub(super) fn new_var(&mut self, name: Option<Name>, ty: Ty<'db>, kind: VarKind) -> VarId {
        self.vars.push(Var {
            name,
            ty,
            kind,
            is_lent: false,
            is_set: false,
        });
        self.vars.len() - 1
    }

    /// Checks `name = borrow(x)` or `name = borrow_mut(x)`, after which `name`
    /// stands for `x`.
    fn borrow(
        &mut self,
        (name, name_span): (&str, Span),
        declared: Option<Ty<'db>>,
        call: &ast::ExprCall,
        (func, mode): (&str, Mode),
    ) -> Option<Stmt<'db>> {
        let arg = self.only_arg(func, call)?;
        let place = self.expr(arg);
        let ty = place.ty;
        if ty == Ty::Error {
            return None;
        }
        if let Some(declared) = declared
            && self.unify(declared, ty, name_span).is_none()
        {
            self.mismatch(declared, &place);
            return None;
        }
        let reason = match ty.payload(self.db) {
            Ty::Slice(_) => Some("a `Slice` is a borrow already, so assign it as it is".into()),
            Ty::None => Some(format!("`{func}` needs something that has a name")),
            _ if !place.is_place(self.db) => {
                Some(format!("`{func}` needs something that has a name"))
            }
            payload if mode == Mode::Read => payload.is_scalar().then(|| {
                let ty = ty.show(self.db);
                format!("this is only read, and a `{ty}` is copied, so leave out `borrow`")
            }),
            _ if matches!(ty, Ty::Option(_)) => {
                Some("`borrow_mut` does not work on an optional yet".into())
            }
            _ => None,
        };
        if let Some(reason) = reason {
            self.error(arg.range(), reason);
            return None;
        }
        let place = match mode {
            Mode::Change => match self.changeable(place) {
                Ok(place) => {
                    self.lend(&place);
                    place
                }
                Err(reason) => {
                    self.error(arg.range(), reason);
                    return None;
                }
            },
            _ => place,
        };
        let var = self.borrower(name, name_span, ty, VarKind::Borrow(mode))?;
        self.known.present.remove(&var);
        Some(Stmt::Borrow(var, place))
    }

    /// Finds the variable `name` that stands for something of this type, or makes
    /// it.
    pub(super) fn borrower(
        &mut self,
        name: &str,
        span: Span,
        ty: Ty<'db>,
        kind: VarKind,
    ) -> Option<VarId> {
        let Some(var) = self.var(name) else {
            return Some(self.new_var(Some(name.into()), ty, kind));
        };
        let known = self.vars[var].ty;
        if self.vars[var].kind == kind && self.unify(known, ty, span).is_some() {
            return Some(var);
        }
        let known = self.known_ty(known).show(self.db);
        self.error(
            span,
            format!("`{name}` is already a `{known}`; use another name"),
        );
        None
    }
}

/// Whether an optional value is there however it is worked out.
fn is_wrapped(value: &Expr<'_>) -> bool {
    match &value.kind {
        ExprKind::Wrap(_) => true,
        ExprKind::If(parts) => is_wrapped(&parts[1]) && is_wrapped(&parts[2]),
        _ => false,
    }
}
