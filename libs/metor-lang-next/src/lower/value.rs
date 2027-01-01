//! Lowers expressions: scalars to [`Expr`], and all else into a place.

use super::{
    Borrow, CompareOp, Expr, ExprKind, Home, Instance, Int, Lower, M, Op, Place, Scalar, Span,
    Stmt, Ty, address, class, size, tag_offset, tree,
};
use crate::db::prelude;
use ruff_python_ast::name::Name;

/// What says which class a union is, or whether an optional is there.
const TAG: Scalar = Scalar::Int(Int::U8);

/// The most elements of an array that `==` compares without a loop.
const MOST_COMPARED: u32 = 16;

fn bool<'db>(value: bool) -> Expr<'db> {
    Expr::bool(M::Bool(value))
}

/// Says whether an optional is there.
fn set_tag<'db>(tag: Place<'db>, is_there: bool, span: Span) -> Stmt<'db> {
    Stmt::Set(tag, bool(is_there), span)
}

impl<'db> Lower<'_, 'db> {
    /// Lowers a scalar.
    pub(super) fn scalar(&mut self, e: &tree::Expr<'db>) -> Expr<'db> {
        let kind = match &e.kind {
            // Of a `T` that turned out to be a scalar.
            ExprKind::Copy(place) | ExprKind::Move(place) => return self.scalar(place),
            ExprKind::Int(value) => M::Int(*value),
            ExprKind::Float(value) => M::Float(*value),
            ExprKind::Bool(value) => M::Bool(*value),
            ExprKind::Call(_, args) if e.built_in(self.db).is_some() && !e.is_element(self.db) => {
                return self.len(&args[0].1);
            }
            ExprKind::Call(callee, args)
                if !e.is_element(self.db) && !self.gives_address(*callee, e.ty) =>
            {
                let to = self.local(Home::Register(self.scalar_of(e.ty)));
                self.call(Some(to), None, *callee, args, e.span);
                M::Load(Place::local(to), e.span)
            }
            ExprKind::Var(_) | ExprKind::Field(..) | ExprKind::Inside(_) | ExprKind::Call(..) => {
                M::Load(self.place(e), e.span)
            }
            ExprKind::IsSome(whole) => match self.nullable(whole) {
                Some(pointer) => M::NotNull(pointer),
                None => M::Load(self.tag(whole), e.span),
            },
            ExprKind::IsClass(whole, class) => {
                let tag = Expr::new(TAG, M::Load(self.tag(whole), e.span));
                let class = Expr::new(TAG, M::Int(*class as i128));
                M::Compare(CompareOp::Eq, Box::new([tag, class]))
            }
            ExprKind::Neg(a) => match self.scalar_of(e.ty) {
                ty @ Scalar::Int(_) => {
                    let sides = [Expr::new(ty, M::Int(0)), self.scalar(a)];
                    M::Binary(Op::Sub, Box::new(sides))
                }
                _ => M::Neg(Box::new(self.scalar(a))),
            },
            ExprKind::Invert(a) => {
                let a = self.scalar(a);
                let Scalar::Int(int) = a.ty else {
                    unreachable!("only an integer has bits to change");
                };
                let ones = if int.is_signed() { -1 } else { int.max() };
                let ones = Expr::new(a.ty, M::Int(ones));
                M::Binary(Op::Xor, Box::new([a, ones]))
            }
            ExprKind::Not(a) => M::Not(Box::new(self.scalar(a))),
            ExprKind::Convert(a) => M::Convert(Box::new(self.scalar(a))),
            ExprKind::Binary(op, sides) => {
                let [a, b] = &**sides;
                let left = self.scalar(a);
                let left = self.keep(left, b.has_call(self.db));
                let sides = [left, self.scalar(b)];
                match e.signed_division() {
                    Some(name) => {
                        let callee = self.library(name, vec![e.ty]);
                        return self.call_scalar(callee, self.scalar_of(e.ty), sides, e.span);
                    }
                    None => M::Binary(*op, Box::new(sides)),
                }
            }
            ExprKind::Compare(first, links) if !first.ty.is_scalar() => {
                let (op, second) = &links[0];
                let same = self.same(first, second);
                match op {
                    CompareOp::Ne => M::Not(Box::new(same)),
                    _ => return same,
                }
            }
            ExprKind::Compare(first, links) => {
                let first = self.scalar(first);
                return self.compare(first, links);
            }
            ExprKind::If(parts) => {
                let [test, then, or_else] = &**parts;
                let test = self.scalar(test);
                return self.either(test, |l| l.scalar(then), |l| l.scalar(or_else));
            }
            _ => unreachable!("`{:?}` is no scalar", e.kind),
        };
        Expr::new(self.scalar_of(e.ty), kind)
    }

    /// Works out only one of two values.
    fn either(
        &mut self,
        test: Expr<'db>,
        then: impl FnOnce(&mut Self) -> Expr<'db>,
        or_else: impl FnOnce(&mut Self) -> Expr<'db>,
    ) -> Expr<'db> {
        let (a, mut then) = self.aside(then);
        let (b, mut or_else) = self.aside(or_else);
        let ty = a.ty;
        if then.is_empty() && or_else.is_empty() {
            return Expr::new(ty, M::If(Box::new([test, a, b])));
        }
        let to = Place::local(self.local(Home::Register(ty)));
        then.push(Stmt::Set(to.clone(), a, Span::default()));
        or_else.push(Stmt::Set(to.clone(), b, Span::default()));
        self.out.push(Stmt::If {
            test,
            then,
            or_else,
        });
        Expr::new(ty, M::Load(to, Span::default()))
    }

    /// Lowers `left < b < c`, given `b < c`.
    fn compare(&mut self, left: Expr<'db>, links: &[(CompareOp, tree::Expr<'db>)]) -> Expr<'db> {
        let ((op, b), rest) = links.split_first().expect("there is something to compare");
        let left = self.keep(left, b.has_call(self.db));
        let right = self.scalar(b);
        if rest.is_empty() {
            return Expr::bool(M::Compare(*op, Box::new([left, right])));
        }
        let right = self.once(right);
        let test = Expr::bool(M::Compare(*op, Box::new([left, right.clone()])));
        self.either(test, |l| l.compare(right, rest), |_| bool(false))
    }

    /// Whether two values that are no scalars are equal.
    fn same(&mut self, a: &tree::Expr<'db>, b: &tree::Expr<'db>) -> Expr<'db> {
        let mut left = self.place(a);
        if b.has_effect(self.db) {
            left = self.snapshot(left, a.ty, a.span);
        } else if !b.is_place(self.db) {
            // Building the other does not change it, but it is in use from here on.
            let to = self.local(Home::Pointer);
            self.point(to, left, a.ty, Borrow::Read, a.span);
            left = Place::local(to);
        }
        let right = self.place(b);
        self.same_parts(a.ty, [(left, a.span), (right, b.span)])
    }

    /// Compares part by part, because there can be anything between them.
    fn same_parts(&mut self, ty: Ty<'db>, sides: [(Place<'db>, Span); 2]) -> Expr<'db> {
        if let Some(method) = ty.equality(self.db) {
            return self.call_same(method, ty, sides);
        }
        let scalar = match ty {
            Ty::Slice(of) => {
                let callee = self.library("_same_slices", vec![of.of(self.db)]);
                return self.call_same(callee, ty, sides);
            }
            Ty::Array(of) if ty.elements(self.db) > MOST_COMPARED => {
                let types = vec![of.of(self.db), of.len(self.db)];
                let callee = self.library("_same_arrays", types);
                return self.call_same(callee, ty, sides);
            }
            // Only the borrow checker looks at this, for which it reads all of both.
            Ty::Param { .. } => Some(Scalar::Bool),
            _ => ty.is_scalar().then(|| self.scalar_of(ty)),
        };
        if let Some(scalar) = scalar {
            let sides = sides.map(|(place, span)| Expr::new(scalar, M::Load(place, span)));
            return Expr::bool(M::Compare(CompareOp::Eq, Box::new(sides)));
        }
        let mut same = None;
        for (i, field) in ty.fields(self.db).into_iter().enumerate() {
            let parts = sides
                .clone()
                .map(|(place, span)| (place.field(self.db, ty, i), span));
            same = Some(match same {
                None => self.same_parts(field, parts),
                Some(test) => self.either(test, |l| l.same_parts(field, parts), |_| bool(false)),
            });
        }
        same.unwrap_or_else(|| bool(true))
    }

    /// A function of the prelude.
    fn library(&self, name: &str, types: Vec<Ty<'db>>) -> Instance<'db> {
        let def = prelude(self.db, name).expect("the prelude has it");
        Instance::new(self.db, def, types)
    }

    /// Calls what compares these.
    fn call_same(
        &mut self,
        callee: Instance<'db>,
        ty: Ty<'db>,
        sides: [(Place<'db>, Span); 2],
    ) -> Expr<'db> {
        let span = sides[0].1;
        let args = sides.map(|(place, span)| {
            let pointer = self.local(Home::Pointer);
            self.point(pointer, place, ty, Borrow::Read, span);
            address(Place::local(pointer), span)
        });
        self.call_scalar(callee, Scalar::Bool, args, span)
    }

    /// Calls a function of two arguments that returns a scalar.
    fn call_scalar(
        &mut self,
        callee: Instance<'db>,
        returns: Scalar,
        args: [Expr<'db>; 2],
        span: Span,
    ) -> Expr<'db> {
        let to = self.local(Home::Register(returns));
        self.out.push(Stmt::Call {
            to: Some(to),
            callee,
            args: args.into(),
            span,
        });
        Expr::new(returns, M::Load(Place::local(to), span))
    }

    /// Copies what is in a place now, so that nothing changes the copy.
    pub(super) fn snapshot(&mut self, from: Place<'db>, ty: Ty<'db>, span: Span) -> Place<'db> {
        let to = self.memory(ty);
        let size = size(self.db, ty).size;
        let copy = self.copied(from, to.clone(), ty, false, span);
        self.out.extend([Stmt::New(to.clone(), size, span), copy]);
        to
    }

    /// Where the tag of an optional or a union is.
    fn tag(&mut self, whole: &tree::Expr<'db>) -> Place<'db> {
        let tag = tag_offset(self.db, whole.ty);
        self.place(whole).skip(tag)
    }

    /// Puts `e` in `to`, which has nothing in it.
    pub(super) fn into(&mut self, e: &tree::Expr<'db>, to: Place<'db>) {
        if e.ty.is_scalar() {
            let value = self.scalar(e);
            return self.set(to, value, e.span);
        }
        let tag = to.clone().skip(tag_offset(self.db, e.ty));
        match &e.kind {
            ExprKind::None => self.out.push(set_tag(tag, false, e.span)),
            ExprKind::Wrap(inner) => {
                self.into(inner, to);
                self.out.push(match e.ty {
                    Ty::Union(of) => {
                        let mut all = of.all(self.db).iter();
                        let class = all.position(|ty| *ty == inner.ty);
                        let class = class.expect("the checker found it there");
                        Stmt::Set(tag, Expr::new(TAG, M::Int(class as i128)), e.span)
                    }
                    _ => set_tag(tag, true, e.span),
                });
            }
            ExprKind::Member(number) => {
                let number = self.scalar(number);
                let number = self.once(number);
                let Ty::Enum(def) = e.ty.payload(self.db) else {
                    unreachable!("only an enum has members");
                };
                let members = class(self.db, def).members.iter().map(|(_, value)| *value);
                let fits = members.filter(|value| match number.ty {
                    Scalar::Int(int) => int.contains(*value),
                    _ => false,
                });
                let is_it = fits.map(|value| {
                    let value = Expr::new(number.ty, M::Int(value));
                    Expr::bool(M::Compare(CompareOp::Eq, Box::new([number.clone(), value])))
                });
                let any = is_it.reduce(|a, b| Expr::bool(M::If(Box::new([a, bool(true), b]))));
                let repr = self.scalar_of(Ty::Enum(def));
                let member = Expr::new(repr, M::Convert(Box::new(number.clone())));
                self.out.push(Stmt::If {
                    test: any.unwrap_or_else(|| bool(false)),
                    then: vec![
                        Stmt::Set(to, member, e.span),
                        set_tag(tag.clone(), true, e.span),
                    ],
                    or_else: vec![set_tag(tag, false, e.span)],
                });
            }
            ExprKind::Make(fields) => {
                for (field, value) in fields {
                    self.into(value, to.clone().field(self.db, e.ty, *field));
                }
            }
            ExprKind::Bytes(bytes) => self.constant(bytes, to, e.span),
            ExprKind::Format(empty, calls) => self.format(Some(to), empty, calls),
            ExprKind::MemberName(member) => {
                let Ty::Enum(def) = member.ty else {
                    unreachable!("only an enum has members");
                };
                let number = self.scalar(member);
                let number = self.once(number);
                let mut members: Vec<_> = class(self.db, def).members.iter().collect();
                members.sort_by_key(|(_, number)| *number);
                self.member_name(&members, &number, to.field(self.db, e.ty, 0), e.span);
            }
            ExprKind::Repeat(value) => self.repeat(value, to, e.ty),
            ExprKind::If(parts) => {
                let [test, a, b] = &**parts;
                let test = self.scalar(test);
                let ((), then) = self.aside(|l| l.into(a, to.clone()));
                let ((), or_else) = self.aside(|l| l.into(b, to));
                self.out.push(Stmt::If {
                    test,
                    then,
                    or_else,
                });
            }
            ExprKind::Call(_, args) if e.is_range(self.db) && e.built_in(self.db).is_some() => {
                self.view(args, to, e);
            }
            ExprKind::Call(callee, args) if !self.gives_address(*callee, e.ty) => {
                self.call(None, Some((to, e.ty)), *callee, args, e.span);
            }
            ExprKind::Copy(from) => self.copy(from, to, false),
            // What a `T` stands for can be `Copy`, and the caller can still use it.
            ExprKind::Move(from) => self.copy(from, to, !e.ty.is_copy(self.db)),
            // An argument that is only read, as a part of a union.
            _ => self.copy(e, to, false),
        }
    }

    /// Puts the name of the member that is this `number` in `to`, which it finds by
    /// halves. They are in the order of their numbers.
    fn member_name(
        &mut self,
        members: &[&(Name, i128)],
        number: &Expr<'db>,
        to: Place<'db>,
        span: Span,
    ) {
        let (low, high) = members.split_at(members.len() / 2);
        let (name, first) = high.first().expect("an enum has members");
        if low.is_empty() {
            return self.constant(name.as_bytes(), to, span);
        }
        let first = Expr::new(number.ty, M::Int(*first));
        let test = M::Compare(CompareOp::Lt, Box::new([number.clone(), first]));
        let ((), then) = self.aside(|l| l.member_name(low, number, to.clone(), span));
        let ((), or_else) = self.aside(|l| l.member_name(high, number, to, span));
        self.out.push(Stmt::If {
            test: Expr::bool(test),
            then,
            or_else,
        });
    }

    /// Adds all parts of an f-string to `first`, which goes in `to` unless it is a place.
    pub(super) fn format(
        &mut self,
        to: Option<Place<'db>>,
        first: &tree::Expr<'db>,
        calls: &[tree::Call<'db>],
    ) {
        let mut passed = Vec::with_capacity(calls.len());
        for (_, args) in calls {
            let args = args.iter().map(|(_, arg)| self.early(arg));
            passed.push(args.collect::<Vec<_>>());
        }
        let to = match to {
            Some(to) => {
                self.into(first, to.clone());
                to
            }
            None => {
                let pointer = self.local(Home::Pointer);
                self.borrow(pointer, first, Borrow::Change);
                Place::local(pointer)
            }
        };
        let (pointer, fits) = (
            self.local(Home::Pointer),
            self.local(Home::Register(Scalar::Bool)),
        );
        // From the last to the first, as each has all after it in its `if`.
        let mut rest = Vec::new();
        for ((callee, args), mut passed) in calls.iter().zip(passed).rev() {
            let span = args[0].1.span;
            passed.insert(0, address(Place::local(pointer), first.span));
            let ((), mut add) =
                self.aside(|l| l.point(pointer, to.clone(), first.ty, Borrow::Change, first.span));
            add.push(Stmt::Call {
                to: Some(fits),
                callee: *callee,
                args: passed,
                span,
            });
            if !rest.is_empty() {
                add.push(Stmt::If {
                    test: Expr::bool(M::Load(Place::local(fits), span)),
                    then: rest,
                    or_else: Vec::new(),
                });
            }
            rest = add;
        }
        self.out.extend(rest);
    }

    /// Works out an argument that is only read, before the call that it is for.
    fn early(&mut self, arg: &tree::Expr<'db>) -> Expr<'db> {
        if arg.ty.is_scalar() {
            let value = self.scalar(arg);
            return self.once(value);
        }
        let pointer = self.local(Home::Pointer);
        self.borrow(pointer, arg, Borrow::Read);
        address(Place::local(pointer), arg.span)
    }

    fn copy(&mut self, from: &tree::Expr<'db>, to: Place<'db>, takes: bool) {
        let span = from.span;
        let (ty, pointer) = match self.nullable(from) {
            Some(pointer) => (from.ty.payload(self.db), Some(pointer)),
            None => (from.ty, None),
        };
        let place = match pointer {
            Some(pointer) => Place::local(pointer),
            None => self.place(from),
        };
        let tag = to.clone().skip(tag_offset(self.db, from.ty));
        let copy = self.copied(place, to, ty, takes, span);
        let Some(pointer) = pointer else {
            return self.out.push(copy);
        };
        self.out.push(Stmt::If {
            test: Expr::bool(M::NotNull(pointer)),
            then: vec![copy, set_tag(tag.clone(), true, span)],
            or_else: vec![set_tag(tag, false, span)],
        });
    }
}
