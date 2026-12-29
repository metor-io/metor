//! Lowers statements.

use super::arrays::element_of;
use super::expressions::{array_of, is_list};
use super::sequences::{SliceOf, bytes, compare};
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
                match value.kind {
                    Kind::Scalar(e) if !matches!(*e.kind, M::Int(_) | M::Float(_) | M::Bool(_)) => {
                        let _ = self.once(e);
                    }
                    Kind::Memory { mut place, .. } => self.check_place(&mut place),
                    _ => {}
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
            StmtKind::With { value, name, body } => {
                self.stmt_with(value, name.as_ref(), body, stmt.span);
            }
            StmtKind::Break | StmtKind::Continue if self.loops.is_empty() => {
                self.error(stmt.span, "not inside a loop");
            }
            StmtKind::Break => {
                self.leave(self.loops.len(), stmt.span);
                self.join_loop_exit(self.flow.clone());
                self.out.push(Stmt::Break);
                self.events.push(Event::Break);
                self.flow.reachable = false;
            }
            StmtKind::Continue => {
                self.leave(self.loops.len(), stmt.span);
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
            l.join_loop_exit(end);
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

    pub(super) fn break_unless(&mut self, test: Expr) {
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
            self.leave(0, span);
            if !matches!(returns, Ty::None | Ty::Option(_) | Ty::Error) {
                self.mismatch(span, &returns, &Ty::None);
            } else if let Ty::Option(_) = returns {
                self.store(&Place::local(0), &returns, Value::none(), span);
            }
            return self.out.push(Stmt::Return(None));
        };
        if self.lends.is_some() {
            if let Some(from) = self.lend_result_of(value, &returns) {
                self.leave(0, span);
                self.give(&[from], value.span);
            }
            return self.out.push(Stmt::Return(None));
        }
        let result = if returns == Ty::None {
            let value_ty = self.value(value, None, None).ty;
            if value_ty != Ty::None {
                self.mismatch(value.span, &Ty::None, &value_ty);
            }
            None
        } else if self.scalar_of(&returns).is_some() {
            let result = self.scalar(value, &returns);
            // Leaving a `with` could change what this reads.
            Some(if self.scopes.is_empty() {
                result
            } else {
                self.once(result)
            })
        } else if returns.borrows(self.db) {
            let from = self.keep_expr(value, &returns, &Place::local(0));
            self.leave(0, span);
            // After that, so that it cannot change what this looks at.
            self.give(&from, value.span);
            return self.out.push(Stmt::Return(None));
        } else {
            self.lower_into(value, &returns, &Place::local(0));
            None
        };
        self.leave(0, span);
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
                if let Some(slice) = SliceOf::new(target) {
                    let lower = |l: &mut Self, ty: &Ty<'db>| match ty {
                        Ty::Slice(element) if is_list(value) => l.list_for(value, element),
                        _ => l.value_for(value, ty),
                    };
                    return self.assign_slice(target, slice, lower, value.span);
                }
                let store = |l: &mut Self, place: &Place, ty: &Ty<'db>| {
                    // Nothing can read a field that `__init__` has not set yet,
                    // so it can be made where it stays, however big it is.
                    let unset = l.init_field(target);
                    if unset.is_some_and(|field| !l.flow.fields.contains(&field))
                        && l.loops.is_empty()
                        && !matches!(ty, Ty::None | Ty::Error)
                        && !ty.borrows(l.db)
                    {
                        l.lower_into(value, ty, place);
                        return None;
                    }
                    Some(l.value_for(value, ty))
                };
                return self.assign_place(target, store, value.span);
            }
        };
        let declared = ty.map(|ty| self.type_of(ty));
        if let ExprKind::Call(func, args) = &value.kind
            && self.is_builtin(func, "borrow")
        {
            return self.stmt_borrow(name, target.span, declared, args, value.span);
        }
        self.with_destination(Moved::Var(name.clone()), |l| {
            match (l.var_named(name), declared) {
                // Only construct in-place outside loops; inside a loop a reused
                // stack slot may still be borrowed by a view read in `value`.
                (None, Some(ty))
                    if l.loops.is_empty()
                        && !matches!(ty, Ty::None | Ty::Error)
                        && !ty.borrows(l.db) =>
                {
                    let place = l.temp(&ty);
                    let present = l.lower_into(value, &ty, &place);
                    l.declare(name, target.span, ty, place);
                    if present {
                        let var = l.vars.len() - 1;
                        l.flow.present.insert(var);
                    }
                }
                (var, declared) => {
                    let known = var.map(|var| l.vars[var].ty.clone());
                    // Lowered before it is stored, because it may read the old one.
                    let new = match declared.as_ref().or(known.as_ref()) {
                        Some(ty) => l.value_for(value, ty),
                        None => l.value(value, None, None),
                    };
                    l.set(name, target.span, declared, new, value.span);
                }
            }
        });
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
            if op == BinaryOp::Add && left.ty.is_text() {
                let result = self.add_text(left, value, span);
                return self.set(name, target.span, None, result, span);
            }
            let hint = self.other_side(op, &left.ty, value);
            let right = self.after(
                |l| l.freeze(&mut left),
                |l| l.value(value, hint.as_ref(), None),
            );
            let result = self.binary_values(op, left, right, span, None, None);
            self.set(name, target.span, None, result, span);
            return;
        }
        if SliceOf::new(target).is_some() {
            let message = format!("`{}=` does not work on a slice", op.symbol());
            self.error(target.span, message);
            return;
        }
        if let Some(field) = self.init_field(target)
            && self.flow.reachable
            && !self.flow.fields.contains(&field)
        {
            // This reports that it is not set yet.
            self.unread(target);
            return;
        }
        self.assign_place(
            target,
            |l, place, target_ty| {
                let mut left = l.read(target_ty.clone(), place.clone(), None);
                if op == BinaryOp::Add && left.ty.is_text() {
                    return Some(l.add_text(left, value, span));
                }
                let hint = l.other_side(op, target_ty, value);
                let right = l.after(
                    |l| l.freeze(&mut left),
                    |l| l.value(value, hint.as_ref(), None),
                );
                Some(l.binary_values(op, left, right, span, None, None))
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
        let from = if all.ty.borrows(self.db) {
            self.loans(&all, span)
        } else {
            None
        };
        let moves_whole = parts.iter().any(|ty| !ty.is_copy(self.db));
        if moves_whole {
            self.take(&all, span);
        }
        let offsets = struct_layout(self.db, parts.iter()).offsets;
        for ((target, ty), offset) in targets.iter().zip(parts).zip(offsets) {
            let path = if moves_whole { None } else { all.path.clone() };
            let mut part = if ty.borrows(self.db) {
                // The whole may be gone, but what it borrowed is not.
                self.made(ty, place.offset_by(offset), from.as_slice(), span)
            } else {
                self.read(ty, place.offset_by(offset), path)
            };
            if let Kind::Memory { owned: part, .. } = &mut part.kind {
                *part = owned && self.loops.is_empty();
            }
            match &target.kind {
                ExprKind::Name(name) => self.set(name, target.span, None, part, span),
                ExprKind::Tuple(targets) => self.unpack(targets, part, span),
                _ => self.assign_part(target, |_, _| part, span),
            }
        }
    }

    /// Reports a call in what is assigned to, which is part of `path`.
    fn refuse_call(&mut self, path: Option<&Path>, span: Span) {
        let message = if path.is_some_and(|path| self.lent.contains(&path.root)) {
            "call this first, as in `x = borrow(..)`"
        } else {
            "call this first, in its own statement"
        };
        self.error(span, message);
    }

    /// Assigns to `base[from:to]`, which keeps its length. What is assigned may
    /// be part of `base` as well, and is then read before any of it changes.
    fn assign_slice(
        &mut self,
        target: &syntax::Expr,
        slice: SliceOf<'_>,
        value: impl FnOnce(&mut Self, &Ty<'db>) -> Value<'db>,
        span: Span,
    ) {
        // Its type is needed first, but it is worked out after the value.
        let effects = self.effects;
        let (found, code) = self.aside(|l| l.slice_to_change(slice));
        let Some((ty, to, path)) = found else {
            return;
        };
        if self.effects != effects {
            return self.refuse_call(path.as_ref(), target.span);
        }
        let before = self.events.len();
        let value = value(self, &ty);
        let Some(from) = self.coerce_at(value, &ty, span, before) else {
            return;
        };
        self.append(code);
        let same = compare(CompareOp::Eq, &from.len, &to.len);
        match (&*same.kind, &*from.len.kind, &*to.len.kind) {
            (M::Bool(true), ..) => {}
            (M::Bool(false), M::Int(from), M::Int(to)) => {
                let message = format!("this slice holds {to}, and this has {from}");
                self.error(span, message);
                return;
            }
            _ => self.out.push(Stmt::Assert(same)),
        }
        let size = bytes(&to.len, self.stride(&ty));
        self.out.push(Stmt::Move {
            to: to.at,
            from: from.at,
            size,
        });
        self.events.push(Event::Read(Path::root(from.root), span));
        if let Some(path) = path {
            let change = Event::Mutate(path.clone().element(), target.span);
            self.events.push(change);
            if matches!(&ty, Ty::Slice(element) if element.borrows(self.db)) {
                self.gain(&path, &[self.within(from.root)], span);
            }
        }
    }

    /// Lowers a list whose parts go in a slice of `element`s.
    fn list_for(&mut self, list: &syntax::Expr, element: &Ty<'db>) -> Value<'db> {
        match self.list_len(list) {
            Some(0) => {
                let message = "a slice keeps its length, so this cannot remove what is in it";
                self.error(list.span, message)
            }
            Some(len) => {
                let ty = array_of(len, element.clone());
                self.value(list, Some(&ty), None)
            }
            None => self.error(list.span, "how long this is must be known when compiling"),
        }
    }

    /// Assigns to a field, an element, or a slice.
    fn assign_part(
        &mut self,
        target: &syntax::Expr,
        value: impl FnOnce(&mut Self, &Ty<'db>) -> Value<'db>,
        span: Span,
    ) {
        match SliceOf::new(target) {
            Some(slice) => self.assign_slice(target, slice, value, span),
            None => self.assign_place(target, |l, _, ty| Some(value(l, ty)), span),
        }
    }

    /// Assigns to a field or an element, unless `value` put it there itself and
    /// returns `None`.
    fn assign_place(
        &mut self,
        target: &syntax::Expr,
        value: impl FnOnce(&mut Self, &Place, &Ty<'db>) -> Option<Value<'db>>,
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
            self.refuse_call(loc.value.path.as_ref(), target.span);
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
        if self.effects != effects
            && place
                .indices
                .iter()
                .any(|index| self.reads_memory(&index.index))
        {
            self.error(
                target.span,
                "work out this index first, in its own statement",
            );
        }
        let from = match value {
            Some(value) => self.keep(&place, &loc.value.ty, value, span),
            None => Vec::new(),
        };
        if let Some(path) = loc.value.path {
            self.events.push(Event::Mutate(path.clone(), target.span));
            self.gain(&path, &from, span);
        }
        self.flow.fields.extend(field);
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
        let Some(var) = self.var_named(name) else {
            return self.declare_value(name, span, declared, value, value_span);
        };
        if self.vars[var].param.is_some() {
            let message = format!("`{name}` is a parameter; assign to a new name");
            self.error(span, message);
            return;
        }
        if self.is_borrow(var) {
            let message = match self.vars[var].borrow {
                Some(_) => format!("`{name}` is a borrow; change its parts, or use a new name"),
                None => format!("`{name}` borrows an element; assign to a new name"),
            };
            self.error(span, message);
            return;
        }
        let ty = self.vars[var].ty.clone();
        if let Some(declared) = declared
            && declared != ty
            && declared != Ty::Error
            && ty != Ty::Error
        {
            let message = format!("`{name}` is already a `{}`", ty.display(self.db));
            self.error(span, message);
        }
        self.flow.assigned.insert(var);
        self.flow.copies.remove(&var);
        let Var { local, root, .. } = self.vars[var];
        if ty.is_view() {
            if let Some(view) = self.coerce(value, &ty, value_span) {
                self.set_view(local, root, view);
            }
            return;
        }
        let present = value.ty == *payload(&ty) && matches!(ty, Ty::Option(_));
        let from = self.keep(&Place::local(local), &ty, value, value_span);
        if !ty.is_scalar() {
            self.events.push(Event::Overwrite(root, span));
        }
        if ty.borrows(self.db) {
            self.hold(root, &from);
        }
        if present {
            self.flow.present.insert(var);
        } else {
            self.flow.present.remove(&var);
        }
    }

    /// Lowers `name = borrow(x)`, after which `name` stands for `x`.
    fn stmt_borrow(
        &mut self,
        name: &str,
        name_span: Span,
        declared: Option<Ty<'db>>,
        args: &[syntax::Arg],
        span: Span,
    ) {
        let Some(arg) = self.single_unnamed_arg("borrow", args, span) else {
            return;
        };
        let loc = self.unread(arg);
        let ty = loc.value.ty.clone();
        if ty == Ty::Error {
            return;
        }
        let shown = ty.display(self.db);
        if let Some(declared) = declared
            && declared != ty
        {
            self.mismatch(span, &declared, &ty);
            return;
        }
        let reason = match &ty {
            ty if ty.is_view() => Some(format!("a `{shown}` is always a read-only borrow")),
            ty if ty.is_scalar() => Some(format!(
                "`borrow` works on what holds fields or elements, not on a `{shown}`"
            )),
            Ty::Option(_) => Some("`borrow` does not work on an optional yet".into()),
            _ => match loc.access {
                Access::Temp => Some("`borrow` needs something that has a name".into()),
                _ => self.refusal(&loc),
            },
        };
        if let Some(reason) = reason {
            self.error(arg.span, reason);
            return;
        }
        let (Kind::Memory { place, .. }, Some(path)) = (loc.value.kind, loc.value.path) else {
            self.error(arg.span, "`borrow` needs something that has a name");
            return;
        };
        let before = self.events.len();
        let view = Ty::Slice(Box::new(ty.clone()));
        let from = self.lend_all(ty.clone(), Some(path), view, true, span, before);
        self.set_borrow(name, name_span, ty, place, from, Some(span));
    }

    /// Makes `name` a borrow of the `ty` at `place`, which `from` looks at.
    /// `borrow` says where, if it can change that.
    pub(super) fn set_borrow(
        &mut self,
        name: &str,
        span: Span,
        ty: Ty<'db>,
        place: Place,
        from: u32,
        borrow: Option<Span>,
    ) {
        let (local, root) = match self.var_named(name) {
            // What is put in it could go to either of two things, and each
            // would have to borrow it.
            Some(var)
                if borrow.is_some()
                    && self.vars[var].borrow.is_some_and(|at| Some(at) != borrow)
                    && ty.borrows(self.db) =>
            {
                let message = format!("`{name}` already borrows something; use another name");
                self.error(span, message);
                return;
            }
            Some(var)
                if self.is_borrow(var)
                    && self.vars[var].ty == ty
                    && self.vars[var].borrow.is_some() == borrow.is_some() =>
            {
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
                self.new_borrow(name, ty, place, from, borrow);
                return;
            }
        };
        self.point(local, root, &ty, place, from, borrow.is_some());
    }

    /// Makes a variable that is a borrow, and returns its index.
    pub(super) fn new_borrow(
        &mut self,
        name: &str,
        ty: Ty<'db>,
        place: Place,
        from: u32,
        borrow: Option<Span>,
    ) -> usize {
        let local = self.local(Local::Pointer);
        let root = self.root(Label::Var(name.into()), &ty, RootKind::View);
        let var = self.vars.len();
        self.flow.assigned.insert(var);
        self.point(local, root, &ty, place, from, borrow.is_some());
        self.vars.push(Var {
            name: name.into(),
            ty,
            local,
            root,
            param: None,
            borrow,
            needs_field_init: false,
        });
        var
    }

    /// Makes `local` point at the `ty` at `place`, which `from` looks at.
    fn point(
        &mut self,
        local: u32,
        root: u32,
        ty: &Ty<'db>,
        place: Place,
        from: u32,
        mutable: bool,
    ) {
        self.hold(root, &[from]);
        let size = self.size(ty).size;
        self.point_at(local, place);
        if mutable {
            let note = Note::Exclusive { to: local, size };
            self.out.push(Stmt::Note(note));
        }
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
        let present = value.ty == *payload(&ty) && matches!(ty, Ty::Option(_));
        let mut from = Vec::new();
        let place = match &value.kind {
            // Outside loops, adopt an owned temporary slot directly. Inside
            // loops, copy into a dedicated local so `Event::Overwrite` cannot alias
            // a view read during RHS evaluation.
            Kind::Memory { place, owned: true }
                if self.loops.is_empty()
                    && value.ty == ty
                    && !ty.borrows(self.db)
                    && place.is_direct_local() =>
            {
                place.clone()
            }
            _ => {
                let place = self.temp(&ty);
                from = self.keep(&place, &ty, value, value_span);
                place
            }
        };
        let borrows = ty.borrows(self.db);
        self.declare(name, span, ty, place);
        if borrows {
            let root = self.vars[self.vars.len() - 1].root;
            self.hold(root, &from);
        }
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
        if let Some(var) = self.var_named(name) {
            // As in Python, this changes nothing.
            let known = self.vars[var].ty.clone();
            if known != ty && known != Ty::Error && ty != Ty::Error {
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
            borrow: None,
            needs_field_init: false,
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
            self.events.push(Event::Overwrite(root, span));
        }
        self.flow.assigned.insert(self.vars.len());
        self.vars.push(Var {
            name: name.into(),
            ty,
            local: place.local,
            root,
            param: None,
            borrow: None,
            needs_field_init: false,
        });
    }

    /// The variable and field that `target` is, if the variable started without
    /// its fields.
    pub(super) fn init_field(&self, target: &syntax::Expr) -> Option<FieldSlot> {
        let ExprKind::Attr(base, field) = &target.kind else {
            return None;
        };
        let ExprKind::Name(name) = &base.kind else {
            return None;
        };
        let var = self
            .vars
            .iter()
            .position(|var| var.needs_field_init && var.name == *name)?;
        let Ty::Struct(def) = self.vars[var].ty else {
            return None;
        };
        let field = class(self.db, def).field_index(field)?;
        Some(FieldSlot { var, field })
    }

    /// Reports a field that `__init__` has not set, if it can end here.
    pub(super) fn check_init(&mut self, span: Span) {
        if let Some(init) = self
            .vars
            .iter()
            .position(|var| var.param == Some(Mode::Init))
        {
            self.check_filled(init, span);
        }
    }

    /// Reports a field of `var` that is not set, if there is one.
    pub(super) fn check_filled(&mut self, var: usize, span: Span) {
        let Ty::Struct(def) = self.vars[var].ty else {
            return;
        };
        let fields = &class(self.db, def).fields;
        let unset =
            (0..fields.len()).find(|&field| !self.flow.fields.contains(&FieldSlot { var, field }));
        if self.flow.reachable
            && let Some(field) = unset
        {
            let name = &self.vars[var].name;
            let message = format!("`{name}.{}` is not set yet", fields[field].name);
            self.error(span, message);
        }
    }
}
