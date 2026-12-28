//! Lowers functions on numbers, which also work on each element of an array.
//!
//! What takes more than an instruction or two is a kernel, so that WASM and
//! native code give the same bits.

use super::arrays::element_of;
use super::expressions::is_list;
use super::*;
use crate::db::{MATH_CONSTANTS, MATH_FUNCTIONS, math_name};
use crate::mir::Arg;

/// What a function works on.
#[derive(Clone, Copy, PartialEq)]
enum Domain {
    Floats,
    Numbers,
}

/// How many arguments `name` takes, and of what.
fn takes(name: &str) -> Option<(std::ops::RangeInclusive<usize>, Domain)> {
    Some(match name {
        "abs" => (1..=1, Domain::Numbers),
        "min" | "max" => (2..=usize::MAX, Domain::Numbers),
        "clamp" => (3..=3, Domain::Numbers),
        "atan2" | "pow" | "hypot" | "copysign" => (2..=2, Domain::Floats),
        "round" => (1..=1, Domain::Floats),
        _ if MATH_FUNCTIONS.contains(&name) => (1..=1, Domain::Floats),
        _ => return None,
    })
}

/// Which need no import.
fn is_builtin(name: &str) -> bool {
    matches!(name, "abs" | "min" | "max" | "clamp" | "round")
}

fn float(ty: Scalar, value: f64) -> mir::Expr {
    let value = match ty {
        Scalar::Float(Float::F32) => f64::from(value as f32),
        _ => value,
    };
    expr(ty, M::Float(Real(value)))
}

fn compare(op: CompareOp, a: &mir::Expr, b: &mir::Expr) -> mir::Expr {
    expr(Scalar::Bool, M::Compare(op, a.clone(), b.clone()))
}

fn either(test: mir::Expr, a: &mir::Expr, b: &mir::Expr) -> mir::Expr {
    expr(a.ty, M::If(test, a.clone(), b.clone()))
}

impl<'db> Lower<'db> {
    /// The value of `name`, if it is a constant from `math`.
    pub(super) fn math_constant(&self, name: &str) -> Option<f64> {
        if self.vars.iter().any(|var| var.name == name)
            || self.ctx.as_ref().is_some_and(|ctx| ctx.name == name)
            || resolve(self.db, self.file, name.into()).is_some()
        {
            return None;
        }
        let name = math_name(self.db, self.file, name.into())?;
        let mut all = MATH_CONSTANTS.iter();
        all.find(|(constant, _)| *constant == name)
            .map(|(_, value)| *value)
    }

    /// Whether the compiler has a function that this file can call `name`.
    pub(super) fn is_function(&self, name: &str) -> bool {
        is_builtin(name) || math_name(self.db, self.file, name.into()).is_some()
    }

    /// Lowers a call to `name`, or returns `None` if it is not one of these.
    pub(super) fn math_call(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Option<Value<'db>> {
        let imported = math_name(self.db, self.file, name.into());
        let (called, name) = (name, imported.unwrap_or(name));
        let imports = math_name(self.db, self.file, called.into()).is_some();
        if !imports && !is_builtin(name) {
            return MATH_FUNCTIONS.contains(&name).then(|| {
                let message =
                    format!("no function is named `{name}`; write `from math import {name}`");
                self.error(span, message)
            });
        }
        let Some((count, domain)) = takes(name) else {
            return Some(self.error(span, format!("`{called}` is a constant, not a function")));
        };
        if !count.contains(&args.len()) || args.iter().any(|arg| arg.name.is_some()) {
            let (least, s) = (count.start(), if *count.start() == 1 { "" } else { "s" });
            let more = if count.end() > count.start() {
                " or more"
            } else {
                ""
            };
            let message = format!("`{called}` takes {least}{more} unnamed argument{s}");
            return Some(self.error(span, message));
        }
        let Some(values) = self.numbers(args, want, domain == Domain::Numbers) else {
            return Some(Value::error());
        };
        let element = element_of(&values[0].ty).clone();
        for (value, arg) in values.iter().zip(args) {
            let own = element_of(&value.ty);
            if !own.is_number() {
                return Some(self.no_operator(called, &value.ty, arg.value.span));
            }
            if domain == Domain::Floats && !matches!(own, Ty::Float(_)) {
                let ty = value.ty.display(self.db);
                let message = format!("`{called}` works on floats, not on `{ty}`");
                return Some(self.error(arg.value.span, message));
            }
            if *own != element {
                return Some(self.mismatch(arg.value.span, &element, own));
            }
        }
        if name == "abs" && matches!(element, Ty::Int(int) if !int.signed()) {
            let ty = element.display(self.db);
            return Some(self.error(span, format!("a `{ty}` is never negative")));
        }
        let Some(dims) = Self::common(&values) else {
            let all: Vec<_> = values
                .iter()
                .map(|value| value.ty.display(self.db))
                .collect();
            let message = format!("`{called}` does not work on `{}`", all.join("` and `"));
            return Some(self.error(span, message));
        };
        let result = match name {
            "isnan" | "isinf" | "isfinite" => Ty::Bool,
            _ => element,
        };
        Some(self.each_number(name, values, dims, result, to))
    }

    /// Lowers `name` on the matching elements of `values`, which `dims`
    /// stretches, or on scalars if there are none.
    pub(super) fn each_number(
        &mut self,
        name: &str,
        values: Vec<Value<'db>>,
        dims: Vec<Dim>,
        result: Ty<'db>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if dims.is_empty() {
            let values: Vec<_> = values
                .into_iter()
                .filter_map(|value| match value.kind {
                    Kind::Scalar(value) => Some(value),
                    _ => None,
                })
                .collect();
            let value = self.numeric(name, &values);
            return Value::scalar(result, value);
        }
        let f = |l: &mut Self, values: &[mir::Expr]| l.numeric(name, values);
        self.map(values, dims, result, to, &f)
    }

    /// Lowers arguments that share a type of number, from left to right. That
    /// is the type of the first that has one of its own, or else the one
    /// wanted, or else `f64`, or `i64` if it takes `integers` and all are.
    fn numbers(
        &mut self,
        args: &[syntax::Arg],
        want: Option<&Ty<'db>>,
        integers: bool,
    ) -> Option<Vec<Value<'db>>> {
        let own = |l: &Self, e| !l.is_literal(e) && !l.is_filler(e);
        let mut found: Option<Ty<'db>> = None;
        for arg in args {
            if own(self, &arg.value) {
                let (ty, defaulted) = self.probe_all(&arg.value);
                if defaulted {
                    continue;
                }
                // An array says more than a scalar does.
                let better = ty.numbers().is_some()
                    && found.as_ref().is_none_or(|ty| ty.numbers().is_none());
                if better || found.is_none() && ty.is_number() {
                    found = Some(ty);
                }
            }
        }
        let wanted = want.filter(|ty| element_of(ty).is_number());
        let ty = found.or(wanted.cloned()).unwrap_or_else(|| {
            let all: Vec<_> = args.iter().map(|arg| &arg.value).collect();
            if integers {
                self.default_element(&all)
            } else {
                F64
            }
        });
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            let bare = (is_list(&arg.value) && ty.numbers().is_none())
                .then(|| self.bare_type(&arg.value, &ty))
                .flatten();
            let hint = match &bare {
                Some(ty) => ty,
                None if self.is_filler(&arg.value) => &ty,
                None => element_of(&ty),
            };
            values.push((self.value(&arg.value, Some(hint), None), self.mark()));
        }
        for (value, mark) in values.iter_mut().rev() {
            self.settle(*mark, value);
        }
        let values = values.into_iter().map(|(value, _)| value);
        let values: Vec<_> = values.collect();
        values
            .iter()
            .all(|value| value.ty != Ty::Error)
            .then_some(values)
    }

    /// Lowers `name` on scalars that `math_call` checked.
    pub(super) fn numeric(&mut self, name: &str, args: &[mir::Expr]) -> mir::Expr {
        let ty = args[0].ty;
        let is_float = matches!(ty, Scalar::Float(_));
        // Whatever uses an argument twice evaluates it once.
        let twice = |l: &mut Self| -> Vec<mir::Expr> {
            args.iter().map(|arg| l.once(arg.clone())).collect()
        };
        let scaled = |by: f64| expr(ty, M::Binary(Op::Mul, args[0].clone(), float(ty, by)));
        match name {
            "sqrt" => expr(ty, M::Sqrt(args[0].clone())),
            // As CPython does it.
            "radians" => scaled(std::f64::consts::PI / 180.0),
            "degrees" => scaled(180.0 / std::f64::consts::PI),
            "abs" if !is_float => {
                let x = &twice(self)[0];
                let negative = compare(CompareOp::Lt, x, &expr(ty, M::Int(0)));
                either(negative, &expr(ty, M::Neg(x.clone())), x)
            }
            "min" | "max" => {
                let least = name == "min";
                let mut rest = args.iter().cloned();
                let first = rest.next().expect("it takes two or more");
                rest.fold(first, |all, next| self.extreme(least, all, next))
            }
            "clamp" => {
                let above = self.extreme(false, args[0].clone(), args[1].clone());
                self.extreme(true, above, args[2].clone())
            }
            "isnan" => {
                let x = &twice(self)[0];
                compare(CompareOp::Ne, x, x)
            }
            "isinf" | "isfinite" => {
                let x = &twice(self)[0];
                let (low, high) = (float(ty, f64::NEG_INFINITY), float(ty, f64::INFINITY));
                let (op, join): (_, fn(_, _) -> M) = match name {
                    "isinf" => (CompareOp::Eq, M::Or),
                    _ => (CompareOp::Lt, M::And),
                };
                let (low, high) = (compare(op, &low, x), compare(op, x, &high));
                expr(Scalar::Bool, join(low, high))
            }
            _ => {
                let suffix = if ty == Scalar::Float(Float::F32) {
                    "f32"
                } else {
                    "f64"
                };
                let callee = self.nox(&format!("{name}_{suffix}"));
                let result = Place::local(self.local(Local::Scalar(ty)));
                self.out.push(Stmt::Call {
                    to: Some(result.clone()),
                    callee,
                    args: args.iter().cloned().map(Arg::Value).collect(),
                });
                expr(ty, M::Load(result))
            }
        }
    }

    /// The lesser of two numbers, or the greater. A NaN gives a NaN.
    fn extreme(&mut self, least: bool, a: mir::Expr, b: mir::Expr) -> mir::Expr {
        if let Scalar::Float(_) = a.ty {
            let op = if least { Op::Min } else { Op::Max };
            return expr(a.ty, M::Binary(op, a, b));
        }
        let (a, b) = (self.once(a), self.once(b));
        let op = if least { CompareOp::Le } else { CompareOp::Ge };
        either(compare(op, &a, &b), &a, &b)
    }
}
