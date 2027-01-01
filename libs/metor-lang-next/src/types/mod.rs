//! Types.

use salsa::{Database, SalsaValue};
use smallvec::{SmallVec, smallvec};

use crate::db::Def;

mod classes;
mod functions;
mod generic;
mod impls;
mod protocols;
mod read;
mod type_args;

#[cfg(feature = "verify")]
pub(crate) use classes::ADDRESS;
pub(crate) use classes::{
    Field, Size, class, class_contents, class_errors, class_grows, field_default, field_offset,
    init, is_recursive, size, value_offset,
};
pub(crate) use functions::{APPLY, CALL, RETURNS_SLICE, as_value};
pub(crate) use generic::{
    Bound, Const, Instance, Needs, TypeParam, grows, type_params, written_type_params,
};
pub(crate) use protocols::{BINARY, ENTER, EXIT, UNARY, conforms, declared};
pub(crate) use read::{Param, Reader, Signature, alias, signature, written_types};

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
}

impl Int {
    const ALL: [Int; 8] = [
        Int::I8,
        Int::I16,
        Int::I32,
        Int::I64,
        Int::U8,
        Int::U16,
        Int::U32,
        Int::U64,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Int::I8 => "i8",
            Int::I16 => "i16",
            Int::I32 => "i32",
            Int::I64 => "i64",
            Int::U8 => "u8",
            Int::U16 => "u16",
            Int::U32 => "u32",
            Int::U64 => "u64",
        }
    }

    pub(crate) fn bits(self) -> u32 {
        match self {
            Int::I8 | Int::U8 => 8,
            Int::I16 | Int::U16 => 16,
            Int::I32 | Int::U32 => 32,
            Int::I64 | Int::U64 => 64,
        }
    }

    pub(crate) fn is_signed(self) -> bool {
        matches!(self, Int::I8 | Int::I16 | Int::I32 | Int::I64)
    }

    pub(crate) fn min(self) -> i128 {
        match self.is_signed() {
            true => -(1 << (self.bits() - 1)),
            false => 0,
        }
    }

    pub(crate) fn max(self) -> i128 {
        self.min() + (1 << self.bits()) - 1
    }

    pub(crate) fn contains(self, value: i128) -> bool {
        (self.min()..=self.max()).contains(&value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Float {
    F32,
    F64,
}

impl Float {
    /// The nearest value that it has.
    pub(crate) fn round(self, value: f64) -> f64 {
        match self {
            Float::F32 => f64::from(value as f32),
            Float::F64 => value,
        }
    }
}

/// What a [`Ty::Unknown`] can turn out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum CanBe {
    /// Any number, as a literal like `1` can.
    Number,
    /// Any integer, as a variable that is made of `1` can.
    Int,
    Float,
    /// Any type, as the `T` of a function that is called can.
    Any,
    /// Any constant, as the `N: u32` of one can.
    Const,
}

/// What a type parameter stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum ParamKind {
    Type,
    /// One of some numbers.
    Number,
    /// A constant, so that it is no type of a value.
    Const,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum Ty<'db> {
    Int(Int),
    Float(Float),
    Bool,
    /// What a function without a result returns.
    None,
    Enum(Def<'db>),
    Class(Instance<'db>),
    Option(Optional<'db>),
    Union(Union<'db>),
    Tuple(Tuple<'db>),
    Array(Array<'db>),
    Slice(Slice<'db>),
    /// A type parameter, in the function that has it.
    Param {
        of: TypeParam<'db>,
        kind: ParamKind,
    },
    /// The `Literal[3]` in a type.
    Const(Const<'db>),
    /// One that the checker has yet to find out, by its place in a table of
    /// those: that of a literal, or what a call has for a type parameter. None is
    /// left in what the checker returns.
    Unknown {
        id: usize,
        can_be: CanBe,
    },
    /// Of something that is reported already, so that nothing else is said
    /// about it.
    Error,
}

/// `T | None`, whose `T` is neither optional nor `None`.
#[salsa::interned(debug)]
pub(crate) struct Optional<'db> {
    #[returns(copy)]
    pub(crate) of: Ty<'db>,
}

/// `A | B`, which holds at least two classes, each of them once.
#[salsa::interned(debug)]
pub(crate) struct Union<'db> {
    #[returns(deref)]
    pub(crate) all: Vec<Ty<'db>>,
}

/// `tuple[A, B]`, which holds at least two values, or any number that a `Fn` takes.
#[salsa::interned(debug)]
pub(crate) struct Tuple<'db> {
    #[returns(deref)]
    pub(crate) all: Vec<Ty<'db>>,
}

/// `Array[T, N]`, which always holds `N` values. One with two dimensions is an
/// array of its rows.
#[salsa::interned(debug)]
pub(crate) struct Array<'db> {
    #[returns(copy)]
    pub(crate) of: Ty<'db>,
    /// A [`Ty::Const`], or what stands for one.
    #[returns(copy)]
    pub(crate) len: Ty<'db>,
}

impl<'db> Array<'db> {
    /// How many values it holds, if that is no type parameter.
    pub(crate) fn count(self, db: &'db dyn Database) -> Option<u32> {
        match self.len(db) {
            Ty::Const(len) => u32::try_from(len.value(db)).ok(),
            _ => None,
        }
    }
}

/// `Slice[T]`, which borrows any number of values that are next to each other. It
/// is where the first one is, and how many there are.
#[salsa::interned(debug)]
pub(crate) struct Slice<'db> {
    #[returns(copy)]
    pub(crate) of: Ty<'db>,
}

/// Says that a signal calls itself, by way of others or not.
pub(crate) fn reaches_itself(name: &str) -> String {
    format!("`{name}` calls itself, so there would be no end to what it remembers")
}

impl<'db> Ty<'db> {
    /// What a length or an index is.
    pub(crate) const U32: Ty<'static> = Ty::Int(Int::U32);
    pub(crate) const I64: Ty<'static> = Ty::Int(Int::I64);
    pub(crate) const F64: Ty<'static> = Ty::Float(Float::F64);

    pub(crate) fn is_number(self) -> bool {
        match self {
            Ty::Int(_) | Ty::Float(_) => true,
            Ty::Param { kind, .. } => kind == ParamKind::Number,
            Ty::Unknown { can_be, .. } => !matches!(can_be, CanBe::Any | CanBe::Const),
            _ => false,
        }
    }

    /// Whether it is an integer, whatever its width.
    pub(crate) fn is_integer(self) -> bool {
        let can_be = CanBe::Int;
        matches!(self, Ty::Int(_))
            || matches!(self, Ty::Unknown { can_be: known, .. } if known == can_be)
    }

    /// Whether it has fields or elements of its own, which can change one by one.
    pub(crate) fn has_parts(self, db: &'db dyn Database) -> bool {
        let ty = self.payload(db);
        !ty.is_scalar() && !matches!(ty, Ty::Slice(_))
    }

    /// Whether a value of it fits in a register. All others live in memory.
    pub(crate) fn is_scalar(self) -> bool {
        self.is_number() || matches!(self, Ty::Bool | Ty::Enum(_))
    }

    pub(crate) fn is_copy(self, db: &'db dyn Database) -> bool {
        match self {
            Ty::Class(of) if of.is_function(db) => true,
            Ty::Class(of) => {
                let is_derived = class(db, of.def(db)).copy.is_some();
                is_derived && of.types(db).iter().all(|ty| ty.is_copy(db))
            }
            Ty::Option(of) => of.of(db).is_copy(db),
            Ty::Union(of) => of.all(db).iter().all(|ty| ty.is_copy(db)),
            Ty::Tuple(_) | Ty::Array(_) => self.values(db).iter().all(|ty| ty.is_copy(db)),
            Ty::Param { of, .. } => of.bound(db).needs().is_none_or(|needs| needs.copy),
            // Moving one that turns out to be `Copy` does no harm.
            Ty::Unknown { can_be, .. } => can_be != CanBe::Any,
            _ => true,
        }
    }

    /// `T` for a `T | None`, and any other type for itself.
    pub(crate) fn payload(self, db: &'db dyn Database) -> Ty<'db> {
        match self {
            Ty::Option(of) => of.of(db),
            ty => ty,
        }
    }

    pub(crate) fn optional(self, db: &'db dyn Database) -> Ty<'db> {
        Ty::Option(Optional::new(db, self))
    }

    /// The types of what is in a tuple or an array.
    pub(crate) fn values(self, db: &'db dyn Database) -> SmallVec<[Ty<'db>; 4]> {
        match self {
            Ty::Tuple(of) => of.all(db).into(),
            Ty::Array(of) => smallvec![of.of(db)],
            _ => SmallVec::new(),
        }
    }

    /// What source writes in the brackets of a type, or what an optional or a
    /// union is made of. The length of an array is the second of two.
    pub(crate) fn inside(self, db: &'db dyn Database) -> SmallVec<[Ty<'db>; 4]> {
        match self {
            Ty::Tuple(of) => of.all(db).into(),
            Ty::Array(of) => smallvec![of.of(db), of.len(db)],
            Ty::Slice(of) => smallvec![of.of(db)],
            Ty::Option(of) => smallvec![of.of(db)],
            Ty::Union(of) => of.all(db).into(),
            Ty::Class(of) => of.types(db).into(),
            _ => SmallVec::new(),
        }
    }

    /// The same type, but made of these instead.
    pub(crate) fn with_inside(self, db: &'db dyn Database, all: &[Ty<'db>]) -> Ty<'db> {
        match self {
            _ if all.contains(&Ty::Error) => Ty::Error,
            Ty::Tuple(_) => Ty::Tuple(Tuple::new(db, all.to_vec())),
            Ty::Array(_) => Ty::Array(Array::new(db, all[0], all[1])),
            Ty::Slice(_) => Ty::Slice(Slice::new(db, all[0])),
            Ty::Option(_) => all[0].optional(db),
            Ty::Union(_) => Ty::Union(Union::new(db, all.to_vec())),
            Ty::Class(of) => Ty::Class(Instance::new(db, of.def(db), all.to_vec())),
            ty => ty,
        }
    }

    /// This type with each that is inside it changed.
    pub(crate) fn map_inside(
        self,
        db: &'db dyn Database,
        change: impl FnMut(Ty<'db>) -> Ty<'db>,
    ) -> Ty<'db> {
        let parts = self.inside(db);
        if parts.is_empty() {
            return self;
        }
        let parts: SmallVec<[_; 4]> = parts.into_iter().map(change).collect();
        self.with_inside(db, &parts)
    }

    /// What is inside two types, in pairs, if they differ at most in that.
    pub(crate) fn beside(
        self,
        db: &'db dyn Database,
        other: Ty<'db>,
    ) -> Option<SmallVec<[(Ty<'db>, Ty<'db>); 4]>> {
        let (own, others) = (self.inside(db), other.inside(db));
        let is_alike = own.len() == others.len() && self.with_inside(db, &others) == other;
        is_alike.then(|| own.into_iter().zip(others).collect())
    }

    /// How many values an array has, over all its dimensions, or the most there can
    /// be if that is not known. Others are one.
    pub(crate) fn elements(self, db: &'db dyn Database) -> u32 {
        match self {
            Ty::Array(of) => {
                let len = of.count(db).unwrap_or(u32::MAX);
                of.of(db).elements(db).saturating_mul(len)
            }
            _ => 1,
        }
    }

    /// The types of the fields of a class, or of the parts of a tuple or an
    /// array.
    pub(crate) fn fields(self, db: &'db dyn Database) -> SmallVec<[Ty<'db>; 4]> {
        match self {
            Ty::Class(of) => of.field_types(db),
            Ty::Tuple(_) => self.values(db),
            Ty::Array(of) => {
                let len = of.count(db).expect("it is known where this matters");
                SmallVec::from_elem(of.of(db), len as usize)
            }
            _ => SmallVec::new(),
        }
    }

    /// This type, and those of all that is in a value of it. What a slice views is
    /// somewhere else.
    pub(crate) fn contents(self, db: &'db dyn Database) -> Vec<Ty<'db>> {
        let mut all = vec![self];
        match self {
            Ty::Class(of) => all.extend_from_slice(class_contents(db, of)),
            Ty::Option(of) => all.extend(of.of(db).contents(db)),
            Ty::Union(of) => all.extend(of.all(db).iter().flat_map(|ty| ty.contents(db))),
            Ty::Tuple(_) | Ty::Array(_) => {
                let parts = self.values(db).into_iter();
                all.extend(parts.flat_map(|ty| ty.contents(db)));
            }
            _ => {}
        }
        all
    }

    /// The types that slices in it view, however far that goes.
    pub(crate) fn viewed(self, db: &'db dyn Database) -> Vec<Ty<'db>> {
        let mut all = Vec::new();
        let mut waiting = vec![self];
        while let Some(ty) = waiting.pop() {
            for part in ty.contents(db) {
                if let Ty::Slice(of) = part
                    && !all.contains(&of.of(db))
                {
                    all.push(of.of(db));
                    waiting.push(of.of(db));
                }
            }
        }
        all
    }

    /// Whether a value of it has one of type `other` in it, or is one.
    pub(crate) fn contains(self, db: &'db dyn Database, other: Ty<'db>) -> bool {
        self.contents(db).contains(&other)
    }

    /// Whether `==` compares two of them, which it does part by part unless a class has
    /// an `__eq__`.
    pub(crate) fn has_equality(self, db: &'db dyn Database) -> bool {
        // A class can have a slice of itself.
        let mut seen = vec![self];
        let mut next = 0;
        while let Some(ty) = seen.get(next).copied() {
            next += 1;
            let parts = match ty {
                _ if let Some(method) = ty.equality(db) => method.compared(db),
                Ty::Class(of)
                    if class(db, of.def(db)).dataclass && !is_recursive(db, of.def(db)) =>
                {
                    ty.fields(db)
                }
                Ty::Tuple(_) | Ty::Array(_) => ty.values(db),
                Ty::Slice(_) => ty.inside(db),
                Ty::Param { of, .. } if of.bound(db).needs().is_some_and(|needs| needs.eq) => {
                    continue;
                }
                _ if ty.is_scalar() => continue,
                _ => return false,
            };
            for part in parts {
                if !seen.contains(&part) {
                    seen.push(part);
                }
            }
        }
        true
    }

    /// Whether something in source says what methods it has.
    pub(crate) fn has_methods(self, db: &'db dyn Database) -> bool {
        match self {
            Ty::Class(_) | Ty::Array(_) | Ty::Slice(_) => true,
            Ty::Param { of, .. } => {
                let needs = of.bound(db).needs();
                needs.is_some_and(|needs| !needs.protocols.is_empty())
            }
            _ => false,
        }
    }

    /// Whether there is a slice in it, so that it borrows something.
    pub(crate) fn has_slice(self, db: &'db dyn Database) -> bool {
        let mut contents = self.contents(db).into_iter();
        !self.is_scalar() && contents.any(|ty| matches!(ty, Ty::Slice(_)))
    }

    /// Whether there is a slice in it, or a `T` that could have one.
    pub(crate) fn can_borrow(self, db: &'db dyn Database) -> bool {
        let mut contents = self.contents(db).into_iter();
        !self.is_scalar() && contents.any(|ty| ty.borrows())
    }

    /// Whether it is a slice, or a `T` that could be anything.
    fn borrows(self) -> bool {
        match self {
            Ty::Slice(_) => true,
            Ty::Param { kind, .. } => kind == ParamKind::Type,
            _ => false,
        }
    }

    /// How source writes it.
    pub(crate) fn show(self, db: &'db dyn Database) -> String {
        match self {
            // What it is if nothing says otherwise.
            Ty::Unknown { can_be, .. } => match can_be {
                CanBe::Float => "f64".into(),
                CanBe::Number | CanBe::Int => "i64".into(),
                CanBe::Any | CanBe::Const => "_".into(),
            },
            Ty::Param { of, .. } => of.name(db).to_string(),
            Ty::Int(int) => int.name().into(),
            Ty::Float(Float::F32) => "f32".into(),
            Ty::Float(Float::F64) => "f64".into(),
            Ty::Bool => "bool".into(),
            Ty::None => "None".into(),
            Ty::Enum(def) => def.name(db).to_string(),
            Ty::Class(of) => of.show(db),
            Ty::Option(of) => format!("{} | None", of.of(db).show(db)),
            Ty::Union(of) => {
                let all: Vec<_> = of.all(db).iter().map(|ty| ty.show(db)).collect();
                all.join(" | ")
            }
            Ty::Tuple(of) => {
                let all: Vec<_> = of.all(db).iter().map(|ty| ty.show(db)).collect();
                format!("tuple[{}]", all.join(", "))
            }
            Ty::Array(_) => {
                let (mut of, mut dims) = (self, String::new());
                while let Ty::Array(array) = of {
                    dims += &format!(", {}", array.len(db).show(db));
                    of = array.of(db);
                }
                format!("Array[{}{dims}]", of.show(db))
            }
            Ty::Slice(of) => format!("Slice[{}]", of.of(db).show(db)),
            Ty::Const(of) => format!("Literal[{}]", of.show(db)),
            Ty::Error => "?".into(),
        }
    }

    /// The number type that is called `name`.
    pub(crate) fn number(name: &str) -> Option<Ty<'static>> {
        match name {
            "f32" => Some(Ty::Float(Float::F32)),
            "f64" => Some(Ty::F64),
            _ => {
                let int = Int::ALL.into_iter().find(|int| int.name() == name);
                int.map(Ty::Int)
            }
        }
    }
}

/// How a function takes an argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Mode {
    /// `x: T`, which is its own from then on: a copy, or moved there.
    Own,
    /// `x: ref[T]`, which it can only read. A `self` without a type is one too.
    Read,
    /// `x: mut[T]`, which it can change where the caller has it.
    Change,
    /// The `self` of an `__init__`, which has nothing in it yet.
    Init,
}
