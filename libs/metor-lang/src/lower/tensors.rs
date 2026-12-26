//! Lowers arithmetic on tensors and matrices.
//!
//! Work on each element is written out here, and products are nox's own. The
//! prelude has the rest. All of it gives the bits that nox does when a
//! Rust pack is built for WASM.

use super::sequences::{advance, usize_};
use super::*;
use crate::mir::Arg;

/// Loops of up to this many elements are unrolled.
const MAX_UNROLLED: u32 = 16;

fn load(float: Float, place: Place) -> mir::Expr {
    expr(Scalar::Float(float), M::Load(place))
}

fn binary(op: Op, a: mir::Expr, b: mir::Expr) -> mir::Expr {
    expr(a.ty, M::Binary(op, a, b))
}

fn stride(float: Float) -> u32 {
    match float {
        Float::F32 => 4,
        Float::F64 => 8,
    }
}

/// Operators.
impl<'db> Lower<'db> {
    /// Runs `body` for each index below `len`.
    fn each(&mut self, len: u32, body: impl Fn(&mut Self, &mir::Expr)) {
        if len <= MAX_UNROLLED {
            for i in 0..len {
                body(self, &usize_(i));
            }
            return;
        }
        let next = Place::local(self.local(Local::Scalar(USIZE)));
        self.out.push(Stmt::Assign(next.clone(), usize_(0)));
        let i = expr(USIZE, M::Load(next.clone()));
        let ((), code) = self.aside(|l| {
            let test = M::Compare(CompareOp::Lt, i.clone(), usize_(len));
            l.break_unless(expr(Scalar::Bool, test));
            body(l, &i);
            l.out
                .push(Stmt::Assign(next, binary(Op::Add, i.clone(), usize_(1))));
        });
        self.out.push(Stmt::Loop(code.stmts));
    }

    /// How to read a value's elements, or a scalar as every element.
    fn elements(&mut self, value: Value<'db>) -> impl Fn(&mir::Expr) -> mir::Expr + use<'db> {
        let float = value.ty.floats().map_or(Float::F64, |(float, _)| float);
        let kind = match value.kind {
            // Evaluated once, however many elements there are.
            Kind::Scalar(value) if !matches!(*value.kind, M::Load(_)) => {
                Kind::Scalar(self.once(value))
            }
            kind => kind,
        };
        move |i| match &kind {
            Kind::Scalar(value) => value.clone(),
            Kind::Memory { place, .. } => load(float, advance(place, i, stride(float))),
            _ => expr(Scalar::Float(float), M::Float(Real(0.0))),
        }
    }

    /// Lowers `v + w`, `v - w`, `v * k`, `k * v`, or `v / k`.
    pub(super) fn elementwise(
        &mut self,
        op: BinaryOp,
        left: Value<'db>,
        right: Value<'db>,
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let shaped = if left.ty.floats().is_some() {
            &left
        } else {
            &right
        };
        let ty = shaped.ty.clone();
        let Some((float, len)) = ty.floats() else {
            return Value::error();
        };
        let len = len.unwrap_or(1);
        let to = self.target(&ty, to);
        let (left, right) = (self.elements(left), self.elements(right));
        self.each(len, |l, i| {
            let element = l.arithmetic(op, Ty::Float(float), left(i), right(i), span);
            if let Kind::Scalar(element) = element.kind {
                let to = advance(&to, i, stride(float));
                l.out.push(Stmt::Assign(to, element));
            }
        });
        Value::owned(ty, to)
    }

    /// Lowers `-v`.
    pub(super) fn negate_all(&mut self, value: Value<'db>) -> Value<'db> {
        let ty = value.ty.clone();
        let Some((float, len)) = ty.floats() else {
            return Value::error();
        };
        let len = len.unwrap_or(1);
        let to = self.temp(&ty);
        let elements = self.elements(value);
        self.each(len, |l, i| {
            let element = expr(Scalar::Float(float), M::Neg(elements(i)));
            let to = advance(&to, i, stride(float));
            l.out.push(Stmt::Assign(to, element));
        });
        Value::owned(ty, to)
    }

    /// Lowers `m @ n` or `m @ v`.
    pub(super) fn matmul(
        &mut self,
        left: &Value<'db>,
        right: &Value<'db>,
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let (float, sizes, ty) = match (&left.ty, &right.ty) {
            (Ty::Matrix(f, rows, inner), Ty::Matrix(g, inner_, cols))
                if (f, inner) == (g, inner_) =>
            {
                if let (Some(r), Some(c)) = (rows.known(), cols.known())
                    && r.checked_mul(c).is_none_or(|n| n > crate::types::MAX_LEN)
                {
                    return self.error(
                        span,
                        format!("a matrix holds at most {} elements", crate::types::MAX_LEN),
                    );
                }
                (
                    *f,
                    [
                        rows.known().unwrap_or(1),
                        inner.known().unwrap_or(1),
                        cols.known().unwrap_or(1),
                    ],
                    Ty::Matrix(*f, rows.clone(), cols.clone()),
                )
            }
            (Ty::Matrix(f, rows, inner), Ty::Tensor(g, inner_)) if (f, inner) == (g, inner_) => (
                *f,
                [rows.known().unwrap_or(1), inner.known().unwrap_or(1), 1],
                Ty::Tensor(*f, rows.clone()),
            ),
            (a, b) => {
                let (a, b) = (a.display(self.db), b.display(self.db));
                return self.error(span, format!("`@` does not work on `{a}` and `{b}`"));
            }
        };
        self.product(float, left, right, sizes, ty, to)
    }

    fn product(
        &mut self,
        float: Float,
        left: &Value<'db>,
        right: &Value<'db>,
        [rows, inner, cols]: [u32; 3],
        ty: Ty<'db>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let to = self.target(&ty, to);
        let args = [&to, &place(left), &place(right)].map(|place| Arg::Address(place.clone()));
        let sizes = [rows, inner, cols].map(|size| Arg::Value(usize_(size)));
        let callee = self.nox(match float {
            Float::F32 => "matmul_f32",
            Float::F64 => "matmul_f64",
        });
        self.out.push(Stmt::Call {
            to: None,
            callee,
            args: args.into_iter().chain(sizes).collect(),
        });
        Value::owned(ty, to)
    }

    /// Lowers `base[row, col]` to a place.
    pub(super) fn matrix_element(
        &mut self,
        base: Loc<'db>,
        index: &syntax::Expr,
        span: Span,
    ) -> Loc<'db> {
        let (Ty::Matrix(float, rows, cols), Kind::Memory { place, .. }) =
            (&base.value.ty, &base.value.kind)
        else {
            return base;
        };
        let (float, rows, cols, mut place) = (*float, rows.clone(), cols.clone(), place.clone());
        let at = match &index.kind {
            ExprKind::Tuple(at) => &at[..],
            _ => &[],
        };
        let [row, col] = at else {
            let message = "a matrix is indexed by row and column, as in `m[0, 1]`";
            let value = self.error(span, message);
            return Loc { value, ..base };
        };
        let stride = stride(float);
        let row_stride = cols.known().unwrap_or(1).saturating_mul(stride);
        let rows_expr = self.dim_expr(&rows);
        let cols_expr = self.dim_expr(&cols);
        for (index, len, stride) in [(row, rows_expr, row_stride), (col, cols_expr, stride)] {
            self.index_place(&mut place, index, len, stride);
        }
        Loc {
            value: Value::memory(Ty::Float(float), place, base.value.path.clone()),
            ..base
        }
    }
}

/// Where a tensor or matrix is.
fn place(value: &Value<'_>) -> Place {
    match &value.kind {
        Kind::Memory { place, .. } => place.clone(),
        _ => unreachable!("only a tensor or matrix gets here, and they live in memory"),
    }
}

/// Library functions.
impl<'db> Lower<'db> {
    /// Lowers a call to `name`, or returns `None` if it is not one of these.
    pub(super) fn tensor_call(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Option<Value<'db>> {
        Some(match name {
            "eye" | "zeros" => self.filled(name, args, span, want, to),
            "from_rows" => self.rows(args, span, to),
            "dot" => match self.operands(name, args, span) {
                Some(operands) => self.dot_of(operands, args),
                None => Value::error(),
            },
            _ => return None,
        })
    }

    /// Lowers `N` unnamed arguments, or reports what is wrong.
    fn operands<const N: usize>(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
    ) -> Option<[Value<'db>; N]> {
        if args.len() != N || args.iter().any(|arg| arg.name.is_some()) {
            let plural = if N == 1 { "" } else { "s" };
            self.error(span, format!("`{name}` takes {N} unnamed argument{plural}"));
            return None;
        }
        let values = self.settled(args.iter().map(|arg| &arg.value));
        let ok = values.iter().all(|value| value.ty != Ty::Error);
        values.try_into().ok().filter(|_| ok)
    }

    /// Lowers `all` from left to right, each safe from what a later one does.
    fn settled<'a>(&mut self, all: impl Iterator<Item = &'a syntax::Expr>) -> Vec<Value<'db>> {
        let mut values: Vec<_> = all
            .map(|e| (self.value(e, None, None), self.mark()))
            .collect();
        for (value, mark) in values.iter_mut().rev() {
            self.settle(*mark, value);
        }
        values.into_iter().map(|(value, _)| value).collect()
    }

    fn dot_of(&mut self, [left, right]: [Value<'db>; 2], args: &[syntax::Arg]) -> Value<'db> {
        let Ty::Tensor(float, len) = &left.ty else {
            return self.no_operator("dot", &left.ty, args[0].value.span);
        };
        let (float, len) = (*float, len.known().unwrap_or(1));
        if left.ty != right.ty {
            return self.mismatch(args[1].value.span, &left.ty, &right.ty);
        }
        Value::scalar(Ty::Float(float), self.dot(float, len, left, right))
    }

    /// The products of `len` pairs of elements, added in order.
    fn dot(&mut self, float: Float, len: u32, left: Value<'db>, right: Value<'db>) -> mir::Expr {
        if len > MAX_UNROLLED {
            let ty = Ty::Tensor(float, Dim::Known(1));
            let sum = self.product(float, &left, &right, [1, len, 1], ty, None);
            return load(float, place(&sum));
        }
        let (left, right) = (self.elements(left), self.elements(right));
        let product = |i| binary(Op::Mul, left(&usize_(i)), right(&usize_(i)));
        (1..len).fold(product(0), |sum, i| binary(Op::Add, sum, product(i)))
    }

    /// Writes an `n × n` matrix that is zero off its diagonal.
    fn diagonal(&mut self, to: &Place, float: Float, n: u32, on: impl Fn(&mir::Expr) -> mir::Expr) {
        self.fill_zero(to, float, n.saturating_mul(n));
        self.each(n, |l, i| {
            let to = advance(to, i, (n + 1).saturating_mul(stride(float)));
            l.out.push(Stmt::Assign(to, on(i)));
        });
    }

    fn fill_zero(&mut self, to: &Place, float: Float, len: u32) {
        self.each(len, |l, i| {
            let zero = expr(Scalar::Float(float), M::Float(Real(0.0)));
            let to = advance(to, i, stride(float));
            l.out.push(Stmt::Assign(to, zero));
        });
    }

    /// Lowers `eye()` or `zeros()`, whose size comes from where it is used.
    fn filled(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if let Some(arg) = args.first() {
            return self.error(arg.value.span, format!("`{name}` takes no arguments"));
        }
        if want == Some(&Ty::Error) {
            return Value::error();
        }
        let shape = want.and_then(|ty| Some((ty, ty.floats()?)));
        let Some((ty, (float, len))) = shape else {
            let message = format!("`{name}` needs a type here, as in `p: Mat3 = {name}()`");
            return self.error(span, message);
        };
        if name == "zeros" {
            let to = self.target(ty, to);
            self.fill_zero(&to, float, len.unwrap_or(1));
            return Value::owned(ty.clone(), to);
        }
        let n = match ty {
            Ty::Matrix(_, rows, cols) if rows == cols => rows.known().unwrap_or(1),
            _ => {
                let ty = ty.display(self.db);
                return self.error(span, format!("`eye` makes a square matrix, not a `{ty}`"));
            }
        };
        let to = self.target(ty, to);
        let one = expr(Scalar::Float(float), M::Float(Real(1.0)));
        self.diagonal(&to, float, n, |_| one.clone());
        Value::owned(ty.clone(), to)
    }

    /// Lowers `from_rows(a, b, ..)`.
    fn rows(
        &mut self,
        args: &[syntax::Arg],
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if args.is_empty() || args.iter().any(|arg| arg.name.is_some()) {
            return self.error(span, "`from_rows` takes the rows, without names");
        }
        let rows = self.settled(args.iter().map(|arg| &arg.value));
        let row = rows[0].ty.clone();
        let Ty::Tensor(float, cols) = &row else {
            return self.no_operator("from_rows", &row, args[0].value.span);
        };
        let (float, cols) = (*float, cols.clone());
        for (value, arg) in rows.iter().zip(args) {
            if value.ty != row {
                return self.mismatch(arg.value.span, &row, &value.ty);
            }
        }
        let row_count = u32::try_from(rows.len()).unwrap_or(u32::MAX);
        if let Some(c) = cols.known()
            && row_count
                .checked_mul(c)
                .is_none_or(|n| n > crate::types::MAX_LEN)
        {
            return self.error(
                span,
                format!("a matrix holds at most {} elements", crate::types::MAX_LEN),
            );
        }
        let ty = Ty::Matrix(float, Dim::Known(row_count), cols.clone());
        let to = self.target(&ty, to);
        let cols_n = cols.known().unwrap_or(1);
        for (i, value) in (0..).zip(&rows) {
            self.copy(
                &to.at((i * cols_n).saturating_mul(stride(float))),
                place(value),
                &row,
            );
        }
        Value::owned(ty, to)
    }

    /// Whether `e` is `eye()` or `zeros()`, whose type comes from elsewhere.
    pub(super) fn is_filler(&self, e: &syntax::Expr) -> bool {
        let ExprKind::Call(func, _) = &e.kind else {
            return false;
        };
        matches!(&func.kind, ExprKind::Name(name) if matches!(name.as_str(), "eye" | "zeros")
            && resolve(self.db, self.file, name.clone()).is_none())
    }
}

/// Shapes.
impl<'db> Lower<'db> {
    /// Lowers `m.rows` or `m.cols`, if `base` is a matrix.
    pub(super) fn dimension(&mut self, base: &syntax::Expr, name: &str) -> Option<Value<'db>> {
        if !matches!(name, "rows" | "cols") {
            return None;
        }
        let Ty::Matrix(_, rows, cols) = self.probe(base) else {
            return None;
        };
        // Evaluate `base` for side effects, bounds checks, and borrow checking.
        let lowered = self.value(base, None, None);
        if lowered.ty == Ty::Error {
            return Some(Value::error());
        }
        let size = if name == "rows" { rows } else { cols };
        Some(Value::scalar(Ty::Int(Int::Usize), self.dim_expr(&size)))
    }
}
