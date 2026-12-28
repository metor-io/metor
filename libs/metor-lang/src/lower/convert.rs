//! Lowers what turns one type into another: numbers, enums, bytes, and times.

use super::sequences::usize_;
use super::*;

impl<'db> Lower<'db> {
    /// Lowers `u16(x)`.
    pub(super) fn convert(&mut self, arg: &syntax::Expr, ty: Ty<'db>, span: Span) -> Value<'db> {
        let can_type_directly =
            self.is_literal(arg) && (matches!(ty, Ty::Float(_)) || !self.has_float(arg));
        if can_type_directly {
            return Value::scalar(ty.clone(), self.scalar(arg, &ty));
        }
        let mut value = self.value(arg, None, None);
        if let Some((element, dims)) = value.ty.numbers() {
            if *element == ty {
                return value;
            }
            let dims = dims.to_vec();
            let scalar = self.scalar_of(&ty).expect("a number is a scalar");
            return self.map(vec![value], dims, ty, None, &|_, values| {
                expr(scalar, M::Convert(values[0].clone()))
            });
        }
        // Integers only, as in Rust.
        if let (Ty::Enum(_) | Ty::Bool, Ty::Int(_)) = (&value.ty, &ty)
            && let Kind::Scalar(inner) = &value.kind
        {
            value.ty = match inner.ty {
                Scalar::Int(int) => Ty::Int(int),
                _ => Ty::Int(Int::U8),
            };
        }
        let (Kind::Scalar(inner), Ty::Int(_) | Ty::Float(_)) = (value.kind, &value.ty) else {
            if value.ty == Ty::Error {
                return Value::error();
            }
            let (from, to) = (value.ty.display(self.db), ty.display(self.db));
            return self.error(span, format!("a `{from}` does not convert to `{to}`"));
        };
        let Some(scalar) = self.scalar_of(&ty) else {
            return Value::error();
        };
        if scalar == inner.ty {
            return Value::scalar(ty, inner);
        }
        Value::scalar(ty, expr(scalar, M::Convert(inner)))
    }

    /// Lowers `Mode(x)`, which is `None` if no member has that number.
    pub(super) fn member_from(
        &mut self,
        def: Def<'db>,
        args: &[syntax::Arg],
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let Some(arg) = self.only(def.name(self.db), args, span) else {
            return Value::error();
        };
        let value = self.value(arg, None, None);
        let (Ty::Int(int), Kind::Scalar(x)) = (&value.ty, value.kind) else {
            if value.ty == Ty::Error {
                return Value::error();
            }
            let found = value.ty.display(self.db);
            let message = format!("`{}` takes an integer, not a `{found}`", def.name(self.db));
            return self.error(arg.span, message);
        };
        let x = self.once(x);
        let mut values: Vec<i128> = enumeration(self.db, def)
            .members
            .iter()
            .map(|(_, value)| *value)
            .filter(|value| int.contains(*value))
            .collect();
        values.sort_unstable();
        let runs: Vec<_> = values.chunk_by(|a, b| a + 1 == *b).collect();
        let compare = |op, value| {
            let value = expr(x.ty, M::Int(value));
            expr(Scalar::Bool, M::Compare(op, x.clone(), value))
        };
        let tests = runs.iter().map(|run| match run {
            [only] => compare(CompareOp::Eq, *only),
            run => {
                let least = compare(CompareOp::Ge, run[0]);
                let most = compare(CompareOp::Le, run[run.len() - 1]);
                expr(Scalar::Bool, M::And(least, most))
            }
        });
        let test = either(tests.collect()).unwrap_or_else(|| bool_(false));
        let member = Ty::Enum(def);
        let ty = Ty::Option(Box::new(member.clone()));
        let to = self.target(&ty, to);
        let scalar = self.scalar_of(&member).expect("an enum is a scalar");
        let ((), found) = self.aside(|l| {
            let value = if scalar == x.ty {
                x
            } else {
                expr(scalar, M::Convert(x))
            };
            l.out.push(Stmt::Assign(to.clone(), value));
            l.set_tag(&to, &member, true);
        });
        let ((), missing) = self.aside(|l| l.set_tag(&to, &member, false));
        self.push_if(test, found, missing);
        Value::owned(ty, to)
    }

    /// Lowers `seconds(x)`, `millis(x)`, or `micros(x)`.
    pub(super) fn time_of(&mut self, name: &str, args: &[syntax::Arg], span: Span) -> Value<'db> {
        let Some(arg) = self.only(name, args, span) else {
            return Value::error();
        };
        let i64_ = Ty::Int(Int::I64);
        let micros = if name == "seconds" {
            let x = self.scalar(arg, &F64);
            if let M::Float(x) = *x.kind {
                // As the code below does it.
                let micros = (x.0 * 1e6).round_ties_even() as i64;
                expr(Scalar::I64, M::Int(micros.into()))
            } else {
                let million = expr(x.ty, M::Float(Real(1e6)));
                let micros = expr(x.ty, M::Binary(Op::Mul, x, million));
                let micros = self.numeric("round", &[micros]);
                expr(Scalar::I64, M::Convert(micros))
            }
        } else {
            let x = self.scalar(arg, &i64_);
            if name == "micros" {
                x
            } else {
                let thousand = expr(Scalar::I64, M::Int(1_000));
                let micros = self.arithmetic(BinaryOp::Mul, i64_, x, thousand, span);
                let Kind::Scalar(micros) = micros.kind else {
                    return Value::error();
                };
                micros
            }
        };
        Value::scalar(Ty::Duration, micros)
    }

    /// Lowers `d.seconds()`, `d.millis()`, or `d.micros()`.
    pub(super) fn time_in(
        &mut self,
        value: Value<'db>,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
    ) -> Value<'db> {
        if let Some(arg) = args.first() {
            return self.error(arg.value.span, format!("`{name}` takes no arguments"));
        }
        let Kind::Scalar(micros) = self.load_scalar(value).kind else {
            return Value::error();
        };
        let i64_ = Ty::Int(Int::I64);
        match name {
            "seconds" => {
                let f64_ = Scalar::Float(Float::F64);
                let micros = expr(f64_, M::Convert(micros));
                let million = expr(f64_, M::Float(Real(1e6)));
                Value::scalar(F64, expr(f64_, M::Binary(Op::Div, micros, million)))
            }
            "millis" => {
                let thousand = expr(Scalar::I64, M::Int(1_000));
                self.arithmetic(BinaryOp::FloorDiv, i64_, micros, thousand, span)
            }
            _ => Value::scalar(i64_, micros),
        }
    }
}

/// Whether any of `tests` holds, or `None` if there are none. It is as shallow
/// as it can be, because an enum can have any number of members.
fn either(mut tests: Vec<mir::Expr>) -> Option<mir::Expr> {
    if tests.len() < 2 {
        return tests.pop();
    }
    let rest = either(tests.split_off(tests.len() / 2))?;
    Some(expr(Scalar::Bool, M::Or(either(tests)?, rest)))
}

pub(super) fn conversion(name: &str) -> Option<Ty<'static>> {
    Some(match name {
        "i8" => Ty::Int(Int::I8),
        "i16" => Ty::Int(Int::I16),
        "i32" => Ty::Int(Int::I32),
        "i64" => Ty::Int(Int::I64),
        "u8" => Ty::Int(Int::U8),
        "u16" => Ty::Int(Int::U16),
        "u32" => Ty::Int(Int::U32),
        "u64" => Ty::Int(Int::U64),
        "usize" => Ty::Int(Int::Usize),
        "f32" => Ty::Float(Float::F32),
        "f64" => F64,
        _ => return None,
    })
}

/// Numbers and their bytes.
impl<'db> Lower<'db> {
    /// Lowers what a type of number makes one from: `u16.from_le_bytes(x)`,
    /// `f32.from_bits(x)`, or `i32.parse(s)`.
    pub(super) fn number_from(
        &mut self,
        ty: &str,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
    ) -> Value<'db> {
        let number = conversion(ty).expect("the caller looked");
        let size = self.size(&number).size;
        match (name, &number) {
            ("parse", _) => return self.parse(number, args, span),
            ("from_le_bytes" | "from_be_bytes", _) => {}
            ("from_bits", Ty::Float(float)) => {
                let bits = bits_of(*float);
                let Some(arg) = self.only(name, args, span) else {
                    return Value::error();
                };
                let value = self.scalar(arg, &Ty::Int(bits));
                return self.reread(value, number, size);
            }
            _ => return self.error(span, format!("`{ty}` has no `{name}`")),
        }
        let Some(arg) = self.only(name, args, span) else {
            return Value::error();
        };
        let byte_slice = Ty::Slice(Box::new(Ty::Int(Int::U8)));
        let Some(view) = self.view(arg, &byte_slice) else {
            return Value::error();
        };
        self.events
            .push(Event::Read(Path::root(view.root), arg.span));
        let right = sequences::compare(CompareOp::Eq, &view.len, &usize_(size));
        match *right.kind {
            M::Bool(true) => {}
            M::Bool(false) => {
                return self.error(arg.span, format!("a `{ty}` is {size} bytes"));
            }
            _ => self.out.push(Stmt::Assert(right)),
        }
        // Copied, because the bytes may not be aligned.
        let to = Place::local(self.local(Local::Memory { size, align: size }));
        self.copy_bytes(&to, view.at, size, name == "from_be_bytes");
        self.read(number, to, None)
    }

    /// Copies a number's bytes, or puts them in the opposite order.
    fn copy_bytes(&mut self, to: &Place, from: Place, size: u32, reverse: bool) {
        if !reverse {
            let to = to.clone();
            return self.out.push(Stmt::Copy { to, from, size });
        }
        let start = self.local(Local::Pointer);
        self.out.push(Stmt::Point {
            to: start,
            address: expr(Scalar::Address, M::Address(from)),
        });
        let from = Place::local(start);
        for i in 0..size {
            let byte = expr(Scalar::Int(Int::U8), M::Load(from.at(size - 1 - i)));
            self.out.push(Stmt::Assign(to.at(i), byte));
        }
    }

    /// Reads the bits of `value` as a `ty`, which is as large.
    fn reread(&mut self, value: mir::Expr, ty: Ty<'db>, size: u32) -> Value<'db> {
        let at = Place::local(self.local(Local::Memory { size, align: size }));
        self.out.push(Stmt::Assign(at.clone(), value));
        self.read(ty, at, None)
    }

    /// Lowers `x.to_le_bytes()`, `x.to_be_bytes()`, or `x.to_bits()`.
    pub(super) fn number_to_bytes(
        &mut self,
        value: Value<'db>,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if let Some(arg) = args.first() {
            return self.error(arg.value.span, format!("`{name}` takes no arguments"));
        }
        let ty = value.ty.clone();
        let size = self.size(&ty).size;
        let Kind::Scalar(number) = self.load_scalar(value).kind else {
            return Value::error();
        };
        if name == "to_bits" {
            let Ty::Float(float) = ty else {
                return self.no_attribute(&ty, name, span);
            };
            return self.reread(number, Ty::Int(bits_of(float)), size);
        }
        let from = Place::local(self.local(Local::Memory { size, align: size }));
        self.out.push(Stmt::Assign(from.clone(), number));
        let ty = Ty::Array(Box::new(Ty::Int(Int::U8)), vec![Dim::Known(size)]);
        let to = self.target(&ty, to);
        self.copy_bytes(&to, from, size, name == "to_be_bytes");
        Value::owned(ty, to)
    }
}

/// The unsigned integer that is as wide as a float.
fn bits_of(float: Float) -> Int {
    match float {
        Float::F32 => Int::U32,
        Float::F64 => Int::U64,
    }
}
