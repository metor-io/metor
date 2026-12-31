//! Checks arrays and slices.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::{Checker, Expr, ExprKind, Ty};
use crate::syntax::{Span, literal_int};
use crate::types::{Array, Int};

impl<'db> Checker<'db> {
    /// Checks `[a, b]` or `[a] * n`, if `e` is either. Something may say what the
    /// type of each `element` has to be, and how many are `wanted`.
    pub(super) fn list(
        &mut self,
        e: &ast::Expr,
        element: Option<Ty<'db>>,
        wanted: Option<Ty<'db>>,
    ) -> Option<Expr<'db>> {
        let (kind, ty, len) = match e {
            ast::Expr::List(list) => {
                let (parts, ty) = self.elements(&list.elts, element, e.range())?;
                let len = Ty::length(self.db, parts.len() as u32);
                (ExprKind::Make(parts), ty, len)
            }
            ast::Expr::BinOp(e) if e.op == ast::Operator::Mult && e.left.is_list_expr() => {
                self.repeated(e, element)
            }
            ast::Expr::BytesLiteral(e) => {
                let ty = Ty::Int(Int::U8);
                let parts = e.value.bytes().enumerate();
                let parts =
                    parts.map(|(i, byte)| (i, Expr::new(ty, e.range, ExprKind::Int(byte.into()))));
                let parts: Vec<_> = parts.collect();
                let len = Ty::length(self.db, parts.len() as u32);
                (ExprKind::Make(parts), ty, len)
            }
            _ => return None,
        };
        let span = e.range();
        if ty == Ty::Error {
            return Some(self.already_reported(span));
        }
        if let Some(wanted) = wanted
            && self.unify(wanted, len, span).is_none()
        {
            let [wanted, len] = [wanted, len].map(|len| match self.known_ty(len) {
                Ty::Const(len) => len.show(self.db),
                len => len.show(self.db),
            });
            let message = format!("this has to have {wanted} elements, and has {len}");
            return Some(self.error(span, message));
        }
        let ty = Ty::Array(Array::new(self.db, ty, len));
        Some(Expr::new(ty, span, kind))
    }

    /// Checks one element, of a type that may be `wanted`.
    fn one_element(&mut self, e: &ast::Expr, wanted: Option<Ty<'db>>) -> Expr<'db> {
        let value = match wanted {
            Some(ty) => self.expect(e, ty),
            None => {
                let value = self.expr(e);
                self.take(value)
            }
        };
        match value.ty {
            Ty::None => self.error(e.range(), "an array cannot hold `None`"),
            _ => value,
        }
    }

    /// Checks what is between the brackets of a list, and finds the type of all
    /// of them.
    fn elements(
        &mut self,
        all: &[ast::Expr],
        wanted: Option<Ty<'db>>,
        span: Span,
    ) -> Option<(Vec<(usize, Expr<'db>)>, Ty<'db>)> {
        let mut parts = Vec::with_capacity(all.len());
        let mut common = wanted;
        for (i, e) in all.iter().enumerate() {
            let part = self.one_element(e, wanted);
            let known = common.unwrap_or(part.ty);
            common = Some(match self.unify(known, part.ty, part.span) {
                _ if part.ty == Ty::Error => Ty::Error,
                Some(ty) => ty,
                None => self.mismatch(known, &part).ty,
            });
            parts.push((i, part));
        }
        if all.is_empty() {
            self.error(span, "an array holds at least one element");
            common = Some(Ty::Error);
        }
        Some((parts, common?))
    }

    /// Checks `[value] * len`.
    fn repeated(
        &mut self,
        e: &ast::ExprBinOp,
        wanted: Option<Ty<'db>>,
    ) -> (ExprKind<'db>, Ty<'db>, Ty<'db>) {
        const WRONG: (ExprKind<'static>, Ty<'static>, Ty<'static>) =
            (ExprKind::Error, Ty::Error, Ty::Error);
        let Some([value]) = e.left.as_list_expr().map(|list| &list.elts[..]) else {
            self.error(e.range, "write one value to repeat, as in `[0] * 8`");
            return WRONG;
        };
        let value = self.one_element(value, wanted);
        let len = self.expr(&e.right);
        if value.ty == Ty::Error || len.ty == Ty::Error {
            return WRONG;
        }
        // There is nothing in a `None` that would be there twice.
        if !value.ty.is_copy(self.db) && value.kind != ExprKind::None {
            let ty = value.ty.show(self.db);
            self.error(
                value.span,
                format!("a `{ty}` is not Copy, so it cannot be repeated"),
            );
            return WRONG;
        }
        let known = match len.kind {
            ExprKind::Int(len) => {
                let len = u32::try_from(len).ok().filter(|len| *len > 0);
                len.map(|len| Ty::length(self.db, len))
            }
            ExprKind::Const(of) if len.ty == Ty::U32 => Some(of),
            _ => None,
        };
        let Some(known) = known else {
            let message = "how often is a constant `u32`, and at least 1";
            self.error(len.span, message);
            return WRONG;
        };
        let ty = value.ty;
        (ExprKind::Repeat(Box::new(value)), ty, known)
    }

    /// Checks an index, which counts from the end if it is a negative literal.
    pub(super) fn position(&mut self, e: &ast::Expr) -> Expr<'db> {
        if let ast::Expr::UnaryOp(minus) = e
            && minus.op == ast::UnaryOp::USub
            && let Some(back) = literal_int(&minus.operand)
            && back > 0
        {
            return match u32::try_from(back) {
                Ok(back) => Expr::new(Ty::U32, e.range(), ExprKind::FromEnd(back)),
                Err(_) => self.error(e.range(), "this index does not fit `u32`"),
            };
        }
        self.expect(e, Ty::U32)
    }

    /// Checks the two sides of the `:` in `xs[start:end]`.
    pub(super) fn positions(
        &mut self,
        start: Option<&ast::Expr>,
        end: Option<&ast::Expr>,
        span: Span,
    ) -> (Expr<'db>, Expr<'db>) {
        let start = match start {
            Some(start) => self.position(start),
            None => Expr::new(Ty::U32, span, ExprKind::Int(0)),
        };
        let end = match end {
            Some(end) => self.position(end),
            None => Expr::new(Ty::U32, span, ExprKind::FromEnd(0)),
        };
        (start, end)
    }

    /// How many elements an array has, if this is one and that is known.
    pub(super) fn count(&self, ty: Ty<'db>) -> Option<u32> {
        match self.known_ty(ty) {
            Ty::Array(of) => of.count(self.db),
            _ => None,
        }
    }

    /// Checks `len(e)`.
    pub(super) fn len(&mut self, e: &ast::Expr, span: Span) -> Expr<'db> {
        let mut value = self.expr(e);
        while self.is_wrapper(value.ty) && !self.has_member(value.ty, "__len__") {
            value = self.lift(value);
        }
        if matches!(value.ty, Ty::Array(_)) && value.has_call(self.db) {
            // Its value is known, so nothing would call that.
            let message = "give this a name first, so that `len` calls nothing";
            return self.error(e.range(), message);
        }
        self.len_of(value, span)
    }

    /// How many elements `value` has.
    pub(super) fn len_of(&mut self, value: Expr<'db>, span: Span) -> Expr<'db> {
        match self.known_ty(value.ty) {
            Ty::Error => self.already_reported(span),
            Ty::Array(of) => {
                let len = ExprKind::constant(self.db, of.len(self.db));
                Expr::new(Ty::U32, span, len)
            }
            ty if ty.has_methods(self.db) => self.len_class(value, span),
            ty => {
                let ty = ty.show(self.db);
                self.error(value.span, format!("a `{ty}` has no length"))
            }
        }
    }
}
