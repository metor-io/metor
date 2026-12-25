//! What a checked function does, with every address, conversion, and copy
//! written out.
//!
//! It is structured, because Python has no `goto` and WASM wants none. Types
//! are gone: only machine scalars, offsets, and sizes are left.

use salsa::SalsaValue;

use crate::db::Instance;
use crate::manifest::{Level, LogField};
use crate::syntax::{CompareOp, Span};
use crate::types::{Float, Int};

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub enum Scalar {
    Int(Int),
    Float(Float),
    Bool,
    /// As wide as the machine's pointers. In memory it takes 8 bytes anywhere,
    /// so that layouts do not depend on the machine.
    Address,
}

impl Scalar {
    pub const U32: Scalar = Scalar::Int(Int::U32);
    pub const I64: Scalar = Scalar::Int(Int::I64);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub enum Local {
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
pub struct Place {
    pub local: u32,
    pub offset: u32,
    pub indices: Vec<Index>,
}

impl Place {
    pub fn local(local: u32) -> Self {
        Place {
            local,
            offset: 0,
            indices: Vec::new(),
        }
    }

    pub fn at(&self, offset: u32) -> Self {
        Place {
            offset: self.offset.saturating_add(offset),
            ..self.clone()
        }
    }
}

/// An offset known only when running.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub struct Index {
    pub index: Expr,
    pub stride: u32,
    /// Traps unless `index` is below this. Absent if that is already known.
    pub len: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub struct Expr {
    pub ty: Scalar,
    pub kind: Box<ExprKind>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub enum ExprKind {
    Int(i128),
    Float(f64),
    Bool(bool),
    Load(Place),
    Address(Place),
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
pub enum Op {
    Add,
    Sub,
    Mul,
    /// Floats only.
    Div,
    /// Integers only. Rounds toward negative infinity.
    FloorDiv,
    /// Integers only. Takes the sign of the divisor.
    Mod,
    And,
    Or,
    Xor,
    /// Floats only. NaN if either side is.
    Min,
    /// Floats only. NaN if either side is.
    Max,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub enum Arg {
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
pub enum Callee<'db> {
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
pub struct Site {
    pub level: Level,
    pub message: String,
    pub fields: Vec<LogField>,
    pub size: u32,
    /// Relative to the definition it is in.
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub enum Stmt<'db> {
    Assign(Place, Expr),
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
}

/// A checked function.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub struct Function<'db> {
    /// The first `params` are the parameters. A function whose result lives in
    /// memory takes the address to write it to as its first.
    pub locals: Vec<Local>,
    pub params: usize,
    pub result: Option<Scalar>,
    pub body: Vec<Stmt<'db>>,
}
