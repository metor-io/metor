//! What metor makes of the functions that a pack exports as systems.
//!
//! The compiler knows nothing of systems. It lists the functions that
//! `@system` marks with their types, and this finds the state, inputs, outputs,
//! and parameters among those. `metor-lang` includes this file in its tests,
//! so it uses nothing else of this crate.

use metor_lang::manifest::{
    Class, ClassArg, Field, Function, Location, Manifest, Mode, Param, Type,
};

/// The tag that the module's `system` gives a function.
const TAG: &str = "system";
const FRAME: &str = "metor.fsw.Frame";
const STATE: &str = "metor.fsw.State";
const INPUT: &str = "metor.fsw.Input";
const OUTPUT: &str = "metor.fsw.Output";

/// The most outputs a system can have, which is how many the stubs for ty know.
const MAX_OUTPUTS: usize = 16;

/// Whether metor adds a port with this name to each system.
fn is_reserved(name: &str) -> bool {
    matches!(name, "log" | "status")
}

/// A function that runs once in each cycle.
#[derive(Clone, Debug)]
pub(crate) struct System {
    /// What the pack exports it as.
    pub name: String,
    pub doc: String,
    /// What each of its arguments is, in order.
    pub args: Vec<Arg>,
    pub state: Option<State>,
    /// What the nodes that it calls remember.
    pub memory: Option<Memory>,
    pub inputs: Vec<Input>,
    /// What it takes as outputs, or the frame it returns.
    pub outputs: Vec<Output>,
    pub params: Block,
}

/// What an argument is, by index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Arg {
    State,
    Now,
    Input(usize),
    Output(usize),
    Param(usize),
    /// Comes last.
    Memory,
}

#[derive(Clone, Debug)]
pub(crate) struct Memory {
    pub size: u32,
    /// The function that fills it in, given its address.
    pub constructor: String,
}

#[derive(Clone, Debug)]
pub(crate) struct State {
    /// The full name of its class, with what it is generic over.
    pub name: String,
    pub size: u32,
    /// The function that makes it, and what that takes.
    pub constructor: String,
    pub params: Block,
}

/// Parameters in one block of memory. Those with defaults come first, where
/// the pack's `NAME.defaults` writes them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Block {
    pub fields: Vec<Field>,
    pub size: u32,
    /// How many of the bytes `NAME.defaults` fills.
    pub defaults: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Input {
    pub name: String,
    /// The system does not run until this has a sample.
    pub required: bool,
    /// The system reads every sample, not only the newest.
    pub queue: bool,
    pub frame: Class,
}

/// Bytes of an `Input`, which is a slice of the samples that the system has not
/// read, oldest first: the address of the first, and a `u32`, how many there
/// are. The system moves the start as it reads.
pub(crate) const QUEUE_SIZE: u32 = 16;
pub(crate) const QUEUE_LEN: u32 = 8;

/// An `Output` is two `u32`s, how many frames it holds and how many did not
/// fit, and then room for `depth` frames, which starts at
/// [`frames_at`](Output::frames_at).
#[derive(Clone, Debug)]
pub(crate) struct Output {
    /// Absent if the system returns the frame. The port is then named after it.
    pub name: Option<String>,
    pub depth: u32,
    pub frame: Class,
    /// Whether it returns the frame or `None`, which a byte after it says.
    pub optional: bool,
    /// Bytes that this takes.
    pub size: u32,
}

impl Output {
    /// Whether all its frames, and what says how many there are, are in `size`.
    pub(crate) fn fits(&self) -> bool {
        let frames = self.depth.checked_mul(self.frame.size);
        let end = frames.and_then(|frames| frames.checked_add(self.frames_at()));
        let end = end.and_then(|end| end.checked_add(self.optional.into()));
        self.frame.align > 0 && end.is_some_and(|end| end <= self.size)
    }

    /// Bytes before the first frame.
    pub(crate) fn frames_at(&self) -> u32 {
        match self.name {
            Some(_) => self.frame.align.max(8),
            None => 0,
        }
    }
}

/// What metor cannot run, and where that is in its source.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Refusal {
    pub at: Location,
    pub message: String,
}

impl core::fmt::Display for Refusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.at, self.message)
    }
}

/// Finds the systems in a manifest.
pub(crate) fn systems(manifest: &Manifest) -> Result<Vec<System>, Refusal> {
    let functions = manifest.functions.iter();
    let systems = functions.filter(|function| function.tag.as_deref() == Some(TAG));
    systems.map(|system| read(manifest, system)).collect()
}

fn error<T>(at: &Location, message: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal {
        at: at.clone(),
        message: message.into(),
    })
}

fn read(manifest: &Manifest, function: &Function) -> Result<System, Refusal> {
    let mut system = System {
        name: function.name.clone(),
        doc: function.doc.clone(),
        args: Vec::with_capacity(function.params.len()),
        state: None,
        memory: None,
        inputs: Vec::new(),
        outputs: Vec::new(),
        params: Block::default(),
    };
    let mut params = Vec::new();
    for param in &function.params {
        let at = &param.at;
        let mutable = param.mode == Mode::Mut;
        let class = match &param.ty {
            Type::Class(class) => Some(class),
            _ => None,
        };
        let name = param.name.clone();
        let arg = if let Some(class) = class.filter(|class| extends(class, STATE)) {
            if param.keyword_only || param.mode == Mode::Own || param.default.is_some() {
                return error(at, "a system's state is a `mut` before the `*`");
            }
            if system.state.is_some() {
                return error(at, "a system has one state");
            }
            system.state = Some(state(manifest, class, at)?);
            Arg::State
        } else if class.is_some_and(|class| class.name == OUTPUT) {
            if param.keyword_only {
                return error(at, "a system's outputs come before the `*`");
            }
            if !mutable || param.default.is_some() {
                return error(at, "an output is a `mut[Output[..]]`, without a default");
            }
            if is_reserved(&name) {
                return error(at, format!("metor adds a port named `{name}`"));
            }
            let Some((frame, depth)) = class.and_then(output) else {
                return error(at, "an `Output` holds a `Frame`");
            };
            check_frame(frame, at)?;
            system.outputs.push(Output {
                name: Some(name),
                depth,
                frame: frame.clone(),
                optional: false,
                size: param.size,
            });
            Arg::Output(system.outputs.len() - 1)
        } else if !param.keyword_only {
            if param.ty != Type::Scalar("Timestamp".into()) {
                return error(at, "a system's inputs and parameters follow a `*`");
            }
            if system.args.contains(&Arg::Now) || param.default.is_some() {
                return error(at, "a system takes the time once, without a default");
            }
            Arg::Now
        } else if class.is_some_and(|class| class.name == INPUT) {
            if !mutable || param.default.is_some() {
                return error(at, "an `Input` is a `mut[Input[..]]`, without a default");
            }
            let frame = class.and_then(|class| match &class.args[..] {
                [ClassArg::Type(ty)] => frame(ty),
                _ => None,
            });
            let Some(frame) = frame else {
                return error(at, "an `Input` holds a `Frame`");
            };
            check_frame(frame, at)?;
            system.inputs.push(Input {
                name,
                required: false,
                queue: true,
                frame: frame.clone(),
            });
            Arg::Input(system.inputs.len() - 1)
        } else if let Some(frame) = frame(payload(&param.ty)) {
            if param.mode != Mode::Read {
                return error(at, "a system's inputs are read-only");
            }
            if param.default.is_some() {
                return error(at, "an input has no default");
            }
            check_frame(frame, at)?;
            system.inputs.push(Input {
                name,
                required: !matches!(param.ty, Type::Option(_)),
                queue: false,
                frame: frame.clone(),
            });
            Arg::Input(system.inputs.len() - 1)
        } else {
            params.push(param);
            Arg::Param(params.len() - 1)
        };
        system.args.push(arg);
    }
    if let Some(memory) = &function.memory {
        system.memory = Some(Memory {
            size: memory.size,
            constructor: memory.constructor.clone(),
        });
        system.args.push(Arg::Memory);
    }
    if let Some(state) = &system.state {
        let taken = state.params.fields.iter();
        let same = |param: &&&Param| taken.clone().any(|field| field.name == param.name);
        if let Some(param) = params.iter().find(same) {
            let message = format!(
                "the system's state already has a parameter `{}`",
                param.name
            );
            return error(&param.at, message);
        }
    }
    system.params = block(params.into_iter(), function.defaults_size)?;
    if function.returns != Type::None {
        let Some(frame) = frame(payload(&function.returns)) else {
            let message = "a system returns a `Frame`, a `Frame | None`, or nothing; for \
                           several outputs, take `mut[Output[..]]` parameters";
            return error(&function.at, message);
        };
        if !system.outputs.is_empty() {
            let message = "a system that takes an `Output` returns nothing";
            return error(&function.at, message);
        }
        check_frame(frame, &function.at)?;
        system.outputs.push(Output {
            name: None,
            depth: 1,
            frame: frame.clone(),
            optional: matches!(function.returns, Type::Option(_)),
            size: function.returns_size,
        });
    }
    if system.outputs.len() > MAX_OUTPUTS {
        let message = format!("a system has at most {MAX_OUTPUTS} outputs");
        return error(&function.at, message);
    }
    Ok(system)
}

/// Refuses a frame that metor cannot publish.
fn check_frame(frame: &Class, at: &Location) -> Result<(), Refusal> {
    let name = frame.short_name();
    if is_reserved(&name.to_ascii_lowercase()) {
        let message = format!("metor has a frame named `{name}`; choose another name");
        return error(at, message);
    }
    for field in &frame.fields {
        if let Some(reason) = unshareable(&field.ty) {
            return error(at, format!("`{name}.{}`: {reason}", field.name));
        }
    }
    if !frame.args.is_empty() {
        let message = format!("`{name}` is generic, and telemetry has one name for each frame");
        return error(at, message);
    }
    Ok(())
}

fn extends(class: &Class, base: &str) -> bool {
    class.bases.iter().any(|name| name == base)
}

/// The type in an optional one.
fn payload(ty: &Type) -> &Type {
    match ty {
        Type::Option(inner) => inner,
        ty => ty,
    }
}

fn frame(ty: &Type) -> Option<&Class> {
    match ty {
        Type::Class(class) if extends(class, FRAME) => Some(class),
        _ => None,
    }
}

/// The frame that an `Output` holds, and how many of them.
fn output(class: &Class) -> Option<(&Class, u32)> {
    match &class.args[..] {
        [ClassArg::Type(ty), ClassArg::Size(depth)] if *depth > 0 => Some((frame(ty)?, *depth)),
        _ => None,
    }
}

fn state(manifest: &Manifest, class: &Class, at: &Location) -> Result<State, Refusal> {
    let constructor = class.constructor();
    let mut all = manifest.constructors.iter();
    let Some(found) = all.find(|function| function.name == constructor) else {
        let message = format!(
            "`{}` needs an `__init__`, or a default for each field",
            class.short_name()
        );
        return error(at, message);
    };
    if let Some(param) = found.params.iter().find(|param| param.mode != Mode::Read) {
        return error(&param.at, "a state's parameters are read-only");
    }
    Ok(State {
        name: class.full_name.clone(),
        size: class.size,
        constructor,
        params: block(found.params.iter(), found.defaults_size)?,
    })
}

/// Lays parameters out, with those that have no default after the others.
fn block<'a>(params: impl Iterator<Item = &'a Param>, defaults: u32) -> Result<Block, Refusal> {
    let mut size = defaults;
    let mut fields = Vec::new();
    for param in params {
        if param.mode != Mode::Read {
            return error(&param.at, "a system's parameters are read-only");
        }
        if let Some(message) = unshareable(&param.ty) {
            return error(&param.at, message);
        }
        let offset = match param.default {
            Some(offset) => offset,
            None => {
                let at = size.checked_next_multiple_of(param.align.max(1));
                let end = at.and_then(|at| Some((at, at.checked_add(param.size)?)));
                let Some((at, end)) = end else {
                    return error(&param.at, "this is too large");
                };
                size = end;
                at
            }
        };
        fields.push(Field {
            name: param.name.clone(),
            offset,
            ty: param.ty.clone(),
            required: param.default.is_none(),
        });
    }
    Ok(Block {
        fields,
        size,
        defaults,
    })
}

/// Why a parameter, or a field of a frame, cannot be a `ty`.
fn unshareable(ty: &Type) -> Option<&'static str> {
    match ty {
        Type::Scalar(name) if name == "usize" => {
            Some("`usize` has no fixed size; use `u32` or `u64`")
        }
        Type::None
        | Type::Bool
        | Type::Scalar(_)
        | Type::Tensor { .. }
        | Type::Text { .. }
        | Type::Enum { .. } => None,
        Type::Array { element, .. } => unshareable(element),
        Type::Class(class) if extends(class, STATE) => Some("a `State` cannot be shared"),
        Type::Class(class) => {
            let mut fields = class.fields.iter();
            fields.find_map(|field| unshareable(&field.ty))
        }
        Type::Option(_) => Some("only an input can be optional"),
        Type::Union { .. }
        | Type::List { .. }
        | Type::Tuple { .. }
        | Type::Slice(_)
        | Type::Str
        | Type::Named(_) => Some("a parameter or a frame's field cannot be of this type yet"),
    }
}
