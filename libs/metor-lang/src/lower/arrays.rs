//! Lowers arrays: arithmetic on each element, products, and what makes one.
//!
//! Work on each element is written out here, and products are nox's own. The
//! prelude has the rest. All of it gives the bits that nox does when a
//! Rust pack is built for WASM.

use super::sequences::{advance, usize_};
use super::*;
use crate::mir::Arg;
use crate::types::{MAX_LEN, count};

/// Loops over up to this many elements are unrolled.
const MAX_UNROLLED: u32 = 16;

fn load(scalar: Scalar, place: Place) -> mir::Expr {
    expr(scalar, M::Load(place))
}

fn binary(op: Op, a: mir::Expr, b: mir::Expr) -> mir::Expr {
    expr(a.ty, M::Binary(op, a, b))
}

/// A number of `ty`, which is a number's type.
fn number(ty: &Ty<'_>, value: u8) -> mir::Expr {
    match ty {
        Ty::Int(int) => expr(Scalar::Int(*int), M::Int(value.into())),
        Ty::Float(float) => expr(Scalar::Float(*float), M::Float(Real(value.into()))),
        _ => unreachable!("only a number's type gets here"),
    }
}

/// The type of a value's elements, or its own if it is no array of numbers.
pub(super) fn element_of<'a, 'db>(ty: &'a Ty<'db>) -> &'a Ty<'db> {
    ty.numbers().map_or(ty, |(element, _)| element)
}

/// The dimensions of an array of numbers. A scalar has none.
fn shape<'a>(ty: &'a Ty<'_>) -> &'a [Dim] {
    ty.numbers().map_or(&[], |(_, dims)| dims)
}

/// The shape that `a` and `b` both stretch to, as in nox and numpy: the last
/// dimensions line up, and a size of 1, or none, repeats.
fn broadcast(a: &[Dim], b: &[Dim]) -> Option<Vec<Dim>> {
    let (long, short) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut dims = long.to_vec();
    let last = long.len() - short.len();
    for (dim, other) in dims[last..].iter_mut().zip(short) {
        if *dim == Dim::Known(1) {
            *dim = other.clone();
        } else if *dim != *other && *other != Dim::Known(1) {
            return None;
        }
    }
    Some(dims)
}

/// What work on each element reads.
enum Operand {
    /// The same for every element.
    Scalar(mir::Expr),
    Array {
        at: Place,
        ty: Scalar,
        /// How far the next element is in each loop, or 0 to repeat.
        strides: Vec<u32>,
    },
}

/// Work on each element.
impl<'db> Lower<'db> {
    /// Runs `body` for each index below `len`.
    fn each(&mut self, len: u32, unroll: bool, body: &mut dyn FnMut(&mut Self, &mir::Expr)) {
        if unroll {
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

    /// Runs `f` on the matching elements of `values`, scalars and arrays of
    /// numbers that `dims` stretches, to make an array of `element`s.
    pub(super) fn map(
        &mut self,
        values: Vec<Value<'db>>,
        dims: Vec<Dim>,
        element: Ty<'db>,
        to: Option<(&Place, &Ty<'db>)>,
        f: &dyn Fn(&mut Self, &[mir::Expr]) -> mir::Expr,
    ) -> Value<'db> {
        let sizes: Vec<u32> = dims.iter().map(|dim| dim.known().unwrap_or(1)).collect();
        let len = count(&dims).unwrap_or(1);
        // One loop does, unless something repeats within it.
        let whole = |ty: &Ty<'db>| matches!(shape(ty), all if all.is_empty() || all == dims);
        let flat = values.iter().all(|value| whole(&value.ty));
        let loops = if flat { vec![len] } else { sizes };
        let size = self.size(&element).size;
        let ty = Ty::Array(Box::new(element), dims);
        let to = self.target(&ty, to);
        let operands: Vec<_> = values
            .into_iter()
            .map(|value| self.operand(value, &loops, flat))
            .collect();
        let to_strides = strides(&loops, size);
        self.nest(
            &loops,
            len <= MAX_UNROLLED,
            &mut Vec::new(),
            &mut |l, at| {
                let values: Vec<_> = operands.iter().map(|operand| operand.at(at)).collect();
                let value = f(l, &values);
                l.out.push(Stmt::Assign(moved(&to, at, &to_strides), value));
            },
        );
        Value::owned(ty, to)
    }

    fn nest(
        &mut self,
        loops: &[u32],
        unroll: bool,
        at: &mut Vec<mir::Expr>,
        body: &mut dyn FnMut(&mut Self, &[mir::Expr]),
    ) {
        let Some((len, rest)) = loops.split_first() else {
            return body(self, at);
        };
        self.each(*len, unroll, &mut |l, i| {
            at.push(i.clone());
            l.nest(rest, unroll, at, body);
            at.pop();
        });
    }

    fn operand(&mut self, value: Value<'db>, loops: &[u32], flat: bool) -> Operand {
        let size = self.size(element_of(&value.ty)).size;
        let ty = self.scalar_of(element_of(&value.ty));
        let dims = shape(&value.ty);
        match value.kind {
            // Evaluated once, however many elements there are.
            Kind::Scalar(value) => Operand::Scalar(self.once(value)),
            Kind::Memory { place, .. } => {
                let sizes: Vec<u32> = match flat {
                    true => loops.to_vec(),
                    false => dims.iter().map(|dim| dim.known().unwrap_or(1)).collect(),
                };
                let mut all = vec![0; loops.len() - sizes.len()];
                let own = strides(&sizes, size).into_iter().zip(&sizes);
                all.extend(own.map(|(stride, size)| if *size == 1 { 0 } else { stride }));
                Operand::Array {
                    at: place,
                    ty: ty.unwrap_or(Scalar::Bool),
                    strides: all,
                }
            }
            _ => unreachable!("only a scalar or an array of numbers gets here"),
        }
    }

    /// The shape of what comes of work on each element of all these, which are
    /// scalars or arrays of numbers.
    pub(super) fn common(values: &[Value<'db>]) -> Option<Vec<Dim>> {
        let mut shapes = values.iter().map(|value| shape(&value.ty));
        shapes.try_fold(Vec::new(), |all, one| broadcast(&all, one))
    }

    /// Lowers `+`, `-`, `*`, or `/` where at least one side is an array of
    /// numbers. Returns `None` if they do not go together.
    pub(super) fn elementwise(
        &mut self,
        op: BinaryOp,
        left: Value<'db>,
        right: Value<'db>,
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Option<Value<'db>> {
        let element = element_of(&left.ty).clone();
        if element != *element_of(&right.ty) || !element.is_number() {
            return None;
        }
        let values = vec![left, right];
        let dims = Self::common(&values)?;
        match (op, &element) {
            (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul, _) | (BinaryOp::Div, Ty::Float(_)) => {}
            (BinaryOp::Div, _) => {
                let message = "`/` is for floats, and these are arrays of integers";
                return Some(self.error(span, message));
            }
            _ => return None,
        }
        let ty = element.clone();
        Some(self.map(values, dims, element, to, &|l, values| {
            let [a, b] = values else {
                unreachable!("there are two operands");
            };
            match l
                .arithmetic(op, ty.clone(), a.clone(), b.clone(), span)
                .kind
            {
                Kind::Scalar(value) => value,
                _ => l.stand_in(&ty),
            }
        }))
    }

    /// Lowers `-v`, for an array of numbers.
    pub(super) fn negate_all(&mut self, value: Value<'db>, span: Span) -> Value<'db> {
        let ty = value.ty.clone();
        let Some((element, dims)) = ty.numbers() else {
            return Value::error();
        };
        if matches!(element, Ty::Int(int) if !int.signed()) {
            return self.no_operator("-", &ty, span);
        }
        let (dims, element) = (dims.to_vec(), element.clone());
        self.map(vec![value], dims, element, None, &|_, values| {
            expr(values[0].ty, M::Neg(values[0].clone()))
        })
    }

    /// Lowers `m @ n`, `m @ v`, or `v @ w`, which is `dot(v, w)`.
    pub(super) fn matmul(
        &mut self,
        left: &Value<'db>,
        right: &Value<'db>,
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if let Some((element, [len])) = left.ty.numbers()
            && left.ty == right.ty
        {
            return self.dot(element, len, left, right);
        }
        let element = element_of(&left.ty);
        let shapes = (shape(&left.ty), shape(&right.ty));
        let ([rows, inner], cols) = match (element, shapes) {
            (Ty::Int(_) | Ty::Float(_), ([rows, inner], [inner_, cols @ ..]))
                if inner == inner_ && cols.len() < 2 && element == element_of(&right.ty) =>
            {
                ([rows, inner], cols)
            }
            _ => {
                let (a, b) = (left.ty.display(self.db), right.ty.display(self.db));
                return self.error(span, format!("`@` does not work on `{a}` and `{b}`"));
            }
        };
        let dims = [std::slice::from_ref(rows), cols].concat();
        if count(&dims).is_some_and(|n| n > MAX_LEN) {
            return self.error(span, format!("an array holds at most {MAX_LEN} elements"));
        }
        let size = |dim: &Dim| dim.known().unwrap_or(1);
        let sizes = [size(rows), size(inner), cols.first().map_or(1, size)];
        let ty = Ty::Array(Box::new(element.clone()), dims);
        self.product(left, right, sizes, ty, to)
    }

    fn product(
        &mut self,
        left: &Value<'db>,
        right: &Value<'db>,
        [rows, inner, cols]: [u32; 3],
        ty: Ty<'db>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let to = self.target(&ty, to);
        let args = [&to, &place(left), &place(right)].map(|place| Arg::Address(place.clone()));
        let sizes = [rows, inner, cols].map(|size| Arg::Value(usize_(size)));
        let callee = self.nox(match element_of(&ty) {
            Ty::Float(Float::F32) => "matmul_f32",
            Ty::Float(Float::F64) => "matmul_f64",
            // Integers wrap, so their sign does not matter.
            Ty::Int(int) => match int.bits() {
                8 => "matmul_u8",
                16 => "matmul_u16",
                32 => "matmul_u32",
                _ => "matmul_u64",
            },
            _ => unreachable!("only numbers are multiplied"),
        });
        self.out.push(Stmt::Call {
            to: None,
            callee,
            args: args.into_iter().chain(sizes).collect(),
        });
        Value::owned(ty, to)
    }

    /// Lowers `base[i]` or `base[i, j]` to a place: an element, or a row.
    pub(super) fn array_element(
        &mut self,
        base: Loc<'db>,
        index: &syntax::Expr,
        span: Span,
    ) -> Loc<'db> {
        let (Ty::Array(element, dims), Kind::Memory { place, .. }) =
            (&base.value.ty, &base.value.kind)
        else {
            return base;
        };
        let (element, mut dims, mut place) = (element.clone(), &dims[..], place.clone());
        let at = match &index.kind {
            ExprKind::Tuple(at) => &at[..],
            _ => std::slice::from_ref(index),
        };
        if at.iter().any(|at| matches!(at.kind, ExprKind::Slice(..))) {
            let value = self.error(span, "a range of rows and columns is not supported yet");
            return Loc { value, ..base };
        }
        if at.len() > dims.len() {
            let ty = base.value.ty.display(self.db);
            let (most, s) = (dims.len(), if dims.len() == 1 { "" } else { "es" });
            let value = self.error(span, format!("a `{ty}` takes at most {most} index{s}"));
            return Loc { value, ..base };
        }
        let size = self.size(&element).size;
        for at in at {
            let len = self.dim_expr(&dims[0]);
            dims = &dims[1..];
            let stride = count(dims).unwrap_or(1).saturating_mul(size);
            self.index_place(&mut place, at, len, stride);
        }
        let ty = match dims {
            [] => *element,
            _ => Ty::Array(element, dims.to_vec()),
        };
        let path = base.value.path.clone();
        let path = path.map(|path| path.field(u32::MAX as usize));
        Loc {
            value: Value::memory(ty, place, path),
            ..base
        }
    }
}

/// How far apart the elements of an array are in each dimension.
fn strides(sizes: &[u32], size: u32) -> Vec<u32> {
    let mut all = vec![size; sizes.len()];
    for i in (1..sizes.len()).rev() {
        all[i - 1] = all[i].saturating_mul(sizes[i]);
    }
    all
}

fn moved(place: &Place, at: &[mir::Expr], strides: &[u32]) -> Place {
    let steps = at.iter().zip(strides).filter(|(_, stride)| **stride != 0);
    steps.fold(place.clone(), |place, (i, stride)| {
        advance(&place, i, *stride)
    })
}

impl Operand {
    fn at(&self, at: &[mir::Expr]) -> mir::Expr {
        match self {
            Operand::Scalar(value) => value.clone(),
            Operand::Array {
                at: place,
                ty,
                strides,
            } => expr(*ty, M::Load(moved(place, at, strides))),
        }
    }
}

/// Where an array is.
pub(super) fn place(value: &Value<'_>) -> Place {
    match &value.kind {
        Kind::Memory { place, .. } => place.clone(),
        _ => unreachable!("only an array or a class gets here, and they live in memory"),
    }
}

/// Literals.
impl<'db> Lower<'db> {
    /// What a list makes when a `ty` is wanted: the type of its parts, how many
    /// there can be, and where the first one goes in it.
    fn listed(&self, ty: &Ty<'db>) -> Option<(Ty<'db>, Dim, u32)> {
        Some(match ty {
            Ty::Array(element, dims) => (Ty::row(element, dims), dims[0].clone(), 0),
            Ty::FixedList(element, room) => {
                let first = crate::types::list_items(self.size(element));
                ((**element).clone(), room.clone(), first)
            }
            _ => return None,
        })
    }

    fn unlisted(&mut self, want: Option<&Ty<'db>>, span: Span) -> Value<'db> {
        match want {
            Some(Ty::Error) => Value::error(),
            Some(ty) => {
                let ty = ty.display(self.db);
                self.error(span, format!("expected `{ty}`, found a list"))
            }
            None => self.error(
                span,
                "a list needs a type here, as in `v: Vec3 = [1.0, 2.0, 3.0]`",
            ),
        }
    }

    /// Lowers `[a, b, ..]`.
    pub(super) fn list(
        &mut self,
        parts: &[syntax::Expr],
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
        span: Span,
    ) -> Value<'db> {
        let Some((ty, (part, room, first))) = want.and_then(|ty| Some((ty, self.listed(ty)?)))
        else {
            return self.unlisted(want, span);
        };
        let is_array = matches!(ty, Ty::Array(..));
        let found = u32::try_from(parts.len()).unwrap_or(u32::MAX);
        let wrong = match &room {
            Dim::Known(room) if is_array && found != *room => {
                Some(format!("holds {room}, and this has {found}"))
            }
            Dim::Known(room) if found > *room => {
                Some(format!("holds at most {room}, and this has {found}"))
            }
            // Every size is at least 1.
            Dim::Param(name) if is_array || found > 1 => {
                Some(format!("holds `{name}`, which could be any number"))
            }
            _ => None,
        };
        if let Some(wrong) = wrong {
            let ty = ty.display(self.db);
            return self.error(span, format!("a `{ty}` {wrong}"));
        }
        let to = self.target(ty, to.zip(want));
        let stride = self.size(&part).size;
        for (i, e) in (0..).zip(parts) {
            let offset = first.saturating_add(stride.saturating_mul(i));
            self.lower_into(e, &part, &to.at(offset));
        }
        if !is_array {
            // Last, so that a part that stops this leaves no length behind.
            self.out.push(Stmt::Assign(to.clone(), usize_(found)));
        }
        Value::owned(ty.clone(), to)
    }

    /// Lowers `[value] * times`.
    pub(super) fn repeat(
        &mut self,
        parts: &[syntax::Expr],
        times: &syntax::Expr,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
        span: Span,
    ) -> Value<'db> {
        let [value] = parts else {
            return self.error(span, "only a list of one value repeats, as in `[0] * 64`");
        };
        let Some((ty, (part, room, first))) = want.and_then(|ty| Some((ty, self.listed(ty)?)))
        else {
            return self.unlisted(want, span);
        };
        if !part.is_copy(self.db) {
            let part = part.display(self.db);
            return self.error(
                value.span,
                format!("a `{part}` is not Copy, so it cannot repeat"),
            );
        }
        let times_at = times.span;
        let times = self.scalar(times, &Ty::Int(Int::Usize));
        let is_array = matches!(ty, Ty::Array(..));
        let wanted = self.dim_expr(&room);
        let count = match (&*times.kind, &*wanted.kind) {
            _ if times == wanted => room.known().unwrap_or(1),
            (M::Int(times), M::Int(room)) if is_array || times > room => {
                let most = if is_array { "" } else { "at most " };
                let ty = ty.display(self.db);
                let message = format!("a `{ty}` holds {most}{room}, and this has {times}");
                return self.error(times_at, message);
            }
            (M::Int(times), _) if !is_array && *times <= 1 => *times as u32,
            (M::Int(times), M::Int(_)) => *times as u32,
            _ => {
                let ty = ty.display(self.db);
                let message = format!("how many a `{ty}` gets must be known when compiling");
                return self.error(times_at, message);
            }
        };
        let to = self.target(ty, to.zip(want));
        let stride = self.size(&part).size;
        let from = match self.scalar_of(&part) {
            Some(_) => {
                let value = self.scalar(value, &part);
                Err(self.once(value))
            }
            None => {
                let from = self.temp(&part);
                self.lower_into(value, &part, &from);
                Ok(from)
            }
        };
        let items = to.at(first);
        self.each(count, count <= MAX_UNROLLED, &mut |l, i| {
            let to = advance(&items, i, stride);
            match &from {
                Ok(from) => l.copy(&to, from.clone(), &part),
                Err(value) => l.out.push(Stmt::Assign(to, value.clone())),
            }
        });
        if !is_array {
            self.out.push(Stmt::Assign(to.clone(), usize_(count)));
        }
        Value::owned(ty.clone(), to)
    }
}

/// Library functions.
impl<'db> Lower<'db> {
    /// Lowers a call to `name`, or returns `None` if it is not one of these.
    pub(super) fn array_call(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Option<Value<'db>> {
        Some(match name {
            "eye" | "zeros" => self.filled(name, args, span, want, to),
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
        let Some((element, [len])) = left.ty.numbers() else {
            return self.no_operator("dot", &left.ty, args[0].value.span);
        };
        if left.ty != right.ty {
            return self.mismatch(args[1].value.span, &left.ty, &right.ty);
        }
        self.dot(element, len, &left, &right)
    }

    /// The products of `len` pairs of elements, added in order.
    fn dot(
        &mut self,
        element: &Ty<'db>,
        len: &Dim,
        left: &Value<'db>,
        right: &Value<'db>,
    ) -> Value<'db> {
        let scalar = element.scalar(self.db).expect("a number is a scalar");
        let len = len.known().unwrap_or(1);
        if len > MAX_UNROLLED {
            let ty = Ty::Array(Box::new(element.clone()), vec![Dim::Known(1)]);
            let sum = self.product(left, right, [1, len, 1], ty, None);
            return Value::scalar(element.clone(), load(scalar, place(&sum)));
        }
        let (left, right) = (place(left), place(right));
        let stride = self.size(element).size;
        let at = |place: &Place, i| load(scalar, place.at(i * stride));
        let product = |i| binary(Op::Mul, at(&left, i), at(&right, i));
        let sum = (1..len).fold(product(0), |sum, i| binary(Op::Add, sum, product(i)));
        Value::scalar(element.clone(), sum)
    }

    fn fill(&mut self, to: &Place, element: &Ty<'db>, len: u32, apart: u32, value: u8) {
        let stride = self.size(element).size.saturating_mul(apart);
        self.each(len, len <= MAX_UNROLLED, &mut |l, i| {
            let to = advance(to, i, stride);
            l.out.push(Stmt::Assign(to, number(element, value)));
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
        let shape = want.and_then(|ty| Some((ty, ty.numbers()?)));
        let Some((ty, (element, dims))) = shape else {
            let message = format!("`{name}` needs a type here, as in `p: Mat3 = {name}()`");
            return self.error(span, message);
        };
        let len = count(dims).unwrap_or(1);
        let n = match dims {
            _ if name == "zeros" => None,
            [rows, cols] if rows == cols => Some(rows.known().unwrap_or(1)),
            _ => {
                let ty = ty.display(self.db);
                return self.error(span, format!("`eye` makes a square matrix, not a `{ty}`"));
            }
        };
        let to = self.target(ty, to);
        self.fill(&to, element, len, 1, 0);
        if let Some(n) = n {
            self.fill(&to, element, n, n + 1, 1);
        }
        Value::owned(ty.clone(), to)
    }

    /// Whether `e` is a list, `eye()`, or `zeros()`, whose whole type comes from
    /// elsewhere.
    pub(super) fn is_filler(&self, e: &syntax::Expr) -> bool {
        match &e.kind {
            ExprKind::List(_) => true,
            ExprKind::Binary(BinaryOp::Mul, list, _) => matches!(list.kind, ExprKind::List(_)),
            ExprKind::Neg(inner) => self.is_filler(inner),
            ExprKind::Call(func, _) => {
                matches!(&func.kind, ExprKind::Name(name)
                    if matches!(name.as_str(), "eye" | "zeros")
                        && resolve(self.db, self.file, name.clone()).is_none())
            }
            _ => false,
        }
    }
}

/// Shapes.
impl<'db> Lower<'db> {
    /// Lowers `m.rows` or `m.cols`, if `base` is a matrix.
    pub(super) fn dimension(&mut self, base: &syntax::Expr, name: &str) -> Option<Value<'db>> {
        if !matches!(name, "rows" | "cols") {
            return None;
        }
        let ty = self.probe(base);
        let Ty::Array(_, dims) = &ty else {
            return None;
        };
        let [rows, cols] = &dims[..] else {
            return None;
        };
        // Evaluate `base` for side effects, bounds checks, and borrow checking.
        let lowered = self.value(base, None, None);
        if lowered.ty == Ty::Error {
            return Some(Value::error());
        }
        let size = if name == "rows" { rows } else { cols };
        Some(Value::scalar(Ty::Int(Int::Usize), self.dim_expr(size)))
    }
}
