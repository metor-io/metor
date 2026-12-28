//! What a compiled module tells the host that runs it.

use serde::{Deserialize, Serialize};

/// The custom section that holds a module's [`Manifest`] as JSON.
pub const SECTION: &str = "metor.manifest";

/// Changes when a host must treat a module differently.
pub const VERSION: u32 = 7;

/// What `step` returns when it ran.
pub const RAN: i32 = 0;
/// What `step` returns when a required input has no sample yet.
pub const WAITING: i32 = 1;

/// Metadata embedded in a compiled module describing its systems, log buffer,
/// and required native kernels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Manifest {
    /// Format version matching [`VERSION`].
    pub version: u32,
    pub systems: Vec<System>,
    /// Absent if nothing in the module logs.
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
            systems: Vec::new(),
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
    At(u32, FieldType),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

/// A system, whose entry points are exported as `NAME.init`, `NAME.params`,
/// and `NAME.step`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct System {
    pub name: String,
    /// Its docstring, or empty.
    pub doc: String,
    /// In the order `step` takes their addresses.
    pub inputs: Vec<Input>,
    /// In the order `step` takes their addresses.
    pub outputs: Vec<Output>,
    /// Zero if the system has no state, and then there is no `NAME.init`.
    pub state_size: u32,
    pub params_size: u32,
    pub params: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Input {
    pub name: String,
    /// The system does not run until this has a sample.
    pub required: bool,
    /// The system reads every sample, so `step` takes the address of a
    /// [`QUEUE_SIZE`] block instead of a sample's.
    pub queue: bool,
    pub frame: Frame,
}

/// Bytes of what `step` takes for an input that reads every sample: the address
/// of the first unread one, and two `u32`s.
///
/// The first, at [`QUEUE_COUNT`], is how many there are, oldest first. The
/// second, at [`QUEUE_READ`], is how many of them the system has read. The host
/// sets that to 0, and keeps the rest for the next step.
pub const QUEUE_SIZE: u32 = 16;
pub const QUEUE_COUNT: u32 = 8;
pub const QUEUE_READ: u32 = 12;

/// Frames that a step leaves for the host to publish.
///
/// `step` takes the address of two `u32`s, how many frames it wrote and how
/// many did not fit, and then space for `depth` frames, starting
/// [`frames_at`](Output::frames_at) bytes in. It sets both counts to 0 first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Output {
    /// Absent if the system returns the frame. The port is then named after it.
    pub name: Option<String>,
    /// How many frames one step can write.
    pub depth: u32,
    pub frame: Frame,
}

impl Output {
    /// Bytes before the first frame.
    pub fn frames_at(&self) -> u32 {
        self.frame.align.max(8)
    }

    /// Bytes that `step` needs for this, unless that is too many.
    pub fn size(&self) -> Option<u32> {
        let frames = self.frame.size.checked_mul(self.depth)?;
        frames.checked_add(self.frames_at())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Frame {
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub fields: Vec<Field>,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            name: String::new(),
            size: 0,
            align: 1,
            fields: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub struct Field {
    pub name: String,
    pub offset: u32,
    pub ty: FieldType,
    /// Has no default, so the host must write it.
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "compiler", derive(salsa::SalsaValue))]
pub enum FieldType {
    /// A number or a `Timestamp`, by name.
    Scalar(String),
    Bool,
    /// Numbers that telemetry shows as one value. `element` names the
    /// type of number.
    Tensor {
        element: String,
        shape: Vec<u32>,
    },
    Array {
        element: Box<FieldType>,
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
    Struct {
        size: u32,
        fields: Vec<Field>,
    },
}
