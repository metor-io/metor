//! Lowers statements.

use super::arrays::element_of;
use super::*;

/// Statements.
impl<'db> Lower<'db> {
    pub(super) fn block(&mut self, stmts: &[syntax::Stmt]) {
        for stmt in stmts {
            self.stmt(stmt);
        }
    }

    pub(super) fn stmt(&mut self, stmt: &syntax::Stmt) {
        match &stmt.kind {
            StmtKind::Assign { target, ty, value } => self.assign(target, ty.as_ref(), value),
            StmtKind::Declare { target, ty } => self.declare_empty(target, ty),
            StmtKind::AugAssign { target, op, value } => {
                self.aug_assign(target, *op, value, stmt.span);
            }
            StmtKind::Expr(expr) => {
                let value = self.value(expr, None, None);
                // Force evaluation of pure-looking scalar expressions that may
                // trap (e.g., `a // b` or indexed loads) even if their result is unused.
                if let Kind::Scalar(e) = value.kind
                    && !matches!(*e.kind, M::Int(_) | M::Float(_) | M::Bool(_))
                {
                    let _ = self.once(e);
                }
            }
            StmtKind::Return(value) => {
                self.stmt_return(stmt.span, value.as_ref());
                self.events.push(Event::Return);
                self.flow.reachable = false;
            }
            StmtKind::If { test, then, orelse } => {
                let cond = self.condition(test);
                let before = self.flow.clone();
                self.assume(test, true);
                let ((), then) = self.aside(|l| l.block(then));
                let after_then = std::mem::replace(&mut self.flow, before);
                self.assume(test, false);
                let ((), orelse) = self.aside(|l| l.block(orelse));
                let after_else = std::mem::take(&mut self.flow);
                self.flow = after_then.join(after_else);
                self.push_if(cond, then, orelse);
            }
            StmtKind::While { test, body } => self.stmt_while(test, body),
            StmtKind::For { target, iter, body } => self.stmt_for(target, iter, body),
            StmtKind::Match { subject, cases } => self.stmt_match(subject, cases, stmt.span),
            StmtKind::Break | StmtKind::Continue if self.loops.is_empty() => {
                self.error(stmt.span, "not inside a loop");
            }
            StmtKind::Break => {
                let end = self.loops.pop().expect("checked by the guard");
                self.loops.push(end.join(self.flow.clone()));
                self.out.push(Stmt::Break);
                self.events.push(Event::Break);
                self.flow.reachable = false;
            }
            StmtKind::Continue => {
                self.out.push(Stmt::Continue);
                self.events.push(Event::Continue);
                self.flow.reachable = false;
            }
        }
    }

    pub(super) fn stmt_while(&mut self, test: &syntax::Expr, body: &[syntax::Stmt]) {
        self.stmt_loop(|l| {
            let cond = l.condition(test);
            let mut end = l.flow.clone();
            end.reachable &= *cond.kind != M::Bool(true);
            std::mem::swap(&mut l.flow, &mut end);
            l.assume(test, false);
            std::mem::swap(&mut l.flow, &mut end);
            let broken = l.loops.pop().expect("pushed above");
            l.loops.push(broken.join(end));
            l.break_unless(cond);
            l.assume(test, true);
            l.block(body);
        });
    }

    /// Lowers a loop whose body is what `body` lowers.
    pub(super) fn stmt_loop(&mut self, body: impl FnOnce(&mut Self)) {
        // The body may run again, after assigning `None` to anything.
        let vars = &self.vars;
        self.flow.present.retain(|&var| vars[var].param.is_some());
        self.loops.push(Flow::default());
        let ((), body) = self.aside(body);
        self.out.push(Stmt::Loop(body.stmts));
        self.events.push(Event::Loop(body.events));
        self.flow = self.loops.pop().expect("pushed above");
    }

    pub(super) fn break_unless(&mut self, test: mir::Expr) {
        let end = Aside {
            stmts: vec![Stmt::Break],
            events: vec![Event::Break],
        };
        self.push_if(test, Aside::default(), end);
    }

    pub(super) fn stmt_return(&mut self, span: Span, value: Option<&syntax::Expr>) {
        self.check_init(span);
        let returns = self.returns.clone();
        let Some(value) = value else {
            if !matches!(returns, Ty::None | Ty::Option(_) | Ty::Error) {
                self.mismatch(span, &returns, &Ty::None);
            } else if let Ty::Option(_) = returns {
                self.store(&Place::local(0), &returns, Value::none(), span);
            }
            return self.out.push(Stmt::Return(None));
        };
        let result = if returns == Ty::None {
            let value_ty = self.value(value, None, None).ty;
            if value_ty != Ty::None {
                self.mismatch(value.span, &Ty::None, &value_ty);
            }
            None
        } else if self.scalar_of(&returns).is_some() {
            Some(self.scalar(value, &returns))
        } else if returns.is_view() {
            if let Some(view) = self.view(value, &returns) {
                self.events.push(Event::Give(view.root, value.span));
                self.store_view(&Place::local(0), view);
            }
            None
        } else if returns.holds_view(self.db) {
            let to = Place::local(0);
            let (span, value) = (value.span, self.value(value, Some(&returns), Some(&to)));
            if let Some(from) = self.keep(&to, &returns, value, span) {
                self.events.push(Event::Give(from, span));
            }
            None
        } else {
            self.lower_into(value, &returns, &Place::local(0));
            None
        };
        self.out.push(Stmt::Return(result));
    }

    pub(super) fn assign(
        &mut self,
        target: &syntax::Expr,
        ty: Option<&syntax::Expr>,
        value: &syntax::Expr,
    ) {
        let name = match &target.kind {
            ExprKind::Name(name) => name,
            _ if ty.is_some() => {
                self.error(target.span, "only a local can be given a type here");
                return;
            }
            ExprKind::Tuple(targets) => {
                let all = self.value(value, None, None);
                return self.unpack(targets, all, value.span);
            }
            _ => {
                return self.assign_place(
                    target,
                    |l, ty| l.value(value, Some(ty), None),
                    value.span,
                );
            }
        };
        let declared = ty.map(|ty| self.type_of(ty));
        let outer = std::mem::replace(&mut self.destination, Moved::Var(name.clone()));
        match (self.vars.iter().position(|var| var.name == *name), declared) {
            // Only construct in-place outside loops; inside a loop a reused
            // stack slot may still be borrowed by a view read in `value`.
            (None, Some(ty))
                if self.loops.is_empty()
                    && !matches!(ty, Ty::None | Ty::Error)
                    && !ty.borrows(self.db) =>
            {
                let place = self.temp(&ty);
                let present = self.lower_into(value, &ty, &place);
                self.declare(name, target.span, ty, place);
                if present {
                    let var = self.vars.len() - 1;
                    self.flow.present.insert(var);
                }
            }
            (var, declared) => {
                let known = var.map(|var| self.vars[var].ty.clone());
                let want = declared.as_ref().or(known.as_ref()).map(payload);
                // Lowered before it is stored, because it may read the old one.
                let new = self.value(value, want, None);
                self.set(name, target.span, declared, new, value.span);
            }
        }
        self.destination = outer;
    }

    pub(super) fn aug_assign(
        &mut self,
        target: &syntax::Expr,
        op: BinaryOp,
        value: &syntax::Expr,
        span: Span,
    ) {
        if let ExprKind::Name(name) = &target.kind {
            let mut left = self.value(target, None, None);
            let mark = self.mark();
            if op == BinaryOp::Add && left.ty.is_text() {
                let result = self.add_text(left, mark, value, span);
                return self.set(name, target.span, None, result, span);
            }
            let hint = self.other_side(op, &left.ty, value);
            let right = self.value(value, hint.as_ref(), None);
            self.settle(mark, &mut left);
            let result = self.binary_values(op, left, right, span, None, None);
            self.set(name, target.span, None, result, span);
            return;
        }
        self.assign_place_with(
            target,
            |l, place, target_ty| {
                let mut left = l.read(target_ty.clone(), place.clone(), None);
                let mark = l.mark();
                if op == BinaryOp::Add && left.ty.is_text() {
                    return l.add_text(left, mark, value, span);
                }
                let hint = l.other_side(op, target_ty, value);
                let right = l.value(value, hint.as_ref(), None);
                l.settle(mark, &mut left);
                l.binary_values(op, left, right, span, None, None)
            },
            span,
        );
    }

    /// The type to want of `value` in `x += value`, where `x` is a `ty`.
    fn other_side(&self, op: BinaryOp, ty: &Ty<'db>, value: &syntax::Expr) -> Option<Ty<'db>> {
        if let BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Pow = op {
            return self.amount(ty, value);
        }
        let scales = matches!(op, BinaryOp::Mul | BinaryOp::Div) && !self.is_filler(value);
        Some(if scales || self.is_literal(value) {
            element_of(ty).clone()
        } else {
            ty.clone()
        })
    }

    /// Assigns each part of the tuple `all` to a target.
    pub(super) fn unpack(&mut self, targets: &[syntax::Expr], all: Value<'db>, span: Span) {
        let parts = match (&all.ty, &all.kind) {
            (Ty::Error, _) => return,
            (Ty::Tuple(parts), Kind::Memory { .. }) if parts.len() == targets.len() => {
                parts.clone()
            }
            (ty, _) => {
                let (ty, len) = (ty.display(self.db), targets.len());
                let message = format!("a `{ty}` does not unpack into {len} parts");
                self.error(span, message);
                return;
            }
        };
        let Kind::Memory { place, owned } = all.kind.clone() else {
            return;
        };
        let moves_whole = parts.iter().any(|ty| !ty.is_copy(self.db));
        if moves_whole {
            self.take(&all, span);
        }
        let offsets = struct_layout(self.db, parts.iter()).offsets;
        for ((target, ty), offset) in targets.iter().zip(parts).zip(offsets) {
            let path = if moves_whole { None } else { all.path.clone() };
            let mut part = self.read(ty, place.at(offset), path);
            if let Kind::Memory { owned: part, .. } = &mut part.kind {
                *part = owned && self.loops.is_empty();
            }
            match &target.kind {
                ExprKind::Name(name) => self.set(name, target.span, None, part, span),
                ExprKind::Tuple(targets) => self.unpack(targets, part, span),
                _ => self.assign_place(target, |_, _| part, span),
            }
        }
    }

    /// Assigns to a field or an element.
    pub(super) fn assign_place(
        &mut self,
        target: &syntax::Expr,
        value: impl FnOnce(&mut Self, &Ty<'db>) -> Value<'db>,
        span: Span,
    ) {
        self.assign_place_with(target, |l, _, ty| value(l, payload(ty)), span);
    }

    fn assign_place_with(
        &mut self,
        target: &syntax::Expr,
        value: impl FnOnce(&mut Self, &Place, &Ty<'db>) -> Value<'db>,
        span: Span,
    ) {
        let field = self.init_field(target);
        // Setting a field for the first time is not reading it.
        let first = field.is_some_and(|field| self.flow.fields.insert(field));
        let effects = self.effects;
        let loc = self.unread(target);
        if first && let Some(field) = field {
            self.flow.fields.remove(&field);
        }
        if self.effects != effects {
            self.error(target.span, "call this first, in its own statement");
        }
        if let Some(reason) = self.refusal(&loc) {
            self.error(target.span, reason);
            return;
        }
        let Kind::Memory { place, .. } = loc.value.kind.clone() else {
            return;
        };
        let effects = self.effects;
        let value = value(self, &place, &loc.value.ty);
        if loc.value.ty.is_view() {
            self.assign_view(&place, loc.value, value, target.span, span);
            self.flow.fields.extend(field);
            return;
        }
        let mut indices = place.indices.iter();
        if self.effects != effects && indices.any(|index| self.reads_memory(&index.index)) {
            self.error(
                target.span,
                "work out this index first, in its own statement",
            );
        }
        self.store(&place, &loc.value.ty, value, span);
        if let Some(path) = loc.value.path {
            self.events.push(Event::Change(path, target.span));
        }
        self.flow.fields.extend(field);
    }

    /// Changes a view that a struct holds.
    fn assign_view(
        &mut self,
        place: &Place,
        old: Value<'db>,
        new: Value<'db>,
        target: Span,
        span: Span,
    ) {
        let (Some(path), Some(view)) = (old.path, self.coerce(new, &old.ty, span)) else {
            return;
        };
        let init = self.vars.iter().find(|var| var.param == Some(Mode::Init));
        if init.is_some_and(|init| init.root == path.root) {
            // Whoever makes it knows what the arguments borrow, and only that.
            self.events.push(Event::Give(view.root, span));
        } else if self.roots[view.root as usize].part.as_ref() != Some(&path) {
            let message = "this can only become a part of itself, as in `a.rest = a.rest[1:]`";
            self.error(span, message);
            return;
        }
        self.store_view(place, view);
        self.events.push(Event::Change(path, target));
    }

    /// Assigns `value` to a local, making it if it is new.
    pub(super) fn set(
        &mut self,
        name: &str,
        span: Span,
        declared: Option<Ty<'db>>,
        value: Value<'db>,
        value_span: Span,
    ) {
        let Some(var) = self.vars.iter().position(|var| var.name == *name) else {
            return self.declare_value(name, span, declared, value, value_span);
        };
        if self.vars[var].param.is_some() {
            let message = format!("`{name}` is a parameter; assign to a new name");
            self.error(span, message);
            return;
        }
        if self.lends_element(var) {
            let message = format!("`{name}` borrows an element; assign to a new name");
            self.error(span, message);
            return;
        }
        let ty = self.vars[var].ty.clone();
        if let Some(declared) = declared
            && declared != ty
            && ![&declared, &ty].contains(&&Ty::Error)
        {
            let message = format!("`{name}` is already a `{}`", ty.display(self.db));
            self.error(span, message);
        }
        self.flow.assigned.insert(var);
        let Var { local, root, .. } = self.vars[var];
        if ty.is_view() {
            if let Some(view) = self.coerce(value, &ty, value_span) {
                self.set_view(local, root, view);
            }
            return;
        }
        if ty.holds_view(self.db) {
            if let Some(from) = self.keep(&Place::local(local), &ty, value, value_span) {
                self.events.push(Event::Write(root, span));
                self.hold(root, &[from]);
            }
            return;
        }
        let present = value.ty == *payload(&ty) && matches!(ty, Ty::Option(_));
        self.store(&Place::local(local), &ty, value, value_span);
        if !ty.is_scalar() {
            self.events.push(Event::Write(root, span));
        }
        if present {
            self.flow.present.insert(var);
        } else {
            self.flow.present.remove(&var);
        }
    }

    /// Makes `name` a borrow of the `ty` at `place`, which `from` looks at.
    pub(super) fn set_element(
        &mut self,
        name: &str,
        span: Span,
        ty: Ty<'db>,
        place: Place,
        from: u32,
    ) {
        let (local, root) = match self.vars.iter().position(|var| var.name == *name) {
            Some(var) if self.lends_element(var) && self.vars[var].ty == ty => {
                self.flow.assigned.insert(var);
                self.flow.present.remove(&var);
                (self.vars[var].local, self.vars[var].root)
            }
            Some(var) => {
                let known = self.vars[var].ty.display(self.db);
                let message = format!("`{name}` is already a `{known}`; use another name");
                self.error(span, message);
                return;
            }
            None => {
                let local = self.local(Local::Pointer);
                let root = self.root(Label::Var(name.into()), &ty, RootKind::View);
                self.flow.assigned.insert(self.vars.len());
                self.vars.push(Var {
                    name: name.into(),
                    ty,
                    local,
                    root,
                    param: None,
                });
                (local, root)
            }
        };
        self.events.push(Event::View(root));
        self.events.push(Event::Join { holder: root, from });
        self.out.push(Stmt::Point {
            to: local,
            address: expr(Scalar::Address, M::Address(place)),
        });
    }

    /// Makes a variable at its first assignment.
    pub(super) fn declare_value(
        &mut self,
        name: &str,
        span: Span,
        declared: Option<Ty<'db>>,
        value: Value<'db>,
        value_span: Span,
    ) {
        let ty = declared.unwrap_or_else(|| value.ty.clone());
        if ty.is_view() {
            let local = self.local(Local::Pointer);
            self.local(Local::Scalar(USIZE));
            self.declare(name, span, ty.clone(), Place::local(local));
            let root = self.vars[self.vars.len() - 1].root;
            if let Some(view) = self.coerce(value, &ty, value_span) {
                self.set_view(local, root, view);
            }
            return;
        }
        if ty == Ty::None {
            self.error(span, format!("`{name}` needs a type, as in `T | None`"));
        }
        if let Ty::None | Ty::Error = ty {
            return self.declare(name, span, Ty::Error, Place::local(0));
        }
        if ty.holds_view(self.db) {
            let place = self.temp(&ty);
            let from = self.keep(&place, &ty, value, value_span);
            self.declare(name, span, ty, place);
            let root = self.vars[self.vars.len() - 1].root;
            self.hold(root, from.as_slice());
            return;
        }
        let present = value.ty == *payload(&ty) && matches!(ty, Ty::Option(_));
        let place = match &value.kind {
            // Outside loops, adopt an owned temporary slot directly. Inside
            // loops, copy into a dedicated local so `Event::Write` cannot alias
            // a view read during RHS evaluation.
            Kind::Memory { place, owned: true }
                if self.loops.is_empty()
                    && value.ty == ty
                    && *place == Place::local(place.local) =>
            {
                place.clone()
            }
            _ => {
                let place = self.temp(&ty);
                self.store(&place, &ty, value, value_span);
                place
            }
        };
        self.declare(name, span, ty, place);
        if present {
            let var = self.vars.len() - 1;
            self.flow.present.insert(var);
        }
    }

    /// Lowers `name: ty`, which gives it no value yet.
    fn declare_empty(&mut self, target: &syntax::Expr, ty: &syntax::Expr) {
        let ExprKind::Name(name) = &target.kind else {
            self.error(target.span, "only a local can be given a type here");
            return;
        };
        let span = ty.span;
        let ty = self.type_of(ty);
        if let Some(var) = self.vars.iter().position(|var| var.name == *name) {
            // As in Python, this changes nothing.
            let known = self.vars[var].ty.clone();
            if known != ty && ![&known, &ty].contains(&&Ty::Error) {
                let message = format!("`{name}` is already a `{}`", known.display(self.db));
                self.error(target.span, message);
            }
            return;
        }
        if ty == Ty::None {
            self.error(span, format!("`{name}` needs a type, as in `T | None`"));
        }
        let (kind, local) = match ty {
            Ty::None | Ty::Error => (RootKind::Owned, 0),
            _ if ty.is_view() => {
                let local = self.local(Local::Pointer);
                self.local(Local::Scalar(USIZE));
                (RootKind::View, local)
            }
            _ => (RootKind::Owned, self.temp(&ty).local),
        };
        let ty = if ty == Ty::None { Ty::Error } else { ty };
        let root = self.root(Label::Var(name.clone()), &ty, kind);
        self.vars.push(Var {
            name: name.clone(),
            ty,
            local,
            root,
            param: None,
        });
    }

    pub(super) fn declare(&mut self, name: &str, span: Span, ty: Ty<'db>, place: Place) {
        let kind = match ty {
            _ if ty.is_view() => RootKind::View,
            _ => RootKind::Owned,
        };
        let root = self.root(Label::Var(name.into()), &ty, kind);
        if kind == RootKind::Owned && !ty.is_scalar() {
            // In a loop this replaces the last one.
            self.events.push(Event::Write(root, span));
        }
        self.flow.assigned.insert(self.vars.len());
        self.vars.push(Var {
            name: name.into(),
            ty,
            local: place.local,
            root,
            param: None,
        });
    }

    /// The field that `target` is, if it is one of `self` in `__init__`.
    pub(super) fn init_field(&self, target: &syntax::Expr) -> Option<usize> {
        let ExprKind::Attr(base, field) = &target.kind else {
            return None;
        };
        let ExprKind::Name(name) = &base.kind else {
            return None;
        };
        let mut vars = self.vars.iter();
        let var = vars.find(|var| var.param == Some(Mode::Init) && var.name == *name)?;
        let Ty::Struct(def) = var.ty else {
            return None;
        };
        class(self.db, def).field(field)
    }

    /// Reports a field that `__init__` has not set, if it can end here.
    pub(super) fn check_init(&mut self, span: Span) {
        let mut vars = self.vars.iter();
        let init = vars.find(|var| var.param == Some(Mode::Init));
        let Some(Ty::Struct(def)) = init.map(|var| &var.ty) else {
            return;
        };
        let fields = &class(self.db, *def).fields;
        let unset = (0..fields.len()).find(|field| !self.flow.fields.contains(field));
        if self.flow.reachable
            && let Some(field) = unset
        {
            let message = format!("`self.{}` is not set yet", fields[field].name);
            self.error(span, message);
        }
    }
}
