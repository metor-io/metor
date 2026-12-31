//! Finds what each [`Ty::Unknown`] is, and checks what depends on that.

use salsa::Database;
use smallvec::SmallVec;

use super::{Checker, Expr, ExprKind, Op, Ty};
use crate::syntax::Span;
use crate::tree::{Real, Stmt, exprs_mut};
use crate::types::{CanBe, Instance, Int, class};

impl<'db> Checker<'db> {
    /// A number whose type is not known yet.
    pub(super) fn unknown(&mut self, can_be: CanBe) -> Ty<'db> {
        self.unknowns.push(None);
        Ty::Unknown {
            id: self.unknowns.len() - 1,
            can_be,
        }
    }

    /// What is known of a type, and of all in it, by now.
    pub(super) fn known_ty(&self, mut ty: Ty<'db>) -> Ty<'db> {
        while let Ty::Unknown { id, .. } = ty
            && let Some((found, _)) = self.unknowns[id]
        {
            ty = found;
        }
        self.map_parts(ty, |part| self.known_ty(part))
    }

    /// Changes each type that is inside another.
    fn map_parts(&self, ty: Ty<'db>, change: impl FnMut(Ty<'db>) -> Ty<'db>) -> Ty<'db> {
        let parts = ty.inside(self.db);
        if parts.is_empty() {
            return ty;
        }
        let parts: SmallVec<[_; 4]> = parts.into_iter().map(change).collect();
        ty.with_inside(self.db, &parts)
    }

    /// Makes two types one, if they can be, and returns that. `span` is what
    /// says that they have to be.
    pub(super) fn unify(&mut self, a: Ty<'db>, b: Ty<'db>, span: Span) -> Option<Ty<'db>> {
        let (a, b) = (self.known_ty(a), self.known_ty(b));
        let (id, found) = match (a, b) {
            _ if a == b => return Some(a),
            _ if self.same_shape(a, b) => {
                let both = a.inside(self.db).into_iter().zip(b.inside(self.db));
                let all: Option<SmallVec<[_; 4]>> =
                    both.map(|(a, b)| self.unify(a, b, span)).collect();
                return Some(a.with_inside(self.db, &all?));
            }
            (_, Ty::Unknown { id, can_be }) if can_be.includes(self.db, a) => (id, a),
            (Ty::Unknown { id, can_be }, _) if can_be.includes(self.db, b) => (id, b),
            _ => return None,
        };
        // No type is a part of itself.
        if a.mentions(self.db, b) || b.mentions(self.db, a) {
            return None;
        }
        self.unknowns[id] = Some((found, span));
        self.set.push(id);
        Some(found)
    }

    /// Whether two types differ at most in what is inside them.
    fn same_shape(&self, a: Ty<'db>, b: Ty<'db>) -> bool {
        match (a, b) {
            (Ty::Tuple(a), Ty::Tuple(b)) => a.all(self.db).len() == b.all(self.db).len(),
            (Ty::Union(a), Ty::Union(b)) => a.all(self.db).len() == b.all(self.db).len(),
            (Ty::Class(a), Ty::Class(b)) => a.def(self.db) == b.def(self.db),
            (Ty::Array(_), Ty::Array(_))
            | (Ty::Slice(_), Ty::Slice(_))
            | (Ty::Option(_), Ty::Option(_)) => true,
            _ => false,
        }
    }

    /// The type of a variable that is made of a `ty`. A literal like `0` can be a
    /// float, but a variable that is made of one is an integer.
    pub(super) fn variable_ty(&mut self, ty: Ty<'db>, span: Span) -> Ty<'db> {
        match self.known_ty(ty) {
            Ty::Unknown {
                can_be: CanBe::Number,
                ..
            } => {
                let int = self.unknown(CanBe::Int);
                self.unify(int, ty, span).unwrap_or(Ty::Error)
            }
            ty => {
                let parts = ty.inside(self.db).into_iter();
                let parts: SmallVec<[_; 4]> = parts.map(|ty| self.variable_ty(ty, span)).collect();
                ty.with_inside(self.db, &parts)
            }
        }
    }

    /// What settled the type of a variable, if that was not where it is made.
    pub(super) fn why(&self, e: &Expr<'db>) -> Option<(Span, String)> {
        let ExprKind::Var(var) = e.kind else {
            return None;
        };
        let mut ty = self.vars[var].ty;
        let mut at = None;
        while let Ty::Unknown { id, .. } = ty
            && let Some((found, span)) = self.unknowns[id]
        {
            (ty, at) = (found, Some(span));
        }
        let name = self.vars[var].name.as_ref()?;
        let ty = ty.show(self.db);
        Some((at?, format!("this makes `{name}` a `{ty}`")))
    }

    /// What a type is, now that all is checked.
    pub(super) fn settled(&self, ty: Ty<'db>) -> Ty<'db> {
        match self.known_ty(ty) {
            Ty::Unknown { can_be, .. } => match can_be {
                CanBe::Float => Ty::F64,
                CanBe::Number | CanBe::Int => Ty::I64,
                // [`Self::settle_callee`] reports it.
                CanBe::Any | CanBe::Const => Ty::Error,
            },
            ty => self.map_parts(ty, |part| self.settled(part)),
        }
    }

    /// Settles a whole function.
    pub(super) fn settle_all(&mut self, stmts: &mut [Stmt<'db>]) {
        for e in exprs_mut(stmts) {
            self.settle(e);
        }
        for var in 0..self.vars.len() {
            self.vars[var].ty = self.settled(self.vars[var].ty);
        }
    }

    /// Settles the types in an expression, and works out what is known already.
    pub(super) fn settle(&mut self, e: &mut Expr<'db>) {
        match (&mut e.kind, e.ty) {
            (ExprKind::Lambda(_), _) => return self.settle_lambda(e),
            (ExprKind::Call(callee, args), _) => {
                // What is called depends on which function this is.
                let lambdas = args.iter_mut().map(|(_, arg)| arg);
                for arg in lambdas.filter(|arg| matches!(arg.kind, ExprKind::Lambda(_))) {
                    self.settle_lambda(arg);
                }
                *callee = self.settle_callee(*callee, args, e.span);
            }
            (ExprKind::Make(args), Ty::Class(of)) => {
                let fields = class(self.db, of.def(self.db)).fields.len();
                self.settle_instance(of, args, fields, e.span);
            }
            _ => {}
        }
        let mut is_wrong = false;
        for part in e.parts_mut() {
            self.settle(part);
            is_wrong |= part.ty == Ty::Error;
        }
        e.ty = self.settled(e.ty);
        if is_wrong {
            return;
        }
        let (ty, span) = (e.ty, e.span);
        let kind = std::mem::replace(&mut e.kind, ExprKind::Error);
        *e = match (kind, ty) {
            (ExprKind::Int(value), _) if !self.holds(ty, value) => {
                let ty = ty.show(self.db);
                self.error(span, format!("{value} does not fit `{ty}`"))
            }
            (ExprKind::Const(of), _) => match self.settled(of) {
                Ty::Error => self.already_reported(span),
                of => Expr::new(ty, span, ExprKind::constant(self.db, of)),
            },
            (ExprKind::Neg(inner), _) => self.negate(*inner, span),
            (ExprKind::Invert(inner), _) => self.invert(*inner, span),
            (ExprKind::Binary(op, sides), _) => self.arithmetic(op, sides, span),
            (ExprKind::Convert(inner), _) if inner.ty == ty => *inner,
            (ExprKind::Call(callee, args), _) if callee.built_in(self.db).is_some() => {
                self.known_positions(callee, args, ty, span)
            }
            (ExprKind::Member(number), _) if !matches!(number.ty, Ty::Int(_)) => {
                let (of, ty) = (ty.payload(self.db).show(self.db), number.ty.show(self.db));
                self.error(
                    number.span,
                    format!("`{of}` takes an integer, not a `{ty}`"),
                )
            }
            (kind, _) => Expr::new(ty, span, kind.literal(ty)),
        };
    }

    /// Whether a number of this type can be this integer, whichever it is if it is
    /// one of some.
    fn holds(&self, ty: Ty<'db>, value: i128) -> bool {
        let mut each = ty.each(self.db).into_iter();
        each.all(|ty| !matches!(ty, Ty::Int(int) if !int.contains(value)))
    }

    /// A call of a method of an array or a slice, which is an error if an index is
    /// known by now to be wrong.
    fn known_positions(
        &mut self,
        callee: Instance<'db>,
        mut args: Vec<(usize, Expr<'db>)>,
        ty: Ty<'db>,
        span: Span,
    ) -> Expr<'db> {
        let xs = args.iter().find(|(param, _)| *param == 0);
        let of = xs.expect("it is a method").1.ty;
        let len = self.count(of);
        let mut known = [None; 2];
        for (param, at) in &mut args {
            if let 1 | 2 = *param {
                position_in(at, len);
                if let ExprKind::Int(index) = at.kind {
                    known[*param - 1] = Some((index, at.span));
                }
            }
        }
        let last = i128::from(len.unwrap_or(u32::MAX));
        let is_element = callee
            .built_in(self.db)
            .is_some_and(|name| name.contains("item"));
        if let ([Some((index, span)), _], true) = (known, is_element)
            && !(0..last).contains(&index)
        {
            let of = of.show(self.db);
            return self.error(span, format!("this is outside an `{of}`"));
        }
        let [start, end] = known.map(|at| at.map(|(index, _)| index));
        let mut both = [start, end].into_iter().flatten();
        if both.any(|index| !(0..=last).contains(&index))
            || start.zip(end).is_some_and(|(start, end)| start > end)
        {
            return self.error(span, "this range is out of order or past the end");
        }
        Expr::new(ty, span, ExprKind::Call(callee, args))
    }

    fn negate(&mut self, inner: Expr<'db>, span: Span) -> Expr<'db> {
        let ty = inner.ty;
        let mut each = ty.each(self.db).into_iter();
        if each.any(|ty| matches!(ty, Ty::Int(int) if !int.is_signed())) {
            return self.no_operator("-", ty, span);
        }
        let kind = match (ty, &inner.kind) {
            (Ty::Int(int), ExprKind::Int(value)) => {
                if !int.contains(-value) {
                    return self.does_not_fit(ty, span);
                }
                ExprKind::Int(-value)
            }
            (_, ExprKind::Float(value)) => ExprKind::Float(Real(-value.0)),
            _ => ExprKind::Neg(Box::new(inner)),
        };
        Expr::new(ty, span, kind)
    }

    fn invert(&mut self, inner: Expr<'db>, span: Span) -> Expr<'db> {
        let ty = inner.ty;
        let kind = match (ty, &inner.kind) {
            (Ty::Int(int), ExprKind::Int(value)) if int.is_signed() => ExprKind::Int(!value),
            (Ty::Int(int), ExprKind::Int(value)) => ExprKind::Int(int.max() - value),
            _ if has_only_ints(&ty.each(self.db)) => ExprKind::Invert(Box::new(inner)),
            _ => return self.no_operator("~", ty, span),
        };
        Expr::new(ty, span, kind)
    }

    /// Joins two numbers. They have one type, unless this shifts.
    fn arithmetic(&mut self, op: Op, sides: Box<[Expr<'db>; 2]>, span: Span) -> Expr<'db> {
        let [left, right] = &*sides;
        let ty = left.ty;
        let each = ty.each(self.db);
        let has_int = each.iter().any(|ty| matches!(ty, Ty::Int(_)));
        let has_float = !has_only_ints(&each);
        let message = match (op, ty, right.ty) {
            (Op::Shl | Op::Shr, Ty::Int(int), Ty::Int(_)) => {
                let [left, right] = *sides;
                match self.shift_by(int, right, span) {
                    Ok(right) => return self.fold(op, Box::new([left, right]), span),
                    Err(error) => return error,
                }
            }
            (Op::Shl | Op::Shr, _, _) if ty != right.ty => {
                return self.no_common_operator(op.symbol(), left, right, span);
            }
            (Op::Div, ..) if has_int => "`/` is for floats; use `//` to divide integers",
            (Op::FloorDiv | Op::Mod, ..) if has_float => "this is not in metor-lang-next yet",
            (Op::And | Op::Or | Op::Xor | Op::Shl | Op::Shr, ..) if has_float => {
                return self.no_operator(op.symbol(), ty, span);
            }
            _ => return self.fold(op, sides, span),
        };
        self.error(span, message)
    }

    /// Makes how far to shift an `int` one too, or says why it cannot be that
    /// far.
    fn shift_by(&mut self, int: Int, by: Expr<'db>, span: Span) -> Result<Expr<'db>, Expr<'db>> {
        let ty = Ty::Int(int);
        match by.kind {
            ExprKind::Int(by) if !(0..int.bits().into()).contains(&by) => {
                let (most, ty) = (int.bits() - 1, ty.show(self.db));
                Err(self.error(span, format!("a `{ty}` shifts by 0 to {most}, not by {by}")))
            }
            ExprKind::Int(_) => Ok(Expr { ty, ..by }),
            _ if by.ty == ty => Ok(by),
            // The low bits are all that count.
            _ => Ok(Expr::new(ty, by.span, ExprKind::Convert(Box::new(by)))),
        }
    }

    /// Works out what two numbers of one type make, if both are known.
    fn fold(&mut self, op: Op, sides: Box<[Expr<'db>; 2]>, span: Span) -> Expr<'db> {
        let [left, right] = &*sides;
        let ty = left.ty;
        let known = match (ty, &left.kind, &right.kind) {
            (_, _, ExprKind::Int(0)) if matches!(op, Op::FloorDiv | Op::Mod) => {
                return self.error(span, "this divides by zero");
            }
            (Ty::Int(int), ExprKind::Int(a), ExprKind::Int(b)) => {
                match fold_int(op, *a, *b).filter(|value| int.contains(*value)) {
                    Some(value) => Some(ExprKind::Int(value)),
                    None => return self.does_not_fit(ty, span),
                }
            }
            (Ty::Float(float), ExprKind::Float(a), ExprKind::Float(b)) => {
                let value = float.round(fold_float(op, a.0, b.0));
                // Each backend has its own NaN, so that is left to it.
                (!value.is_nan()).then_some(ExprKind::Float(Real(value)))
            }
            _ => None,
        };
        let kind = known.unwrap_or(ExprKind::Binary(op, sides));
        Expr::new(ty, span, kind)
    }

    fn does_not_fit(&mut self, ty: Ty<'db>, span: Span) -> Expr<'db> {
        let ty = ty.show(self.db);
        self.error(span, format!("the result does not fit `{ty}`"))
    }
}

impl CanBe {
    /// Whether whatever `ty` is, or can be, is one of these.
    fn includes<'db>(self, db: &'db dyn Database, ty: Ty<'db>) -> bool {
        let each = ty.each(db);
        match (self, ty) {
            // One that is not known yet can still be a constant, or a type.
            (CanBe::Any, Ty::Unknown { can_be, .. }) => can_be != CanBe::Const,
            (CanBe::Any, _) => ty.constant_ty(db).is_none(),
            (CanBe::Const, _) => {
                matches!(ty, Ty::Unknown { can_be, .. } if can_be == self)
                    || ty.constant_ty(db).is_some()
            }
            (CanBe::Number, _) => ty.is_number(),
            (_, Ty::Unknown { can_be, .. }) => self == can_be,
            (CanBe::Int, _) => has_only_ints(&each),
            (CanBe::Float, _) => each.iter().all(|ty| matches!(ty, Ty::Float(_))),
        }
    }
}

/// Makes an index that counts from the end one that does not, if the length is
/// known.
fn position_in(index: &mut Expr<'_>, len: Option<u32>) {
    if let (ExprKind::FromEnd(back), Some(len)) = (&index.kind, len) {
        index.kind = ExprKind::Int(i128::from(len) - i128::from(*back));
    }
}

fn has_only_ints(all: &[Ty<'_>]) -> bool {
    all.iter().all(|ty| matches!(ty, Ty::Int(_)))
}

fn fold_int(op: Op, a: i128, b: i128) -> Option<i128> {
    match op {
        Op::Add => a.checked_add(b),
        Op::Sub => a.checked_sub(b),
        Op::Mul => a.checked_mul(b),
        Op::FloorDiv => Some(floor_div(a, b)),
        Op::Mod => Some(a - floor_div(a, b) * b),
        Op::And => Some(a & b),
        Op::Or => Some(a | b),
        Op::Xor => Some(a ^ b),
        // The amount is less than the width.
        Op::Shl => a.checked_mul(1 << b),
        Op::Shr => Some(a >> b),
        Op::Div => None,
    }
}

/// Divides, rounding down. Neither can be beyond an `i64` or a `u64`.
pub(crate) fn floor_div(a: i128, b: i128) -> i128 {
    a / b - i128::from(a % b != 0 && (a < 0) != (b < 0))
}

fn fold_float(op: Op, a: f64, b: f64) -> f64 {
    match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a * b,
        _ => a / b,
    }
}
