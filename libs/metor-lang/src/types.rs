//! Types, their C layout, and what a definition's head declares.

use salsa::{Database, SalsaValue};

use crate::db::{Def, GenericArg, Instance, Project, SourceFile, export, generics, resolve};
use crate::mir::Scalar;
use crate::syntax::{BinaryOp, Bound, ClassKind, Error, Expr, ExprKind, Head, Receiver, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Int {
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
    pub(crate) fn bits(self) -> u32 {
        match self {
            Int::I8 | Int::U8 => 8,
            Int::I16 | Int::U16 => 16,
            Int::I32 | Int::U32 | Int::Usize => 32,
            Int::I64 | Int::U64 => 64,
        }
    }

    pub(crate) fn is_signed(self) -> bool {
        matches!(self, Int::I8 | Int::I16 | Int::I32 | Int::I64)
    }

    /// Returns the unsigned integer type of the same bit width.
    pub(crate) fn to_unsigned(self) -> Int {
        match self {
            Int::I8 => Int::U8,
            Int::I16 => Int::U16,
            Int::I32 => Int::U32,
            Int::I64 => Int::U64,
            int => int,
        }
    }

    pub(crate) fn contains(self, value: i128) -> bool {
        let bits = self.bits();
        let (min, max) = if self.is_signed() {
            (-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
        } else {
            (0, (1 << bits) - 1)
        };
        (min..=max).contains(&value)
    }
}

impl std::fmt::Display for Int {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Int::I8 => "i8",
            Int::I16 => "i16",
            Int::I32 => "i32",
            Int::I64 => "i64",
            Int::U8 => "u8",
            Int::U16 => "u16",
            Int::U32 => "u32",
            Int::U64 => "u64",
            Int::Usize => "usize",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Float {
    F32,
    F64,
}

impl Float {
    pub(crate) fn bits(self) -> u32 {
        match self {
            Float::F32 => 32,
            Float::F64 => 64,
        }
    }
}

impl std::fmt::Display for Float {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Float::F32 => "f32",
            Float::F64 => "f64",
        })
    }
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
}

impl std::fmt::Display for Dim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Dim::Known(n) => write!(f, "Literal[{n}]"),
            Dim::Param(name) => f.write_str(name),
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
    /// One of several classes.
    Union(Vec<Ty<'db>>),
    /// A borrowed view of any number of elements.
    Slice(Box<Ty<'db>>),
    /// A borrowed view of UTF-8.
    Str,
    /// UTF-8 in this many bytes, the last of which is a NUL, and so is all
    /// after the text. A frame from Rust can break this, so what is not text
    /// ends it when it is read.
    FrameStr(Dim),
    /// A class, with something for each of its type parameters.
    Struct(Instance<'db>),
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
            Ty::Enum(def) => Scalar::Int(enumeration(db, *def).repr()),
            _ => return None,
        })
    }

    /// Whether it is only an address and a length, which borrow something.
    pub(crate) fn is_view(&self) -> bool {
        matches!(self, Ty::Slice(_) | Ty::Str)
    }

    /// Whether it lives in memory and has a view somewhere inside.
    pub(crate) fn holds_view(&self, db: &'db dyn Database) -> bool {
        match self {
            Ty::Struct(instance) => class_borrows(db, *instance),
            Ty::Array(inner, _) | Ty::Option(inner) | Ty::FixedList(inner, _) => inner.borrows(db),
            Ty::Tuple(all) | Ty::Union(all) => all.iter().any(|ty| ty.borrows(db)),
            _ => false,
        }
    }

    /// Whether one of the views in it could look into the memory of a `place`,
    /// apart from what that borrows itself.
    pub(crate) fn could_view(&self, db: &'db dyn Database, place: &Ty<'db>) -> bool {
        let mut elements = Vec::new();
        self.viewed(db, &mut elements);
        elements.iter().any(|element| place.has_run(db, element))
    }

    /// Adds the element type of each view in it.
    fn viewed(&self, db: &'db dyn Database, elements: &mut Vec<Ty<'db>>) {
        let mut add = |element: &Ty<'db>| {
            let new = !elements.contains(element);
            if new {
                elements.push(element.clone());
            }
            new
        };
        match self {
            // Text is a run of bytes.
            Ty::Str => {
                add(&Ty::Int(Int::U8));
            }
            Ty::Slice(element) => {
                if add(element) {
                    element.viewed(db, elements);
                }
            }
            Ty::Array(inner, _) | Ty::Option(inner) | Ty::FixedList(inner, _) => {
                inner.viewed(db, elements);
            }
            Ty::Tuple(all) | Ty::Union(all) => all.iter().for_each(|ty| ty.viewed(db, elements)),
            Ty::Struct(instance) if class_borrows(db, *instance) => {
                for field in &class(db, *instance).fields {
                    field.ty.viewed(db, elements);
                }
            }
            _ => {}
        }
    }

    /// Whether it has a contiguous run of `wanted` in its own memory.
    fn has_run(&self, db: &'db dyn Database, wanted: &Ty<'db>) -> bool {
        match self {
            Ty::Param(_) => true,
            Ty::FrameStr(_) => *wanted == Ty::Int(Int::U8),
            Ty::Array(element, dims) => {
                **element == *wanted
                    || matches!(
                        wanted,
                        Ty::Array(other_elem, other_dims)
                            if other_elem == element
                                && other_dims.len() < dims.len()
                                && dims.ends_with(other_dims)
                    )
                    || element.has_run(db, wanted)
            }
            Ty::FixedList(element, _) => **element == *wanted || element.has_run(db, wanted),
            Ty::Option(inner) => inner.has_run(db, wanted),
            Ty::Tuple(all) | Ty::Union(all) => all.iter().any(|ty| ty.has_run(db, wanted)),
            Ty::Struct(instance) if layout(db, *instance).is_recursive() => true,
            Ty::Struct(instance) => class(db, *instance)
                .fields
                .iter()
                .any(|field| field.ty.has_run(db, wanted)),
            _ => false,
        }
    }

    /// Whether it borrows something.
    pub(crate) fn borrows(&self, db: &'db dyn Database) -> bool {
        self.is_view() || self.holds_view(db)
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
        self.is_copy_with(db, false)
    }

    fn is_copy_with(&self, db: &'db dyn Database, param_is_copy: bool) -> bool {
        match self {
            // A generic struct is Copy only if all of its instantiated fields are Copy.
            Ty::Struct(instance) => {
                let class_def = class(db, *instance);
                class_def.copy
                    && (instance.args(db).is_empty()
                        || class_def
                            .fields
                            .iter()
                            .all(|f| f.ty.is_copy_with(db, param_is_copy)))
            }
            Ty::Array(element, _) | Ty::Option(element) => element.is_copy_with(db, param_is_copy),
            Ty::Tuple(all) | Ty::Union(all) => {
                all.iter().all(|ty| ty.is_copy_with(db, param_is_copy))
            }
            Ty::FixedList(..) => false,
            Ty::Param(_) => param_is_copy,
            _ => true,
        }
    }

    pub(crate) fn display(&self, db: &'db dyn Database) -> String {
        self.format(db, TypeFormat::Short)
    }

    /// Formats this type with fully qualified `module.Class` names and explicit
    /// generic arguments.
    pub(crate) fn qualified_name(&self, db: &'db dyn Database) -> String {
        self.format(db, TypeFormat::Qualified)
    }

    fn format(&self, db: &'db dyn Database, style: TypeFormat) -> String {
        let full = style == TypeFormat::Qualified;
        let name = |def: Def<'db>| {
            if full {
                format!("{}.{}", def.file(db).name(db), def.name(db))
            } else {
                def.name(db).into()
            }
        };
        match self {
            Ty::Int(int) => int.to_string(),
            Ty::Float(float) => float.to_string(),
            Ty::Bool => "bool".into(),
            Ty::Timestamp => "Timestamp".into(),
            Ty::Duration => "Duration".into(),
            Ty::None => "None".into(),
            Ty::Array(element, dims) => match (&**element, &dims[..]) {
                (Ty::Float(Float::F64), [Dim::Known(3)]) => "Vec3".into(),
                (Ty::Float(Float::F64), [Dim::Known(3), Dim::Known(3)]) => "Mat3".into(),
                (Ty::Float(Float::F64), [Dim::Known(6), Dim::Known(6)]) => "Mat6".into(),
                _ => {
                    let dims: Vec<_> = dims.iter().map(ToString::to_string).collect();
                    format!("Array[{}, {}]", element.format(db, style), dims.join(", "))
                }
            },
            Ty::FixedList(element, n) => {
                format!("FixedList[{}, {n}]", element.format(db, style))
            }
            Ty::Slice(element) => format!("Slice[{}]", element.format(db, style)),
            Ty::Str => "str".into(),
            Ty::FrameStr(n) => format!("FrameStr[{n}]"),
            Ty::Tuple(all) => {
                let all: Vec<_> = all.iter().map(|ty| ty.format(db, style)).collect();
                format!("tuple[{}]", all.join(", "))
            }
            Ty::Union(all) => {
                let all: Vec<_> = all.iter().map(|ty| ty.format(db, style)).collect();
                all.join(" | ")
            }
            Ty::Option(inner) => format!("{} | None", inner.format(db, style)),
            Ty::Enum(def) => name(*def),
            Ty::Struct(instance) => {
                let (def, args) = (instance.def(db), instance.args(db));
                // Omit trailing default arguments in short display mode.
                let written = (0..args.len())
                    .rev()
                    .find(|i| {
                        full || default_arg(db, def, *i, &mut Vec::new()).as_ref() != args.get(*i)
                    })
                    .map_or(0, |last| last + 1);
                let args: Vec<_> = args[..written]
                    .iter()
                    .map(|arg| match arg {
                        GenericArg::Type(ty) => ty.format(db, style),
                        GenericArg::Size(size) => size.to_string(),
                    })
                    .collect();
                if args.is_empty() {
                    name(def)
                } else {
                    format!("{}[{}]", name(def), args.join(", "))
                }
            }
            Ty::Param(name) => name.clone(),
            Ty::Error => "?".into(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypeFormat {
    Short,
    Qualified,
}

/// Whether a class contains a borrowed view anywhere in its fields.
#[salsa::tracked(returns(copy))]
pub fn class_borrows<'db>(db: &'db dyn Database, instance: Instance<'db>) -> bool {
    !layout(db, instance).is_recursive()
        && class(db, instance)
            .fields
            .iter()
            .any(|field| field.ty.borrows(db))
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

/// How a function lends what it returns, if that is a `mut[T]` or a `new[T]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Lends {
    Mut,
    /// Whoever calls it has to set each field.
    New,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Signature<'db> {
    pub params: Vec<Param<'db>>,
    /// If it lends a `T`, a `Slice[T]` of that one.
    pub returns: Ty<'db>,
    pub lends: Option<Lends>,
    pub errors: Vec<Error>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Field<'db> {
    pub name: String,
    pub span: Span,
    pub ty: Ty<'db>,
    /// Evaluated in the file that defines `owner`.
    pub default: Option<Expr>,
    /// The class that declares it, which may be one that this extends.
    pub owner: Instance<'db>,
}

#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Class<'db> {
    pub kind: ClassKind,
    pub copy: bool,
    /// Whether what makes it from its fields takes them by name only.
    pub keyword_only: bool,
    /// The class that it extends.
    pub base: Option<Instance<'db>>,
    /// Those of its base come first.
    pub fields: Vec<Field<'db>>,
    /// An enum's members and values.
    pub members: Vec<(String, i128)>,
    pub errors: Vec<Error>,
}

impl<'db> Class<'db> {
    pub(crate) fn field_index(&self, name: &str) -> Option<usize> {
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

pub(crate) enum ResolveError {
    /// Already reported by the target definition itself.
    AlreadyReported,
    Message(String),
}

impl From<String> for ResolveError {
    fn from(message: String) -> Self {
        ResolveError::Message(message)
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
    /// Whether the types are only for a [`Matcher`], so that a class takes any
    /// type parameters.
    patterns: bool,
}

/// Reads the type `expr` names in `file`.
pub(crate) fn read_type<'db>(
    db: &'db dyn Database,
    file: SourceFile,
    generics: &[(String, GenericArg<'db>)],
    expr: &Expr,
    errors: &mut Vec<Error>,
) -> Ty<'db> {
    let mut reader = Reader::new(db, file, generics);
    std::mem::swap(&mut reader.errors, errors);
    let ty = reader.ty(expr);
    *errors = reader.errors;
    ty
}

impl<'a, 'db> Reader<'a, 'db> {
    fn new(
        db: &'db dyn Database,
        file: SourceFile,
        generics: &'a [(String, GenericArg<'db>)],
    ) -> Self {
        Reader {
            db,
            file,
            errors: Vec::new(),
            aliases: Vec::new(),
            circular: false,
            generics,
            patterns: false,
        }
    }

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
                let (left, right) = (self.ty(left), self.ty(right));
                self.union(left, right, expr.span)
            }
            ExprKind::None => Ty::None,
            ExprKind::Index(base, args) => self.generic(expr.span, base, args),
            ExprKind::Error => Ty::Error,
            _ => self.error(expr.span, "expected a type"),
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
        // Python can only ask which class a value is, not which version of it.
        let mut defs = Vec::new();
        for ty in &all {
            if let Ty::Struct(of) = ty {
                if defs.contains(&of.def(self.db)) {
                    let name = of.def(self.db).name(self.db);
                    let message = format!("a `match` cannot tell two versions of `{name}` apart");
                    return self.error(span, message);
                }
                defs.push(of.def(self.db));
            }
        }
        let inner = match &all[..] {
            [_] => all.remove(0),
            _ if all.len() > 255 => return self.error(span, "a union holds at most 255 classes"),
            _ if all.iter().all(|ty| {
                matches!(ty, Ty::Struct(_)) || self.patterns && matches!(ty, Ty::Param(_))
            }) =>
            {
                Ty::Union(all)
            }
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
                Head::Class(_) => self.class(span, def, &[]),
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
        if let Some(def) = resolve(self.db, self.file, name.clone())
            && let Head::Class(head) = def.head(self.db)
        {
            if head.generics.is_empty() {
                return self.error(span, format!("`{name}` is not generic"));
            }
            return self.class(span, def, args);
        }
        match (name.as_str(), args) {
            ("FixedList", [element, len]) => {
                let element = self.ty(element);
                match (element, self.len(len)) {
                    (Ty::Error, _) | (_, None) => Ty::Error,
                    (Ty::None, _) => self.error(span, "elements cannot be `None`"),
                    (element, Some(len)) => Ty::FixedList(Box::new(element), len),
                }
            }
            ("FrameStr", [len]) => self.len(len).map_or(Ty::Error, Ty::FrameStr),
            ("Array", [element, dims @ ..]) if !dims.is_empty() => self.array(span, element, dims),
            // `type Matrix[T, R: int, C: int] = Array[T, R, C]`
            ("Matrix", [element, dims @ ..]) if dims.len() == 2 => self.array(span, element, dims),
            ("Slice", [element]) => match self.ty(element) {
                Ty::Error => Ty::Error,
                Ty::None => self.error(span, "elements cannot be `None`"),
                element => Ty::Slice(Box::new(element)),
            },
            ("tuple", [_, _, ..]) => {
                let all: Vec<_> = args.iter().map(|arg| self.ty(arg)).collect();
                if all.contains(&Ty::None) {
                    return self.error(span, "a tuple cannot hold `None`");
                }
                if all.contains(&Ty::Error) {
                    return Ty::Error;
                }
                Ty::Tuple(all)
            }
            ("mut", _) => self.error(span, "only a parameter or a result can be `mut`"),
            ("own", _) => self.error(span, "only a parameter can be `own`"),
            ("new", _) => self.error(span, "only what `__enter__` returns can be `new`"),
            ("ref" | "Pool" | "Handle" | "list", _) => {
                self.error(span, format!("`{name}` is not supported yet"))
            }
            _ => self.error(span, "expected a type"),
        }
    }

    /// Reads a class with what stands for its type parameters.
    fn class(&mut self, span: Span, def: Def<'db>, args: &[Expr]) -> Ty<'db> {
        let db = self.db;
        let params = generics(def.head(db));
        let name = def.name(db);
        if args.len() > params.len() {
            let message = format!("`{name}` has only {} type parameters", params.len());
            return self.error(span, message);
        }
        if !self.patterns && reaches_itself(db, def) {
            return Ty::Error;
        }
        let mut found = Vec::with_capacity(params.len());
        for (i, param) in params.iter().enumerate() {
            let arg = match (args.get(i), &param.bound) {
                (None, _) => {
                    let default = default_arg(db, def, i, &mut Vec::new());
                    if default.is_none() && param.default.is_none() {
                        let all: Vec<_> = params.iter().map(|param| &*param.name).collect();
                        let all = all.join(", ");
                        let message = format!("say what `{name}` is of, as in `{name}[{all}]`");
                        return self.error(span, message);
                    }
                    default
                }
                (Some(arg), Bound::Size) => self.len(arg).map(GenericArg::Size),
                (Some(arg), _) => match self.ty(arg) {
                    Ty::Error => None,
                    Ty::None => {
                        self.error(arg.span, "a type parameter cannot be `None`");
                        None
                    }
                    ty => Some(GenericArg::Type(ty)),
                },
            };
            let Some(arg) = arg else {
                return Ty::Error;
            };
            found.push(arg);
        }
        if self.patterns {
            return Ty::Struct(Instance::new(db, def, found));
        }
        match version(db, def, found) {
            Ok(instance) => Ty::Struct(instance),
            Err(ResolveError::AlreadyReported) => Ty::Error,
            Err(ResolveError::Message(message)) => self.error(span, message),
        }
    }

    /// Reads the class that `def` extends, or returns why it cannot be extended.
    fn base(&mut self, def: Def<'db>, expr: &Expr) -> Result<Instance<'db>, ResolveError> {
        let db = self.db;
        let mut seen = vec![def];
        while let Some(next) = seen.last().and_then(|last| base_def(db, *last)) {
            if next == def {
                return Err(format!("`{}` extends itself", def.name(db)).into());
            }
            if seen.contains(&next) {
                // The classes in that circle report it.
                return Err(ResolveError::AlreadyReported);
            }
            seen.push(next);
        }
        let is_class = |def: Def<'db>| matches!(def.head(db), Head::Class(_));
        if base_def(db, def).is_some_and(|base| !is_class(base)) {
            return Err("only a class can be extended".to_string().into());
        }
        match self.ty(expr) {
            Ty::Struct(base) => Ok(base),
            Ty::Error => Err(ResolveError::AlreadyReported),
            Ty::Enum(_) => Err("an enum cannot be extended".to_string().into()),
            _ => Err("only a class can be extended".to_string().into()),
        }
    }

    fn array(&mut self, span: Span, element: &Expr, dims: &[Expr]) -> Ty<'db> {
        let element = self.ty(element);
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

    /// Reads a parameter's type, and `mut` or `own` around it.
    fn param(&mut self, expr: &Expr) -> (Ty<'db>, Mode) {
        let (inner, mode) = match &expr.kind {
            ExprKind::Index(base, inner) if is_name(base, "mut") => (&**inner, Mode::Mut),
            ExprKind::Index(base, inner) if is_name(base, "own") => (&**inner, Mode::Own),
            _ => return (self.ty(expr), Mode::Read),
        };
        let ty = self.ty(inner);
        (self.lendable(ty, mode, expr.span), mode)
    }

    /// Reads the type in `mut[T]`, `own[T]`, or `new[T]`, or one that is in none
    /// of them.
    fn inside_mode(&mut self, expr: &Expr) -> Ty<'db> {
        match &expr.kind {
            ExprKind::Index(base, inner)
                if ["mut", "own", "new"].iter().any(|mode| is_name(base, mode)) =>
            {
                self.ty(inner)
            }
            _ => self.ty(expr),
        }
    }

    /// Reports a `ty` that cannot be wrapped in `mut` or `own`.
    fn lendable(&mut self, ty: Ty<'db>, mode: Mode, span: Span) -> Ty<'db> {
        match ty {
            Ty::Option(_) => self.error(span, "this cannot be optional yet"),
            ty if ty.is_view() => {
                let ty = ty.display(self.db);
                self.error(span, format!("a `{ty}` is always a read-only borrow"))
            }
            ty if ty.is_scalar() && mode == Mode::Mut => {
                let message = "a `mut` holds fields or elements; return a new value instead";
                self.error(span, message)
            }
            ty => ty,
        }
    }

    /// Reads what a function returns, and `mut` or `new` around it.
    fn returns(&mut self, expr: &Expr, def: Def<'db>) -> (Ty<'db>, Option<Lends>) {
        let (inner, lends) = match &expr.kind {
            ExprKind::Index(base, inner) if is_name(base, "mut") => (inner, Lends::Mut),
            ExprKind::Index(base, inner)
                if is_name(base, "new") && is_method_named(self.db, def, "__enter__") =>
            {
                (inner, Lends::New)
            }
            _ => return (self.ty(expr), None),
        };
        let ty = self.ty(inner);
        let ty = self.lendable(ty, Mode::Mut, expr.span);
        let is_external = matches!(def.head(self.db), Head::Function(f) if f.external.is_some());
        if export(self.db, def).is_some() || is_external {
            let message = "what a host calls cannot lend its result; return a value";
            return (self.error(expr.span, message), None);
        }
        match ty {
            Ty::Error | Ty::None => (Ty::Error, None),
            ty => (Ty::Slice(Box::new(ty)), Some(lends)),
        }
    }
}

/// Whether `def` is a method of this name.
fn is_method_named(db: &dyn Database, def: Def, name: &str) -> bool {
    let method = def.name(db).split_once('.');
    method.is_some_and(|(_, method)| method == name)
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
    let generics = instance.generic_bindings(db);
    let mut reader = Reader::new(db, def.file(db), &generics);
    let mut signature = Signature {
        params: Vec::new(),
        returns: Ty::None,
        lends: None,
        errors: Vec::new(),
    };
    let Head::Function(head) = def.head(db) else {
        return signature;
    };
    if let Some((class, short)) = def.name(db).split_once('.')
        && let Some(base) = resolve(db, def.file(db), class.into())
            .and_then(|class| base_def(db, class))
        && let Some((_, owner)) = static_of(db, base, short)
        // Extending one of these is refused already.
        && short != "__init__"
    {
        let message = format!("`{}` already has a `{short}`", owner.name(db));
        reader.error(Span::default(), message);
    }
    let mut params = head.params.iter();
    if let Some(receiver) = head.receiver {
        signature.params.extend(receiver_param(
            &mut reader,
            instance,
            receiver,
            params.next(),
        ));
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
        if let Some(message) = misused(db, &ty) {
            let span = param.ty.as_ref().map_or(param.span, |ty| ty.span);
            reader.error(span, message);
        }
        let mut others = signature.params.iter();
        if others.any(|p: &Param| p.name == param.name) {
            reader.error(param.span, format!("`{}` is declared twice", param.name));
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
        (signature.returns, signature.lends) = reader.returns(returns, def);
        if matches!(
            checked_size(db, &signature.returns),
            Err(SizeError::TooLarge)
        ) {
            reader.error(returns.span, "return type exceeds maximum allowed size");
        }
        if let Some(message) = misused(db, &signature.returns) {
            reader.error(returns.span, message);
        }
        if head.receiver == Some(Receiver::Init)
            && !matches!(signature.returns, Ty::None | Ty::Error)
        {
            reader.error(returns.span, "`__init__` returns nothing");
            signature.returns = Ty::Error;
        }
        if is_method_named(db, def, "__exit__")
            && !matches!(signature.returns, Ty::None | Ty::Error)
        {
            reader.error(returns.span, "`__exit__` returns nothing");
        }
    }
    signature.errors = reader.errors;
    signature
}

/// Reads a method's `self`.
fn receiver_param<'db>(
    reader: &mut Reader<'_, 'db>,
    method: Instance<'db>,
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
    let written = first.ty.as_ref().map(|ty| match &ty.kind {
        ExprKind::Index(base, inner) if is_name(inner, "Self") => match &base.kind {
            ExprKind::Name(name) if name == "mut" => Some(Mode::Mut),
            ExprKind::Name(name) if name == "own" => Some(Mode::Own),
            _ => None,
        },
        _ => None,
    });
    let mode = match (receiver, written) {
        (Receiver::Init, written) => {
            if written.is_some() {
                reader.error(
                    first.span,
                    "`__init__` always writes to `self`; leave its type out",
                );
            }
            Mode::Init
        }
        (Receiver::Typed, None) => Mode::Borrow,
        (Receiver::Typed, Some(Some(mode))) => mode,
        (Receiver::Typed, Some(None)) => {
            let message = "`self` is a `mut[Self]`, an `own[Self]`, or has no type";
            reader.error(first.span, message);
            // Rather than report each change to it as well.
            Mode::Mut
        }
    };
    let def = method.def(reader.db);
    let (class, _) = def.name(reader.db).split_once('.')?;
    let class = resolve(reader.db, reader.file, class.to_string())?;
    let own = generics(class.head(reader.db)).len();
    let args = method.args(reader.db).get(..own)?.to_vec();
    if reaches_itself(reader.db, class) {
        return None;
    }
    Some(Param {
        name: first.name.clone(),
        span: first.span,
        ty: Ty::Struct(Instance::new(reader.db, class, args)),
        mode,
        default: None,
        positional_only: false,
        keyword_only: false,
    })
}

/// Whether `def` is the prelude's own `Quat`, rather than a module's.
pub(crate) fn is_quat<'db>(db: &'db dyn Database, class: Instance<'db>) -> bool {
    let def = class.def(db);
    def.name(db) == "Quat" && def.file(db) == Project::get(db).prelude(db)
}

/// A class's own `__init__`, if it has one.
pub(crate) fn init<'db>(db: &'db dyn Database, class: Instance<'db>) -> Option<Instance<'db>> {
    let def = class.def(db);
    let init = resolve(db, def.file(db), format!("{}.__init__", def.name(db)))?;
    Some(Instance::new(db, init, class.args(db).to_vec()))
}

/// Whether only a host can make a `ty`, because it is or holds a class that
/// says no way to make it.
pub(crate) fn is_host_made<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> bool {
    match ty {
        Ty::Struct(instance) if layout(db, *instance).is_recursive() => false,
        Ty::Struct(instance) => {
            let class_def = class(db, *instance);
            // A `@dataclass_transform` base class exists only to be extended.
            let is_base = matches!(
                instance.def(db).head(db),
                Head::Class(head) if head.dataclass_transform.is_some()
            );
            (class_def.kind == ClassKind::Plain && init(db, *instance).is_none() && !is_base)
                || class_def
                    .fields
                    .iter()
                    .any(|field| is_host_made(db, &field.ty))
        }
        Ty::Array(inner, _) | Ty::Option(inner) | Ty::FixedList(inner, _) => {
            is_host_made(db, inner)
        }
        Ty::Tuple(all) | Ty::Union(all) => all.iter().any(|ty| is_host_made(db, ty)),
        _ => false,
    }
}

/// The classes and aliases that a definition's head names.
fn named<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Def<'db>> {
    fn walk<'a>(expr: &'a Expr, names: &mut Vec<&'a str>) {
        match &expr.kind {
            ExprKind::Name(name) => names.push(name),
            ExprKind::Index(a, b) | ExprKind::Binary(_, a, b) => {
                walk(a, names);
                walk(b, names);
            }
            ExprKind::Tuple(all) => all.iter().for_each(|expr| walk(expr, names)),
            _ => {}
        }
    }
    let mut names = Vec::new();
    let head = def.head(db);
    match head {
        Head::Class(class) => {
            let fields = class.fields.iter().filter_map(|field| field.ty.as_ref());
            let defaults = class.generics.iter().filter_map(|p| p.default.as_ref());
            let base = class.base.iter();
            let all = fields.chain(defaults).chain(base);
            all.for_each(|e| walk(e, &mut names));
        }
        Head::Alias(expr) => walk(expr, &mut names),
        _ => {}
    }
    names.retain(|name| generics(head).iter().all(|param| param.name != *name));
    let defs = names.into_iter();
    defs.filter_map(|name| resolve(db, def.file(db), name.into()))
        .collect()
}

/// Whether a generic class holds itself, or could: each version might then need
/// another, without end, so none is ever read.
#[salsa::tracked(returns(copy))]
pub fn reaches_itself<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    if generics(def.head(db)).is_empty() {
        return false;
    }
    let mut seen = Vec::new();
    let mut waiting = named(db, def);
    while let Some(next) = waiting.pop() {
        if next == def {
            return true;
        }
        if !seen.contains(&next) {
            seen.push(next);
            waiting.extend(named(db, next));
        }
    }
    false
}

/// What the type parameter `index` of a class is if nothing says.
pub(crate) fn default_arg<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    index: usize,
    errors: &mut Vec<Error>,
) -> Option<GenericArg<'db>> {
    let param = generics(def.head(db)).get(index)?;
    let expr = param.default.as_ref()?;
    if param.bound == Bound::Size {
        let mut reader = Reader::new(db, def.file(db), &[]);
        std::mem::swap(&mut reader.errors, errors);
        let size = reader.len(expr);
        *errors = reader.errors;
        return size.map(GenericArg::Size);
    }
    match read_type(db, def.file(db), &[], expr, errors) {
        Ty::Error => None,
        ty if ty == Ty::None || ty.is_view() => {
            errors.push(Error {
                span: expr.span,
                message: format!("a type parameter cannot be `{}`", ty.display(db)),
            });
            None
        }
        ty => Some(GenericArg::Type(ty)),
    }
}

/// The most types that one version of a function or class can be made of. A
/// function that calls itself with ever larger types would have no last version.
pub(crate) const MAX_WEIGHT: usize = 64;

/// What is wrong with where `ty` has a class, that only what is in the class
/// tells. Reading a type leaves this out, because a class can name itself in the
/// types of its own fields.
pub(crate) fn misused<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Option<String> {
    match ty {
        Ty::Option(inner) | Ty::Array(inner, _) | Ty::FixedList(inner, _) => misused(db, inner),
        Ty::Slice(inner) => misused(db, inner),
        Ty::Tuple(all) | Ty::Union(all) => all.iter().find_map(|ty| misused(db, ty)),
        Ty::Struct(of) => misused_args(db, of.def(db), of.args(db)),
        _ => None,
    }
}

/// The same for what stands for the type parameters of `def`.
pub(crate) fn misused_args<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    args: &[GenericArg<'db>],
) -> Option<String> {
    let params = generics(def.head(db)).iter();
    params.zip(args).find_map(|(param, arg)| {
        let GenericArg::Type(ty) = arg else {
            return None;
        };
        if ty.borrows(db) {
            let ty = ty.display(db);
            return Some(format!("a type parameter cannot be `{ty}`, which borrows"));
        }
        if let Bound::Extends(base) = &param.bound
            && *ty != Ty::Error
            && let Some(base) = extended(db, def, base, &mut Vec::new())
        {
            let extends = |of: &Instance<'db>| bases(db, *of).any(|other| other == base);
            if !matches!(ty, Ty::Struct(of) if extends(of)) {
                let base = Ty::Struct(base).display(db);
                let (name, ty) = (def.name(db), ty.display(db));
                return Some(format!(
                    "`{name}` works on what extends `{base}`, and `{ty}` does not"
                ));
            }
        }
        misused(db, ty)
    })
}

/// Instantiates `def` with `args`, returning an error if bounds/limits fail or
/// if the class definition itself has errors.
pub(crate) fn version<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    args: Vec<GenericArg<'db>>,
) -> Result<Instance<'db>, ResolveError> {
    if args.is_empty() {
        return Ok(Instance::plain(db, def));
    }
    if reaches_itself(db, def) {
        return Err(ResolveError::AlreadyReported);
    }
    let name = def.name(db);
    if args.iter().map(|arg| weight(db, arg)).sum::<usize>() > MAX_WEIGHT {
        return Err(format!("this `{name}` is made of too many types").into());
    }
    bounds(db, def, &args)?;
    let instance = Instance::new(db, def, args);
    if let Some(error) = class(db, instance).errors.first() {
        return if checked_as(db, def)
            .iter()
            .all(|check| class(db, *check).errors.is_empty())
        {
            Err(format!("in `{}`: {}", instance.display(db), error.message).into())
        } else {
            Err(ResolveError::AlreadyReported)
        };
    }
    Ok(instance)
}

/// Checks that each of `args` is one that `T: (f32, f64)` lists. [`misused_args`]
/// checks `T: Base`.
pub(crate) fn bounds<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    args: &[GenericArg<'db>],
) -> Result<(), String> {
    for (param, arg) in generics(def.head(db)).iter().zip(args) {
        let (Bound::OneOf(_), GenericArg::Type(ty)) = (&param.bound, arg) else {
            continue;
        };
        let all = bound_types(db, def, &param.bound, &mut Vec::new());
        if !all.contains(ty) && *ty != Ty::Error {
            let all: Vec<_> = all.iter().map(|ty| ty.display(db)).collect();
            let (name, ty) = (def.name(db), ty.display(db));
            let all = all.join("` or `");
            return Err(format!("`{name}` works on `{all}`, not on `{ty}`"));
        }
    }
    Ok(())
}

/// Reads a class. A definition of another kind gives an empty one.
#[salsa::tracked]
pub fn class<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Class<'db> {
    let def = instance.def(db);
    let generics = instance.generic_bindings(db);
    let mut reader = Reader::new(db, def.file(db), &generics);
    let mut class = Class {
        kind: ClassKind::Dataclass,
        copy: false,
        keyword_only: false,
        base: None,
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
        let makes_itself = init(db, instance).is_some();
        if let Some(expr) = &head.base {
            match reader.base(def, expr) {
                Ok(base) => extend(&mut reader, &mut class, base, expr.span),
                Err(ResolveError::Message(message)) => {
                    reader.error(expr.span, message);
                }
                Err(ResolveError::AlreadyReported) => {}
            }
        }
        if makes_itself {
            class.kind = ClassKind::Plain;
        }
        for field in &head.fields {
            let ty = field.ty.as_ref().map_or(Ty::Error, |ty| reader.ty(ty));
            if ty == Ty::None {
                reader.error(field.span, "a field cannot be only `None`");
            }
            if makes_itself && field.default.is_some() {
                reader.error(field.span, "set this in `__init__`");
            }
            if let Some(other) = class.field_index(&field.name) {
                let owner = class.fields[other].owner.def(db);
                let message = if owner == def {
                    format!("`{}` is declared twice", field.name)
                } else {
                    format!("`{}` already has a `{}`", owner.name(db), field.name)
                };
                reader.error(field.span, message);
            }
            class.fields.push(Field {
                name: field.name.clone(),
                span: field.span,
                ty,
                default: field.default.clone(),
                owner: instance,
            });
        }
    }
    class.errors = reader.errors;
    class
}

/// Adds what `class_def` inherits from `base`.
fn extend<'db>(
    reader: &mut Reader<'_, 'db>,
    class_def: &mut Class<'db>,
    base: Instance<'db>,
    span: Span,
) {
    let db = reader.db;
    if init(db, base).is_some() {
        let name = base.def(db).name(db);
        let message = format!("`{name}` has its own `__init__`, so nothing can extend it yet");
        reader.error(span, message);
        return;
    }
    class_def.base = Some(base);
    class_def.fields.clone_from(&class(db, base).fields);
    if let Some(transform) = bases(db, base).find_map(|base| match base.def(db).head(db) {
        Head::Class(head) => head.dataclass_transform,
        _ => None,
    }) {
        class_def.kind = ClassKind::Dataclass;
        class_def.keyword_only = transform.kw_only_default;
    }
}

/// `class`, the one that it extends, and so on.
pub(crate) fn bases<'db>(
    db: &'db dyn Database,
    instance: Instance<'db>,
) -> impl Iterator<Item = Instance<'db>> {
    std::iter::successors(Some(instance), |of| class(db, *of).base)
}

/// Finds a method of `class` or of one that it extends, and which of these has
/// it.
pub(crate) fn method_of<'db>(
    db: &'db dyn Database,
    class: Instance<'db>,
    name: &str,
) -> Option<(Def<'db>, Instance<'db>)> {
    bases(db, class).find_map(|owner| {
        let def = owner.def(db);
        let method = resolve(db, def.file(db), format!("{}.{name}", def.name(db)))?;
        Some((method, owner))
    })
}

/// The same for what can be called on the class itself, whatever its type
/// parameters are.
pub(crate) fn static_of<'db>(
    db: &'db dyn Database,
    mut class: Def<'db>,
    name: &str,
) -> Option<(Def<'db>, Def<'db>)> {
    let mut seen = Vec::new();
    // One that extends itself reports it.
    while !seen.contains(&class) {
        let method = format!("{}.{name}", class.name(db));
        if let Some(method) = resolve(db, class.file(db), method) {
            return Some((method, class));
        }
        seen.push(class);
        class = base_def(db, class)?;
    }
    None
}

/// The class that `def` says it extends, whatever is wrong with that.
fn base_def<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Def<'db>> {
    let Head::Class(head) = def.head(db) else {
        return None;
    };
    let base = match &head.base.as_ref()?.kind {
        ExprKind::Index(base, _) => &base.kind,
        kind => kind,
    };
    match base {
        ExprKind::Name(name) => resolve(db, def.file(db), name.clone()),
        _ => None,
    }
}

/// Reads an enum, which is never generic.
pub(crate) fn enumeration<'db>(db: &'db dyn Database, def: Def<'db>) -> &'db Class<'db> {
    class(db, Instance::plain(db, def))
}

/// Errors that need the classes a class's fields name.
pub(crate) fn class_errors<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Vec<Error> {
    let def = instance.def(db);
    if reaches_itself(db, def) {
        return vec![Error {
            span: Span::default(),
            message: format!("`{}` contains itself", def.name(db)),
        }];
    }
    let class_def = class(db, instance);
    let mut errors = class_def.errors.clone();
    let mut error = |span, message| errors.push(Error { span, message });
    match layout(db, instance).error {
        Some(SizeError::Recursive) => {
            error(
                Span::default(),
                format!("`{}` contains itself", def.name(db)),
            );
            return errors;
        }
        Some(SizeError::TooLarge) => {
            error(
                Span::default(),
                format!("`{}` exceeds the maximum allowed size", def.name(db)),
            );
        }
        None => {}
    }
    let (copy, base) = match def.head(db) {
        Head::Class(head) => (head.copy, head.base.as_ref()),
        _ => (None, None),
    };
    if let (Some(expr), Some(base)) = (base, class_def.base)
        && let Some(message) = misused(db, &Ty::Struct(base))
    {
        error(expr.span, message);
    }
    for field in class_def
        .fields
        .iter()
        .filter(|field| field.owner == instance)
    {
        if let Some(message) = misused(db, &field.ty) {
            error(field.span, message);
        }
    }
    // One version of a generic class that is Copy is enough. A version whose
    // base is refused lacks its fields, and that is reported already.
    let never_copy = |name: &str| {
        checked_as(db, def).iter().all(|inst| {
            class(db, *inst)
                .fields
                .iter()
                .find(|field| field.name == name)
                .is_some_and(|field| !field.ty.is_copy_with(db, true))
        })
    };
    for field in &class_def.fields {
        if class_def.copy && never_copy(&field.name) {
            let message = format!("`{}.{}` is not Copy", def.name(db), field.name);
            error(copy.unwrap_or_default(), message);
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
    pub(crate) const ZERO: Self = Size { size: 0, align: 1 };

    fn scalar(size: u32) -> Self {
        Size { size, align: size }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum SizeError {
    Recursive,
    TooLarge,
}

/// An alignment padding gap inside a struct or tuple layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Padding {
    pub offset: u32,
    pub len: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Layout {
    pub size: Size,
    /// Byte offset of each field, in declaration order.
    pub offsets: Vec<u32>,
    /// Alignment padding gaps within the layout.
    pub padding: Vec<Padding>,
    /// Set if the layout is recursive or overflows [`MAX_SIZE`].
    pub error: Option<SizeError>,
}

impl Layout {
    pub(crate) fn is_recursive(&self) -> bool {
        self.error == Some(SizeError::Recursive)
    }

    fn checked_size(&self) -> Result<Size, SizeError> {
        match self.error {
            Some(err) => Err(err),
            None => Ok(self.size),
        }
    }
}

/// Maximum total byte size permitted for any single value.
pub(crate) const MAX_SIZE: u32 = 1 << 30;

/// Lays `types` out as the fields of a C struct.
pub(crate) fn struct_layout<'a, 'db: 'a>(
    db: &'db dyn Database,
    types: impl Iterator<Item = &'a Ty<'db>>,
) -> Layout {
    extended_layout(db, None, types)
}

/// Lays `types` out after `base`.
fn extended_layout<'a, 'db: 'a>(
    db: &'db dyn Database,
    base: Option<&Layout>,
    types: impl Iterator<Item = &'a Ty<'db>>,
) -> Layout {
    let Layout {
        size: Size {
            size: mut at,
            mut align,
        },
        mut offsets,
        mut padding,
        mut error,
    } = base.cloned().unwrap_or(Layout {
        size: Size::ZERO,
        offsets: Vec::new(),
        padding: Vec::new(),
        error: None,
    });
    let mut pad = |at: u32, align: u32, error: &mut Option<SizeError>| -> u32 {
        match at.checked_next_multiple_of(align) {
            Some(next) if next <= MAX_SIZE => {
                if next > at {
                    padding.push(Padding {
                        offset: at,
                        len: next - at,
                    });
                }
                next
            }
            _ => {
                error.get_or_insert(SizeError::TooLarge);
                MAX_SIZE
            }
        }
    };
    for ty in types {
        let field = match checked_size(db, ty) {
            Ok(field) => field,
            Err(err) => {
                error = Some(err);
                break;
            }
        };
        at = pad(at, field.align, &mut error);
        offsets.push(at);
        match at.checked_add(field.size) {
            Some(next) if next <= MAX_SIZE => at = next,
            _ => {
                error.get_or_insert(SizeError::TooLarge);
                at = MAX_SIZE;
            }
        }
        align = align.max(field.align);
    }
    let size = pad(at, align, &mut error);
    Layout {
        size: Size { size, align },
        offsets,
        padding,
        error,
    }
}

#[salsa::tracked(cycle_result = recursive_layout)]
pub fn layout<'db>(db: &'db dyn Database, instance: Instance<'db>) -> Layout {
    let class_def = class(db, instance);
    // Its base is all of its start, with the padding at its end, so that what
    // writes a whole base cannot write to the fields after that.
    let base = class_def.base.map(|base| layout(db, base));
    let inherited = base.map_or(0, |base| base.offsets.len());
    let own = class_def.fields.iter().skip(inherited);
    extended_layout(db, base, own.map(|field| &field.ty))
}

fn recursive_layout<'db>(_: &'db dyn Database, _: salsa::Id, _: Instance<'db>) -> Layout {
    Layout {
        size: Size::ZERO,
        offsets: Vec::new(),
        padding: Vec::new(),
        error: Some(SizeError::Recursive),
    }
}

/// Where a `FixedList`'s elements start, after its length.
pub(crate) fn list_items(element: Size) -> u32 {
    4_u32.next_multiple_of(element.align)
}

/// Where a union's tag is: after its largest member. It holds the index of the
/// class that is there.
pub(crate) fn union_tag<'db>(db: &'db dyn Database, all: &[Ty<'db>]) -> u32 {
    let sizes = all.iter().filter_map(|ty| size(db, ty));
    sizes.map(|size| size.size).max().unwrap_or(0)
}

/// Checks a `type` alias, which may also name a size.
pub(crate) fn alias_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut reader = Reader::new(db, def.file(db), &[]);
    reader.aliases.push(def);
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
        Ty::None | Ty::Error => Size::ZERO,
        Ty::Param(_) => Size::scalar(8),
        Ty::Enum(def) => Size::scalar(enumeration(db, *def).repr().bits() / 8),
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
        Ty::FixedList(element, len) => {
            let element = checked_size(db, element)?;
            let align = element.align.max(4);
            let count = len.known().unwrap_or(1);
            let room = check_mul(element.size, count)?;
            let raw = list_items(element)
                .checked_add(room)
                .ok_or(SizeError::TooLarge)?;
            Size {
                size: check_pad(raw, align)?,
                align,
            }
        }
        Ty::Tuple(all) => struct_layout(db, all.iter()).checked_size()?,
        Ty::Union(all) => {
            let mut max_size = Size::ZERO;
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
        Ty::FrameStr(len) => Size {
            size: len.known().unwrap_or(1),
            align: 1,
        },
        Ty::Struct(instance) => layout(db, *instance).checked_size()?,
    })
}

/// The size of `ty`, or `None` if it is recursive or exceeds [`MAX_SIZE`].
///
/// An optional value is its payload followed by a byte that is 1 when the
/// payload is there, so a pointer to one is also a pointer to the payload.
pub(crate) fn size<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Option<Size> {
    checked_size(db, ty).ok()
}

/// Maximum number of type-parameter combinations checked for one definition.
const MAX_COMBINATIONS: usize = 16;

/// Representative instances to check a function or class against: concrete
/// choices for bounded type parameters, `Ty::Param` for unbounded types, and
/// `Dim::Param` for size parameters.
#[salsa::tracked(returns(deref))]
pub fn checked_as<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Instance<'db>> {
    if let Head::Alias(_) | Head::Const { .. } = def.head(db) {
        return Vec::new();
    }
    let mut all = vec![Vec::new()];
    for param in generics(def.head(db)) {
        let choices = match &param.bound {
            Bound::Any => vec![GenericArg::Type(Ty::Param(param.name.clone()))],
            // The base itself, which has all that a body can use.
            Bound::Extends(base) => {
                let base = extended(db, def, base, &mut Vec::new());
                vec![GenericArg::Type(base.map_or(Ty::Error, Ty::Struct))]
            }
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

/// What is wrong with a definition's type parameters themselves.
pub(crate) fn generics_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = Vec::new();
    let (inherited, external) = match def.head(db) {
        Head::Function(head) => (head.inherited, head.external.is_some()),
        _ => (0, false),
    };
    let params = generics(def.head(db));
    for (i, param) in params.iter().enumerate().skip(inherited) {
        bound_types(db, def, &param.bound, &mut errors);
        if let Bound::Extends(base) = &param.bound {
            extended(db, def, base, &mut errors);
        }
        default_arg(db, def, i, &mut errors);
        if matches!(param.bound, Bound::Any | Bound::Extends(_)) && external {
            errors.push(Error {
                span: Span::default(),
                message: format!(
                    "an extern function lists its types, as in `{}: (f32, f64)`",
                    param.name
                ),
            });
        }
    }
    let first = params.iter().position(|param| param.default.is_some());
    if let Some(param) =
        first.and_then(|first| params[first..].iter().find(|param| param.default.is_none()))
    {
        errors.push(Error {
            span: Span::default(),
            message: format!("`{}` needs a default, as those before it have", param.name),
        });
    }
    if checked_as(db, def).len() > MAX_COMBINATIONS {
        errors.push(Error {
            span: Span::default(),
            message: format!("this lists over {MAX_COMBINATIONS} combinations of types"),
        });
    }
    errors
}

/// The class that `T: Frame` names.
fn extended<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    base: &Expr,
    errors: &mut Vec<Error>,
) -> Option<Instance<'db>> {
    match read_type(db, def.file(db), &[], base, errors) {
        Ty::Struct(base) => Some(base),
        Ty::Error => None,
        _ => {
            errors.push(Error {
                span: base.span,
                message: "a type parameter is `N: int` for a size, `T: Base` for what extends a \
                          class, or lists its types, as in `T: (f32, f64)`"
                    .into(),
            });
            None
        }
    }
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

/// The types that a head names, in terms of its own type parameters: each is a
/// [`Ty::Param`] or a [`Dim::Param`], whatever its bound is.
#[derive(Clone, Debug, PartialEq, SalsaValue)]
pub(crate) struct Patterns<'db> {
    /// The parameters of a function, or the fields of a class with those of its
    /// bases. One that cannot be read is an error, which its own definition
    /// reports.
    pub params: Vec<(String, Ty<'db>)>,
    pub returns: Ty<'db>,
}

/// Reads what a [`Matcher`] compares a call of `def` with.
#[salsa::tracked]
pub fn patterns<'db>(db: &'db dyn Database, def: Def<'db>) -> Patterns<'db> {
    let head = def.head(db);
    let args = generics(head).iter().map(|param| match param.bound {
        Bound::Size => GenericArg::Size(Dim::Param(param.name.clone())),
        _ => GenericArg::Type(Ty::Param(param.name.clone())),
    });
    let own = Instance::new(db, def, args.collect::<Vec<_>>());
    let Head::Function(head) = head else {
        return Patterns {
            params: field_patterns(db, own),
            returns: Ty::None,
        };
    };
    let names = own.generic_bindings(db);
    let mut reader = Reader::new(db, def.file(db), &names);
    reader.patterns = true;
    let params = head.params.iter().map(|param| {
        let ty = param.ty.as_ref().map(|ty| reader.inside_mode(ty));
        (param.name.clone(), ty.unwrap_or(Ty::Error))
    });
    let params = params.collect();
    let returns = head.returns.as_ref().map(|ty| reader.inside_mode(ty));
    Patterns {
        params,
        returns: returns.unwrap_or(Ty::None),
    }
}

fn field_patterns<'db>(db: &'db dyn Database, class: Instance<'db>) -> Vec<(String, Ty<'db>)> {
    let def = class.def(db);
    let Head::Class(head) = def.head(db) else {
        return Vec::new();
    };
    let names = class.generic_bindings(db);
    let mut reader = Reader::new(db, def.file(db), &names);
    reader.patterns = true;
    // This also refuses one that extends itself.
    let base = head.base.as_ref().and_then(|e| reader.base(def, e).ok());
    let mut fields = base.map_or_else(Vec::new, |base| field_patterns(db, base));
    for field in &head.fields {
        let ty = field.ty.as_ref().map(|ty| reader.ty(ty));
        fields.push((field.name.clone(), ty.unwrap_or(Ty::Error)));
    }
    fields
}

/// Works out what type parameters stand for, by comparing the [`Patterns`] of a
/// head with the types that a call has.
pub(crate) struct Matcher<'a, 'db> {
    pub db: &'db dyn Database,
    /// Each parameter, and what it is once known.
    pub known: Vec<(&'a str, Option<GenericArg<'db>>)>,
}

impl std::fmt::Debug for Matcher<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Matcher")
            .field("known", &self.known)
            .finish_non_exhaustive()
    }
}

impl<'db> Matcher<'_, 'db> {
    /// Whether `pattern` has a parameter that is not known yet.
    pub(crate) fn needs(&self, pattern: &Ty<'db>) -> bool {
        match pattern {
            Ty::Param(name) => self.is_unknown(name),
            Ty::Array(element, dims) => {
                self.needs(element) || dims.iter().any(|dim| self.needs_size(dim))
            }
            Ty::FixedList(element, room) => self.needs(element) || self.needs_size(room),
            Ty::FrameStr(size) => self.needs_size(size),
            Ty::Option(inner) | Ty::Slice(inner) => self.needs(inner),
            Ty::Tuple(all) | Ty::Union(all) => all.iter().any(|ty| self.needs(ty)),
            Ty::Struct(instance) => instance.args(self.db).iter().any(|arg| match arg {
                GenericArg::Type(ty) => self.needs(ty),
                GenericArg::Size(size) => self.needs_size(size),
            }),
            _ => false,
        }
    }

    fn needs_size(&self, pattern: &Dim) -> bool {
        matches!(pattern, Dim::Param(name) if self.is_unknown(name))
    }

    fn is_unknown(&self, name: &str) -> bool {
        self.known
            .iter()
            .any(|(param, arg)| *param == name && arg.is_none())
    }

    fn set(&mut self, name: &str, found: GenericArg<'db>) {
        if let Some((_, arg)) = self.known.iter_mut().find(|(param, _)| *param == name) {
            arg.get_or_insert(found);
        }
    }

    /// Learns from `ty` being passed where `pattern` is wanted. What does not
    /// match is reported later, against the types this finds.
    pub(crate) fn learn(&mut self, pattern: &Ty<'db>, ty: &Ty<'db>) {
        match (pattern, ty) {
            (Ty::Param(name), ty) => {
                if !matches!(ty, Ty::None | Ty::Error) && !ty.is_view() {
                    self.set(name, GenericArg::Type(ty.clone()));
                }
            }
            (Ty::Option(pattern), Ty::Option(ty)) => self.learn(pattern, ty),
            (Ty::Option(pattern), ty) => self.learn(pattern, ty),
            (Ty::Union(patterns), Ty::Union(all)) => {
                for ty in all {
                    self.learn_one_of(patterns, ty);
                }
            }
            (Ty::Union(patterns), ty) => self.learn_one_of(patterns, ty),
            (Ty::Struct(pattern), Ty::Struct(of)) if pattern.def(self.db) == of.def(self.db) => {
                let (patterns, args) = (pattern.args(self.db), of.args(self.db));
                for pair in patterns.iter().zip(args) {
                    match pair {
                        (GenericArg::Type(pattern), GenericArg::Type(ty)) => {
                            self.learn(pattern, ty);
                        }
                        (GenericArg::Size(pattern), GenericArg::Size(size)) => {
                            self.learn_size(pattern, size);
                        }
                        _ => {}
                    }
                }
            }
            (Ty::Array(pattern, wanted), Ty::Array(element, dims))
                if wanted.len() == dims.len() =>
            {
                self.learn(pattern, element);
                for (pattern, dim) in wanted.iter().zip(dims) {
                    self.learn_size(pattern, dim);
                }
            }
            (Ty::FixedList(pattern, wanted), Ty::FixedList(element, room)) => {
                self.learn(pattern, element);
                self.learn_size(wanted, room);
            }
            (Ty::FrameStr(pattern), Ty::FrameStr(size)) => self.learn_size(pattern, size),
            (Ty::Slice(pattern), Ty::Array(element, dims)) => {
                self.learn(pattern, &Ty::row(element, dims));
            }
            (Ty::Slice(pattern), Ty::FixedList(element, _) | Ty::Slice(element)) => {
                self.learn(pattern, element);
            }
            (Ty::Tuple(patterns), Ty::Tuple(all)) if patterns.len() == all.len() => {
                for (pattern, ty) in patterns.iter().zip(all) {
                    self.learn(pattern, ty);
                }
            }
            _ => {}
        }
    }

    /// Learns from a `ty` that is one of a union: a version of a class in it,
    /// or else what a parameter in it stands for.
    fn learn_one_of(&mut self, patterns: &[Ty<'db>], ty: &Ty<'db>) {
        let def = |ty: &Ty<'db>| match ty {
            Ty::Struct(instance) => Some(instance.def(self.db)),
            _ => None,
        };
        let same = |pattern: &&Ty<'db>| def(pattern).is_some() && def(pattern) == def(ty);
        let is_param = |pattern: &&Ty<'db>| matches!(pattern, Ty::Param(_));
        if let Some(pattern) = patterns
            .iter()
            .find(same)
            .or_else(|| patterns.iter().find(is_param))
        {
            self.learn(pattern, ty);
        }
    }

    fn learn_size(&mut self, pattern: &Dim, size: &Dim) {
        if let Dim::Param(name) = pattern {
            self.set(name, GenericArg::Size(size.clone()));
        }
    }
}

/// How many types `arg` is made of.
pub(crate) fn weight(db: &dyn Database, arg: &GenericArg<'_>) -> usize {
    fn type_weight(db: &dyn Database, ty: &Ty<'_>) -> usize {
        1 + match ty {
            Ty::Array(inner, _)
            | Ty::Option(inner)
            | Ty::FixedList(inner, _)
            | Ty::Slice(inner) => type_weight(db, inner),
            Ty::Tuple(all) | Ty::Union(all) => all.iter().map(|ty| type_weight(db, ty)).sum(),
            Ty::Struct(class) => class.args(db).iter().map(|arg| weight(db, arg)).sum(),
            _ => 0,
        }
    }
    match arg {
        GenericArg::Type(ty) => type_weight(db, ty),
        GenericArg::Size(_) => 1,
    }
}
