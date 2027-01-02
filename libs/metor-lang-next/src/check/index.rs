//! Checks `xs[key]`, `xs[a:b]`, and `len(xs)`, each of which calls a method of a
//! protocol in the prelude. `Array` and `Slice` have these as any class does, but
//! lowering writes theirs in place.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::{Checker, Expr, ExprKind, Op, Ty};
use crate::db::Project;
use crate::syntax::Span;
use crate::tree::Stmt;
use crate::types::{Instance, conforms, signature};

pub(super) const READ: &str = "__getitem__";
const CHANGE: &str = "__getitem_mut__";
/// The method that `x in xs` calls.
pub(super) const CONTAINS: &str = "__contains__";
pub(super) const SET_SLICE: &str = "__set_slice__";

impl<'db> Checker<'db> {
    /// Finds what `x.name(..)` calls, where `x` is a `ty`.
    pub(super) fn method_of(
        &mut self,
        ty: Ty<'db>,
        name: &str,
        span: Span,
    ) -> Option<Instance<'db>> {
        let found = Instance::methods(self.db, ty, name);
        if found.len() > 1 {
            let classes = found
                .iter()
                .filter_map(|of| of.def(self.db).method(self.db));
            let classes: Vec<_> = classes
                .map(|(class, _)| format!("`{}`", class.name(self.db)))
                .collect();
            let (ty, classes) = (ty.show(self.db), classes.join(" and "));
            self.error(
                span,
                format!("`{ty}` has a `{name}` of {classes}, so this could be either"),
            );
        }
        found.first().copied()
    }

    /// Whether a method looks as what calls it for an operator relies on.
    fn is_operator(&self, method: Instance<'db>) -> bool {
        let class = method.def(self.db).method(self.db);
        class.is_some_and(|(class, _)| conforms(self.db, class))
    }

    /// Finds what a class has for an operator, or reports that it has nothing.
    pub(super) fn operator(
        &mut self,
        ty: Ty<'db>,
        name: &str,
        span: Span,
    ) -> Option<Instance<'db>> {
        let found = self.method_of(ty, name, span);
        let is_right = match ty {
            Ty::Class(of) => conforms(self.db, of.def(self.db)),
            _ => found.is_none_or(|method| self.is_operator(method)),
        };
        if !is_right {
            self.already_reported(span);
            return None;
        }
        if found.is_none() {
            if name == CONTAINS && matches!(ty, Ty::Array(_) | Ty::Slice(_)) {
                self.error(span, "`in` does not search a list; use `find(xs, x)`");
                return None;
            }
            if self.is_text(ty) {
                let message = "text has no elements; `text.as_bytes()` has its bytes";
                self.error(span, message);
                return None;
            }
            let protocol = match name {
                READ => "Seq` or `Index",
                CONTAINS => "Contains",
                "__len__" => "Seq",
                "__slice__" => "Sliced",
                _ => "SlicedMut",
            };
            let ty = ty.show(self.db);
            self.error(span, format!("`{ty}` is no `{protocol}`"));
        }
        found
    }

    /// Calls a method for an operator, with what each parameter gets, in the order that
    /// those run in.
    pub(super) fn operate(
        &mut self,
        callee: Instance<'db>,
        args: impl IntoIterator<Item = (usize, Expr<'db>)>,
        span: Span,
    ) -> Expr<'db> {
        let name = callee.def(self.db).called(self.db);
        let sig = callee.signature(self.db);
        let mut all = Vec::with_capacity(sig.params.len());
        for (i, arg) in args {
            all.push((i, self.pass(arg, &sig.params[i], name)));
        }
        match self.known_ty(sig.returns) {
            Ty::Error => self.already_reported(span),
            ty => Expr::new(ty, span, ExprKind::Call(callee, all)),
        }
    }

    /// Checks `xs[key]` or `xs[a:b]`, where `xs` has methods. For an array or a
    /// slice, that can be `xs[row, column]`.
    pub(super) fn index_class(
        &mut self,
        mut xs: Expr<'db>,
        index: &ast::Expr,
        span: Span,
    ) -> Expr<'db> {
        let of = self.known_ty(xs.ty);
        let is_built_in = matches!(of, Ty::Array(_) | Ty::Slice(_));
        if let ast::Expr::Slice(range) = index {
            return match &range.step {
                Some(step) => self.error(step.range(), "a slice has no step"),
                None => self.view(xs, range.lower.as_deref(), range.upper.as_deref(), span),
            };
        }
        if let ast::Expr::Tuple(indices) = index
            && is_built_in
        {
            for index in &indices.elts {
                xs = match self.known_ty(xs.ty) {
                    Ty::Error => return xs,
                    ty if ty.has_methods(self.db) => self.index_class(xs, index, span),
                    _ => return self.error(index.range(), "this array has fewer dimensions"),
                };
            }
            return xs;
        }
        let Some(read) = self.operator(of, READ, span) else {
            return self.already_reported(span);
        };
        let key = if is_built_in {
            self.position(index)
        } else {
            let param = &signature(self.db, read.def(self.db)).params[1];
            let ty = self.known_ty(param.ty.replace(self.db, read.types(self.db)));
            self.wanted(index, ty)
        };
        self.operate(read, [(0, xs), (1, key)], span)
    }

    /// Checks `xs[start:end]`. Without an `end`, that is where `len(xs)` says.
    pub(super) fn view(
        &mut self,
        xs: Expr<'db>,
        start: Option<&ast::Expr>,
        end: Option<&ast::Expr>,
        span: Span,
    ) -> Expr<'db> {
        let of = self.known_ty(xs.ty);
        let Some(slice) = self.operator(of, "__slice__", span) else {
            return self.already_reported(span);
        };
        let mut start = match start {
            Some(start) => self.position(start),
            None => Expr::new(Ty::U32, span, ExprKind::Int(0)),
        };
        let mut end = match end {
            Some(end) => self.position(end),
            None => Expr::new(Ty::U32, span, ExprKind::FromEnd(0)),
        };
        let needs_len = [&start, &end]
            .into_iter()
            .any(|at| matches!(at.kind, ExprKind::FromEnd(_)));
        // Lowering knows how many an array or a slice has.
        if needs_len && !matches!(of, Ty::Array(_) | Ty::Slice(_)) {
            if !xs.is_place(self.db) || xs.has_effect(self.db) {
                return self.error(xs.span, "give this a name first, so that it is made once");
            }
            start = self.position_in(&xs, start);
            end = self.position_in(&xs, end);
        }
        self.operate(slice, [(0, xs), (1, start), (2, end)], span)
    }

    /// Works out a position that counts from the end of `xs`.
    fn position_in(&mut self, xs: &Expr<'db>, at: Expr<'db>) -> Expr<'db> {
        let ExprKind::FromEnd(back) = at.kind else {
            return at;
        };
        let len = self.call_operator(self.known_ty(xs.ty), "__len__", [(0, xs.clone())], at.span);
        if back == 0 || len.ty == Ty::Error {
            return len;
        }
        let back = Expr::new(Ty::U32, at.span, ExprKind::Int(back.into()));
        // If there are not as many, this wraps to what is past any end.
        let at_start = ExprKind::Binary(Op::Sub, Box::new([len, back]));
        Expr::new(Ty::U32, at.span, at_start)
    }

    /// Calls what a `ty` has for an operator, if it has that.
    pub(super) fn call_operator(
        &mut self,
        ty: Ty<'db>,
        name: &str,
        args: impl IntoIterator<Item = (usize, Expr<'db>)>,
        span: Span,
    ) -> Expr<'db> {
        match self.operator(ty, name, span) {
            Some(method) => self.operate(method, args, span),
            None => self.already_reported(span),
        }
    }

    /// Makes `place` one that can be changed, or says why that is not possible.
    /// Each `xs[key]` in it was only going to be read until now.
    pub(super) fn changeable(&mut self, place: Expr<'db>) -> Result<Expr<'db>, String> {
        if let Some(name) = self.fixed(&place) {
            return Err(format!("`{name}` is fixed when this signal starts"));
        }
        let Expr { ty, span, kind } = place;
        let kind = match kind {
            ExprKind::Field(base, field) => {
                ExprKind::Field(Box::new(self.changeable(*base)?), field)
            }
            ExprKind::Inside(whole) => ExprKind::Inside(Box::new(self.changeable(*whole)?)),
            ExprKind::Call(callee, mut args) if is_read(self, callee) => {
                let (_, xs) = args.remove(0);
                let of = self.known_ty(xs.ty);
                if let Ty::Slice(_) = of {
                    return Err("a `Slice` is read-only".into());
                }
                let mut found = Instance::methods(self.db, of, CHANGE).into_iter();
                let Some(change) = found.find(|change| self.is_operator(*change)) else {
                    let of = of.show(self.db);
                    return Err(format!("`{of}` is no `SeqMut` or `IndexMut`"));
                };
                let xs = self.changeable(xs)?;
                self.lend(&xs);
                args.insert(0, (0, xs));
                ExprKind::Call(change, args)
            }
            kind => {
                let place = Expr::new(ty, span, kind);
                return match self.refusal(&place) {
                    Some(reason) => Err(reason),
                    None => Ok(place),
                };
            }
        };
        Ok(Expr::new(ty, span, kind))
    }

    /// Makes `place` one that is changed now, or reports why that is not possible.
    pub(super) fn lend_to_change(&mut self, place: Expr<'db>, span: Span) -> Expr<'db> {
        match self.changeable(place) {
            Ok(place) => {
                self.lend(&place);
                place
            }
            Err(reason) => self.error(span, reason),
        }
    }

    /// Assigns to an `xs[a:b]`.
    pub(super) fn set_range(
        &mut self,
        part: Expr<'db>,
        value: impl FnOnce(&mut Self, Ty<'db>) -> Expr<'db>,
    ) -> Option<Stmt<'db>> {
        let (ty, span) = (self.known_ty(part.ty), part.span);
        let Ty::Slice(slice) = ty else {
            self.error(span, "a part of text cannot be changed");
            return None;
        };
        let element = self.known_ty(slice.of(self.db));
        // `FixedList` does this for any `T`, but only `xs[a:b] = ..` calls it.
        let is_prelude = self.file == Project::get(self.db).prelude(self.db);
        if !is_prelude && !element.is_copy(self.db) {
            let element = element.show(self.db);
            let message = format!("assigning to a slice copies, and `{element}` is not `Copy`");
            self.error(span, message);
            return None;
        }
        let ExprKind::Call(_, mut args) = part.kind else {
            unreachable!("an `xs[a:b]` is a call");
        };
        let value = value(self, ty);
        let of = self.known_ty(args[0].1.ty);
        if let Ty::Slice(_) = of {
            self.error(span, "a `Slice` is read-only");
            return None;
        }
        let set = self.operator(of, SET_SLICE, span)?;
        match self.changeable(args.remove(0).1) {
            Ok(xs) => args.insert(0, (0, xs)),
            Err(reason) => {
                self.error(span, reason);
                return None;
            }
        }
        args.push((3, value));
        let mut call = self.operate(set, args, span);
        // As in Python, the value is worked out first.
        if let ExprKind::Call(_, args) = &mut call.kind {
            args.rotate_right(1);
        }
        Some(Stmt::Eval(call))
    }

    /// The key in `xs[key]`, and `xs`, if `e` is that for a class.
    pub(super) fn parts_of_index<'a>(
        &self,
        e: &'a mut Expr<'db>,
    ) -> Option<&'a mut [(usize, Expr<'db>)]> {
        match &mut e.kind {
            ExprKind::Call(callee, args) if is_read(self, *callee) => Some(args),
            _ => None,
        }
    }
}

/// Whether this is what `xs[key]` calls.
fn is_read<'db>(checker: &Checker<'db>, callee: Instance<'db>) -> bool {
    let method = callee.def(checker.db).method(checker.db);
    method.is_some_and(|(_, name)| name == READ)
}
