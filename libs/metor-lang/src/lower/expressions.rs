//! Lowers operators, literals, and names.

use super::arrays::{element_of, place};
use super::format::Room;
use super::*;
use crate::db::MATH_CONSTANTS;
use crate::mir::{Arg, Callee};
use crate::types::{MAX_LEN, count, is_quat};

/// Expressions.
impl<'db> Lower<'db> {
    /// Lowers `e` to a scalar of type `ty`.
    pub(super) fn scalar(&mut self, e: &syntax::Expr, ty: &Ty<'db>) -> Expr {
        let value = self.value(e, Some(ty), None);
        if value.ty == *ty
            && let Kind::Scalar(expr) = value.kind
        {
            return expr;
        }
        self.mismatch(e.span, ty, &value.ty);
        self.stand_in(ty)
    }

    /// A value to go on with after an error.
    pub(super) fn stand_in(&self, ty: &Ty<'db>) -> Expr {
        Expr::int(self.scalar_of(ty).unwrap_or(Scalar::Bool), 0)
    }

    /// Lowers `e`.
    ///
    /// `want` is a hint that gives literals their type. A value that is built
    /// in memory is built in `to` if it is a `want`.
    pub(super) fn value(
        &mut self,
        e: &syntax::Expr,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
    ) -> Value<'db> {
        if want.is_none() && is_list(e) {
            return self.bare_list(e);
        }
        match &e.kind {
            ExprKind::Error => Value::error(),
            ExprKind::None => Value::none(),
            ExprKind::Bytes(bytes) => self.byte_literal(bytes, want, to, e.span),
            ExprKind::Str(text) => self.text_literal(text, want, to, e.span),
            ExprKind::Format(parts) => {
                let room = match want {
                    Some(Ty::FrameStr(size)) => Room::Exact(size.clone()),
                    _ => Room::Longest,
                };
                self.format(parts, room, e.span)
            }
            ExprKind::Bool(value) => Value::scalar(Ty::Bool, Expr::bool(*value)),
            ExprKind::Int(value) => self.int_literal(*value, want, e.span),
            ExprKind::Float(value) => match want {
                Some(Ty::Float(Float::F32)) => {
                    let value = M::Float(Real(f64::from(value.0 as f32)));
                    let float = Float::F32;
                    Value::scalar(Ty::Float(float), Expr::new(Scalar::Float(float), value))
                }
                _ => Value::scalar(F64, Expr::new(Scalar::Float(Float::F64), M::Float(*value))),
            },
            ExprKind::Name(name) => self.name(name, want, to, e.span),
            ExprKind::Attr(base, name) => match self.attribute(base, name, e.span) {
                Some(value) => value,
                None => match self.dimension(base, name) {
                    Some(value) => value,
                    None => self.load(e),
                },
            },
            ExprKind::Index(..) => self.load(e),
            ExprKind::Tuple(parts) => self.tuple(parts, want, to),
            ExprKind::List(parts) => self.list(parts, want, to, e.span),
            ExprKind::Slice(..) => self.error(e.span, "a range goes between brackets"),
            ExprKind::Call(func, args) => self.call(func, args, e.span, want, to),
            ExprKind::Neg(inner) => self.negate(inner, want, e.span),
            ExprKind::Plus(inner) => {
                let value = self.value(inner, want, None);
                if element_of(&value.ty).is_number() || value.ty == Ty::Error {
                    return value;
                }
                self.no_operator("+", &value.ty, e.span)
            }
            ExprKind::Invert(inner) => self.invert(inner, want, e.span),
            ExprKind::Not(inner) => {
                let inner = self.condition(inner);
                Value::scalar(Ty::Bool, Expr::not(inner))
            }
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b, e.span, want, to),
            ExprKind::Compare(op, a, b) => self.compare(*op, a, b, e.span),
            ExprKind::Chain(first, links) => self.chain(first, links, e.span),
            ExprKind::In {
                part,
                whole,
                negated,
            } => self.contains(part, whole, *negated, e.span),
            ExprKind::IsNone { value, negated } => self.is_none(value, *negated, e.span),
            ExprKind::And(a, b) => self.logical(a, b, LogicOp::And),
            ExprKind::Or(a, b) => self.logical(a, b, LogicOp::Or),
            ExprKind::If { test, then, orelse } => self.ternary(test, then, orelse, want),
        }
    }

    pub(super) fn int_literal(
        &mut self,
        value: i128,
        want: Option<&Ty<'db>>,
        span: Span,
    ) -> Value<'db> {
        match want {
            Some(Ty::Float(float)) => {
                let value = M::Float(Real(match float {
                    Float::F32 => f64::from(value as f32),
                    Float::F64 => value as f64,
                }));
                Value::scalar(Ty::Float(*float), Expr::new(Scalar::Float(*float), value))
            }
            Some(ty @ Ty::Int(int)) => {
                if !int.contains(value) {
                    let ty = ty.display(self.db);
                    return self.error(span, format!("{value} does not fit `{ty}`"));
                }
                Value::scalar(ty.clone(), Expr::int(Scalar::Int(*int), value))
            }
            Some(Ty::Error) => Value::error(),
            Some(ty) => {
                let message = format!("expected `{}`, found an integer", ty.display(self.db));
                self.error(span, message)
            }
            None => {
                self.defaulted = true;
                self.int_literal(value, Some(&I64_TY), span)
            }
        }
    }

    pub(super) fn load(&mut self, e: &syntax::Expr) -> Value<'db> {
        let value = self.loc(e).value;
        self.touch(&value, e.span);
        self.load_scalar(value)
    }

    /// Reads a scalar that is in memory. Leaves anything else there.
    pub(super) fn load_scalar(&mut self, value: Value<'db>) -> Value<'db> {
        match value.kind {
            Kind::Memory { place, .. } if value.ty.is_scalar() => self.read(value.ty, place, None),
            _ => value,
        }
    }

    pub(super) fn name(
        &mut self,
        name: &str,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
        span: Span,
    ) -> Value<'db> {
        if let Some(var) = self.var_named(name) {
            let value = self.variable(var, span).value;
            let value = self.loaded(value, span);
            self.touch(&value, span);
            return self.load_scalar(value);
        }
        let Some(def) = resolve(self.db, self.file, name.into()) else {
            if let Some(value) = self.math_constant(name) {
                let kind = ExprKind::Float(Real(value));
                return self.value(&syntax::Expr { span, kind }, want, to);
            }
            if self.is_function(name) {
                return self.error(span, "a function can only be called");
            }
            if MATH_CONSTANTS.iter().any(|(constant, _)| *constant == name) {
                let message = format!("nothing is named `{name}`; write `from math import {name}`");
                return self.error(span, message);
            }
            return self.error(span, format!("nothing is named `{name}`"));
        };
        match def.head(self.db) {
            Head::Const { .. } => {
                let to = to.zip(want);
                self.constant(def, to, false)
            }
            Head::Function(_) => self.error(span, "a function can only be called"),
            Head::Class(_) | Head::Alias(_) => {
                self.error(span, format!("`{name}` is a type, not a value"))
            }
        }
    }

    /// Lowers a constant's value where it is used.
    pub(super) fn constant(
        &mut self,
        def: Def<'db>,
        to: Option<(&Place, &Ty<'db>)>,
        report: bool,
    ) -> Value<'db> {
        let Head::Const { ty, value } = def.head(self.db) else {
            return Value::error();
        };
        if self.expanding.contains(&def) {
            self.circular = true;
            self.hid = true;
            return Value::error();
        }
        if let Some(value) = self.literals.get(&def) {
            return value.clone();
        }
        let mut errors = Vec::new();
        let ty = ty
            .as_ref()
            .map(|ty| read_type(self.db, def.file(self.db), &[], ty, &mut errors));
        if report {
            self.errors.append(&mut errors);
        }
        let before = (self.out.len(), self.events.len());
        let expand = |l: &mut Self| {
            let Some(ty) = ty else {
                let made = l.value(value, None, None);
                if made.ty.holds_view(l.db) {
                    let from: Vec<u32> = l.loans(&made, value.span).into_iter().collect();
                    l.give(&from, value.span);
                }
                return made;
            };
            if ty == Ty::Str {
                return l.value(value, Some(&ty), None);
            }
            if matches!(ty, Ty::Slice(_)) {
                return l.error(value.span, "a constant cannot be a `Slice`");
            }
            if l.scalar_of(&ty).is_some() {
                return Value::scalar(ty.clone(), l.scalar(value, &ty));
            }
            let place = match to {
                Some((place, want)) if *want == ty => place.clone(),
                _ => l.temp(&ty),
            };
            l.lower_into(value, &ty, &place);
            // What it borrows lasts as long as the program.
            l.made(ty, place, &[], value.span)
        };
        let result = self.expand(def, |l| {
            if report {
                expand(l)
            } else {
                l.elsewhere(def.file(l.db), expand)
            }
        });
        let Some(result) = result else {
            return Value::error();
        };
        // Unless it also left code behind, which may not run before a later use.
        if let Kind::Scalar(value) = &result.kind
            && is_const(value)
            && before == (self.out.len(), self.events.len())
            && !(self.hid || self.circular || self.sprawling)
        {
            self.literals.insert(def, result.clone());
        }
        result
    }

    pub(super) fn negate(
        &mut self,
        inner: &syntax::Expr,
        want: Option<&Ty<'db>>,
        span: Span,
    ) -> Value<'db> {
        // `-128` fits an `i8`, though `128` does not.
        if let ExprKind::Int(value) = inner.kind {
            if let Some(negated) = value.checked_neg() {
                return self.int_literal(negated, want, span);
            }
            return self.error(span, "integer literal overflows");
        }
        // Fold `-(-n)` on integer literals so `-(-128)` checks range against `i8`
        // instead of silently wrapping.
        if let ExprKind::Neg(nested) = &inner.kind
            && let ExprKind::Int(value) = nested.kind
        {
            return self.int_literal(value, want, span);
        }
        let value = self.value(inner, want, None);
        if value.ty.numbers().is_some() {
            return self.negate_all(value, span);
        }
        let Kind::Scalar(inner) = value.kind else {
            return self.no_operator("-", &value.ty, span);
        };
        match (inner.ty, &*inner.kind) {
            (Scalar::Float(_), M::Float(x)) => Value::scalar(value.ty, Expr::float(inner.ty, -x.0)),
            (Scalar::Int(int), _)
                if !int.is_signed() || !matches!(value.ty, Ty::Int(_) | Ty::Duration) =>
            {
                self.no_operator("-", &value.ty, span)
            }
            (Scalar::Bool, _) => self.no_operator("-", &value.ty, span),
            _ => Value::scalar(value.ty, Expr::new(inner.ty, M::Neg(inner))),
        }
    }

    /// Lowers `+` or `-` on times. Returns `None` if there is no such sum.
    fn add_time(
        &mut self,
        op: BinaryOp,
        left: &Value<'db>,
        right: &Value<'db>,
        span: Span,
    ) -> Option<Value<'db>> {
        use Ty::{Duration, Timestamp};
        let ty = match (op, &left.ty, &right.ty) {
            (BinaryOp::Sub, Timestamp, Timestamp)
            | (BinaryOp::Add | BinaryOp::Sub, Duration, Duration) => Duration,
            (BinaryOp::Add | BinaryOp::Sub, Timestamp, Duration)
            | (BinaryOp::Add, Duration, Timestamp) => Timestamp,
            _ => return None,
        };
        let (Kind::Scalar(a), Kind::Scalar(b)) = (&left.kind, &right.kind) else {
            return None;
        };
        let sum = self.arithmetic(op, I64_TY, a.clone(), b.clone(), span);
        Some(match sum.ty {
            Ty::Error => sum,
            _ => Value { ty, ..sum },
        })
    }

    /// Lowers `~x`.
    fn invert(&mut self, inner: &syntax::Expr, want: Option<&Ty<'db>>, span: Span) -> Value<'db> {
        let value = self.value(inner, want, None);
        let (Ty::Int(int), Kind::Scalar(x)) = (&value.ty, value.kind) else {
            if value.ty == Ty::Bool {
                return self.error(span, "`~` is for integers; write `not`");
            }
            return self.no_operator("~", &value.ty, span);
        };
        let ones = if int.is_signed() {
            -1
        } else {
            (1 << int.bits()) - 1
        };
        let ones = Expr::int(x.ty, ones);
        self.arithmetic(BinaryOp::BitXor, value.ty, x, ones, span)
    }

    /// The type to want of `b` in `a << b` or `a ** b`, whose sides need not
    /// have one type.
    pub(super) fn amount(&self, a: &Ty<'db>, b: &syntax::Expr) -> Option<Ty<'db>> {
        let float = matches!(element_of(a), Ty::Float(_));
        (float && self.has_float(b)).then(|| element_of(a).clone())
    }

    /// Lowers `a << b` or `a >> b`.
    fn shift(
        &mut self,
        op: BinaryOp,
        left: Value<'db>,
        right: Value<'db>,
        span: Span,
    ) -> Value<'db> {
        let (Ty::Int(int), Ty::Int(_)) = (&left.ty, &right.ty) else {
            let (a, b) = (left.ty.display(self.db), right.ty.display(self.db));
            let message = format!("`{}` does not work on `{a}` and `{b}`", op.symbol());
            return self.error(span, message);
        };
        let (Kind::Scalar(a), Kind::Scalar(b)) = (left.kind, right.kind) else {
            return Value::error();
        };
        let bits = i128::from(int.bits());
        let by = match *b.kind {
            M::Int(by) if !(0..bits).contains(&by) && self.generics.is_empty() => {
                let ty = left.ty.display(self.db);
                let message = format!("a `{ty}` shifts by 0 to {}, not by {by}", bits - 1);
                return self.error(span, message);
            }
            M::Int(by) => Expr::int(a.ty, by.rem_euclid(bits)),
            _ if b.ty == a.ty => b,
            // The low bits are all that count.
            _ => Expr::convert(a.ty, b),
        };
        self.arithmetic(op, left.ty, a, by, span)
    }

    /// Lowers `a ** b`.
    fn power(
        &mut self,
        left: Value<'db>,
        right: Value<'db>,
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let element = element_of(&left.ty).clone();
        if !element.is_number() {
            return self.no_operator("**", &left.ty, span);
        }
        let float = matches!(element, Ty::Float(_));
        if let Kind::Scalar(by) = &right.kind
            && let (Ty::Int(_), M::Int(by)) = (&right.ty, &*by.kind)
        {
            let by = *by;
            if by < 0 && !float {
                return self.error(span, "an integer has no negative power; use a float");
            }
            if let Kind::Scalar(x) = left.kind {
                return self.whole_power(&element, x, by, span);
            }
            let Some((_, dims)) = left.ty.numbers() else {
                return Value::error();
            };
            let (dims, ty) = (dims.to_vec(), element.clone());
            return self.map(vec![left], dims, element, to, &|l, values| match l
                .whole_power(&ty, values[0].clone(), by, span)
                .kind
            {
                Kind::Scalar(value) => value,
                _ => l.stand_in(&ty),
            });
        }
        if let Ty::Int(_) = right.ty {
            let message = if float {
                "a whole power has to be a constant; use a float for one that varies"
            } else {
                "the power of an integer has to be a constant"
            };
            return self.error(span, message);
        }
        let (a, b) = (left.ty.clone(), right.ty.clone());
        let values = vec![left, right];
        let dims = Self::common(&values).filter(|_| float && *element_of(&b) == element);
        let Some(dims) = dims else {
            let (a, b) = (a.display(self.db), b.display(self.db));
            return self.error(span, format!("`**` does not work on `{a}` and `{b}`"));
        };
        self.each_number("pow", values, dims, element, to)
    }

    /// Lowers `x ** by` by multiplying.
    fn whole_power(&mut self, ty: &Ty<'db>, x: Expr, by: i128, span: Span) -> Value<'db> {
        let one = match (ty, x.ty) {
            (Ty::Float(_), scalar) => Expr::float(scalar, 1.0),
            (_, scalar) => Expr::int(scalar, 1),
        };
        let (mut square, mut rest) = (self.once(x), by.unsigned_abs());
        let mut all: Option<Expr> = None;
        while rest > 0 {
            if rest % 2 == 1 {
                all = Some(match all {
                    None => square.clone(),
                    Some(all) => {
                        let all =
                            self.arithmetic(BinaryOp::Mul, ty.clone(), all, square.clone(), span);
                        let Kind::Scalar(all) = all.kind else {
                            return Value::error();
                        };
                        self.once(all)
                    }
                });
            }
            rest /= 2;
            if rest > 0 {
                let next = self.arithmetic(BinaryOp::Mul, ty.clone(), square.clone(), square, span);
                let Kind::Scalar(next) = next.kind else {
                    return Value::error();
                };
                square = self.once(next);
            }
        }
        let all = all.unwrap_or_else(|| one.clone());
        if by < 0 {
            return self.arithmetic(BinaryOp::Div, ty.clone(), one, all, span);
        }
        Value::scalar(ty.clone(), all)
    }

    pub(super) fn no_operator(&mut self, op: &str, ty: &Ty<'db>, span: Span) -> Value<'db> {
        if *ty == Ty::Error {
            return Value::error();
        }
        let message = format!("`{op}` does not work on `{}`", ty.display(self.db));
        self.error(span, message)
    }

    /// Lowers both sides, letting a literal take the type of the other side's
    /// elements, and `eye()` its whole type. The sides of a product need not
    /// have one shape, so there a list keeps its own.
    pub(super) fn sides(
        &mut self,
        a: &syntax::Expr,
        b: &syntax::Expr,
        want: Option<&Ty<'db>>,
        product: bool,
    ) -> (Value<'db>, Value<'db>) {
        let element = |ty: &Ty<'db>| element_of(ty).clone();
        let (a_fills, b_fills) = (self.is_filler(a), self.is_filler(b));
        // Such as `2 * pi`, where neither side says which float it is.
        let numeral = self.is_literal(a) && self.is_literal(b);
        let bare = |l: &Self, e| l.is_literal(e) || is_list(e);
        if !numeral && bare(self, a) && bare(self, b) && (product || want.is_none()) {
            let wanted = want.map(element).filter(Ty::is_number);
            let element = wanted.unwrap_or_else(|| self.default_element(&[a, b]));
            let hints = [a, b].map(|e| self.bare_type(e, &element));
            let mut a = self.value(a, hints[0].as_ref(), None);
            let b = self.after(
                |l| l.freeze(&mut a),
                |l| l.value(b, hints[1].as_ref(), None),
            );
            return (a, b);
        }
        let has_float = numeral && (self.has_float(a) || self.has_float(b));
        let hint = |l: &mut Self, e, fills: bool, other: Option<&Ty<'db>>| match other {
            Some(other) if fills => {
                let shaped = matches!(other, Ty::Array(..) | Ty::FixedList(..));
                if shaped && !(product && is_list(e)) {
                    return Some(other.clone());
                }
                let want = want.filter(|_| !product).cloned();
                want.or_else(|| l.bare_type(e, element_of(other)))
            }
            None if fills => want.filter(|_| !product).cloned(),
            // Text to compare with need not fit where the other is.
            Some(Ty::FrameStr(_)) => Some(Ty::Str),
            Some(other) => Some(element(other)),
            None if b_fills => want.map(element),
            // In `k * v`, wanting an array says nothing about the scalar, unless
            // it is a literal.
            None => match want {
                Some(ty) if ty.is_scalar() || numeral => Some(element(ty)),
                _ if has_float => Some(F64),
                _ => None,
            },
        };
        if (self.is_literal(a) || a_fills) && !self.is_literal(b) && !b_fills {
            let wanted = hint(self, b, false, None);
            // Lowered first for its type, but it runs second.
            let effects = self.effects;
            let (b, code) = self.aside(|l| l.value(b, wanted.as_ref(), None));
            let changes = self.effects != effects;
            let wanted = hint(self, a, a_fills, Some(&b.ty));
            let mut a = self.value(a, wanted.as_ref(), None);
            if changes {
                self.freeze(&mut a);
            }
            self.append(code);
            (a, b)
        } else {
            let wanted = hint(self, a, a_fills, None);
            let mut a = self.value(a, wanted.as_ref(), None);
            let wanted = hint(self, b, b_fills, Some(&a.ty));
            let b = self.after(|l| l.freeze(&mut a), |l| l.value(b, wanted.as_ref(), None));
            (a, b)
        }
    }

    /// The type of literals that nothing else gives one: that of the first
    /// value beside them that has its own, or else `f64` if there is a float
    /// among them, or else `i64`.
    pub(super) fn default_element(&mut self, all: &[&syntax::Expr]) -> Ty<'db> {
        fn leaves<'a>(e: &'a syntax::Expr, all: &mut Vec<&'a syntax::Expr>) {
            match &e.kind {
                ExprKind::List(parts) => parts.iter().for_each(|part| leaves(part, all)),
                ExprKind::Binary(BinaryOp::Mul, list, _) if is_list(list) => leaves(list, all),
                ExprKind::Neg(inner) if is_list(inner) => leaves(inner, all),
                _ => all.push(e),
            }
        }
        let mut found = Vec::new();
        all.iter().for_each(|e| leaves(e, &mut found));
        let mut defaulted = None;
        for e in &found {
            if self.is_literal(e) || self.is_filler(e) {
                continue;
            }
            match self.probe_all(e) {
                (Ty::Error | Ty::None, _) => {}
                (ty, false) => return element_of(&ty).clone(),
                (ty, true) => defaulted = defaulted.or(Some(element_of(&ty).clone())),
            }
        }
        self.defaulted = true;
        let has_float = found.iter().any(|e| self.has_float(e));
        match defaulted {
            _ if has_float => F64,
            Some(ty) => ty,
            None => I64_TY,
        }
    }

    /// The type of `e`, a literal or a list, if its literals are `element`s.
    pub(super) fn bare_type(&mut self, e: &syntax::Expr, element: &Ty<'db>) -> Option<Ty<'db>> {
        let part = match &e.kind {
            _ if self.is_literal(e) => return Some(element.clone()),
            ExprKind::Neg(inner) if is_list(inner) => return self.bare_type(inner, element),
            ExprKind::List(parts) => parts.first()?,
            ExprKind::Binary(BinaryOp::Mul, list, _) if is_list(list) => {
                let ExprKind::List(parts) = &list.kind else {
                    return None;
                };
                parts.first()?
            }
            _ => {
                let ty = self.probe(e);
                let stored = ty.is_scalar()
                    || matches!(ty, Ty::Struct(_) | Ty::Array(..) | Ty::FixedList(..))
                    || ty.is_view();
                return stored.then_some(ty);
            }
        };
        let len = self.list_len(e).filter(|len| *len > 0)?;
        Some(array_of(len, self.bare_type(part, element)?))
    }

    /// How many parts `e` has, which is written as a list, if that is known.
    pub(super) fn list_len(&mut self, e: &syntax::Expr) -> Option<u32> {
        match &e.kind {
            ExprKind::Neg(inner) => self.list_len(inner),
            ExprKind::List(parts) => u32::try_from(parts.len()).ok(),
            ExprKind::Binary(BinaryOp::Mul, _, times) => {
                let times = self.attempt(|l| l.scalar(times, &USIZE_TY));
                match *times.kind {
                    M::Int(times) => u32::try_from(times).ok(),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Lowers a list that nothing gives a type.
    fn bare_list(&mut self, e: &syntax::Expr) -> Value<'db> {
        let element = self.default_element(&[e]);
        let Some(ty) = self.bare_type(e, &element) else {
            let before = self.errors.len();
            // What is wrong with a part says more than that there is no type.
            if let ExprKind::List(parts) = &e.kind {
                for part in parts {
                    self.value(part, None, None);
                }
            }
            if self.errors.len() > before {
                return Value::error();
            }
            return self.error(
                e.span,
                "a list needs a type here, as in `v: Vec3 = [1.0, 2.0, 3.0]`",
            );
        };
        if let Ty::Array(_, dims) = &ty
            && count(dims).is_some_and(|n| n > MAX_LEN)
        {
            return self.error(e.span, format!("an array holds at most {MAX_LEN} elements"));
        }
        self.value(e, Some(&ty), None)
    }

    pub(super) fn binary(
        &mut self,
        op: BinaryOp,
        a: &syntax::Expr,
        b: &syntax::Expr,
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
    ) -> Value<'db> {
        if let (BinaryOp::Mul, ExprKind::List(parts)) = (op, &a.kind) {
            return self.repeat(parts, b, want, to, span);
        }
        if let BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Pow = op {
            let wanted = want.filter(|_| self.is_literal(a)).map(element_of);
            let mut wanted = wanted.filter(|ty| ty.is_number()).cloned();
            if wanted.is_none() && op == BinaryOp::Pow && self.is_literal(a) {
                // Such as `2 ** x`, where only `x` says which float it is.
                let ty = if self.is_literal(b) {
                    self.has_float(b).then_some(F64)
                } else {
                    Some(element_of(&self.probe(b)).clone())
                };
                wanted = ty.filter(|ty| matches!(ty, Ty::Float(_)));
            }
            let mut left = self.value(a, wanted.as_ref(), None);
            let wanted = self.amount(&left.ty, b);
            let right = self.after(
                |l| l.freeze(&mut left),
                |l| l.value(b, wanted.as_ref(), None),
            );
            return self.binary_values(op, left, right, span, want, to);
        }
        let (left, right) = self.sides(a, b, want, op == BinaryOp::MatMul);
        self.binary_values(op, left, right, span, want, to)
    }

    pub(super) fn binary_values(
        &mut self,
        op: BinaryOp,
        left: Value<'db>,
        right: Value<'db>,
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
    ) -> Value<'db> {
        if left.ty == Ty::Error || right.ty == Ty::Error {
            return Value::error();
        }
        let to = to.zip(want);
        if op == BinaryOp::MatMul {
            return self.matmul(&left, &right, span, to);
        }
        if let BinaryOp::Shl | BinaryOp::Shr = op {
            return self.shift(op, left, right, span);
        }
        if op == BinaryOp::Pow {
            return self.power(left, right, span, to);
        }
        if let (BinaryOp::Mul, Ty::Struct(def)) = (op, &left.ty)
            && is_quat(self.db, *def)
            && let Some(value) = self.turn(&left, &right, to)
        {
            return value;
        }
        if op == BinaryOp::Add && left.ty.is_text() && right.ty.is_text() {
            let message = "text does not join with `+`; write `f\"{a}{b}\"`";
            return self.error(span, message);
        }
        let (a, b) = (left.ty.clone(), right.ty.clone());
        if a.numbers().is_some() || b.numbers().is_some() {
            if let Some(value) = self.elementwise(op, left, right, span, to) {
                return value;
            }
            let (a, b) = (a.display(self.db), b.display(self.db));
            let message = format!("`{}` does not work on `{a}` and `{b}`", op.symbol());
            return self.error(span, message);
        }
        if let Some(value) = self.add_time(op, &left, &right, span) {
            return value;
        }
        match (op, &left.ty, &right.ty) {
            _ if left.ty != right.ty => {
                let (left, right) = (left.ty.display(self.db), right.ty.display(self.db));
                let op = op.symbol();
                let message = format!("`{op}` does not work on `{left}` and `{right}`");
                self.error(span, message)
            }
            (_, Ty::Int(_) | Ty::Float(_), _) => {
                let (Kind::Scalar(a), Kind::Scalar(b)) = (left.kind, right.kind) else {
                    return Value::error();
                };
                self.arithmetic(op, left.ty, a, b, span)
            }
            (BinaryOp::BitXor, Ty::Bool, _) => {
                let (Kind::Scalar(a), Kind::Scalar(b)) = (left.kind, right.kind) else {
                    return Value::error();
                };
                Value::scalar(Ty::Bool, Expr::compare(CompareOp::Ne, a, b))
            }
            (BinaryOp::BitAnd | BinaryOp::BitOr, Ty::Bool, _) => {
                let word = if op == BinaryOp::BitAnd { "and" } else { "or" };
                let message = format!("`{}` is for integers; write `{word}`", op.symbol());
                self.error(span, message)
            }
            (_, ty, _) => self.no_operator(op.symbol(), ty, span),
        }
    }

    /// Lowers `q * r` or `q * v`, where `q` is a `Quat`, with the prelude's own
    /// functions. Returns `None` if the right side is neither.
    fn turn(
        &mut self,
        left: &Value<'db>,
        right: &Value<'db>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Option<Value<'db>> {
        let name = match &right.ty {
            ty if *ty == left.ty => "_compose",
            Ty::Array(element, dims) if **element == F64 && dims[..] == [Dim::Known(3)] => {
                "_rotate"
            }
            _ => return None,
        };
        let def = self.prelude(name);
        let to = self.target(&right.ty, to);
        self.out.push(Stmt::Call {
            to: Some(to.clone()),
            callee: Callee::Def(Instance::plain(self.db, def)),
            args: vec![Arg::Address(place(left)), Arg::Address(place(right))],
        });
        Some(Value::owned(right.ty.clone(), to))
    }

    /// Lowers arithmetic on two scalars of type `ty`, folding constants.
    pub(super) fn arithmetic(
        &mut self,
        op: BinaryOp,
        ty: Ty<'db>,
        a: Expr,
        b: Expr,
        span: Span,
    ) -> Value<'db> {
        let float = matches!(ty, Ty::Float(_));
        let mir_op = match op {
            BinaryOp::Add => Op::Add,
            BinaryOp::Sub => Op::Sub,
            BinaryOp::Mul => Op::Mul,
            BinaryOp::Div if float => Op::Div,
            BinaryOp::Div => {
                return self.error(span, "`/` is for floats; use `//` to divide integers");
            }
            BinaryOp::FloorDiv | BinaryOp::Mod if float => {
                let name = if op == BinaryOp::Mod {
                    "mod"
                } else {
                    "floordiv"
                };
                return Value::scalar(ty, self.numeric(name, &[a, b]));
            }
            _ if float => return self.no_operator(op.symbol(), &ty, span),
            BinaryOp::FloorDiv => Op::FloorDiv,
            BinaryOp::Mod => Op::Mod,
            BinaryOp::BitAnd => Op::And,
            BinaryOp::BitOr => Op::Or,
            BinaryOp::BitXor => Op::Xor,
            BinaryOp::Shl => Op::Shl,
            BinaryOp::Shr => Op::Shr,
            BinaryOp::MatMul | BinaryOp::Pow => {
                return self.no_operator(op.symbol(), &ty, span);
            }
        };
        let scalar = a.ty;
        let folded = match (&*a.kind, &*b.kind, scalar) {
            (_, M::Int(0), _) if matches!(mir_op, Op::FloorDiv | Op::Mod) => {
                if self.generics.is_empty() {
                    return self.error(span, "this divides by zero");
                }
                None
            }
            (M::Int(a), M::Int(b), Scalar::Int(int)) => {
                let value = fold_int(mir_op, *a, *b).filter(|value| int.contains(*value));
                if value.is_none() && self.generics.is_empty() {
                    let ty = ty.display(self.db);
                    return self.error(span, format!("the result does not fit `{ty}`"));
                }
                // A size need not fit in code that checks it first, so there the
                // result wraps when it runs.
                value.map(M::Int)
            }
            (M::Float(a), M::Float(b), Scalar::Float(Float::F64)) => {
                let result = match mir_op {
                    Op::Add => a.0 + b.0,
                    Op::Sub => a.0 - b.0,
                    Op::Mul => a.0 * b.0,
                    _ => a.0 / b.0,
                };
                // Each backend picks its own NaN, so leave that to run time.
                (!result.is_nan()).then_some(M::Float(Real(result)))
            }
            _ => None,
        };
        Value::scalar(
            ty,
            Expr::new(scalar, folded.unwrap_or(M::Binary(mir_op, a, b))),
        )
    }

    /// Where to build a `ty`: `to` if it holds one, or else a new temporary.
    pub(super) fn target(&mut self, ty: &Ty<'db>, to: Option<(&Place, &Ty<'db>)>) -> Place {
        match to {
            Some((place, want)) if want == ty => place.clone(),
            // A union's members start where it does.
            Some((place, Ty::Union(all))) if all.contains(ty) => place.clone(),
            _ => self.temp(ty),
        }
    }

    pub(super) fn compare(
        &mut self,
        op: CompareOp,
        a: &syntax::Expr,
        b: &syntax::Expr,
        span: Span,
    ) -> Value<'db> {
        let (left, right) = self.sides(a, b, None, false);
        self.compare_values(op, left, right, [a.span, b.span], span)
    }

    /// Lowers `a < b < c`, which works `b` out once, and `c` only if `a < b`.
    fn chain(
        &mut self,
        first: &syntax::Expr,
        links: &[(CompareOp, syntax::Expr)],
        span: Span,
    ) -> Value<'db> {
        let [(_, second), ..] = links else {
            unreachable!("a chain has two links or more");
        };
        let (left, right) = self.sides(first, second, None, false);
        self.link(left, right, first.span, links, span)
    }

    /// Compares `left` with `right`, the lowered value of the first of `links`,
    /// and so on down the rest.
    fn link(
        &mut self,
        left: Value<'db>,
        mut right: Value<'db>,
        left_span: Span,
        links: &[(CompareOp, syntax::Expr)],
        span: Span,
    ) -> Value<'db> {
        let [(op, e), rest @ ..] = links else {
            unreachable!("there is one to compare");
        };
        if let [(_, next), ..] = rest {
            match right.kind {
                Kind::Scalar(value) => right.kind = Kind::Scalar(self.once(value)),
                _ if right.ty == Ty::Error => return right,
                _ => {
                    let message = "only numbers chain here; join two comparisons with `and`";
                    return self.error(e.span, message);
                }
            }
            let middle = right.clone();
            let test = self.compare_values(*op, left, right, [left_span, e.span], span);
            let Kind::Scalar(test) = test.kind else {
                return Value::error();
            };
            let (more, stmts) = self.aside(|l| {
                let want = l.is_literal(next).then(|| middle.ty.clone());
                let next = l.value(next, want.as_ref(), None);
                l.link(middle, next, e.span, rest, span)
            });
            let Kind::Scalar(more) = more.kind else {
                return Value::error();
            };
            return Value::scalar(Ty::Bool, self.join(test, more, stmts, LogicOp::And));
        }
        self.compare_values(*op, left, right, [left_span, e.span], span)
    }

    fn compare_values(
        &mut self,
        op: CompareOp,
        left: Value<'db>,
        right: Value<'db>,
        spans: [Span; 2],
        span: Span,
    ) -> Value<'db> {
        if left.ty == Ty::Error || right.ty == Ty::Error {
            return Value::error();
        }
        let ordered = !matches!(op, CompareOp::Eq | CompareOp::Ne);
        if left.ty.is_text() && right.ty.is_text() {
            if ordered {
                return self.error(span, "text has no order here; it compares with `==`");
            }
            let Some(same) = self.same_text(left, right, spans) else {
                return Value::error();
            };
            let same = if op == CompareOp::Eq {
                same
            } else {
                Expr::not(same)
            };
            return Value::scalar(Ty::Bool, same);
        }
        // Arrays have to be of one length, so they compare as any others do.
        let is_array = |ty: &Ty<'db>| matches!(ty, Ty::Array(..));
        if !ordered
            && !(is_array(&left.ty) && is_array(&right.ty))
            && self.is_bytes(&left.ty)
            && self.is_bytes(&right.ty)
        {
            let Some(same) = self.same_bytes(left, right, spans) else {
                return Value::error();
            };
            let same = if op == CompareOp::Eq {
                same
            } else {
                Expr::not(same)
            };
            return Value::scalar(Ty::Bool, same);
        }
        if left.ty != right.ty {
            return self.mismatch(span, &left.ty, &right.ty);
        }
        let numeric = matches!(
            left.ty,
            Ty::Int(_) | Ty::Float(_) | Ty::Timestamp | Ty::Duration
        );
        match (left.kind, right.kind) {
            (Kind::Scalar(a), Kind::Scalar(b)) if numeric || !ordered => {
                Value::scalar(Ty::Bool, Expr::compare(op, a, b))
            }
            (Kind::Memory { place: x, .. }, Kind::Memory { place: y, .. })
                if !ordered && self.has_equality(&left.ty) =>
            {
                for (path, span) in [left.path, right.path].into_iter().zip(spans) {
                    if let Some(path) = path {
                        self.events.push(Event::Read(path, span));
                    }
                }
                let same = self.equal(&left.ty, &x, &y);
                let same = if op == CompareOp::Eq {
                    same
                } else {
                    Expr::not(same)
                };
                Value::scalar(Ty::Bool, same)
            }
            _ => {
                let message = format!("`{}` values cannot be compared this way", {
                    left.ty.display(self.db)
                });
                self.error(span, message)
            }
        }
    }

    /// Whether `==` works on a `ty` in memory: a dataclass, tuple, or array
    /// whose parts all have it.
    pub(super) fn has_equality(&self, ty: &Ty<'db>) -> bool {
        match ty {
            Ty::Array(element, dims) => {
                element.is_scalar() && count(dims).is_none_or(|len| len <= MAX_COMPARED)
            }
            Ty::Tuple(parts) => parts.iter().all(|ty| self.has_equality(ty)),
            Ty::Struct(def) => {
                let class = class(self.db, *def);
                class.kind == ClassKind::Dataclass
                    && !layout(self.db, *def).is_recursive()
                    && class
                        .fields
                        .iter()
                        .all(|field| self.has_equality(&field.ty))
            }
            Ty::FrameStr(_) => true,
            ty => ty.is_scalar(),
        }
    }

    /// Compares two values part by part, which skips any padding.
    pub(super) fn equal(&mut self, ty: &Ty<'db>, a: &Place, b: &Place) -> Expr {
        if let Some(scalar) = self.scalar_of(ty) {
            let load = |place: &Place| Expr::load(scalar, place.clone());
            let same = Expr::compare(CompareOp::Eq, load(a), load(b));
            return same;
        }
        if let Ty::FrameStr(_) = ty {
            return self.equal_text(ty, a, b);
        }
        let parts: Vec<(Ty<'db>, u32)> = match ty {
            Ty::Array(element, dims) => {
                // Symbolic dimensions are only type-checked, never executed.
                let len = count(dims).unwrap_or(1);
                let stride = self.size(element).size;
                (0..len)
                    .map(|i| ((**element).clone(), i * stride))
                    .collect()
            }
            Ty::Tuple(parts) => {
                let offsets = struct_layout(self.db, parts.iter()).offsets;
                parts.iter().cloned().zip(offsets).collect()
            }
            Ty::Struct(def) => {
                let fields = class(self.db, *def).fields.iter();
                let offsets = &layout(self.db, *def).offsets;
                let fields = fields.zip(offsets);
                fields.map(|(f, offset)| (f.ty.clone(), *offset)).collect()
            }
            _ => Vec::new(),
        };
        let parts = parts.iter();
        let parts =
            parts.map(|(ty, offset)| self.equal(ty, &a.offset_by(*offset), &b.offset_by(*offset)));
        let all = parts.reduce(Expr::and);
        all.unwrap_or_else(|| Expr::bool(true))
    }

    /// Lowers `a, b`.
    pub(super) fn tuple(
        &mut self,
        parts: &[syntax::Expr],
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
    ) -> Value<'db> {
        let hints = match want {
            Some(Ty::Tuple(hints)) if hints.len() == parts.len() => Some(hints),
            _ => None,
        };
        if parts.len() < 2 {
            let span = parts.first().map(|part| part.span).unwrap_or_default();
            return self.error(span, "a tuple has at least two parts");
        }
        let mut values: Vec<Value<'db>> = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            let hint = hints.map(|hints| payload(&hints[i]));
            let value = self.after(
                |l| values.iter_mut().for_each(|value| l.freeze(value)),
                |l| l.value(part, hint, None),
            );
            values.push(value);
        }
        let types: Vec<_> = match hints {
            Some(hints) => hints.clone(),
            None => values.iter().map(|value| value.ty.clone()).collect(),
        };
        if types.contains(&Ty::Error) {
            return Value::error();
        }
        if let Some(bad) = types.iter().position(|ty| *ty == Ty::None) {
            return self.error(parts[bad].span, "a tuple cannot hold a `None`");
        }
        let offsets = struct_layout(self.db, types.iter()).offsets;
        let ty = Ty::Tuple(types.clone());
        let to = self.target(&ty, to.zip(want));
        let mut from = Vec::new();
        let typed = types.iter().zip(offsets);
        for ((value, part), (ty, offset)) in values.into_iter().zip(parts).zip(typed) {
            from.extend(self.keep(&to.offset_by(offset), ty, value, part.span));
        }
        self.made(ty, to, &from, parts[0].span)
    }

    pub(super) fn ternary(
        &mut self,
        test: &syntax::Expr,
        then: &syntax::Expr,
        orelse: &syntax::Expr,
        want: Option<&Ty<'db>>,
    ) -> Value<'db> {
        if let Some(ty) = want.filter(|ty| ty.is_view()) {
            return self.view_either(test, then, orelse, ty);
        }
        let cond = self.condition(test);
        let before = self.flow.clone();
        let bare = |l: &Self, e| l.is_literal(e) || is_list(e);
        let mut settled = None;
        if want.is_none() && bare(self, then) {
            self.assume(test, false);
            settled = if bare(self, orelse) {
                let element = self.default_element(&[then, orelse]);
                self.bare_type(then, &element)
            } else {
                Some(self.probe(orelse)).filter(|ty| !matches!(ty, Ty::Error | Ty::None))
            };
            self.flow = before.clone();
        }
        let want = want.or(settled.as_ref());
        self.assume(test, true);
        let (a, mut a_stmts) = self.aside(|l| l.value(then, want, None));
        self.flow = before.clone();
        self.assume(test, false);
        let hint = want.unwrap_or(&a.ty);
        let (b, mut b_stmts) = self.aside(|l| l.value(orelse, Some(hint), None));
        self.flow = before;
        let ty = a.ty.clone();
        if ty == Ty::Error || b.ty == Ty::Error {
            return Value::error();
        }
        if ty != b.ty {
            return self.mismatch(orelse.span, &ty, &b.ty);
        }
        if let (Kind::Scalar(a), Kind::Scalar(b)) = (&a.kind, &b.kind)
            && a_stmts.stmts.is_empty()
            && b_stmts.stmts.is_empty()
        {
            self.events.push(Event::If(a_stmts.events, b_stmts.events));
            let value = Expr::select(cond, a.clone(), b.clone());
            return Value::scalar(ty, value);
        }
        if let (Kind::View(a), Kind::View(b)) = (&a.kind, &b.kind) {
            let view = self.new_view(Label::Temp, &ty);
            let local = view.at.local;
            a_stmts.append(self.aside(|l| l.set_view(local, view.root, a.clone())).1);
            b_stmts.append(self.aside(|l| l.set_view(local, view.root, b.clone())).1);
            self.push_if(cond, a_stmts, b_stmts);
            return Value::view(ty, view);
        }
        if ty == Ty::None {
            if !a_stmts.stmts.is_empty()
                || !b_stmts.stmts.is_empty()
                || !a_stmts.events.is_empty()
                || !b_stmts.events.is_empty()
            {
                self.push_if(cond, a_stmts, b_stmts);
            }
            return Value::none();
        }
        let to = self.temp(&ty);
        if ty.holds_view(self.db) {
            let made = self.made(ty.clone(), to.clone(), &[], then.span);
            let root = made.path.as_ref().map(|path| path.root);
            let arm = |value, span| {
                let (to, ty) = (&to, &ty);
                move |l: &mut Self| {
                    let from = l.keep(to, ty, value, span);
                    if let Some(root) = root {
                        l.hold(root, &from);
                    }
                }
            };
            a_stmts.append(self.aside(arm(a, then.span)).1);
            b_stmts.append(self.aside(arm(b, orelse.span)).1);
            self.push_if(cond, a_stmts, b_stmts);
            return made;
        }
        a_stmts.append(self.aside(|l| l.store(&to, &ty, a, then.span)).1);
        b_stmts.append(self.aside(|l| l.store(&to, &ty, b, orelse.span)).1);
        self.push_if(cond, a_stmts, b_stmts);
        match self.scalar_of(&ty) {
            Some(_) => self.read(ty, to, None),
            None => Value::owned(ty, to),
        }
    }
}

fn fold_int(op: Op, a: i128, b: i128) -> Option<i128> {
    match op {
        Op::Add => a.checked_add(b),
        Op::Sub => a.checked_sub(b),
        Op::Mul => a.checked_mul(b),
        Op::FloorDiv => {
            let quotient = a.checked_div(b)?;
            Some(quotient - i128::from(a % b != 0 && (a < 0) != (b < 0)))
        }
        Op::Mod => {
            let rest = a.checked_rem(b)?;
            Some(if rest != 0 && (rest < 0) != (b < 0) {
                rest + b
            } else {
                rest
            })
        }
        Op::And => Some(a & b),
        Op::Or => Some(a | b),
        Op::Xor => Some(a ^ b),
        // The amount is already less than the width.
        Op::Shl => a.checked_mul(1 << b),
        Op::Shr => Some(a >> b),
        Op::Div | Op::Min | Op::Max => None,
    }
}

/// An array of `len` parts, each of which can be an array too.
pub(super) fn array_of<'db>(len: u32, part: Ty<'db>) -> Ty<'db> {
    let len = Dim::Known(len);
    match part {
        Ty::Array(element, dims) => Ty::Array(element, [vec![len], dims].concat()),
        part => Ty::Array(Box::new(part), vec![len]),
    }
}

/// Whether `e` is written as a list, such as `[1, 2]`, `[0] * 4`, or `-[1, 2]`.
pub(super) fn is_list(e: &syntax::Expr) -> bool {
    match &e.kind {
        ExprKind::List(_) => true,
        ExprKind::Binary(BinaryOp::Mul, list, _) => matches!(list.kind, ExprKind::List(_)),
        ExprKind::Neg(inner) => is_list(inner),
        _ => false,
    }
}
