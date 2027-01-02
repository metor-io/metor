//! The typed tree: what a function does, with nothing left to find out.
//!
//! Every name is resolved, every expression has its type, and what source leaves
//! unsaid is written out, such as default arguments. The order of evaluation is
//! the order in the tree: parts run from left to right, before what they are
//! part of.
//!
//! Some expressions are places, which [`Expr::is_place`] tells. A place stands
//! for something that is in memory already. Where a value is wanted instead, it
//! is in a `Copy` or a `Move`, unless it is a scalar or an argument that is only
//! read.

use ruff_python_ast::name::Name;
use salsa::{Database, SalsaValue};
use smallvec::{SmallVec, smallvec};

use crate::syntax::Span;
use crate::types::{Float, Instance, Mode, Ty, signature};

/// A float, equal to another only if their bits are.
///
/// Salsa keeps what it made from a value that is equal to the last one. So `0.0`
/// and `-0.0` must differ, and a NaN must equal itself.
#[derive(Clone, Copy, Debug, SalsaValue)]
pub(crate) struct Real(pub f64);

impl PartialEq for Real {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CompareOp {
    /// How source writes it.
    pub(crate) fn symbol(self) -> &'static str {
        match self {
            CompareOp::Eq => "==",
            CompareOp::Ne => "!=",
            CompareOp::Lt => "<",
            CompareOp::Le => "<=",
            CompareOp::Gt => ">",
            CompareOp::Ge => ">=",
        }
    }

    /// Whether it needs one value to be less than another.
    pub(crate) fn is_order(self) -> bool {
        !matches!(self, CompareOp::Eq | CompareOp::Ne)
    }
}

/// A function's body.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Body<'db> {
    /// The parameters come first.
    pub vars: Vec<Var<'db>>,
    pub stmts: Vec<Stmt<'db>>,
}

/// A variable, which has one type wherever it is used.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Var<'db> {
    /// What source calls it, unless the checker made it.
    pub name: Option<Name>,
    pub ty: Ty<'db>,
    pub kind: VarKind,
    /// Whether something else can change it, so that it has to be in memory.
    pub is_lent: bool,
    /// Whether anything assigns to it, or to a part of it.
    pub is_set: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum VarKind {
    Param(Mode),
    Local,
    /// `name = borrow(x)` or `name = borrow_mut(x)`, which stands for something
    /// else.
    Borrow(Mode),
    /// What a `for` goes through, or the element that it is at. It stands for
    /// something else as well, but can only read it.
    Element,
}

/// A place in [`Body::vars`].
pub(crate) type VarId = usize;

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Stmt<'db> {
    /// Puts a value in a place.
    Set(Expr<'db>, Expr<'db>),
    /// Makes a [`VarKind::Borrow`] or a [`VarKind::Element`] stand for a place.
    Borrow(VarId, Expr<'db>),
    /// Works something out for what else it does, such as trap.
    Eval(Expr<'db>),
    /// Returns a value, or a place if the function lends its result.
    Return(Option<Expr<'db>>),
    If {
        test: Expr<'db>,
        then: Vec<Stmt<'db>>,
        or_else: Vec<Stmt<'db>>,
    },
    While {
        test: Expr<'db>,
        body: Vec<Stmt<'db>>,
        /// What runs after that, unless a `Break` ends it. One in here ends the
        /// loop around this one.
        or_else: Vec<Stmt<'db>>,
    },
    Break,
    Continue,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Expr<'db> {
    pub ty: Ty<'db>,
    pub span: Span,
    pub kind: ExprKind<'db>,
}

/// What to call, with each argument and which parameter it is for.
pub(crate) type Call<'db> = (Instance<'db>, Vec<(usize, Expr<'db>)>);

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum ExprKind<'db> {
    /// Fits its type. An enum's member is its number.
    Int(i128),
    /// Is a value of its type, even if that is `f32`.
    Float(Real),
    Bool(bool),
    /// A slice of these, which are a part of the program.
    Bytes(Vec<u8>),
    /// A type parameter that is a constant, as `N` or as the length of an array.
    /// None is left in the body of an instance.
    Const(Ty<'db>),

    /// A place.
    Var(VarId),
    /// A field of a class or a part of a tuple, which is a place if the whole is.
    Field(Box<Expr<'db>>, usize),
    /// What is in an optional that is known not to be `None`, or in a union that
    /// is known to be this class. It is a place if the whole is.
    Inside(Box<Expr<'db>>),

    /// What is in a place, which stays there.
    Copy(Box<Expr<'db>>),
    /// What is in a place, which nothing may use after this.
    Move(Box<Expr<'db>>),
    /// An optional that is `None`.
    None,
    /// An optional or a union that has this in it.
    Wrap(Box<Expr<'db>>),
    /// A class, a tuple, or an array, with a value for each field, in the order
    /// that they run in.
    Make(Vec<(usize, Expr<'db>)>),
    /// An array that is full of copies of a value.
    Repeat(Box<Expr<'db>>),
    /// How many elements the array or the slice that this is an index of has, less
    /// this many.
    FromEnd(u32),
    /// An f-string: text that starts as the first, and the calls that add each part,
    /// until one returns that it did not fit. They have no argument for `self`. All
    /// arguments run before that. If this has no value, the first is a place to change.
    Format(Box<Expr<'db>>, Vec<Call<'db>>),
    /// Whether an optional has something in it.
    IsSome(Box<Expr<'db>>),
    /// Whether a union is the class that is at this place in its type.
    IsClass(Box<Expr<'db>>, usize),

    /// Calls a function, with each argument and which parameter it is for. A
    /// call of an `__init__` makes a class, and has no argument for `self`. If
    /// the function lends its result, this is a place.
    Call(Instance<'db>, Vec<(usize, Expr<'db>)>),
    /// Of an integer it wraps.
    Neg(Box<Expr<'db>>),
    /// Changes every bit of an integer.
    Invert(Box<Expr<'db>>),
    Not(Box<Expr<'db>>),
    /// Both sides have the type of the whole.
    Binary(Op, Box<[Expr<'db>; 2]>),
    /// `a < b < c`, whose parts have one type. Each runs once, and only if all
    /// before it hold. There is at least one link, and only one if they are
    /// no scalars, which can also be places.
    Compare(Box<Expr<'db>>, Vec<(CompareOp, Expr<'db>)>),
    /// The first is the test, then what it is if that holds, and if not. So this is `and`
    /// and `or` too.
    If(Box<[Expr<'db>; 3]>),
    /// The member of an enum that has this number, or `None`.
    Member(Box<Expr<'db>>),
    /// The name of an enum's member, as a `str`.
    MemberName(Box<Expr<'db>>),
    /// A function that the checker makes of something in this one. That becomes a
    /// [`Make`](Self::Make) once all types are known.
    Lambda(Box<Lambda<'db>>),
    /// Converts a number, an enum, or a `bool` as Rust's `as` does.
    Convert(Box<Expr<'db>>),
    /// Reported already. No body that has one is lowered.
    Error,
}

/// What a function is made of.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Lambda<'db> {
    /// How errors name it.
    pub name: Name,
    pub params: Vec<VarId>,
    /// What it keeps, each with the variable that stands for it in `body`.
    pub captures: Vec<(VarId, Expr<'db>)>,
    pub body: Expr<'db>,
}

/// A function that the checker made. Its variables are its parameters, and then its
/// fields, which are what it keeps.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Made<'db> {
    /// The type parameters of the function that it is in, which are its own too.
    pub scope: Vec<Ty<'db>>,
    pub params: Vec<Ty<'db>>,
    pub fields: Vec<Ty<'db>>,
    pub returns: Ty<'db>,
    pub body: Expr<'db>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Op {
    /// Integers wrap.
    Add,
    Sub,
    Mul,
    /// For floats. MIR has it for signed integers too, where it rounds toward zero, and
    /// traps if it divides by zero. Nothing divides one by -1.
    Div,
    /// The rest are for integers only. Rounds down. Dividing by zero traps, and
    /// the lowest integer divided by -1 wraps. MIR has this and the next only for
    /// unsigned integers, as the prelude does the others with `Div`.
    FloorDiv,
    /// Has the sign of the divisor.
    Mod,
    And,
    Or,
    Xor,
    /// Both shift by the amount modulo the width.
    Shl,
    /// Keeps the sign.
    Shr,
}

impl Op {
    /// How source writes it.
    pub(crate) fn symbol(self) -> &'static str {
        match self {
            Op::Add => "+",
            Op::Sub => "-",
            Op::Mul => "*",
            Op::Div => "/",
            Op::FloorDiv => "//",
            Op::Mod => "%",
            Op::And => "&",
            Op::Or => "|",
            Op::Xor => "^",
            Op::Shl => "<<",
            Op::Shr => ">>",
        }
    }
}

impl<'db> Body<'db> {
    /// This body with one of `types` instead of each type parameter.
    pub(crate) fn replace(&self, db: &'db dyn Database, types: &[Ty<'db>]) -> Self {
        let mut body = self.clone();
        for var in &mut body.vars {
            var.ty = var.ty.replace(db, types);
        }
        for e in exprs_mut(&mut body.stmts) {
            e.replace(db, types);
        }
        body
    }
}

/// The expressions that are in statements, but not those in others, in the order
/// that source has them in.
pub(crate) fn exprs_mut<'a, 'db>(stmts: &'a mut [Stmt<'db>]) -> Vec<&'a mut Expr<'db>> {
    let mut all = Vec::new();
    for stmt in stmts {
        match stmt {
            Stmt::Set(place, value) => all.extend([place, value]),
            Stmt::Borrow(_, e) | Stmt::Eval(e) | Stmt::Return(Some(e)) => all.push(e),
            Stmt::If {
                test,
                then,
                or_else,
            } => {
                all.push(test);
                all.extend(exprs_mut(then));
                all.extend(exprs_mut(or_else));
            }
            Stmt::While {
                test,
                body,
                or_else,
            } => {
                all.push(test);
                all.extend(exprs_mut(body));
                all.extend(exprs_mut(or_else));
            }
            Stmt::Return(None) | Stmt::Break | Stmt::Continue => {}
        }
    }
    all
}

impl<'db> ExprKind<'db> {
    /// What a constant in a type is as a value, if it is known.
    pub(crate) fn constant(db: &'db dyn Database, ty: Ty<'db>) -> Self {
        match ty {
            Ty::Const(of) if of.ty(db) == Ty::Bool => ExprKind::Bool(of.value(db) != 0),
            Ty::Const(of) => ExprKind::Int(of.value(db)),
            ty => ExprKind::Const(ty),
        }
    }

    /// What a literal is, now that it is known to be a `ty`.
    pub(crate) fn literal(self, ty: Ty<'db>) -> Self {
        let value = match (&self, ty) {
            // Not through `f64`, which would round twice.
            (ExprKind::Int(value), Ty::Float(Float::F32)) => f64::from(*value as f32),
            (ExprKind::Int(value), Ty::Float(Float::F64)) => *value as f64,
            (ExprKind::Float(value), Ty::Float(float)) => float.round(value.0),
            _ => return self,
        };
        ExprKind::Float(Real(value))
    }
}

impl<'db> Expr<'db> {
    /// `a and b`, or else `a or b`.
    pub(crate) fn logic(is_and: bool, a: Self, b: Self, span: Span) -> Self {
        let known = Expr::new(Ty::Bool, span, ExprKind::Bool(!is_and));
        let parts = if is_and { [a, b, known] } else { [a, known, b] };
        Expr::new(Ty::Bool, span, ExprKind::If(Box::new(parts)))
    }

    pub(crate) fn new(ty: Ty<'db>, span: Span, kind: ExprKind<'db>) -> Self {
        Expr { ty, span, kind }
    }

    /// The parts of it, in the order that they run in. Those of a function that it makes
    /// do not run here.
    pub(crate) fn parts(&self) -> SmallVec<[&Expr<'db>; 3]> {
        match &self.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Bytes(_)
            | ExprKind::Const(_)
            | ExprKind::Var(_)
            | ExprKind::FromEnd(_)
            | ExprKind::None
            | ExprKind::Error => SmallVec::new(),
            ExprKind::Field(a, _)
            | ExprKind::Inside(a)
            | ExprKind::Copy(a)
            | ExprKind::Move(a)
            | ExprKind::Wrap(a)
            | ExprKind::Repeat(a)
            | ExprKind::IsSome(a)
            | ExprKind::IsClass(a, _)
            | ExprKind::Neg(a)
            | ExprKind::Invert(a)
            | ExprKind::Not(a)
            | ExprKind::Member(a)
            | ExprKind::MemberName(a)
            | ExprKind::Convert(a) => smallvec![&**a],
            ExprKind::Binary(_, sides) => sides.iter().collect(),
            ExprKind::Call(_, all) | ExprKind::Make(all) => all.iter().map(|(_, e)| e).collect(),
            ExprKind::Compare(first, links) => {
                let rest = links.iter().map(|(_, e)| e);
                std::iter::once(&**first).chain(rest).collect()
            }
            ExprKind::If(parts) => parts.iter().collect(),
            ExprKind::Lambda(lambda) => lambda.captures.iter().map(|(_, e)| e).collect(),
            ExprKind::Format(first, calls) => {
                let args = calls.iter().flat_map(|(_, args)| args).map(|(_, e)| e);
                args.chain([&**first]).collect()
            }
        }
    }

    /// The [`parts`](Self::parts), to change them.
    pub(crate) fn parts_mut(&mut self) -> SmallVec<[&mut Expr<'db>; 3]> {
        match &mut self.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Bytes(_)
            | ExprKind::Const(_)
            | ExprKind::Var(_)
            | ExprKind::FromEnd(_)
            | ExprKind::None
            | ExprKind::Error => SmallVec::new(),
            ExprKind::Field(a, _)
            | ExprKind::Inside(a)
            | ExprKind::Copy(a)
            | ExprKind::Move(a)
            | ExprKind::Wrap(a)
            | ExprKind::Repeat(a)
            | ExprKind::IsSome(a)
            | ExprKind::IsClass(a, _)
            | ExprKind::Neg(a)
            | ExprKind::Invert(a)
            | ExprKind::Not(a)
            | ExprKind::Member(a)
            | ExprKind::MemberName(a)
            | ExprKind::Convert(a) => smallvec![&mut **a],
            ExprKind::Binary(_, sides) => sides.iter_mut().collect(),
            ExprKind::Call(_, all) | ExprKind::Make(all) => {
                all.iter_mut().map(|(_, e)| e).collect()
            }
            ExprKind::Compare(first, links) => {
                let rest = links.iter_mut().map(|(_, e)| e);
                std::iter::once(&mut **first).chain(rest).collect()
            }
            ExprKind::If(parts) => parts.iter_mut().collect(),
            ExprKind::Lambda(lambda) => lambda.captures.iter_mut().map(|(_, e)| e).collect(),
            ExprKind::Format(first, calls) => {
                let args = calls.iter_mut().flat_map(|(_, args)| args);
                args.map(|(_, e)| e).chain([&mut **first]).collect()
            }
        }
    }

    fn replace(&mut self, db: &'db dyn Database, types: &[Ty<'db>]) {
        for part in self.parts_mut() {
            part.replace(db, types);
        }
        let ty = self.ty.replace(db, types);
        let kind = std::mem::replace(&mut self.kind, ExprKind::Error);
        let kind = match kind {
            ExprKind::Call(callee, args) => {
                let (callee, args) = concrete_call(db, callee.replace(db, types), args);
                ExprKind::Call(callee, args)
            }
            ExprKind::Format(first, mut calls) => {
                for (callee, _) in &mut calls {
                    *callee = callee.replace(db, types);
                }
                ExprKind::Format(first, calls)
            }
            ExprKind::Convert(inner) if inner.ty == ty => inner.kind,
            ExprKind::Const(of) => ExprKind::constant(db, of.replace(db, types)),
            kind => kind.literal(ty),
        };
        *self = Expr::new(ty, self.span, kind);
    }

    /// How many expressions there are in it, itself included.
    pub(crate) fn node_count(&self) -> usize {
        let parts = self.parts();
        1 + parts.into_iter().map(Expr::node_count).sum::<usize>()
    }

    /// What a place is part of: a variable, or what a call lends or makes.
    pub(crate) fn root(&self) -> &Expr<'db> {
        match &self.kind {
            ExprKind::Field(base, _) | ExprKind::Inside(base) => base.root(),
            _ => self,
        }
    }

    pub(crate) fn is_place(&self, db: &'db dyn Database) -> bool {
        match &self.root().kind {
            ExprKind::Var(_) => true,
            ExprKind::Call(callee, _) => signature(db, callee.def(db)).lends.is_some(),
            _ => false,
        }
    }

    /// Whether it is an `xs[a:b]`.
    pub(crate) fn is_range(&self, db: &'db dyn Database) -> bool {
        let ExprKind::Call(callee, _) = self.kind else {
            return false;
        };
        let method = callee.def(db).method(db);
        method.is_some_and(|(_, name)| name == "__slice__")
    }

    /// The method of an array or a slice that this calls, and with what. Lowering
    /// writes it in place, so it is no call after that.
    pub(crate) fn built_in(
        &self,
        db: &'db dyn Database,
    ) -> Option<(&'db str, &[(usize, Expr<'db>)])> {
        match &self.kind {
            ExprKind::Call(callee, args) => Some((callee.built_in(db)?, args)),
            _ => None,
        }
    }

    /// Whether it is an element of an array or a slice.
    pub(crate) fn is_element(&self, db: &'db dyn Database) -> bool {
        let method = self.built_in(db);
        matches!(method, Some(("__getitem__" | "__getitem_mut__", _)))
    }

    /// Whether it is, or is part of, an element of an array or a slice.
    pub(crate) fn has_index(&self, db: &'db dyn Database) -> bool {
        match &self.kind {
            ExprKind::Field(base, _) | ExprKind::Inside(base) => base.has_index(db),
            _ => self.is_element(db),
        }
    }

    /// Whether working it out calls a function.
    pub(crate) fn has_call(&self, db: &'db dyn Database) -> bool {
        let here = match self.kind {
            ExprKind::Call(..) => self.built_in(db).is_none(),
            ExprKind::Format(..) => true,
            _ => self.signed_division().is_some(),
        };
        here || self.parts().into_iter().any(|part| part.has_call(db))
    }

    /// The function of the prelude that divides signed integers, if this does.
    pub(crate) fn signed_division(&self) -> Option<&'static str> {
        match (&self.kind, self.ty) {
            (ExprKind::Binary(Op::FloorDiv, _), Ty::Int(int)) if int.is_signed() => {
                Some("_floor_div")
            }
            (ExprKind::Binary(Op::Mod, _), Ty::Int(int)) if int.is_signed() => Some("_floor_mod"),
            _ => None,
        }
    }

    /// Whether working it out can change a variable, or move what is in one. So
    /// whatever runs before it has to be read before it.
    pub(crate) fn has_effect(&self, db: &'db dyn Database) -> bool {
        let here = match &self.kind {
            ExprKind::Move(_) => true,
            ExprKind::Call(callee, _) if callee.built_in(db).is_none() => {
                signature(db, callee.def(db)).can_change()
            }
            _ => false,
        };
        here || self.parts().into_iter().any(|part| part.has_effect(db))
    }
}

/// What a call by a protocol calls, now that its class is known, and with what.
fn concrete_call<'db>(
    db: &'db dyn Database,
    declared: Instance<'db>,
    mut args: Vec<(usize, Expr<'db>)>,
) -> (Instance<'db>, Vec<(usize, Expr<'db>)>) {
    let callee = declared.concrete(db);
    if callee == declared {
        return (callee, args);
    }
    // A function has no `self`, and there is nothing in one, unless the checker made it.
    if callee.def(db).method(db).is_none() && !signature(db, callee.def(db)).has_self {
        args.retain(|(param, _)| *param != 0);
        for (param, _) in &mut args {
            *param -= 1;
        }
    }
    let params = &signature(db, callee.def(db)).params;
    for (param, arg) in &mut args {
        // The protocol only lends this.
        if params[*param].mode == Mode::Own && arg.is_place(db) && !arg.ty.is_scalar() {
            let lent = std::mem::replace(arg, Expr::new(Ty::Error, arg.span, ExprKind::Error));
            *arg = Expr::new(lent.ty, lent.span, ExprKind::Copy(Box::new(lent)));
        }
    }
    (callee, args)
}
