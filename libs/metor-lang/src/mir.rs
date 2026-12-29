//! Structured mid-level IR (MIR) produced by lowering and consumed by the
//! WebAssembly backend, LLVM backend, and interpreter.
//!
//! Control flow is structured (`If`, `Loop`, `Break`, `Continue`, `Return`),
//! and source types are erased to machine scalars, byte offsets, and sizes.

use salsa::SalsaValue;

use crate::db::Instance;
use crate::manifest::{Level, LogField, LogValue};
use crate::syntax::{CompareOp, Real, Span};
use crate::types::{Float, Int};

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Scalar {
    Int(Int),
    Float(Float),
    Bool,
    /// Pointer-sized integer in registers; always stored as 8 bytes in memory
    /// so struct layouts are target-independent.
    Address,
}

impl Scalar {
    pub(crate) const U32: Scalar = Scalar::Int(Int::U32);
    pub(crate) const I64: Scalar = Scalar::Int(Int::I64);
    pub(crate) const USIZE: Scalar = Scalar::Int(Int::Usize);

    pub(crate) fn bits(self) -> u32 {
        match self {
            Scalar::Int(int) => int.bits(),
            Scalar::Float(float) => float.bits(),
            Scalar::Bool => 1,
            Scalar::Address => 64,
        }
    }

    /// Byte size in memory.
    pub(crate) fn bytes(self) -> u32 {
        self.bits().div_ceil(8)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Local {
    Scalar(Scalar),
    /// The address of something that lives elsewhere. Null means absent.
    Pointer,
    /// Bytes in this function's stack frame.
    Memory {
        size: u32,
        align: u32,
    },
}

/// A scalar local, or an address.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Place {
    pub local: u32,
    pub offset: u32,
    pub indices: Vec<Index>,
}

impl Place {
    pub(crate) fn local(local: u32) -> Self {
        Place {
            local,
            offset: 0,
            indices: Vec::new(),
        }
    }

    /// Returns a place shifted forward by `bytes` from `self`.
    pub(crate) fn offset_by(&self, bytes: u32) -> Self {
        Place {
            offset: self.offset.saturating_add(bytes),
            ..self.clone()
        }
    }

    /// Returns whether this place refers directly to the base of a local with
    /// no byte offset or dynamic indices.
    pub(crate) fn is_direct_local(&self) -> bool {
        self.offset == 0 && self.indices.is_empty()
    }
}

/// An offset known only when running.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Index {
    pub index: Expr,
    pub stride: u32,
    /// Traps unless `index` is below this. Absent if that is already known.
    pub len: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Expr {
    pub ty: Scalar,
    pub kind: Box<ExprKind>,
}

impl Expr {
    pub(crate) fn new(ty: Scalar, kind: ExprKind) -> Self {
        Expr {
            ty,
            kind: Box::new(kind),
        }
    }

    pub(crate) fn int(ty: Scalar, value: i128) -> Self {
        Expr::new(ty, ExprKind::Int(value))
    }

    pub(crate) fn usize(value: u32) -> Self {
        Expr::int(Scalar::USIZE, value.into())
    }

    pub(crate) fn float(ty: Scalar, value: f64) -> Self {
        Expr::new(ty, ExprKind::Float(Real(value)))
    }

    pub(crate) fn bool(value: bool) -> Self {
        Expr::new(Scalar::Bool, ExprKind::Bool(value))
    }

    pub(crate) fn load(ty: Scalar, place: Place) -> Self {
        Expr::new(ty, ExprKind::Load(place))
    }

    pub(crate) fn address(place: Place) -> Self {
        Expr::new(Scalar::Address, ExprKind::Address(place))
    }

    pub(crate) fn not_null(pointer: u32) -> Self {
        Expr::new(Scalar::Bool, ExprKind::NotNull(pointer))
    }

    /// Constructs a binary expression whose result type matches `a.ty`.
    pub(crate) fn binary(op: Op, a: Expr, b: Expr) -> Self {
        Expr::new(a.ty, ExprKind::Binary(op, a, b))
    }

    pub(crate) fn compare(op: CompareOp, a: Expr, b: Expr) -> Self {
        Expr::new(Scalar::Bool, ExprKind::Compare(op, a, b))
    }

    pub(crate) fn and(a: Expr, b: Expr) -> Self {
        Expr::new(Scalar::Bool, ExprKind::And(a, b))
    }

    pub(crate) fn or(a: Expr, b: Expr) -> Self {
        Expr::new(Scalar::Bool, ExprKind::Or(a, b))
    }

    /// The opposite of `value`, which undoes another `not`.
    pub(crate) fn not(value: Expr) -> Self {
        match *value.kind {
            ExprKind::Not(inner) => inner,
            ExprKind::Bool(value) => Expr::bool(!value),
            _ => Expr::new(Scalar::Bool, ExprKind::Not(value)),
        }
    }

    /// `then` if `test` holds, or else `orelse`.
    pub(crate) fn select(test: Expr, then: Expr, orelse: Expr) -> Self {
        Expr::new(then.ty, ExprKind::If(test, then, orelse))
    }

    pub(crate) fn convert(to: Scalar, value: Expr) -> Self {
        Expr::new(to, ExprKind::Convert(value))
    }
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum ExprKind {
    Int(i128),
    Float(Real),
    Bool(bool),
    Load(Place),
    Address(Place),
    /// The address of these bytes, which nothing can change. There is at least
    /// one.
    Data(Vec<u8>),
    /// Whether a pointer local is not null.
    NotNull(u32),
    Neg(Expr),
    Not(Expr),
    /// Integer arithmetic wraps. Dividing by zero traps.
    Binary(Op, Expr, Expr),
    Compare(CompareOp, Expr, Expr),
    And(Expr, Expr),
    Or(Expr, Expr),
    If(Expr, Expr, Expr),
    /// Converts as Rust's `as` does: integers keep their low bits, and floats
    /// clamp to the integer's limits, with NaN becoming 0.
    Convert(Expr),
    Sqrt(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Op {
    Add,
    Sub,
    Mul,
    /// Floats only.
    Div,
    /// Integers only. Rounds toward negative infinity; traps on zero divisor
    /// and wraps `INT_MIN // -1` to `INT_MIN`.
    FloorDiv,
    /// Integers only. Result takes the sign of the divisor; traps on zero
    /// divisor and returns `0` for `INT_MIN % -1`.
    Mod,
    And,
    Or,
    Xor,
    /// Integers only. Both use the amount modulo the width.
    Shl,
    /// Keeps the sign of a signed integer.
    Shr,
    /// Floats only. NaN if either side is.
    Min,
    /// Floats only. NaN if either side is.
    Max,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Arg {
    Value(Expr),
    Address(Place),
    /// The address of an optional's payload, or null when its tag is 0.
    Optional {
        place: Place,
        tag: u32,
    },
    /// Passes a pointer local on, null or not.
    Pointer(u32),
    Null,
    /// The index a host knows this by.
    Site(Site),
}

/// What a call calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Callee<'db> {
    Def(Instance<'db>),
    /// By index.
    External {
        library: u32,
        function: u32,
    },
    /// `(site, size) -> address`. Starts a log record of `size` bytes, returning
    /// its address, or null if there is no room.
    Record,
}

/// A call that logs.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Site {
    pub level: Level,
    pub message: LogValue,
    pub fields: Vec<LogField>,
    pub size: u32,
    /// Relative to the definition it is in.
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Stmt<'db> {
    Assign(Place, Expr),
    /// Copies `size` bytes from `from` to `to`. The regions must either be
    /// identical (`to == from`) or completely non-overlapping; use
    /// [`Stmt::Move`] when regions may partially overlap.
    Copy {
        to: Place,
        from: Place,
        size: u32,
    },
    Zero {
        at: Place,
        size: u32,
    },
    /// Copies as many bytes as `size` says. They may overlap.
    Move {
        to: Place,
        from: Place,
        size: Expr,
    },
    /// Sets a pointer local to an address.
    Point {
        to: u32,
        address: Expr,
    },
    /// Traps unless this is true.
    Assert(Expr),
    /// Calls `callee`, which leaves its result in `to`.
    Call {
        to: Option<Place>,
        callee: Callee<'db>,
        args: Vec<Arg>,
    },
    If {
        test: Expr,
        then: Vec<Stmt<'db>>,
        orelse: Vec<Stmt<'db>>,
    },
    Loop(Vec<Stmt<'db>>),
    Break,
    Continue,
    Return(Option<Expr>),
    /// Only for [`verify`](crate::verify). It compiles to nothing.
    Note(Note),
}

/// What the borrow checker promises, for checking that it is so.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) enum Note {
    /// The pointer local `view` now borrows as many elements, each `stride`
    /// bytes long, as the local after it says.
    View { view: u32, stride: u32 },
    /// The pointer local `to` now borrows this many bytes. Only what goes
    /// through it reads or writes them, for as long as it is used.
    Exclusive { to: u32, size: u32 },
    /// All of these bytes count as changed, even those that are not.
    Changed { at: Place, size: u32 },
    /// These bytes moved away, so nothing reads them again.
    Moved { at: Place, size: u32 },
}

/// What a function may do through a parameter while it runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Borrow {
    /// It is a scalar, or an address that a host vouches for.
    None,
    /// Read this many bytes, which nothing changes meanwhile.
    Shared(u32),
    /// Read and write them, which nothing else does meanwhile.
    Exclusive(u32),
    /// The same, but they hold nothing yet.
    Out(u32),
    /// The same as `Exclusive`, and nothing reads them afterwards.
    Owned(u32),
    /// Read elements of this size. The next parameter says how many.
    View(u32),
}

/// A lowered function body in MIR.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Function<'db> {
    /// The first `param_count` locals are the parameters. A function whose
    /// result lives in memory takes its output address as local 0.
    pub locals: Vec<Local>,
    pub param_count: usize,
    /// Borrow contract for each parameter (length equals `param_count`).
    pub borrows: Vec<Borrow>,
    pub result: Option<Scalar>,
    pub body: Vec<Stmt<'db>>,
}
