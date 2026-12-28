//! Types, their C layout, and what a definition's head declares.

use salsa::{Database, SalsaValue};

use crate::db::{Def, GenericArg, Instance, Project, SourceFile, resolve};
use crate::manifest::QUEUE_SIZE;
use crate::mir::Scalar;
use crate::syntax::{BinaryOp, Bound, ClassKind, Error, Expr, ExprKind, Head, Receiver, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub enum Int {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    /// 32 bits wide on WASM.
    Usize,
}

impl Int {
    pub fn bits(self) -> u32 {
        match self {
            Int::I8 | Int::U8 => 8,
            Int::I16 | Int::U16 => 16,
            Int::I32 | Int::U32 | Int::Usize => 32,
            Int::I64 | Int::U64 => 64,
        }
    }

    pub fn signed(self) -> bool {
        matches!(self, Int::I8 | Int::I16 | Int::I32 | Int::I64)
    }

    /// The unsigned integer of the same width.
    pub(crate) fn unsigned(self) -> Int {
        match self {
            Int::I8 => Int::U8,
            Int::I16 => Int::U16,
            Int::I32 => Int::U32,
            Int::I64 => Int::U64,
            int => int,
        }
    }

    pub fn contains(self, value: i128) -> bool {
        let bits = self.bits();
        let (min, max) = if self.signed() {
            (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
        } else {
            (0, (1 << bits) - 1)
        };
        (min..=max).contains(&value)
    }

    fn name(self) -> &'static str {
        match self {
            Int::I8 => "i8",
            Int::I16 => "i16",
            Int::I32 => "i32",
            Int::I64 => "i64",
            Int::U8 => "u8",
            Int::U16 => "u16",
            Int::U32 => "u32",
            Int::U64 => "u64",
            Int::Usize => "usize",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub enum Float {
    F32,
    F64,
}

/// A compile-time dimension: either a concrete positive length or a symbolic
/// generic size parameter used while checking a generic function body.
#[derive(Clone, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Dim {
    Known(u32),
    Param(String),
}

impl Dim {
    pub(crate) fn known(&self) -> Option<u32> {
        match self {
            Dim::Known(n) => Some(*n),
            Dim::Param(_) => None,
        }
    }

    pub(crate) fn display(&self) -> String {
        match self {
            Dim::Known(n) => format!("Literal[{n}]"),
            Dim::Param(name) => name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Ty<'db> {
    Int(Int),
    Float(Float),
    Bool,
    /// Microseconds since the epoch.
    Timestamp,
    /// Microseconds.
    Duration,
    /// The type of `None`, and of a function that returns nothing.
    None,
    /// Elements, and at least one dimension, stored in row-major order.
    Array(Box<Ty<'db>>, Vec<Dim>),
    Option(Box<Ty<'db>>),
    /// A length followed by storage for up to `Dim` elements.
    FixedList(Box<Ty<'db>>, Dim),
    Tuple(Vec<Ty<'db>>),
    /// Room for the frames that a system publishes in one step: how many there
    /// are, how many did not fit, and then up to `Dim` of them.
    Output(Box<Ty<'db>>, Dim),
    /// The samples of an input that a system has not read: the address of the
    /// first, how many there are, and how many of those it has read since.
    Input(Box<Ty<'db>>),
    /// One of several classes.
    Union(Vec<Ty<'db>>),
    /// A borrowed view of any number of elements. It can only be a parameter,
    /// a local, or a result.
    Slice(Box<Ty<'db>>),
    /// A borrowed view of UTF-8.
    Str,
    /// UTF-8 in this many bytes, the last of which is a NUL, and so is all
    /// after the text. A frame from Rust can break this, so what is not text
    /// ends it when it is read.
    FrameStr(Dim),
    Struct(Def<'db>),
    Enum(Def<'db>),
    /// A type parameter, while checking the generic function it belongs to.
    Param(String),
    /// Already reported. Compatible with everything.
    Error,
}

pub(crate) const F64: Ty<'static> = Ty::Float(Float::F64);

impl<'db> Ty<'db> {
    /// Whether a value fits a machine register, rather than living in memory.
    pub(crate) fn is_scalar(&self) -> bool {
        use Ty::{Bool, Duration, Enum, Float, Int, Timestamp};
        matches!(
            self,
            Int(_) | Float(_) | Bool | Timestamp | Duration | Enum(_)
        )
    }

    /// How a machine holds it, if it is a scalar.
    pub(crate) fn scalar(&self, db: &'db dyn Database) -> Option<Scalar> {
        Some(match self {
            Ty::Int(int) => Scalar::Int(*int),
            Ty::Float(float) => Scalar::Float(*float),
            Ty::Bool => Scalar::Bool,
            Ty::Timestamp | Ty::Duration => Scalar::I64,
            Ty::Enum(def) => Scalar::Int(class(db, *def).repr()),
            _ => return None,
        })
    }

    /// Whether it is only an address and a length, which borrow something.
    pub(crate) fn is_view(&self) -> bool {
        matches!(self, Ty::Slice(_) | Ty::Str)
    }

    pub(crate) fn is_text(&self) -> bool {
        matches!(self, Ty::Str | Ty::FrameStr(_))
    }

    pub(crate) fn is_number(&self) -> bool {
        matches!(self, Ty::Int(_) | Ty::Float(_))
    }

    /// The element type and dimensions of an array of numbers, which is what
    /// arithmetic works on.
    pub(crate) fn numbers(&self) -> Option<(&Ty<'db>, &[Dim])> {
        match self {
            Ty::Array(element, dims) if element.is_number() => Some((element, dims)),
            _ => None,
        }
    }

    /// What `a[i]` is, for an array of these: an element, or a row.
    pub(crate) fn row(element: &Ty<'db>, dims: &[Dim]) -> Ty<'db> {
        match dims {
            [] | [_] => element.clone(),
            [_, rest @ ..] => Ty::Array(Box::new(element.clone()), rest.to_vec()),
        }
    }

    pub(crate) fn is_copy(&self, db: &'db dyn Database) -> bool {
        match self {
            Ty::Struct(def) => class(db, *def).copy,
            Ty::Array(element, _) | Ty::Option(element) => element.is_copy(db),
            Ty::Tuple(all) | Ty::Union(all) => all.iter().all(|ty| ty.is_copy(db)),
            Ty::FixedList(..) | Ty::Output(..) | Ty::Input(_) | Ty::Param(_) => false,
            _ => true,
        }
    }

    pub(crate) fn display(&self, db: &'db dyn Database) -> String {
        let float = |f: &Float| match f {
            Float::F32 => "f32",
            Float::F64 => "f64",
        };
        match self {
            Ty::Int(int) => int.name().into(),
            Ty::Float(f) => float(f).into(),
            Ty::Bool => "bool".into(),
            Ty::Timestamp => "Timestamp".into(),
            Ty::Duration => "Duration".into(),
            Ty::None => "None".into(),
            Ty::Array(element, dims) => match (&**element, &dims[..]) {
                (Ty::Float(Float::F64), [Dim::Known(3)]) => "Vec3".into(),
                (Ty::Float(Float::F64), [Dim::Known(3), Dim::Known(3)]) => "Mat3".into(),
                (Ty::Float(Float::F64), [Dim::Known(6), Dim::Known(6)]) => "Mat6".into(),
                _ => {
                    let dims: Vec<_> = dims.iter().map(Dim::display).collect();
                    format!("Array[{}, {}]", element.display(db), dims.join(", "))
                }
            },
            Ty::FixedList(element, n) => {
                format!("FixedList[{}, {}]", element.display(db), n.display())
            }
            Ty::Output(frame, Dim::Known(1)) => format!("Output[{}]", frame.display(db)),
            Ty::Output(frame, n) => format!("Output[{}, {}]", frame.display(db), n.display()),
            Ty::Input(frame) => format!("Input[{}]", frame.display(db)),
            Ty::Slice(element) => format!("Slice[{}]", element.display(db)),
            Ty::Str => "str".into(),
            Ty::FrameStr(n) => format!("FrameStr[{}]", n.display()),
            Ty::Tuple(all) => {
                let all: Vec<_> = all.iter().map(|ty| ty.display(db)).collect();
                format!("tuple[{}]", all.join(", "))
            }
            Ty::Union(all) => {
                let all: Vec<_> = all.iter().map(|ty| ty.display(db)).collect();
                all.join(" | ")
            }
            Ty::Option(inner) => format!("{} | None", inner.display(db)),
            Ty::Struct(def) | Ty::Enum(def) => def.name(db).into(),
            Ty::Param(name) => name.clone(),
            Ty::Error => "?".into(),
        }
    }
}

/// What a system's first parameter declares.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Ctx<'db> {
    pub name: String,
    pub state: Option<Def<'db>>,
    /// Declared `Mut[Ctx[..]]`.
    pub mutable: bool,
}

/// How a function takes a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Mode {
    /// Read-only. A copy if the type is `Copy`, or else a borrow.
    Read,
    /// A read-only borrow of `self`, whatever its type.
    Borrow,
    Mut,
    Own,
    /// `self` in `__init__`.
    Init,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Param<'db> {
    pub name: String,
    pub span: Span,
    pub ty: Ty<'db>,
    pub mode: Mode,
    pub default: Option<Expr>,
    pub positional_only: bool,
    pub keyword_only: bool,
}

impl<'db> Param<'db> {
    /// Whether a view the function returns could look into this argument.
    pub(crate) fn is_borrow(&self, db: &'db dyn Database) -> bool {
        match self.mode {
            Mode::Read => !self.ty.is_copy(db) || self.ty.is_view(),
            Mode::Borrow | Mode::Mut => true,
            Mode::Own | Mode::Init => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Signature<'db> {
    pub ctx: Option<Ctx<'db>>,
    pub params: Vec<Param<'db>>,
    pub returns: Ty<'db>,
    pub errors: Vec<Error>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Field<'db> {
    pub name: String,
    pub span: Span,
    pub ty: Ty<'db>,
    /// Evaluated in the file that defines the class.
    pub default: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Class<'db> {
    pub kind: ClassKind,
    pub copy: bool,
    pub fields: Vec<Field<'db>>,
    /// An enum's members and values.
    pub members: Vec<(String, i128)>,
    pub errors: Vec<Error>,
}

impl<'db> Class<'db> {
    pub(crate) fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|field| field.name == name)
    }

    /// The smallest unsigned integer that holds every member.
    pub(crate) fn repr(&self) -> Int {
        let max = self.members.iter().map(|(_, value)| *value).max();
        let fits = |int: &Int| int.contains(max.unwrap_or(0));
        let sizes = [Int::U8, Int::U16, Int::U32];
        sizes.into_iter().find(fits).unwrap_or(Int::U64)
    }
}

/// Maximum element count for a single array or list.
pub(crate) const MAX_LEN: u32 = 1 << 16;

/// How many elements an array with these dimensions has, or `None` if one is
/// symbolic.
pub(crate) fn count(dims: &[Dim]) -> Option<u32> {
    dims.iter()
        .try_fold(1_u32, |n, dim| Some(n.saturating_mul(dim.known()?)))
}

/// Reads the types a definition's head names, collecting what is wrong.
struct Reader<'a, 'db> {
    db: &'db dyn Database,
    file: SourceFile,
    errors: Vec<Error>,
    /// Aliases being read, to catch one that names itself.
    aliases: Vec<Def<'db>>,
    /// Whether one did, which reading it elsewhere would otherwise hide.
    circular: bool,
    /// The type parameters in scope.
    generics: &'a [(String, GenericArg<'db>)],
}

/// Reads the type `expr` names in `file`.
pub(crate) fn read_type<'db>(
    db: &'db dyn Database,
    file: SourceFile,
    generics: &[(String, GenericArg<'db>)],
    expr: &Expr,
    errors: &mut Vec<Error>,
) -> Ty<'db> {
    let mut reader = Reader {
        db,
        file,
        errors: std::mem::take(errors),
        aliases: Vec::new(),
        circular: false,
        generics,
    };
    let ty = reader.ty(expr);
    *errors = reader.errors;
    ty
}

impl<'db> Reader<'_, 'db> {
    fn error(&mut self, span: Span, message: impl Into<String>) -> Ty<'db> {
        self.errors.push(Error {
            span,
            message: message.into(),
        });
        Ty::Error
    }

    fn ty(&mut self, expr: &Expr) -> Ty<'db> {
        match &expr.kind {
            ExprKind::Name(name) => self.named(expr.span, name),
            ExprKind::Binary(BinaryOp::BitOr, left, right) => {
                let (left, right) = (self.stored(left), self.stored(right));
                self.union(left, right, expr.span)
            }
            ExprKind::None => Ty::None,
            ExprKind::Index(base, args) => self.generic(expr.span, base, args),
            ExprKind::Error => Ty::Error,
            _ => self.error(expr.span, "expected a type"),
        }
    }

    /// Reads a type that something else holds, so it cannot be a view.
    fn stored(&mut self, expr: &Expr) -> Ty<'db> {
        match self.ty(expr) {
            ty if ty.is_view() => {
                self.error(expr.span, "only a parameter, local, or result can borrow")
            }
            ty => ty,
        }
    }

    fn union(&mut self, left: Ty<'db>, right: Ty<'db>, span: Span) -> Ty<'db> {
        let mut none = 0;
        let mut all: Vec<Ty<'db>> = Vec::new();
        for ty in [left, right] {
            let ty = match ty {
                Ty::Error => return Ty::Error,
                Ty::Option(inner) => {
                    none += 1;
                    *inner
                }
                ty => ty,
            };
            match ty {
                Ty::None => none += 1,
                Ty::Union(more) => all.extend(more),
                ty => all.push(ty),
            }
        }
        if none > 1 {
            return self.error(span, "`None` appears twice");
        }
        for (i, ty) in all.iter().enumerate() {
            if all[..i].contains(ty) {
                let message = format!("`{}` appears twice", ty.display(self.db));
                return self.error(span, message);
            }
        }
        let inner = match &all[..] {
            [_] => all.remove(0),
            _ if all.len() > 255 => return self.error(span, "a union holds at most 255 classes"),
            _ if all.iter().all(|ty| matches!(ty, Ty::Struct(_))) => Ty::Union(all),
            _ => {
                let message = "a union holds classes, or any one type and `None`";
                return self.error(span, message);
            }
        };
        if none == 1 {
            Ty::Option(Box::new(inner))
        } else {
            inner
        }
    }

    /// Reads an alias's type where the alias is, which reports its own errors.
    fn alias<T>(
        &mut self,
        def: Def<'db>,
        read: impl FnOnce(&mut Self, &'db Expr) -> T,
    ) -> Option<T> {
        let Head::Alias(expr) = def.head(self.db) else {
            return None;
        };
        if self.aliases.contains(&def) {
            self.circular = true;
            return None;
        }
        self.aliases.push(def);
        let outer = std::mem::replace(&mut self.file, def.file(self.db));
        let generics = std::mem::take(&mut self.generics);
        let errors = self.errors.len();
        let result = read(self, expr);
        self.generics = generics;
        self.errors.truncate(errors);
        self.file = outer;
        self.aliases.pop();
        Some(result)
    }

    fn generic_arg(&self, name: &str) -> Option<&GenericArg<'db>> {
        let mut all = self.generics.iter();
        all.find(|(param, _)| param == name).map(|(_, arg)| arg)
    }

    fn named(&mut self, span: Span, name: &str) -> Ty<'db> {
        match self.generic_arg(name) {
            Some(GenericArg::Type(ty)) => return ty.clone(),
            Some(GenericArg::Size(_)) => {
                return self.error(span, format!("`{name}` is a size, not a type"));
            }
            None => {}
        }
        if let Some(def) = resolve(self.db, self.file, name.to_string()) {
            if let Head::Alias(expr) = def.head(self.db) {
                if is_size(self.db, def.file(self.db), expr) {
                    return self.error(span, format!("`{name}` is a size, not a type"));
                }
                return self.alias(def, |r, ty| r.ty(ty)).unwrap_or(Ty::Error);
            }
            return match def.head(self.db) {
                Head::Class(head) if head.kind == ClassKind::Enum => Ty::Enum(def),
                Head::Class(_) => Ty::Struct(def),
                _ => self.error(span, format!("`{name}` is not a type")),
            };
        }
        match name {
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
            "bool" => Ty::Bool,
            "str" => Ty::Str,
            "Timestamp" => Ty::Timestamp,
            "Duration" => Ty::Duration,
            "int" => self.error(
                span,
                "`int` exists only at compile time; pick a width, as in `i32`",
            ),
            "float" => self.error(span, "`float` is not a type; use `f64` or `f32`"),
            "Ctx" => self.error(span, "only a system's first parameter can be a `Ctx`"),
            _ => self.error(span, format!("no type is named `{name}`")),
        }
    }

    fn generic(&mut self, span: Span, base: &Expr, args: &Expr) -> Ty<'db> {
        let ExprKind::Name(name) = &base.kind else {
            return self.error(span, "expected a type");
        };
        let args = match &args.kind {
            ExprKind::Tuple(args) => &args[..],
            _ => std::slice::from_ref(args),
        };
        match (name.as_str(), args) {
            ("FixedList", [element, len]) => {
                let element = self.stored(element);
                match (element, self.len(len)) {
                    (Ty::Error, _) | (_, None) => Ty::Error,
                    (Ty::None, _) => self.error(span, "elements cannot be `None`"),
                    (element, Some(len)) => Ty::FixedList(Box::new(element), len),
                }
            }
            ("Output", [frame, depth @ ..]) if depth.len() < 2 => {
                let depth = match depth {
                    [depth] => self.len(depth),
                    _ => Some(Dim::Known(1)),
                };
                match (self.stored(frame), depth) {
                    (Ty::Error, _) | (_, None) => Ty::Error,
                    (ty, Some(depth)) => Ty::Output(Box::new(ty), depth),
                }
            }
            ("Input", [frame]) => match self.stored(frame) {
                Ty::Error => Ty::Error,
                ty => Ty::Input(Box::new(ty)),
            },
            ("FrameStr", [len]) => self.len(len).map_or(Ty::Error, Ty::FrameStr),
            ("Array", [element, dims @ ..]) if !dims.is_empty() => self.array(span, element, dims),
            // `type Matrix[T, R: int, C: int] = Array[T, R, C]`
            ("Matrix", [element, dims @ ..]) if dims.len() == 2 => self.array(span, element, dims),
            ("Slice", [element]) => match self.stored(element) {
                Ty::Error => Ty::Error,
                Ty::None => self.error(span, "elements cannot be `None`"),
                element => Ty::Slice(Box::new(element)),
            },
            ("tuple", [_, _, ..]) => {
                let all: Vec<_> = args.iter().map(|arg| self.stored(arg)).collect();
                if all.contains(&Ty::None) {
                    return self.error(span, "a tuple cannot hold `None`");
                }
                if all.contains(&Ty::Error) {
                    return Ty::Error;
                }
                Ty::Tuple(all)
            }
            ("Mut" | "Own", _) => {
                let message = format!("only a parameter can be `{name}`");
                self.error(span, message)
            }
            ("Ref" | "Pool" | "Handle" | "list", _) => {
                self.error(span, format!("`{name}` is not supported yet"))
            }
            _ => self.error(span, "expected a type"),
        }
    }

    fn array(&mut self, span: Span, element: &Expr, dims: &[Expr]) -> Ty<'db> {
        let element = self.stored(element);
        let dims: Vec<Option<Dim>> = dims.iter().map(|dim| self.len(dim)).collect();
        let Some(mut dims) = dims.into_iter().collect::<Option<Vec<Dim>>>() else {
            return Ty::Error;
        };
        match element {
            Ty::Error => Ty::Error,
            Ty::None => self.error(span, "elements cannot be `None`"),
            Ty::Array(inner, rest) if inner.is_number() => {
                dims.extend(rest);
                let flat = Ty::Array(inner, dims).display(self.db);
                self.error(span, format!("write this as one array, `{flat}`"))
            }
            _ if count(&dims).is_some_and(|n| n > MAX_LEN) => {
                self.error(span, format!("an array holds at most {MAX_LEN} elements"))
            }
            element => Ty::Array(Box::new(element), dims),
        }
    }

    /// Reads `Literal[n]`, a generic size parameter, or a size alias.
    fn len(&mut self, expr: &Expr) -> Option<Dim> {
        if let ExprKind::Name(name) = &expr.kind
            && let Some(GenericArg::Size(len)) = self.generic_arg(name)
        {
            return Some(len.clone());
        }
        if let ExprKind::Name(name) = &expr.kind
            && let Some(def) = resolve(self.db, self.file, name.clone())
            && let Some(len) = self.alias(def, |r, len| r.len(len)).flatten()
        {
            return Some(len);
        }
        if let ExprKind::Index(base, len) = &expr.kind
            && matches!(&base.kind, ExprKind::Name(name) if name == "Literal")
            && let ExprKind::Int(len) = len.kind
            && (1..=i128::from(MAX_LEN)).contains(&len)
        {
            return Some(Dim::Known(len as u32));
        }
        self.error(
            expr.span,
            format!("expected a size from 1 to {MAX_LEN}, as in `Literal[3]`"),
        );
        None
    }

    /// Reads a parameter's type, and `Mut` or `Own` around it.
    fn param(&mut self, expr: &Expr) -> (Ty<'db>, Mode) {
        let (inner, mode) = match &expr.kind {
            ExprKind::Index(base, inner) if is_name(base, "Mut") => (&**inner, Mode::Mut),
            ExprKind::Index(base, inner) if is_name(base, "Own") => (&**inner, Mode::Own),
            _ => return (self.ty(expr), Mode::Read),
        };
        let ty = match self.stored(inner) {
            Ty::Option(_) => self.error(expr.span, "this cannot be optional yet"),
            ty if ty.is_scalar() && mode == Mode::Mut => {
                let message =
                    "a `Mut` parameter holds fields or elements; return a new value instead";
                self.error(expr.span, message)
            }
            ty => ty,
        };
        (ty, mode)
    }

    /// Reads `Ctx`, `Ctx[S]`, or either inside `Mut[..]`.
    fn ctx(&mut self, name: &str, expr: &Expr) -> Option<Ctx<'db>> {
        let (inner, mutable) = match &expr.kind {
            ExprKind::Index(base, inner) if is_name(base, "Mut") => (&**inner, true),
            _ => (expr, false),
        };
        let state = match &inner.kind {
            ExprKind::Name(name) if name == "Ctx" => {
                if mutable {
                    self.error(expr.span, "`Mut[Ctx]` requires a state type");
                }
                None
            }
            ExprKind::Index(base, state) if is_name(base, "Ctx") => match self.ty(state) {
                Ty::Struct(def) if class(self.db, def).kind == ClassKind::State => Some(def),
                Ty::Error => None,
                _ => {
                    self.error(state.span, "a system's state extends `State`");
                    None
                }
            },
            _ => return None,
        };
        Some(Ctx {
            name: name.into(),
            state,
            mutable,
        })
    }
}

/// Whether `expr` denotes a size (`Literal[n]` or a chain of size aliases).
fn is_size(db: &dyn Database, file: SourceFile, expr: &Expr) -> bool {
    let mut visited = Vec::new();
    let mut current_file = file;
    let mut current_expr = expr;
    loop {
        match &current_expr.kind {
            ExprKind::Index(base, _) if is_name(base, "Literal") => return true,
            ExprKind::Name(name) => {
                let Some(def) = resolve(db, current_file, name.clone()) else {
                    return false;
                };
                if visited.contains(&def) {
                    return false;
                }
                visited.push(def);
                let Head::Alias(next) = def.head(db) else {
                    return false;
                };
                current_file = def.file(db);
                current_expr = next;
            }
            _ => return false,
        }
    }
}

fn is_name(expr: &Expr, expected: &str) -> bool {
    matches!(&expr.kind, ExprKind::Name(name) if name == expected)
}

/// Reads a function's head. A definition of another kind gives an empty one.
#[salsa::tracked]
pub fn signature<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Signature<'db> {
    let def = instance.def(db);
    let generics = instance.names(db);
    let mut reader = Reader {
        db,
        file: def.file(db),
        errors: Vec::new(),
        aliases: Vec::new(),
        circular: false,
        generics: &generics,
    };
    let mut signature = Signature {
        ctx: None,
        params: Vec::new(),
        returns: Ty::None,
        errors: Vec::new(),
    };
    let Head::Function(head) = def.head(db) else {
        return signature;
    };
    for (i, param) in head.generics.iter().enumerate() {
        if head.generics[..i].iter().any(|p| p.name == param.name) {
            reader.error(
                Span::default(),
                format!("`{}` is declared twice", param.name),
            );
        }
    }
    let mut params = head.params.iter();
    if head.system {
        if let Some(first) = params.next() {
            if first.keyword_only {
                reader.error(
                    first.span,
                    "a system's `Ctx` parameter cannot be keyword-only",
                );
            }
            if first.default.is_some() {
                reader.error(
                    first.span,
                    "a system's `Ctx` parameter cannot have a default",
                );
            }
            signature.ctx = first.ty.as_ref().and_then(|ty| reader.ctx(&first.name, ty));
            if signature.ctx.is_none() {
                reader.error(first.span, "a system's first parameter is a `Ctx`");
            }
        } else {
            reader.error(Span::default(), "a system needs a `Ctx` parameter");
        }
    }
    if let Some(receiver) = head.receiver {
        signature
            .params
            .extend(receiver_param(&mut reader, def, receiver, params.next()));
    }
    for param in params {
        let (ty, mode) = match &param.ty {
            Some(ty) => reader.param(ty),
            None => {
                reader.error(param.span, format!("`{}` needs a type", param.name));
                (Ty::Error, Mode::Read)
            }
        };
        if ty == Ty::None {
            reader.error(param.span, "a parameter cannot be only `None`");
        }
        if matches!(checked_size(db, &ty), Err(SizeError::TooLarge)) {
            reader.error(param.span, "type exceeds maximum allowed size");
        }
        let dup_ctx = signature
            .ctx
            .as_ref()
            .is_some_and(|ctx| ctx.name == param.name);
        if dup_ctx
            || signature
                .params
                .iter()
                .any(|p: &Param| p.name == param.name)
        {
            reader.error(param.span, format!("`{}` is declared twice", param.name));
        }
        let is_queue = matches!(ty, Ty::Input(_));
        let is_input = is_queue || is_frame(db, &ty);
        let output = match &ty {
            Ty::Output(frame, _) => Some(&**frame),
            _ => None,
        };
        if let Ty::Output(frame, _) | Ty::Input(frame) = &ty
            && !matches!(**frame, Ty::Param(_))
            && (!is_frame(db, frame) || matches!(**frame, Ty::Option(_)))
        {
            let frame = frame.display(db);
            let port = if is_queue { "Input" } else { "Output" };
            let message = format!("an `{port}` holds a `Frame`, and `{frame}` is not one");
            reader.error(param.span, message);
        }
        if head.system && output.is_some() {
            if param.keyword_only {
                reader.error(param.span, "a system's outputs come before the `*`");
            } else if mode != Mode::Mut {
                let ty = ty.display(db);
                reader.error(param.span, format!("an output is a `Mut[{ty}]`"));
            } else if param.default.is_some() {
                reader.error(param.span, "an output has no default");
            } else if matches!(param.name.as_str(), "log" | "status") {
                let message = format!("metor adds a port named `{}`", param.name);
                reader.error(param.span, message);
            }
        } else if head.system && !param.keyword_only && ty != Ty::Error {
            reader.error(param.span, "a system's inputs and parameters follow a `*`");
        }
        if head.system && !is_input && output.is_none() && ty != Ty::Error {
            if matches!(ty, Ty::Option(_)) {
                reader.error(param.span, "only an input can be optional");
            } else if mode != Mode::Read {
                reader.error(param.span, "a system's parameters are read-only");
            } else if let Some(field) = unshareable(db, &ty) {
                reader.error(param.span, field);
            }
        }
        if head.system && is_queue && mode != Mode::Mut {
            let ty = ty.display(db);
            reader.error(
                param.span,
                format!("an input that is read is a `Mut[{ty}]`"),
            );
        } else if head.system && is_input && !is_queue && mode != Mode::Read {
            reader.error(param.span, "a system's inputs are read-only");
        } else if head.system && is_input && param.default.is_some() {
            reader.error(param.span, "an input has no default");
        }
        signature.params.push(Param {
            name: param.name.clone(),
            span: param.span,
            ty,
            mode,
            default: param.default.clone(),
            positional_only: param.positional_only,
            keyword_only: param.keyword_only,
        });
    }
    if let Some(returns) = &head.returns {
        signature.returns = reader.ty(returns);
        if matches!(
            checked_size(db, &signature.returns),
            Err(SizeError::TooLarge)
        ) {
            reader.error(returns.span, "return type exceeds maximum allowed size");
        }
        if head.receiver == Some(Receiver::Init)
            && !matches!(signature.returns, Ty::None | Ty::Error)
        {
            reader.error(returns.span, "`__init__` returns nothing");
            signature.returns = Ty::Error;
        }
        let nothing = matches!(signature.returns, Ty::None | Ty::Error);
        if head.system && !nothing {
            if !is_frame(db, &signature.returns) {
                let message = "a system returns a `Frame`, a `Frame | None`, or nothing; for \
                               several outputs, take `Mut[Output[..]]` parameters";
                reader.error(returns.span, message);
            } else if outputs(db, &signature).len() > 1 {
                let message = "a system that takes an `Output` returns nothing";
                reader.error(returns.span, message);
            }
        }
    }
    if head.system && outputs(db, &signature).len() > MAX_OUTPUTS {
        let message = format!("a system has at most {MAX_OUTPUTS} outputs");
        reader.error(Span::default(), message);
    }
    signature.errors = reader.errors;
    signature
}

/// Reads a method's `self`.
fn receiver_param<'db>(
    reader: &mut Reader<'_, 'db>,
    def: Def<'db>,
    receiver: Receiver,
    first: Option<&crate::syntax::Param>,
) -> Option<Param<'db>> {
    let Some(first) = first.filter(|first| first.name == "self") else {
        reader.error(Span::default(), "a method's first parameter is `self`");
        return None;
    };
    if first.keyword_only {
        reader.error(first.span, "`self` cannot be keyword-only");
    }
    if first.default.is_some() {
        reader.error(first.span, "`self` cannot have a default");
    }
    let mut mode = match receiver {
        Receiver::Borrow => Mode::Borrow,
        Receiver::Mut => Mode::Mut,
        Receiver::Own => Mode::Own,
        Receiver::Init => Mode::Init,
    };
    if let Some(ty) = &first.ty {
        let message = match &ty.kind {
            ExprKind::Index(base, _) if is_name(base, "Mut") => {
                mode = Mode::Mut;
                "write `@mut` instead of annotating `self`"
            }
            ExprKind::Index(base, _) if is_name(base, "Own") => {
                mode = Mode::Own;
                "write `@own` instead of annotating `self`"
            }
            _ => "`self` needs no type",
        };
        reader.error(first.span, message);
    }
    let (class, _) = def.name(reader.db).split_once('.')?;
    let class = resolve(reader.db, reader.file, class.to_string())?;
    Some(Param {
        name: first.name.clone(),
        span: first.span,
        ty: Ty::Struct(class),
        mode,
        default: None,
        positional_only: false,
        keyword_only: false,
    })
}

/// Whether `def` is the prelude's own `Quat`, rather than a module's.
pub(crate) fn is_quat<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    def.name(db) == "Quat" && def.file(db) == Project::get(db).prelude(db)
}

/// Whether `ty` is a `Frame` or `Frame | None`.
pub(crate) fn is_frame<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> bool {
    match ty {
        Ty::Struct(def) => class(db, *def).kind == ClassKind::Frame,
        Ty::Option(inner) => is_frame(db, inner),
        _ => false,
    }
}

/// The most outputs a system can have, which is how many the stubs know of.
pub(crate) const MAX_OUTPUTS: usize = 16;

/// A frame that a system publishes.
pub(crate) struct Output<'a, 'db> {
    /// The parameter for it, unless the system returns it.
    pub name: Option<&'a str>,
    pub frame: &'a Ty<'db>,
    /// How many of them one step can write.
    pub depth: u32,
}

/// What the system `signature` publishes, in order.
pub(crate) fn outputs<'a, 'db>(
    db: &'db dyn Database,
    signature: &'a Signature<'db>,
) -> Vec<Output<'a, 'db>> {
    let params = signature.params.iter().filter_map(|param| {
        let Ty::Output(frame, depth) = &param.ty else {
            return None;
        };
        Some(Output {
            name: Some(&param.name),
            frame,
            depth: depth.known()?,
        })
    });
    let returned = is_frame(db, &signature.returns).then_some(Output {
        name: None,
        frame: match &signature.returns {
            Ty::Option(inner) => inner,
            ty => ty,
        },
        depth: 1,
    });
    params.chain(returned).collect()
}

/// Why a frame, a parameter, or other memory Rust reads cannot hold a `ty`.
fn unshareable<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Option<String> {
    match ty {
        Ty::Int(Int::Usize) => Some("`usize` has no fixed size; use `u32` or `u64`".into()),
        Ty::Array(element, _) => unshareable(db, element),
        Ty::Option(_) => Some("a frame cannot hold an optional value".into()),
        Ty::Union(_)
        | Ty::FixedList(..)
        | Ty::Output(..)
        | Ty::Input(_)
        | Ty::Tuple(_)
        | Ty::Slice(_)
        | Ty::Str => Some(format!("a frame cannot hold a `{}` yet", ty.display(db))),
        Ty::Struct(def) if class(db, *def).kind == ClassKind::State => {
            Some("a `State` cannot be shared".into())
        }
        // A frame's own fields are checked where it is defined. A dataclass
        // may hold anything until a frame holds it.
        Ty::Struct(def) if class(db, *def).kind != ClassKind::Frame => {
            if layout(db, *def).recursive {
                return None;
            }
            let fields = &class(db, *def).fields;
            fields.iter().find_map(|field| unshareable(db, &field.ty))
        }
        _ => None,
    }
}

/// Reads a class. A definition of another kind gives an empty one.
#[salsa::tracked]
pub fn class<'db>(db: &'db dyn Database, def: Def<'db>) -> Class<'db> {
    let mut reader = Reader {
        db,
        file: def.file(db),
        errors: Vec::new(),
        aliases: Vec::new(),
        circular: false,
        generics: &[],
    };
    let mut class = Class {
        kind: ClassKind::Dataclass,
        copy: false,
        fields: Vec::new(),
        members: Vec::new(),
        errors: Vec::new(),
    };
    let Head::Class(head) = def.head(db) else {
        return class;
    };
    class.kind = head.kind;
    class.copy = head.copy.is_some();
    if head.kind == ClassKind::Enum {
        for member in &head.fields {
            if class.members.iter().any(|(name, _)| name == &member.name) {
                reader.error(member.span, format!("`{}` is declared twice", member.name));
            }
            let value = match member.default.as_ref().map(|value| &value.kind) {
                Some(ExprKind::Int(value)) => Some(*value),
                // One more than the highest so far, as in Python.
                Some(ExprKind::Call(func, args)) if is_name(func, "auto") && args.is_empty() => {
                    let highest = class.members.iter().map(|(_, value)| *value).max();
                    Some(highest.unwrap_or(0) + 1)
                }
                _ => None,
            };
            match value {
                Some(value) if Int::U64.contains(value) => {
                    if class.members.iter().any(|(_, other)| *other == value) {
                        reader.error(member.span, "two members have this value");
                    }
                    class.members.push((member.name.clone(), value));
                }
                _ => {
                    reader.error(
                        member.span,
                        "a member's value is an unsigned integer or `auto()`",
                    );
                }
            }
        }
        if class.members.is_empty() {
            reader.error(Span::default(), "an enum needs a member");
        }
    } else {
        if head.kind == ClassKind::Frame {
            class.fields.push(Field {
                name: "timestamp".into(),
                span: Span::default(),
                ty: Ty::Timestamp,
                default: None,
            });
        }
        for field in &head.fields {
            let ty = field.ty.as_ref().map_or(Ty::Error, |ty| reader.ty(ty));
            if ty == Ty::None {
                reader.error(field.span, "a field cannot be only `None`");
            }
            if ty.is_view() {
                reader.error(field.span, "a struct cannot store a borrow");
            }
            if head.kind == ClassKind::Plain && field.default.is_some() {
                reader.error(field.span, "set this in `__init__`");
            }
            if class.field(&field.name).is_some() {
                reader.error(field.span, format!("`{}` is declared twice", field.name));
            }
            class.fields.push(Field {
                name: field.name.clone(),
                span: field.span,
                ty,
                default: field.default.clone(),
            });
        }
    }
    class.errors = reader.errors;
    class
}

/// Errors that need the classes a class's fields name.
pub(crate) fn class_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let class = class(db, def);
    let mut errors = class.errors.clone();
    let mut error = |span, message| errors.push(Error { span, message });
    if class.kind == ClassKind::Frame
        && matches!(def.name(db).to_ascii_lowercase().as_str(), "log" | "status")
    {
        error(
            Span::default(),
            format!(
                "`{}` is a reserved frame/port name; choose another name",
                def.name(db)
            ),
        );
    }
    let class_layout = layout(db, def);
    if class_layout.recursive {
        error(
            Span::default(),
            format!("`{}` contains itself", def.name(db)),
        );
        return errors;
    }
    if class_layout.too_large {
        error(
            Span::default(),
            format!("`{}` exceeds the maximum allowed size", def.name(db)),
        );
    }
    let copy = match def.head(db) {
        Head::Class(head) => head.copy,
        _ => None,
    };
    for field in &class.fields {
        if class.copy && !field.ty.is_copy(db) {
            let message = format!("`{}.{}` is not Copy", def.name(db), field.name);
            error(copy.unwrap_or(field.span), message);
        }
        if class.kind == ClassKind::Frame
            && let Some(message) = unshareable(db, &field.ty)
        {
            error(field.span, message);
        }
        if class.kind == ClassKind::State && field.default.is_none() {
            let message = format!("`{}` needs a default, for the first step", field.name);
            error(field.span, message);
        }
    }
    errors
}

/// The size and alignment of a type, as C lays it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Size {
    pub size: u32,
    pub align: u32,
}

impl Size {
    fn scalar(size: u32) -> Self {
        Size { size, align: size }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SizeError {
    Recursive,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Layout {
    pub size: Size,
    /// One per field, in order.
    pub offsets: Vec<u32>,
    /// The offset and length of each gap.
    pub padding: Vec<(u32, u32)>,
    /// The class contains itself, so it has no size.
    pub recursive: bool,
    /// The layout overflowed [`MAX_SIZE`].
    pub too_large: bool,
}

/// Maximum total byte size permitted for any single value.
pub(crate) const MAX_SIZE: u32 = 1 << 30;

/// Lays `types` out as the fields of a C struct.
pub(crate) fn struct_layout<'a, 'db: 'a>(
    db: &'db dyn Database,
    types: impl Iterator<Item = &'a Ty<'db>>,
) -> Layout {
    let (mut at, mut align) = (0_u32, 1);
    let (mut offsets, mut padding) = (Vec::new(), Vec::new());
    let mut recursive = false;
    let mut too_large = false;
    let mut pad = |at: u32, align: u32, too_large: &mut bool| -> u32 {
        match at.checked_next_multiple_of(align) {
            Some(next) if next <= MAX_SIZE => {
                if next > at {
                    padding.push((at, next - at));
                }
                next
            }
            _ => {
                *too_large = true;
                MAX_SIZE
            }
        }
    };
    for ty in types {
        let field = match checked_size(db, ty) {
            Ok(field) => field,
            Err(SizeError::Recursive) => {
                recursive = true;
                break;
            }
            Err(SizeError::TooLarge) => {
                too_large = true;
                break;
            }
        };
        at = pad(at, field.align, &mut too_large);
        offsets.push(at);
        match at.checked_add(field.size) {
            Some(next) if next <= MAX_SIZE => at = next,
            _ => {
                too_large = true;
                at = MAX_SIZE;
            }
        }
        align = align.max(field.align);
    }
    let size = pad(at, align, &mut too_large);
    Layout {
        size: Size { size, align },
        offsets,
        padding,
        recursive,
        too_large,
    }
}

#[salsa::tracked(cycle_result = recursive_layout)]
pub fn layout<'db>(db: &'db dyn Database, def: Def<'db>) -> Layout {
    struct_layout(db, class(db, def).fields.iter().map(|field| &field.ty))
}

fn recursive_layout<'db>(_: &'db dyn Database, _: salsa::Id, _: Def<'db>) -> Layout {
    Layout {
        size: Size { size: 0, align: 1 },
        offsets: Vec::new(),
        padding: Vec::new(),
        recursive: true,
        too_large: false,
    }
}

/// Where a `FixedList`'s elements start, after its length.
pub(crate) fn list_items(element: Size) -> u32 {
    4_u32.next_multiple_of(element.align)
}

/// Where an `Output`'s frames start, after its two counts.
pub(crate) fn output_frames(frame: Size) -> u32 {
    8_u32.next_multiple_of(frame.align)
}

/// Where a union's tag is: after its largest member. It holds the index of the
/// class that is there.
pub(crate) fn union_tag<'db>(db: &'db dyn Database, all: &[Ty<'db>]) -> u32 {
    let sizes = all.iter().filter_map(|ty| size(db, ty));
    sizes.map(|size| size.size).max().unwrap_or(0)
}

/// Checks a `type` alias, which may also name a size.
pub(crate) fn alias_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut reader = Reader {
        db,
        file: def.file(db),
        errors: Vec::new(),
        aliases: vec![def],
        circular: false,
        generics: &[],
    };
    if let Head::Alias(expr) = def.head(db) {
        if is_size(db, def.file(db), expr) {
            reader.len(expr);
        } else {
            let ty = reader.ty(expr);
            if matches!(checked_size(db, &ty), Err(SizeError::TooLarge)) {
                reader.error(expr.span, "type exceeds maximum allowed size");
            }
        }
    }
    if reader.circular {
        reader.error(Span::default(), format!("`{}` names itself", def.name(db)));
    }
    reader.errors
}

/// Computes the C size and alignment of `ty`, rejecting recursive types and
/// layouts exceeding [`MAX_SIZE`].
pub(crate) fn checked_size<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Result<Size, SizeError> {
    let check_mul = |a: u32, b: u32| -> Result<u32, SizeError> {
        a.checked_mul(b)
            .filter(|&n| n <= MAX_SIZE)
            .ok_or(SizeError::TooLarge)
    };
    let check_pad = |n: u32, align: u32| -> Result<u32, SizeError> {
        n.checked_next_multiple_of(align)
            .filter(|&n| n <= MAX_SIZE)
            .ok_or(SizeError::TooLarge)
    };
    Ok(match ty {
        Ty::Int(int) => Size::scalar(int.bits() / 8),
        Ty::Float(Float::F32) => Size::scalar(4),
        Ty::Float(Float::F64) | Ty::Timestamp | Ty::Duration => Size::scalar(8),
        Ty::Bool => Size::scalar(1),
        Ty::None | Ty::Error => Size { size: 0, align: 1 },
        Ty::Param(_) => Size::scalar(8),
        Ty::Enum(def) => Size::scalar(class(db, *def).repr().bits() / 8),
        Ty::Array(element, dims) => {
            let element = checked_size(db, element)?;
            let count = count(dims).unwrap_or(1);
            Size {
                size: check_mul(element.size, count)?,
                align: element.align,
            }
        }
        Ty::Option(inner) => {
            let inner = checked_size(db, inner)?;
            let raw = inner.size.checked_add(1).ok_or(SizeError::TooLarge)?;
            Size {
                size: check_pad(raw, inner.align)?,
                align: inner.align,
            }
        }
        Ty::FixedList(element, len) | Ty::Output(element, len) => {
            let element = checked_size(db, element)?;
            let align = element.align.max(4);
            let count = len.known().unwrap_or(1);
            let room = check_mul(element.size, count)?;
            let first = match ty {
                Ty::Output(..) => output_frames(element),
                _ => list_items(element),
            };
            let raw = first.checked_add(room).ok_or(SizeError::TooLarge)?;
            Size {
                size: check_pad(raw, align)?,
                align,
            }
        }
        Ty::Tuple(all) => {
            let layout = struct_layout(db, all.iter());
            if layout.recursive {
                return Err(SizeError::Recursive);
            }
            if layout.too_large {
                return Err(SizeError::TooLarge);
            }
            layout.size
        }
        Ty::Union(all) => {
            let mut max_size = Size { size: 0, align: 1 };
            for ty in all {
                let one = checked_size(db, ty)?;
                max_size.size = max_size.size.max(one.size);
                max_size.align = max_size.align.max(one.align);
            }
            let raw = max_size.size.checked_add(1).ok_or(SizeError::TooLarge)?;
            Size {
                size: check_pad(raw, max_size.align)?,
                align: max_size.align,
            }
        }
        // Address (8 bytes on all targets) + u32 length + 4 bytes padding.
        Ty::Slice(_) | Ty::Str => Size { size: 16, align: 8 },
        Ty::Input(_) => Size {
            size: QUEUE_SIZE,
            align: 8,
        },
        Ty::FrameStr(len) => Size {
            size: len.known().unwrap_or(1),
            align: 1,
        },
        Ty::Struct(def) => {
            let layout = layout(db, *def);
            if layout.recursive {
                return Err(SizeError::Recursive);
            }
            if layout.too_large {
                return Err(SizeError::TooLarge);
            }
            layout.size
        }
    })
}

/// The size of `ty`, or `None` if it is recursive or exceeds [`MAX_SIZE`].
///
/// An optional value is its payload followed by a byte that is 1 when the
/// payload is there, so a pointer to one is also a pointer to the payload.
pub(crate) fn size<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Option<Size> {
    checked_size(db, ty).ok()
}

/// Maximum number of type-parameter combinations checked for a generic function.
const MAX_COMBINATIONS: usize = 16;

/// Representative instances to check a generic function body against: concrete
/// choices for bounded type parameters, `Ty::Param` for unbounded types, and
/// `Dim::Param` for size parameters.
#[salsa::tracked]
pub fn checked_as<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Instance<'db>> {
    let Head::Function(head) = def.head(db) else {
        return Vec::new();
    };
    let mut all = vec![Vec::new()];
    for param in &head.generics {
        let choices = match &param.bound {
            Bound::Any => vec![GenericArg::Type(Ty::Param(param.name.clone()))],
            Bound::Size => vec![GenericArg::Size(Dim::Param(param.name.clone()))],
            Bound::OneOf(_) => {
                let types = bound_types(db, def, &param.bound, &mut Vec::new());
                if types.is_empty() {
                    vec![GenericArg::Type(Ty::Error)]
                } else {
                    types.into_iter().map(GenericArg::Type).collect()
                }
            }
        };
        let extend = |args: Vec<_>| {
            let more = choices.iter().map(move |choice| {
                let mut args = args.clone();
                args.push(choice.clone());
                args
            });
            more.collect::<Vec<_>>()
        };
        all = all.into_iter().flat_map(extend).collect();
        all.truncate(MAX_COMBINATIONS + 1);
    }
    all.into_iter()
        .map(|args| Instance::new(db, def, args))
        .collect()
}

/// What is wrong with a function's type parameters themselves.
pub(crate) fn generics_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = Vec::new();
    let Head::Function(head) = def.head(db) else {
        return errors;
    };
    for param in &head.generics {
        bound_types(db, def, &param.bound, &mut errors);
        if let (Bound::Any, Some(_)) = (&param.bound, &head.external) {
            errors.push(Error {
                span: Span::default(),
                message: format!(
                    "an extern function lists its types, as in `{}: (f32, f64)`",
                    param.name
                ),
            });
        }
    }
    if checked_as(db, def).len() > MAX_COMBINATIONS {
        errors.push(Error {
            span: Span::default(),
            message: format!("this lists over {MAX_COMBINATIONS} combinations of types"),
        });
    }
    errors
}

/// The types `T: (f32, f64)` lists.
pub(crate) fn bound_types<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    bound: &Bound,
    errors: &mut Vec<Error>,
) -> Vec<Ty<'db>> {
    let Bound::OneOf(all) = bound else {
        return Vec::new();
    };
    let mut types = Vec::new();
    for expr in all {
        match read_type(db, def.file(db), &[], expr, errors) {
            Ty::Error => {}
            ty if ty == Ty::None || ty.is_view() => errors.push(Error {
                span: expr.span,
                message: format!("a type parameter cannot be `{}`", ty.display(db)),
            }),
            ty => types.push(ty),
        }
    }
    types
}

/// Works out what type parameters stand for, by comparing the types a head
/// names with the types a call has.
pub(crate) struct Matcher<'a, 'db> {
    /// Each parameter, and what it is once known.
    pub known: Vec<(&'a str, &'a Bound, Option<GenericArg<'db>>)>,
}

impl<'db> Matcher<'_, 'db> {
    /// Whether `expr` names a parameter that is not known yet.
    pub(crate) fn needs(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Name(name) => {
                let mut known = self.known.iter();
                known.any(|(param, _, arg)| param == name && arg.is_none())
            }
            ExprKind::Index(_, args) => self.needs(args),
            ExprKind::Tuple(all) => all.iter().any(|e| self.needs(e)),
            ExprKind::Binary(_, a, b) => self.needs(a) || self.needs(b),
            _ => false,
        }
    }

    /// Learns from `ty` being passed where `expr` is wanted. What does not
    /// match is reported later, against the types this finds.
    pub(crate) fn ty(&mut self, expr: &Expr, ty: &Ty<'db>) {
        match &expr.kind {
            ExprKind::Name(name) => {
                let usable = !matches!(ty, Ty::None | Ty::Error) && !ty.is_view();
                for (param, bound, arg) in &mut self.known {
                    if param == name && usable && arg.is_none() && **bound != Bound::Size {
                        *arg = Some(GenericArg::Type(ty.clone()));
                    }
                }
            }
            // The other side of `T | None`.
            ExprKind::Binary(_, a, b) => {
                let ty = match ty {
                    Ty::Option(inner) => inner,
                    ty => ty,
                };
                for side in [a, b] {
                    self.ty(side, ty);
                }
            }
            ExprKind::Index(base, args) => {
                let args = match &args.kind {
                    ExprKind::Tuple(args) => &args[..],
                    _ => std::slice::from_ref(&**args),
                };
                let ExprKind::Name(base) = &base.kind else {
                    return;
                };
                match (base.as_str(), args, ty) {
                    ("Mut" | "Own", [inner], ty) => self.ty(inner, ty),
                    ("Array" | "Matrix", [element, dims @ ..], Ty::Array(e, all))
                        if dims.len() == all.len() =>
                    {
                        self.ty(element, e);
                        for (dim, size) in dims.iter().zip(all) {
                            self.size(dim, size);
                        }
                    }
                    ("FixedList", [element, len], Ty::FixedList(e, n)) => {
                        self.ty(element, e);
                        self.size(len, n);
                    }
                    ("Output", [frame], Ty::Output(f, Dim::Known(1))) => self.ty(frame, f),
                    ("Output", [frame, depth], Ty::Output(f, n)) => {
                        self.ty(frame, f);
                        self.size(depth, n);
                    }
                    ("Input", [frame], Ty::Input(f)) => self.ty(frame, f),
                    ("FrameStr", [len], Ty::FrameStr(n)) => self.size(len, n),
                    ("Slice", [element], Ty::Array(e, dims)) => {
                        self.ty(element, &Ty::row(e, dims));
                    }
                    ("Slice", [element], Ty::FixedList(e, _) | Ty::Slice(e)) => {
                        self.ty(element, e);
                    }
                    ("tuple", all, Ty::Tuple(types)) if all.len() == types.len() => {
                        for (expr, ty) in all.iter().zip(types) {
                            self.ty(expr, ty);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn size(&mut self, expr: &Expr, size: &Dim) {
        let ExprKind::Name(name) = &expr.kind else {
            return;
        };
        for (param, bound, arg) in &mut self.known {
            if param == name && arg.is_none() && **bound == Bound::Size {
                *arg = Some(GenericArg::Size(size.clone()));
            }
        }
    }
}

/// How many types `arg` is made of.
pub(crate) fn weight(arg: &GenericArg<'_>) -> usize {
    fn of(ty: &Ty<'_>) -> usize {
        1 + match ty {
            Ty::Array(inner, _)
            | Ty::Option(inner)
            | Ty::FixedList(inner, _)
            | Ty::Output(inner, _)
            | Ty::Input(inner)
            | Ty::Slice(inner) => of(inner),
            Ty::Tuple(all) | Ty::Union(all) => all.iter().map(of).sum(),
            _ => 0,
        }
    }
    match arg {
        GenericArg::Type(ty) => of(ty),
        GenericArg::Size(_) => 1,
    }
}
