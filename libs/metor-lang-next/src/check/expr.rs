//! Checks literals and operators.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::index::CONTAINS;
use super::{Checker, Expr, ExprKind, Op, Ty};
use crate::syntax::{Error, Span, is_none_test, literal_int, name_of};
use crate::tree::{CompareOp, Real};
use crate::types::{CanBe, Tuple};

impl<'db> Checker<'db> {
    /// Checks an expression that has to be a `ty`, for a value of its own.
    pub(super) fn expect(&mut self, e: &ast::Expr, ty: Ty<'db>) -> Expr<'db> {
        let found = self.wanted(e, ty);
        self.fit(found, ty, true)
    }

    /// Checks an expression for a value of its own, which has to be a `ty` if there is one.
    pub(super) fn owned(&mut self, e: &ast::Expr, ty: Option<Ty<'db>>) -> Expr<'db> {
        match ty {
            Some(ty) => self.expect(e, ty),
            None => {
                let value = self.expr(e);
                self.take(value)
            }
        }
    }

    /// The same for a part of something, such as `an array`.
    pub(super) fn held(&mut self, e: &ast::Expr, ty: Option<Ty<'db>>, by: &str) -> Expr<'db> {
        let value = self.owned(e, ty);
        match value.ty {
            Ty::None => self.error(e.range(), format!("{by} cannot hold `None`")),
            _ => value,
        }
    }

    /// Checks an expression that should be a `ty`, or something that fits one.
    pub(super) fn wanted(&mut self, e: &ast::Expr, ty: Ty<'db>) -> Expr<'db> {
        if let ast::Expr::StringLiteral(e) = e {
            return self.text(e, Some(ty));
        }
        if let ast::Expr::FString(e) = e {
            return self.format(e, Some(ty));
        }
        // Each arm of `x if c else None` fits by itself.
        if let ast::Expr::If(e) = e
            && (self.is_stored_text(ty)
                || matches!(
                    ty,
                    Ty::Option(_) | Ty::Union(_) | Ty::Tuple(_) | Ty::Array(_) | Ty::Slice(_)
                ))
        {
            return self.conditional(e, |c, arm| c.expect(arm, ty));
        }
        if let ast::Expr::Tuple(e) = e
            && let Ty::Tuple(of) = ty.payload(self.db)
            && of.all(self.db).len() == e.elts.len()
        {
            return self.tuple(e, Some(of.all(self.db)));
        }
        let element = match ty.payload(self.db) {
            Ty::Array(of) => Some((of.of(self.db), Some(of.len(self.db)))),
            Ty::Slice(of) => Some((of.of(self.db), None)),
            _ => None,
        };
        if let Some((of, len)) = element
            && let Some(list) = self.list(e, Some(of), len)
        {
            return list;
        }
        self.expr(e)
    }

    /// Makes `found` a `ty`, by putting it in an optional or a union if that is
    /// what a `ty` is. If it `moves`, that is a value of its own.
    pub(super) fn fit(&mut self, found: Expr<'db>, ty: Ty<'db>, moves: bool) -> Expr<'db> {
        let span = found.span;
        let ty = self.known_ty(ty);
        if ty == Ty::Error || found.ty == Ty::Error {
            return self.already_reported(span);
        }
        if let Some(ty) = self.unify(ty, found.ty, span) {
            let found = Expr { ty, ..found };
            return if moves { self.take(found) } else { found };
        }
        let inner = match (ty, found.ty) {
            (Ty::Slice(to), Ty::Array(from))
                if self.unify(to.of(self.db), from.of(self.db), span).is_some() =>
            {
                return self.view(found, None, None, span);
            }
            (to, from) if self.has_view(to, from) => return self.as_str(found),
            (Ty::Option(_), Ty::None) => return Expr::new(ty, span, ExprKind::None),
            (Ty::Option(of), _) => self.fit(found, of.of(self.db), moves),
            (Ty::Union(of), from) => {
                let mut all = of.all(self.db).iter();
                let same = all.find(|ty| ty.has_name_of(self.db, from));
                match same.and_then(|ty| self.unify(*ty, from, span)) {
                    Some(ty) if moves => self.take(Expr { ty, ..found }),
                    Some(ty) => Expr { ty, ..found },
                    None => return self.mismatch(ty, &found),
                }
            }
            _ => return self.mismatch(ty, &found),
        };
        match inner.ty {
            Ty::Error => inner,
            _ => Expr::new(ty, span, ExprKind::Wrap(Box::new(inner))),
        }
    }

    /// Checks an expression.
    pub(super) fn expr(&mut self, e: &ast::Expr) -> Expr<'db> {
        let span = e.range();
        if let Some(list) = self.list(e, None, None) {
            return list;
        }
        match e {
            ast::Expr::NoneLiteral(_) => Expr::new(Ty::None, span, ExprKind::None),
            ast::Expr::BooleanLiteral(e) => Expr::new(Ty::Bool, span, ExprKind::Bool(e.value)),
            ast::Expr::NumberLiteral(number) => match &number.value {
                ast::Number::Int(_) => match literal_int(e) {
                    Some(value) => {
                        Expr::new(self.unknown(CanBe::Number), span, ExprKind::Int(value))
                    }
                    None => self.error(span, "this integer fits no type"),
                },
                ast::Number::Float(value) => Expr::new(
                    self.unknown(CanBe::Float),
                    span,
                    ExprKind::Float(Real(*value)),
                ),
                ast::Number::Complex { .. } => {
                    self.error(span, "complex numbers are not supported")
                }
            },
            ast::Expr::StringLiteral(e) => self.text(e, None),
            ast::Expr::FString(e) => self.format(e, None),
            ast::Expr::Name(name) => match self.var(&name.id) {
                Some(var) => self.variable(var, span),
                None => self.global(&name.id, span),
            },
            ast::Expr::Attribute(e) => self.attribute(&e.value, &e.attr, span),
            ast::Expr::Call(e) => self.call(e),
            ast::Expr::UnaryOp(e) => self.unary(e),
            ast::Expr::BoolOp(e) => self.logic(e),
            ast::Expr::BinOp(e) => {
                let (left, right) = (self.expr(&e.left), self.expr(&e.right));
                self.binary(e.op, left, right, span)
            }
            ast::Expr::Compare(e) => self.comparison(e),
            ast::Expr::Tuple(e) => self.tuple(e, None),
            ast::Expr::Subscript(e) => self.index(&e.value, &e.slice, span),
            ast::Expr::If(e) => {
                let mut value = self.conditional(e, |c, arm| c.owned(arm, None));
                if let ExprKind::If(parts) = &value.kind {
                    let [_, then, or_else] = &**parts;
                    match self.unify(then.ty, or_else.ty, or_else.span) {
                        Some(ty) => value.ty = ty,
                        None => return self.mismatch(then.ty, or_else),
                    }
                }
                value
            }
            _ => self.error(span, "this expression is not in metor-lang-next yet"),
        }
    }

    /// Checks `(a, b)`, whose parts are `wanted` if something says so.
    fn tuple(&mut self, e: &ast::ExprTuple, wanted: Option<&[Ty<'db>]>) -> Expr<'db> {
        if e.elts.len() < 2 {
            return self.error(e.range, "a tuple has at least two parts");
        }
        let mut parts = Vec::with_capacity(e.elts.len());
        for (i, part) in e.elts.iter().enumerate() {
            let wanted = wanted.map(|types| types[i]);
            parts.push((i, self.held(part, wanted, "a tuple")));
        }
        let types: Vec<_> = parts.iter().map(|(_, part)| part.ty).collect();
        if types.contains(&Ty::Error) {
            return self.already_reported(e.range);
        }
        let ty = Ty::Tuple(Tuple::new(self.db, types));
        Expr::new(ty, e.range, ExprKind::Make(parts))
    }

    /// Checks `a if test else b`, with `check` for each side of it.
    fn conditional(
        &mut self,
        e: &ast::ExprIf,
        mut check: impl FnMut(&mut Self, &ast::Expr) -> Expr<'db>,
    ) -> Expr<'db> {
        let test = self.expect(&e.test, Ty::Bool);
        let then = self.arm(e, true, &mut check);
        let or_else = self.arm(e, false, &mut check);
        Expr::new(
            then.ty,
            e.range,
            ExprKind::If(Box::new([test, then, or_else])),
        )
    }

    /// Checks one side of `a if test else b`, given that `test` is `truth` there.
    fn arm(
        &mut self,
        e: &ast::ExprIf,
        truth: bool,
        check: &mut impl FnMut(&mut Self, &ast::Expr) -> Expr<'db>,
    ) -> Expr<'db> {
        let before = self.known.present.clone();
        self.assume(&e.test, truth);
        let value = check(self, if truth { &e.body } else { &e.orelse });
        self.known.present = before;
        value
    }

    /// Checks `a and b`, or `a or b`, where `b` can use what `a` says.
    fn logic(&mut self, e: &ast::ExprBoolOp) -> Expr<'db> {
        let is_and = e.op == ast::BoolOp::And;
        let before = self.known.present.clone();
        let mut all = Vec::with_capacity(e.values.len());
        for value in &e.values {
            all.push(self.expect(value, Ty::Bool));
            self.assume(value, is_and);
        }
        self.known.present = before;
        let make = if is_and { ExprKind::And } else { ExprKind::Or };
        all.into_iter()
            .reduce(|a, b| Expr::new(Ty::Bool, e.range, make(Box::new([a, b]))))
            .expect("the parser finds at least two")
    }

    fn comparison(&mut self, e: &ast::ExprCompare) -> Expr<'db> {
        if let Some(test) = is_none_test(e) {
            let value = match name_of(test.value).and_then(|name| self.var(name)) {
                Some(var) => self.whole_variable(var, test.value.range()),
                None => self.expr(test.value),
            };
            return match value.ty {
                Ty::Error => self.already_reported(e.range),
                Ty::Option(_) => {
                    let is_some = ExprKind::IsSome(Box::new(value));
                    let is_some = Expr::new(Ty::Bool, e.range, is_some);
                    match test.negated {
                        true => is_some,
                        false => Expr::new(Ty::Bool, e.range, ExprKind::Not(Box::new(is_some))),
                    }
                }
                ty => {
                    let ty = ty.show(self.db);
                    self.error(e.range, format!("a `{ty}` is never `None`"))
                }
            };
        }
        if let ([op @ (ast::CmpOp::In | ast::CmpOp::NotIn)], [whole]) =
            (&e.ops[..], &e.comparators[..])
        {
            let found = self.contains(&e.left, whole, e.range);
            return match op {
                ast::CmpOp::In => found,
                _ => Expr::new(Ty::Bool, e.range, ExprKind::Not(Box::new(found))),
            };
        }
        let first = self.expr(&e.left);
        let first = self.as_str(first);
        let mut links = Vec::with_capacity(e.ops.len());
        for (op, right) in e.ops.iter().zip(&e.comparators) {
            let op = match op {
                ast::CmpOp::Eq => CompareOp::Eq,
                ast::CmpOp::NotEq => CompareOp::Ne,
                ast::CmpOp::Lt => CompareOp::Lt,
                ast::CmpOp::LtE => CompareOp::Le,
                ast::CmpOp::Gt => CompareOp::Gt,
                ast::CmpOp::GtE => CompareOp::Ge,
                ast::CmpOp::Is | ast::CmpOp::IsNot => {
                    let message = "`is` only compares with `None`; use `==`";
                    return self.error(e.range, message);
                }
                ast::CmpOp::In | ast::CmpOp::NotIn => {
                    return self.error(e.range, "`in` cannot be in a chain; use `and`");
                }
            };
            let right = self.expr(right);
            links.push((op, self.as_str(right)));
        }
        self.compare(first, links, e.range)
    }

    /// Checks `part in whole`.
    fn contains(&mut self, part: &ast::Expr, whole: &ast::Expr, span: Span) -> Expr<'db> {
        let part = self.expr(part);
        let whole = self.expr(whole);
        let whole = self.as_str(whole);
        if part.ty == Ty::Error || whole.ty == Ty::Error {
            return self.already_reported(span);
        }
        let ty = self.known_ty(whole.ty);
        // The left side runs first.
        self.call_operator(ty, CONTAINS, [(1, part), (0, whole)], span)
    }

    fn unary(&mut self, e: &ast::ExprUnaryOp) -> Expr<'db> {
        let span = e.range;
        if e.op == ast::UnaryOp::Not {
            let inner = self.expect(&e.operand, Ty::Bool);
            return Expr::new(Ty::Bool, span, ExprKind::Not(Box::new(inner)));
        }
        let inner = self.expr(&e.operand);
        let ty = inner.ty;
        // `-128` fits an `i8`, though `128` does not. Nor is `-(-0)` a `-0.0`.
        if let (ast::UnaryOp::USub, ExprKind::Int(value), Ty::Unknown { .. }) =
            (e.op, &inner.kind, ty)
        {
            return Expr::new(ty, span, ExprKind::Int(-value));
        }

        self.unary_of(e.op, inner, span)
    }

    fn unary_of(&mut self, op: ast::UnaryOp, inner: Expr<'db>, span: Span) -> Expr<'db> {
        let ty = inner.ty;
        if let Some(call) = self.call_unary(op.as_str(), &inner, span) {
            return call;
        }
        if self.is_wrapper(ty) {
            let before = self.holes.len();
            let inner = self.lift(inner);
            let result = self.unary_of(op, inner, span);
            return self.applied(before, op.as_str(), result);
        }
        match op {
            ast::UnaryOp::Invert if ty == Ty::Bool => {
                self.error(span, "`~` is for integers; write `not`")
            }
            op if !ty.is_number() => self.no_operator(op.as_str(), ty, span),
            ast::UnaryOp::USub => Expr::new(ty, span, ExprKind::Neg(Box::new(inner))),
            ast::UnaryOp::Invert => Expr::new(ty, span, ExprKind::Invert(Box::new(inner))),
            _ => inner,
        }
    }

    pub(super) fn no_operator(&mut self, op: &str, ty: Ty<'db>, span: Span) -> Expr<'db> {
        if ty == Ty::Error {
            return self.already_reported(span);
        }
        let ty = ty.show(self.db);
        self.error(span, format!("`{op}` does not work on `{ty}`"))
    }

    /// Checks `left op right`. What depends on which numbers they are waits for
    /// [`settle`](super::settle).
    pub(super) fn binary(
        &mut self,
        op: ast::Operator,
        left: Expr<'db>,
        right: Expr<'db>,
        span: Span,
    ) -> Expr<'db> {
        use ast::Operator as O;
        let symbol = op.as_str();
        if left.ty == Ty::Error || right.ty == Ty::Error {
            return self.already_reported(span);
        }
        if let Some(call) = self.call_binary(symbol, &left, &right, span) {
            return call;
        }
        if self.is_wrapper(left.ty) || self.is_wrapper(right.ty) {
            let before = self.holes.len();
            let [left, right] = [left, right].map(|side| self.lift(side));
            let result = self.binary(op, left, right, span);
            return self.applied(before, symbol, result);
        }
        // How far to shift can be any integer.
        let shifts = matches!(op, O::LShift | O::RShift);
        let ty = match shifts && left.ty.is_number() && right.ty.is_number() {
            true => Some(left.ty),
            false => self.unify(left.ty, right.ty, right.span),
        };
        let Some(ty) = ty else {
            return self.no_common_operator(symbol, &left, &right, span);
        };
        if ty == Ty::Bool {
            return match op {
                O::BitXor => self.compare(left, vec![(CompareOp::Ne, right)], span),
                O::BitAnd => self.error(span, "`&` is for integers; write `and`"),
                O::BitOr => self.error(span, "`|` is for integers; write `or`"),
                _ => self.no_operator(symbol, ty, span),
            };
        }
        if !ty.is_number() {
            return self.no_operator(symbol, ty, span);
        }
        let op = match op {
            O::Add => Op::Add,
            O::Sub => Op::Sub,
            O::Mult => Op::Mul,
            O::Div => Op::Div,
            O::FloorDiv => Op::FloorDiv,
            O::Mod => Op::Mod,
            O::BitAnd => Op::And,
            O::BitOr => Op::Or,
            O::BitXor => Op::Xor,
            O::LShift => Op::Shl,
            O::RShift => Op::Shr,
            O::Pow | O::MatMult => {
                return self.error(span, format!("`{symbol}` is not in metor-lang-next yet"));
            }
        };
        let kind = ExprKind::Binary(op, Box::new([left, right]));
        Expr::new(ty, span, kind)
    }

    /// Reports an operator between two types that no operator works on.
    pub(super) fn no_common_operator(
        &mut self,
        op: &str,
        left: &Expr<'db>,
        right: &Expr<'db>,
        span: Span,
    ) -> Expr<'db> {
        let [a, b] = [left, right].map(|side| self.known_ty(side.ty).show(self.db));
        let mut error = Error::new(span, format!("`{op}` does not work on `{a}` and `{b}`"));
        error.labels.extend(self.why(left));
        error.labels.extend(self.why(right));
        self.errors.push(error);
        self.already_reported(span)
    }

    /// Whether a comparison is of what is in a wrapper, and not of wrappers.
    fn has_to_lift(&mut self, first: &Expr<'db>, links: &[(CompareOp, Expr<'db>)]) -> bool {
        let mut all = std::iter::once(first).chain(links.iter().map(|(_, e)| e));
        if !all.any(|e| self.is_wrapper(e.ty)) {
            return false;
        }
        let ty = first.ty;
        let is_order = links.iter().any(|(op, _)| op.is_order());
        let is_same = links.iter().all(|(_, e)| self.fits(ty, e.ty));
        is_order || !is_same || !self.known_ty(ty).has_equality(self.db)
    }

    pub(super) fn compare(
        &mut self,
        mut first: Expr<'db>,
        mut links: Vec<(CompareOp, Expr<'db>)>,
        span: Span,
    ) -> Expr<'db> {
        for (_, other) in &mut links {
            match (self.known_ty(first.ty), self.known_ty(other.ty)) {
                (Ty::Array(_), Ty::Slice(_)) => first = self.view(first, None, None, span),
                (Ty::Slice(_), Ty::Array(_)) => {
                    *other = self.view(other.clone(), None, None, span);
                }
                _ => {}
            }
        }
        if self.has_to_lift(&first, &links) {
            let before = self.holes.len();
            let first = self.lift(first);
            let links: Vec<_> = links
                .into_iter()
                .map(|(op, e)| (op, self.lift(e)))
                .collect();
            let name = links[0].0.symbol();
            let result = self.compare(first, links, span);
            return self.applied(before, name, result);
        }
        let mut ty = first.ty;
        for (_, other) in &links {
            match self.unify(ty, other.ty, other.span) {
                Some(common) => ty = common,
                None => return self.mismatch(ty, other),
            }
        }
        if ty == Ty::Error {
            return self.already_reported(span);
        }
        let works = match ty {
            ty if ty.is_number() => true,
            _ if links.iter().any(|(op, _)| op.is_order()) => false,
            ty => ty.is_scalar() || links.len() == 1 && ty.has_equality(self.db),
        };
        if !works {
            let ty = ty.show(self.db);
            return self.error(span, format!("`{ty}` values cannot be compared this way"));
        }
        Expr::new(Ty::Bool, span, ExprKind::Compare(Box::new(first), links))
    }
}
