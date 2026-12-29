//! Host-facing metadata schema describing a compiled module's ABI.

use serde::{Deserialize, Serialize};

/// Custom WASM section and native symbol holding a module's [`Manifest`] as JSON.
pub const SECTION: &str = "lang.manifest";

/// Manifest schema version; incremented on breaking ABI or format changes.
pub const VERSION: u32 = 10;

/// Metadata embedded in a compiled module describing what a host can call, the
/// log buffer, and required native kernels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Manifest {
    /// Format version matching [`VERSION`].
    pub version: u32,
    /// Exported functions, ordered by module name and source position.
    pub functions: Vec<Function>,
    /// Constructors for classes accepted by `functions`, unless a field lacks
    /// a default and the class defines no `__init__`.
    pub constructors: Vec<Function>,
    /// Log buffer descriptor, or `None` if nothing in the module logs.
    pub log: Option<Log>,
    /// Built-in `nox` kernel names required by native machine code via
    /// [`Context`](crate::native::Context). WebAssembly modules bundle their
    /// own kernels.
    #[serde(default)]
    pub kernels: Vec<String>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            version: VERSION,
            functions: Vec::new(),
            constructors: Vec::new(),
            log: None,
            kernels: Vec::new(),
        }
    }
}

/// Where a module leaves what it logs, and how to read it.
///
/// At `at` are two `u32`s, how many bytes are used and how many records did not
/// fit, and then `size` bytes for the records. Each starts with the `u32` index
/// of its [`LogSite`]. The host sets both counts to 0 once it has read them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Log {
    pub at: u32,
    pub size: u32,
    pub sites: Vec<LogSite>,
}

/// One call that logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct LogSite {
    pub level: Level,
    /// Literal text, or text that the record holds.
    pub message: LogValue,
    pub file: String,
    pub line: u32,
    /// The size of its records, a multiple of 8.
    pub size: u32,
    pub fields: Vec<LogField>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct LogField {
    pub name: String,
    pub value: LogValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum LogValue {
    /// The same in every record.
    Text(String),
    /// A `ty` this many bytes into the record.
    At(u32, Type),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl std::fmt::Display for Level {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        })
    }
}

/// A function that a host can call.
///
/// Its parameters are passed directly. A number, a `bool`, an enum, a
/// `Timestamp`, and a `Duration` are passed by value. A [`Slice`](Type::Slice)
/// and a [`Str`](Type::Str) are two arguments, the address of the first element
/// and a `usize` that says how many there are. All else is one address, which is
/// null for the `None` of an [`Option`](Type::Option). A result that is not
/// passed by value goes to an address that comes before the parameters.
///
/// A WebAssembly module exports a function as its `name`. Machine code exports
/// it as `NAME.call`, and [`native`](crate::native) says what else is passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Function {
    /// A constructor is called `module.Class.__init__`, and takes the address
    /// of the memory to fill before its parameters.
    pub name: String,
    /// What the host's own decorator says, as in `system = export("system")`.
    pub tag: Option<String>,
    /// Its docstring, or empty.
    pub doc: String,
    pub at: Location,
    pub params: Vec<Param>,
    /// Bytes that `NAME.defaults` fills with the parameters' defaults, given
    /// their address. There is no such function if this is 0.
    pub defaults_size: u32,
    pub returns: Type,
    /// Bytes of the result.
    pub returns_size: u32,
    /// What it remembers between calls, if it is a node that calls nodes. Its
    /// address comes after the parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
}

/// What a node remembers. Whoever calls the node keeps it, and passes the same
/// one each time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Memory {
    /// Can be 0, and the function then still takes an address.
    pub size: u32,
    pub align: u32,
    /// The function that fills it in before the first call, given its address.
    pub constructor: String,
    pub parts: Vec<MemoryPart>,
}

/// What a node remembers for one of the calls in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct MemoryPart {
    /// The function that is called, and how many calls of it come before this
    /// one, as in `delta_0`. If the part is for one parameter, that follows, as
    /// in `delta_0.state`.
    pub name: String,
    /// Where the call is.
    pub at: Location,
    /// From the start of the whole memory.
    pub offset: u32,
    pub value: MemoryValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum MemoryValue {
    /// What a parameter has.
    Type(Type),
    /// What the calls in the called function remember.
    Parts(Vec<MemoryPart>),
}

/// Where something is in the source, for messages about it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Location {
    /// With its extension.
    pub file: String,
    /// From 1.
    pub line: u32,
    /// From 1, in bytes.
    pub column: u32,
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Param {
    pub name: String,
    pub at: Location,
    pub mode: Mode,
    /// Whether it comes before a `/`.
    pub positional_only: bool,
    /// Whether it comes after a `*`.
    pub keyword_only: bool,
    pub ty: Type,
    /// Bytes of its value.
    pub size: u32,
    pub align: u32,
    /// Where its default is in what `NAME.defaults` fills, if it has one.
    pub default: Option<u32>,
    /// Whether a node remembers what is in it. The host then uses the default
    /// for the first call only, and passes the same address each time.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remembered: bool,
}

/// What a function may do with an argument that is passed as an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum Mode {
    /// Only read it.
    Read,
    /// `mut[T]`: change it.
    Mut,
    /// `own[T]`: leave anything there, so nothing can use it again.
    Own,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Class {
    /// With its module, as in `frames.Imu`.
    pub name: String,
    /// Also with what each of its type parameters is, as in
    /// `rings.Ring[frames.Imu, Literal[8]]`.
    pub full_name: String,
    /// What each of its type parameters is.
    pub args: Vec<ClassArg>,
    /// Fully qualified ancestor class names from immediate base to root.
    pub bases: Vec<String>,
    pub size: u32,
    pub align: u32,
    pub fields: Vec<Field>,
}

impl Class {
    /// Its name without the module.
    pub fn short_name(&self) -> &str {
        self.name.rsplit('.').next().unwrap_or_default()
    }

    /// The function that makes one, if the module exports it.
    pub fn constructor(&self) -> String {
        format!("{}.__init__", self.full_name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum ClassArg {
    Type(Type),
    Size(u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Field {
    pub name: String,
    pub offset: u32,
    pub ty: Type,
    /// Has no default, so whoever makes one must write it.
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum Type {
    /// Only what a function returns can be this.
    None,
    /// A number or a `Timestamp`, by name. A `Duration` is the `i64` of its
    /// microseconds.
    Scalar(String),
    Bool,
    /// Numbers that belong together. `element` names the type of number. A
    /// `Quat` is one too.
    Tensor {
        element: String,
        shape: Vec<u32>,
    },
    Array {
        element: Box<Type>,
        len: u32,
    },
    /// UTF-8 in `len` bytes, the last of which is a NUL, and so is all after
    /// the text. This is Rust's `FrameStr`.
    Text {
        len: u32,
    },
    /// An unsigned integer of `size` bytes. A host must not pass any value
    /// but a member's.
    Enum {
        size: u32,
        members: Vec<(String, u64)>,
    },
    Class(Class),
    /// The value, and then a byte that is 1 if it is there.
    Option(Box<Type>),
    /// The value, and then at `tag` a byte with the index of its type.
    Union {
        members: Vec<Type>,
        tag: u32,
        size: u32,
    },
    /// A `u32` that says how many elements there are, and then room for `len`
    /// of them.
    List {
        element: Box<Type>,
        len: u32,
        size: u32,
    },
    /// Its items, and where each is.
    Tuple {
        items: Vec<(u32, Type)>,
        size: u32,
    },
    /// The address of elements that something else holds, and at 8 how many.
    Slice(Box<Type>),
    /// The same for the bytes of UTF-8 text.
    Str,
    /// A class inside its own description, which a [`Slice`](Type::Slice) of it
    /// leads to.
    Named(String),
}
