//! What a function does, in small steps that the backends and the interpreter
//! share.
//!
//! An expression only reads and calculates, though it can trap. A call is a
//! statement, so the order of calls is the order of statements. Control flow is
//! structured, as it is in WASM.
//!
//! A scalar is in a register, unless it is part of something. All else is in
//! memory, where statements build it in place. Whatever makes a pointer is a
//! [`Stmt::Borrow`], so [`flow`](crate::flow) sees all that could be used in
//! two ways at once.

use ruff_python_ast::name::Name;
use salsa::{Database, SalsaValue};
use smallvec::{SmallVec, smallvec};

use crate::syntax::Span;
pub(crate) use crate::tree::{CompareOp, Op, Real};
use crate::types::{Float, Instance, Int, Size, Ty, class, field_offset, size};

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Function<'db> {
    /// The parameters come first. If the result is in memory, then before those
    /// is a pointer to where it goes.
    pub locals: Vec<Local>,
    pub params: usize,
    pub result: Option<Scalar>,
    /// The class that this is the `__init__` of. The first parameter points to
    /// one that has nothing in it yet.
    pub init: Option<Instance<'db>>,
    pub body: Vec<Stmt<'db>>,
}

/// What `stmts` call, and where.
pub(crate) fn calls<'db>(stmts: &[Stmt<'db>]) -> Vec<(Instance<'db>, Span)> {
    let mut found = Vec::new();
    for stmt in stmts {
        if let Stmt::Call { callee, span, .. } = stmt {
            found.push((*callee, *span));
        }
        found.extend(stmt.blocks().into_iter().flat_map(calls));
    }
    found
}

/// A place in [`Function::locals`].
pub(crate) type LocalId = usize;

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Local {
    pub home: Home,
    /// What source calls it. A temporary has no name.
    pub name: Option<Name>,
    /// Whether what it holds, or what it points to, ends with the call.
    pub owned: bool,
    /// Whether there is or could be a slice in what it holds, or in what it points
    /// to.
    pub has_slice: bool,
}

impl Local {
    pub(crate) fn is_pointer(&self) -> bool {
        self.home == Home::Pointer
    }

    /// Whether it has a value of the function's own, though that of a parameter is
    /// elsewhere.
    pub(crate) fn is_own(&self) -> bool {
        !self.is_pointer() || self.owned && self.name.is_some()
    }

    /// Whether it can borrow anything.
    pub(crate) fn borrows(&self) -> bool {
        self.is_pointer() || self.has_slice
    }
}

/// Where a local is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Home {
    Register(Scalar),
    /// In a register, as the address of a value that is elsewhere. A place in
    /// this local is a place in that value.
    Pointer,
    Memory(Size),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Scalar {
    Int(Int),
    Float(Float),
    Bool,
    Address,
}

/// A type, and which of its fields. An element whose index is not known has
/// none.
type FieldOf<'db> = (Ty<'db>, Option<usize>);

/// Where a value, or a part of one, is.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Place<'db> {
    pub local: LocalId,
    /// Which part it is, as the fields that lead to it and what each is of.
    pub fields: SmallVec<[FieldOf<'db>; 1]>,
    /// How many bytes into the value it starts, without what `indices` add.
    pub offset: u32,
    /// Registers that each have an index, and how many bytes one of those is.
    pub indices: SmallVec<[(LocalId, u32); 1]>,
}

impl<'db> Place<'db> {
    pub(crate) fn local(local: LocalId) -> Self {
        Place {
            local,
            fields: SmallVec::new(),
            offset: 0,
            indices: SmallVec::new(),
        }
    }

    pub(crate) fn field(mut self, db: &'db dyn Database, of: Ty<'db>, field: usize) -> Self {
        self.fields.push((of, Some(field)));
        // One that is too large is an error elsewhere.
        self.offset = self.offset.saturating_add(field_offset(db, of, field));
        self
    }

    /// The element of an array, or of what a slice views, whose index is in the register `index`.
    pub(crate) fn element(mut self, db: &'db dyn Database, of: Ty<'db>, index: LocalId) -> Self {
        self.fields.push((of, None));
        let stride = size(db, of.inside(db)[0]).size;
        self.indices.push((index, stride));
        self
    }

    /// The place `offset` bytes on, which is still the same part.
    pub(crate) fn skip(mut self, offset: u32) -> Self {
        self.offset = self.offset.saturating_add(offset);
        self
    }

    /// Whether one of them is, or could be, all or part of the other.
    pub(crate) fn overlaps(&self, other: &Place<'db>) -> bool {
        let both = self.fields.iter().zip(&other.fields);
        self.local == other.local && both.into_iter().all(may_match)
    }

    /// How source writes it, if its local has a name.
    pub(crate) fn show(&self, db: &'db dyn Database, locals: &[Local]) -> Option<String> {
        let mut text = locals[self.local].name.as_ref()?.to_string();
        for (of, field) in &self.fields {
            text += &match (of, field) {
                (Ty::Class(of), Some(field)) => {
                    format!(".{}", class(db, of.def(db)).fields[*field].name)
                }
                (_, Some(field)) => format!("[{field}]"),
                (_, None) => "[..]".into(),
            };
        }
        Some(text)
    }
}

/// Whether two fields can be the same one.
fn may_match((a, b): (&FieldOf<'_>, &FieldOf<'_>)) -> bool {
    a.0 == b.0 && (a.1 == b.1 || a.1.is_none() || b.1.is_none())
}

/// What a pointer is for.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Borrow {
    Read,
    Change,
    /// To hand the value over to the function of this name.
    Take(Name),
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Stmt<'db> {
    /// Puts a scalar in a place.
    Set(Place<'db>, Expr<'db>, Span),
    /// Forgets what is in a place of this size. What comes next fills it.
    New(Place<'db>, u32, Span),
    /// Copies a value of this type, or as many as `count` says if there is one,
    /// which can overlap. If it `takes` it, nothing uses it where it was again.
    Copy {
        to: Place<'db>,
        from: Place<'db>,
        ty: Ty<'db>,
        size: u32,
        count: Option<LocalId>,
        takes: bool,
        span: Span,
    },
    /// Points a local to a place of this size.
    Borrow {
        to: LocalId,
        place: Place<'db>,
        size: u32,
        how: Borrow,
        span: Span,
    },
    /// Points a local to where the address at a place says, which is in a slice.
    Open(LocalId, Place<'db>, Span),
    /// Traps unless this holds.
    Check(Expr<'db>),
    /// Points a local to nothing, for an optional argument.
    Null(LocalId),
    /// Calls a function with one argument for each of [`Function::params`]. If
    /// it has a result, that goes in `to`, which may point into whatever the
    /// function can change.
    Call {
        to: Option<LocalId>,
        callee: Instance<'db>,
        args: Vec<Expr<'db>>,
        span: Span,
    },
    If {
        test: Expr<'db>,
        then: Vec<Stmt<'db>>,
        or_else: Vec<Stmt<'db>>,
    },
    /// Runs until a `Break` or a `Return`.
    Loop(Vec<Stmt<'db>>),
    /// Ends the loop around this, or the one that is as many loops further out.
    Break(u32),
    Continue(u32),
    Return(Option<Expr<'db>>, Span),
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Expr<'db> {
    pub ty: Scalar,
    pub kind: ExprKind<'db>,
}

/// These mean what they do in [`crate::tree`].
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum ExprKind<'db> {
    Int(i128),
    Float(Real),
    Bool(bool),
    /// Where these bytes are, which are a part of the program.
    Bytes(Vec<u8>),
    /// Reads a scalar, for what source has at this span.
    Load(Place<'db>, Span),
    /// Where a place is, which has to be in what a [`Home::Pointer`] points to.
    Pointer(Place<'db>, Span),
    /// Whether a pointer points to anything.
    NotNull(LocalId),
    Neg(Box<Expr<'db>>),
    /// Rounds to the closest, and is NaN for less than 0.
    Sqrt(Box<Expr<'db>>),
    Not(Box<Expr<'db>>),
    Binary(Op, Box<[Expr<'db>; 2]>),
    Compare(CompareOp, Box<[Expr<'db>; 2]>),
    /// The first is the test. Only one of the others is worked out, so this is
    /// `and` and `or` too.
    If(Box<[Expr<'db>; 3]>),
    Convert(Box<Expr<'db>>),
}

impl<'db> Expr<'db> {
    pub(crate) fn new(ty: Scalar, kind: ExprKind<'db>) -> Self {
        Expr { ty, kind }
    }

    /// Whether it is a pointer itself, as an argument in memory is.
    pub(crate) fn is_pointer(&self) -> bool {
        matches!(self.kind, ExprKind::Pointer(..))
    }

    pub(crate) fn bool(kind: ExprKind<'db>) -> Self {
        Expr::new(Scalar::Bool, kind)
    }

    /// The parts of it, in the order that they run in.
    pub(crate) fn parts(&self) -> SmallVec<[&Expr<'db>; 3]> {
        match &self.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Bytes(_)
            | ExprKind::Load(..)
            | ExprKind::Pointer(..)
            | ExprKind::NotNull(_) => SmallVec::new(),
            ExprKind::Neg(a) | ExprKind::Sqrt(a) | ExprKind::Not(a) | ExprKind::Convert(a) => {
                smallvec![&**a]
            }
            ExprKind::Binary(_, sides) | ExprKind::Compare(_, sides) => sides.iter().collect(),
            ExprKind::If(parts) => parts.iter().collect(),
        }
    }

    /// The [`parts`](Self::parts), to change them.
    pub(crate) fn parts_mut(&mut self) -> SmallVec<[&mut Expr<'db>; 3]> {
        match &mut self.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Bytes(_)
            | ExprKind::Load(..)
            | ExprKind::Pointer(..)
            | ExprKind::NotNull(_) => SmallVec::new(),
            ExprKind::Neg(a) | ExprKind::Sqrt(a) | ExprKind::Not(a) | ExprKind::Convert(a) => {
                smallvec![&mut **a]
            }
            ExprKind::Binary(_, sides) | ExprKind::Compare(_, sides) => sides.iter_mut().collect(),
            ExprKind::If(parts) => parts.iter_mut().collect(),
        }
    }
}

impl<'db> Stmt<'db> {
    /// The expressions in it, but not those in its blocks.
    pub(crate) fn exprs(&self) -> &[Expr<'db>] {
        match self {
            Stmt::Set(_, e, _) | Stmt::Check(e) | Stmt::Return(Some(e), _) => {
                std::slice::from_ref(e)
            }
            Stmt::If { test, .. } => std::slice::from_ref(test),
            Stmt::Call { args, .. } => args,
            _ => &[],
        }
    }

    /// The places that it uses by itself, rather than in an expression.
    pub(crate) fn places(&self) -> SmallVec<[&Place<'db>; 2]> {
        match self {
            Stmt::Set(place, ..)
            | Stmt::New(place, ..)
            | Stmt::Borrow { place, .. }
            | Stmt::Open(_, place, _) => smallvec![place],
            Stmt::Copy { to, from, .. } => smallvec![to, from],
            _ => SmallVec::new(),
        }
    }

    /// The statements that it runs, perhaps not all or more than once.
    pub(crate) fn blocks(&self) -> SmallVec<[&[Stmt<'db>]; 2]> {
        match self {
            Stmt::If { then, or_else, .. } => smallvec![&then[..], &or_else[..]],
            Stmt::Loop(body) => smallvec![&body[..]],
            _ => SmallVec::new(),
        }
    }

    /// The [`blocks`](Self::blocks), to change them.
    pub(crate) fn blocks_mut(&mut self) -> SmallVec<[&mut Vec<Stmt<'db>>; 2]> {
        match self {
            Stmt::If { then, or_else, .. } => smallvec![then, or_else],
            Stmt::Loop(body) => smallvec![body],
            _ => SmallVec::new(),
        }
    }
}
