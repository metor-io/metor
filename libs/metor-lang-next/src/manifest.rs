//! What a host needs to know to call a compiled module.

use serde::{Deserialize, Serialize};

/// The custom section of a WASM module that holds its [`Manifest`] as JSON.
pub const SECTION: &str = "lang.manifest";

/// The [`Manifest::version`] that this crate makes and reads.
pub const VERSION: u32 = 12;

/// What a module exports.
///
/// Each function is one of C, by the rules in [`By`]. Every value has the layout
/// that C gives it, on every machine, but an address inside one takes 8 bytes. A
/// result that is a scalar is returned. Any other goes to an address that the host
/// passes first, before the parameters.
///
/// Nothing checks what a host passes. It has to be right, as in Rust's `unsafe`:
///
/// - Each address is aligned, and has a value of its type, unless it is where a
///   result goes. [`Manifest::is_valid`] says whether bytes are such a value.
/// - Nothing overlaps with where a result goes, or with a [`By::Mut`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    /// What `@export` marks, in the order of modules and then of source.
    pub functions: Vec<Function>,
    /// What makes the classes that those take. Each returns one. There is none for
    /// a class that is generic, has a `Slice` in it, or needs what a host cannot
    /// pass.
    pub constructors: Vec<Function>,
    /// Every type that is used here, each of them once.
    pub types: Vec<Type>,
}

/// A place in [`Manifest::types`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TypeId(pub u32);

/// A function that a host can call by its `name`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Function {
    pub name: String,
    /// What the host's own decorator says, as in `system = export("system")`.
    pub tag: Option<String>,
    /// Its docstring, or empty.
    pub doc: String,
    pub at: Location,
    pub params: Vec<Param>,
    /// What `NAME_defaults` returns, if there is one: a field for each parameter
    /// that has a default. Those are the same each time.
    pub defaults: Option<TypeId>,
    pub returns: Option<TypeId>,
}

/// Where something is in the source, for messages about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    /// With its extension.
    pub file: String,
    /// From 1.
    pub line: u32,
    /// From 1, in bytes.
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub at: Location,
    /// Whether it comes before a `/`.
    pub positional_only: bool,
    /// Whether it comes after a `*`.
    pub keyword_only: bool,
    pub ty: TypeId,
    pub by: By,
}

/// How a host passes an argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum By {
    /// The scalar itself. An enum is its number. In WASM, all that has less than 32
    /// bits is extended to an `i32`, by its sign if it has one.
    Value,
    /// The address of one, which the function only reads.
    Ref,
    /// The address of what is in an [`Option`](Kind::Option), or null for `None`.
    /// The function only reads it.
    RefOrNull,
    /// The address of one, which the function can change.
    Mut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Type {
    /// As source writes it.
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// A byte that is 0 or 1.
    Bool,
    /// The type's name says which.
    Number,
    /// An unsigned integer, which is one of these.
    Enum { members: Vec<(String, u64)> },
    /// A class or a tuple. The fields of a tuple are called `0`, `1`, and so on. A
    /// `MaybeUninit` has none here, as nothing says whether there is a value.
    Class {
        /// Nothing for a tuple.
        class: Option<Class>,
        fields: Vec<Field>,
    },
    /// Elements that are next to each other.
    Array { element: TypeId, len: u32 },
    /// The address of the first element, and at 8 a `u32` that says how many there
    /// are.
    Slice { element: TypeId },
    /// A byte that is 1 if the value is there, or else 0. The value is at the offset that
    /// is the type's `align`.
    Option { inside: TypeId },
    /// A byte that says which of these it is. The value is where an optional has it.
    Union { members: Vec<TypeId> },
}

/// What says which class one is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Class {
    /// With its module, as in `frames.Imu`.
    pub name: String,
    /// What it has for each of its type parameters.
    pub args: Vec<Arg>,
    /// The protocols that it names, and those that they extend, with their modules.
    pub protocols: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arg {
    Type(TypeId),
    /// A number, a `bool`, or the number of an enum's member.
    Constant(i128),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub offset: u32,
    pub ty: TypeId,
    pub has_default: bool,
}

/// Why [`Manifest::parse`] cannot read one.
#[derive(Debug)]
pub enum ParseError {
    /// Another version of this crate made it.
    Version(u32),
    Json(serde_json::Error),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Version(found) => {
                write!(f, "the manifest has version {found}, not {VERSION}")
            }
            ParseError::Json(error) => write!(f, "this is no manifest: {error}"),
        }
    }
}

impl std::error::Error for ParseError {}

impl From<serde_json::Error> for ParseError {
    fn from(error: serde_json::Error) -> Self {
        ParseError::Json(error)
    }
}

impl Manifest {
    /// Reads what is in the [`SECTION`] of a module. This trusts it as much as the
    /// code that is beside it, and only checks the version.
    ///
    /// # Errors
    ///
    /// Says why it cannot be read.
    pub fn parse(json: &[u8]) -> Result<Self, ParseError> {
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        // First, because another version can have other fields.
        let Header { version } = serde_json::from_slice(json)?;
        if version != VERSION {
            return Err(ParseError::Version(version));
        }
        Ok(serde_json::from_slice(json)?)
    }

    pub fn ty(&self, id: TypeId) -> &Type {
        &self.types[id.0 as usize]
    }

    /// Whether `bytes` are a value of a type: whether each `bool`, enum, and tag in
    /// them is one that it can be. Compiled code relies on that. This does not look
    /// at what a slice views.
    pub fn is_valid(&self, ty: TypeId, bytes: &[u8]) -> bool {
        let ty = self.ty(ty);
        if bytes.len() != ty.size as usize {
            return false;
        }
        match &ty.kind {
            Kind::Number | Kind::Slice { .. } => true,
            Kind::Bool => bytes[0] < 2,
            Kind::Enum { members } => {
                let mut value = [0; 8];
                value[..bytes.len()].copy_from_slice(bytes);
                let value = u64::from_le_bytes(value);
                members.iter().any(|(_, member)| *member == value)
            }
            Kind::Class { fields, .. } => fields
                .iter()
                .all(|field| self.is_part_valid(field.ty, bytes, field.offset)),
            Kind::Array { element, len } => {
                let of = self.ty(*element);
                of.kind == Kind::Number
                    || (0..*len).all(|i| self.is_part_valid(*element, bytes, i * of.size))
            }
            Kind::Option { inside } => match bytes[0] {
                0 => true,
                1 => self.is_part_valid(*inside, bytes, ty.align),
                _ => false,
            },
            Kind::Union { members } => {
                let member = members.get(usize::from(bytes[0]));
                member.is_some_and(|member| self.is_part_valid(*member, bytes, ty.align))
            }
        }
    }

    /// The same for the part of `bytes` that starts at `at`.
    fn is_part_valid(&self, ty: TypeId, bytes: &[u8], at: u32) -> bool {
        let (start, size) = (at as usize, self.ty(ty).size as usize);
        self.is_valid(ty, &bytes[start..start + size])
    }
}
