//! Lowers what is about the elements of an array or a slice.

use super::{
    Borrow, CompareOp, Expr, ExprKind, Home, LocalId, Lower, M, Op, Place, Scalar, Span, Stmt, Ty,
    address, tree,
};
use crate::types::{Array, Int, size};

/// The two fields of a slice: where its first element is, and how many it has.
const FIRST: usize = 0;
const LEN: usize = 1;

const INDEX: Scalar = Scalar::Int(Int::U32);

fn int<'db>(value: u32) -> Expr<'db> {
    Expr::new(INDEX, M::Int(value.into()))
}

fn load<'db>(register: LocalId) -> Expr<'db> {
    Expr::new(INDEX, M::Load(Place::local(register), Span::default()))
}

impl<'db> Lower<'db> {
    /// An element of an array or a slice, which traps if there is none.
    pub(super) fn element(&mut self, of: &tree::Expr<'db>, index: &tree::Expr<'db>) -> Place<'db> {
        let (elements, len) = match of.ty {
            Ty::Array(array) => (self.place(of), self.count_of(array)),
            _ => self.open(of),
        };
        let len = self.keep(len, index.has_call(self.db));
        let index = self.position(index, &len);
        if let (Ty::Array(_), M::Int(at), M::Int(len)) = (of.ty, &index.kind, &len.kind)
            && at < len
        {
            return elements.field(self.db, of.ty, *at as usize);
        }
        let index = self.once(index);
        self.check(CompareOp::Lt, index.clone(), len);
        let register = self.register(index);
        elements.element(self.db, of.ty, register)
    }

    /// How many elements an array or a slice has.
    pub(super) fn len(&mut self, of: &tree::Expr<'db>) -> Expr<'db> {
        match of.ty {
            Ty::Array(array) => self.count_of(array),
            _ => {
                let len = self.place(of).field(self.db, of.ty, LEN);
                Expr::new(INDEX, M::Load(len, of.span))
            }
        }
    }

    fn count_of(&self, array: Array<'db>) -> Expr<'db> {
        int(array.count(self.db).expect("an instance has every length"))
    }

    /// Traps if this does not hold.
    fn check(&mut self, op: CompareOp, a: Expr<'db>, b: Expr<'db>) {
        if let (M::Int(a), M::Int(b)) = (&a.kind, &b.kind)
            && (a < b || op == CompareOp::Le && a == b)
        {
            return;
        }
        let test = M::Compare(op, Box::new([a, b]));
        self.out.push(Stmt::Check(Expr::bool(test)));
    }

    /// Where the elements of a slice are, and how many it has.
    fn open(&mut self, slice: &tree::Expr<'db>) -> (Place<'db>, Expr<'db>) {
        let place = self.place(slice);
        let first = place.clone().field(self.db, slice.ty, FIRST);
        let to = self.local(Home::Pointer);
        self.out.push(Stmt::Open(to, first, slice.span));
        let len = place.field(self.db, slice.ty, LEN);
        (Place::local(to), Expr::new(INDEX, M::Load(len, slice.span)))
    }

    /// The index that `e` is, in something of this length.
    fn position(&mut self, e: &tree::Expr<'db>, len: &Expr<'db>) -> Expr<'db> {
        match e.kind {
            ExprKind::FromEnd(0) => len.clone(),
            // If there are too few, it wraps, and so is past the end.
            ExprKind::FromEnd(back) => {
                let sides = Box::new([len.clone(), int(back)]);
                Expr::new(INDEX, M::Binary(Op::Sub, sides))
            }
            _ => self.scalar(e),
        }
    }

    fn register(&mut self, value: Expr<'db>) -> LocalId {
        let register = self.local(Home::Register(INDEX));
        self.set(Place::local(register), value, Span::default());
        register
    }

    /// Puts a slice in `to`, or traps if its range is out of order or past the
    /// end.
    pub(super) fn view(
        &mut self,
        args: &[(usize, tree::Expr<'db>)],
        to: Place<'db>,
        e: &tree::Expr<'db>,
    ) {
        let [(_, of), (_, start), (_, end)] = args else {
            unreachable!("the prelude declares three");
        };
        let (elements, len) = match of.ty {
            Ty::Array(array) => {
                let pointer = self.local(Home::Pointer);
                self.borrow(pointer, of, Borrow::Read);
                (Place::local(pointer), self.count_of(array))
            }
            _ => self.open(of),
        };
        let (start, len) = self.range(start, end, len);
        let first = match start.kind {
            M::Int(0) => elements,
            _ => {
                let start = self.register(start);
                elements.element(self.db, e.ty, start)
            }
        };
        let field = to.clone().field(self.db, e.ty, FIRST);
        self.set(field, address(first, e.span), e.span);
        self.set(to.field(self.db, e.ty, LEN), len, e.span);
    }

    /// Puts a slice of bytes that are a part of the program in `to`.
    pub(super) fn constant(&mut self, bytes: &[u8], to: Place<'db>, e: &tree::Expr<'db>) {
        let first = Expr::new(Scalar::Address, M::Bytes(bytes.to_vec()));
        self.set(to.clone().field(self.db, e.ty, FIRST), first, e.span);
        let len = int(bytes.len() as u32);
        self.set(to.field(self.db, e.ty, LEN), len, e.span);
    }

    /// Where a range starts and how many it has, in something of this length. It
    /// traps if that is out of order or past the end.
    fn range(
        &mut self,
        start: &tree::Expr<'db>,
        end: &tree::Expr<'db>,
        len: Expr<'db>,
    ) -> (Expr<'db>, Expr<'db>) {
        let len = self.keep(len, start.has_call(self.db) || end.has_call(self.db));
        let start = self.position(start, &len);
        let start = self.once(start);
        let end = self.position(end, &len);
        let end = self.once(end);
        self.check(CompareOp::Le, start.clone(), end.clone());
        self.check(CompareOp::Le, end.clone(), len);
        let len = match start.kind {
            M::Int(0) => end,
            _ => Expr::new(INDEX, M::Binary(Op::Sub, Box::new([end, start.clone()]))),
        };
        (start, len)
    }

    /// Assigns to `xs[a:b]`, as one copy. The value can be a part of `xs`, and is
    /// worked out first.
    pub(super) fn set_slice(&mut self, args: &[(usize, tree::Expr<'db>)]) {
        let [(_, value), (_, of), (_, start), (_, end)] = args else {
            unreachable!("the prelude declares four");
        };
        let Ty::Array(array) = of.ty else {
            unreachable!("a `Slice` is read-only");
        };
        let from = self.memory(value.ty);
        self.fill(value, from.clone());
        let first = from.clone().field(self.db, value.ty, FIRST);
        let elements = self.local(Home::Pointer);
        self.out.push(Stmt::Open(elements, first, value.span));
        let count = from.field(self.db, value.ty, LEN);
        let count = self.register(Expr::new(INDEX, M::Load(count, value.span)));

        let place = self.place(of);
        let len = self.count_of(array);
        let (start, len) = self.range(start, end, len);
        self.check(CompareOp::Eq, len, load(count));
        let start = self.register(start);
        let ty = array.of(self.db);
        self.out.push(Stmt::Copy {
            to: place.element(self.db, of.ty, start),
            from: Place::local(elements),
            ty,
            size: size(self.db, ty).size,
            count: Some(count),
            takes: false,
            span: of.span,
        });
    }

    /// Makes the body of `_move_items(xs, start, to, count)`.
    pub(super) fn move_items(&mut self) {
        let [xs, start, to, count] = self.homes[..] else {
            unreachable!("the prelude declares four");
        };
        let array = self.vars[0].ty;
        let ty = array.inside(self.db)[0];
        self.out.push(Stmt::Copy {
            to: Place::local(xs).element(self.db, array, to),
            from: Place::local(xs).element(self.db, array, start),
            ty,
            size: size(self.db, ty).size,
            count: Some(count),
            takes: false,
            span: Span::default(),
        });
    }

    /// Fills `to`, which is an array of type `ty`, with copies of a value.
    pub(super) fn repeat(&mut self, value: &tree::Expr<'db>, to: Place<'db>, ty: Ty<'db>) {
        let Ty::Array(array) = ty else {
            unreachable!("only an array is made so");
        };
        let len = array.count(self.db).expect("an instance has every length");
        if value.ty.is_scalar() {
            let one = self.scalar(value);
            let one = self.once(one);
            return self.count(0, len, |lower, index| {
                let to = to.element(lower.db, ty, index);
                lower.set(to, one, value.span);
            });
        }
        // There is no place for the first if an `N` is 0.
        if len == 0 {
            return self.eval(value);
        }
        let first = to.clone().field(self.db, ty, 0);
        self.into(value, first.clone());
        self.count(1, len, |lower, index| {
            lower.out.push(Stmt::Copy {
                to: to.element(lower.db, ty, index),
                from: first,
                ty: value.ty,
                size: size(lower.db, value.ty).size,
                count: None,
                takes: false,
                span: value.span,
            });
        });
    }

    /// Runs what `body` adds for each index from `start` to before `end`.
    fn count(&mut self, start: u32, end: u32, body: impl FnOnce(&mut Self, LocalId)) {
        let index = self.local(Home::Register(INDEX));
        self.set(Place::local(index), int(start), Span::default());
        let ((), body) = self.aside(|lower| {
            let done = M::Compare(CompareOp::Ge, Box::new([load(index), int(end)]));
            lower.out.push(Stmt::If {
                test: Expr::bool(done),
                then: vec![Stmt::Break(0)],
                or_else: Vec::new(),
            });
            body(lower, index);
            let next = M::Binary(Op::Add, Box::new([load(index), int(1)]));
            lower.set(Place::local(index), Expr::new(INDEX, next), Span::default());
        });
        self.out.push(Stmt::Loop(body));
    }
}
