//! Makes machine code through LLVM.
//!
//! A local is a slot on the stack, which LLVM turns into a register if it can. Memory is
//! laid out as in WASM, and each scalar in it is aligned.
//!
//! A function takes a [`Context`](metor_lang_std::Context), then where a scalar result
//! goes, and then its parameters. It returns 0, or why it stopped, which each caller
//! returns too, because a machine's own trap would end the process.
//!
//! All is compiled at once, each time. While someone edits, WASM is what has to be fast.

mod emit;
mod jit;
mod number;
mod object;
#[cfg(feature = "shared")]
mod shared;

use std::collections::HashMap;

use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::builder::BuilderError;
use inkwell::context::Context;
use inkwell::module::{Linkage, Module};
use inkwell::targets::TargetMachine;
use inkwell::types::{BasicMetadataTypeEnum, BasicTypeEnum, IntType, PointerType};
use inkwell::values::{FunctionValue, PointerValue};
use inkwell::{AddressSpace, passes::PassBuilderOptions};
use salsa::Database;

pub use self::jit::Jit;
pub(crate) use self::jit::jit;
pub(crate) use self::object::object;
#[cfg(feature = "shared")]
pub(crate) use self::object::shared_library;
pub use self::object::{Machine, Object};
use crate::Diagnostic;
use crate::host::{Entry, Runs};
use crate::inline::{has_out, inline};
use crate::lower::lower_defaults;
use crate::mir::{Function, Home, Scalar};
use crate::types::{Float, Instance};
use crate::wasm::body;

/// Why there is no machine code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeError {
    /// This is wrong with the source.
    Source(Vec<Diagnostic>),
    /// Nothing provides the extern of this name.
    Missing(String),
    /// No export has this type, for which there is one in Rust.
    Unused(String),
    /// There is no machine code for this kind of machine.
    Machine(String),
    /// LLVM refuses what the compiler made.
    Llvm(String),
    /// The linker refuses it, or cannot run.
    Linker(String),
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeError::Source(errors) => write!(f, "the source has {} errors", errors.len()),
            NativeError::Missing(name) => write!(f, "nothing provides `{name}`"),
            NativeError::Unused(name) => write!(f, "nothing that is exported uses `{name}`"),
            NativeError::Machine(triple) => write!(f, "this cannot compile for `{triple}`"),
            NativeError::Llvm(message) => write!(f, "LLVM: {message}"),
            NativeError::Linker(message) => write!(f, "the linker: {message}"),
        }
    }
}

impl std::error::Error for NativeError {}

impl From<BuilderError> for NativeError {
    fn from(error: BuilderError) -> Self {
        NativeError::Llvm(error.to_string())
    }
}

type Result<T> = std::result::Result<T, NativeError>;

/// Says what LLVM has to say.
fn llvm(error: impl ToString) -> NativeError {
    NativeError::Llvm(error.to_string())
}

/// Makes a module with these functions, and all that they call. Nothing may be wrong with
/// any of them. If it is `with_lists`, each has a second function that takes a list, as
/// [`Jit::call`] does.
fn build<'ctx>(
    db: &dyn Database,
    context: &'ctx Context,
    entries: &[Entry<'_>],
    target: &TargetMachine,
    with_lists: bool,
) -> Result<Module<'ctx>> {
    let layout = target.get_target_data();
    let module = context.create_module("metor");
    let triple = target.get_triple();
    module.set_triple(&triple);
    module.set_data_layout(&layout.get_data_layout());
    let triple = triple.as_str().to_string_lossy();
    let is_arm64 = triple.starts_with("aarch64") || triple.starts_with("arm64");
    let mut backend = Backend {
        db,
        context,
        module,
        size: context.ptr_sized_int_type(&layout, None),
        pointer: context.ptr_type(AddressSpace::default()),
        extends: !is_arm64 || triple.contains("apple"),
        functions: HashMap::new(),
        waiting: Vec::new(),
        texts: HashMap::new(),
    };
    let mut defaults = Vec::new();
    for entry in entries {
        if let Runs::Defaults(def) = entry.runs {
            let function = lower_defaults(db, def).as_ref().expect(CHECKED);
            defaults.push((&entry.name, inline(db, function)));
        }
    }
    for (name, function) in &defaults {
        let value = backend.declare(name, function, Linkage::External);
        backend.emit(value, function)?;
        if with_lists {
            backend.emit_listed(name, value, function)?;
        }
    }
    for entry in entries {
        if let Runs::Body(instance) = entry.runs {
            let function = body(db, instance).expect(CHECKED);
            let value = backend.declare(&entry.name, function, Linkage::External);
            backend.functions.insert(instance, value);
            backend.waiting.push((value, function));
            if with_lists {
                backend.emit_listed(&entry.name, value, function)?;
            }
        }
    }
    // A call can add another function.
    while let Some((value, function)) = backend.waiting.pop() {
        backend.emit(value, function)?;
    }
    backend.module.verify().map_err(llvm)?;
    Ok(backend.module)
}

const CHECKED: &str = "only what is checked is compiled";

/// The functions that a module calls and does not have, which the source declares with
/// `@extern`.
fn externs<'ctx>(module: &Module<'ctx>) -> impl Iterator<Item = (String, FunctionValue<'ctx>)> {
    let missing = module
        .get_functions()
        .filter(|function| function.count_basic_blocks() == 0);
    let named = missing.map(|function| {
        let name = function.get_name().to_string_lossy().into_owned();
        (name, function)
    });
    named.filter(|(name, _)| !name.starts_with("llvm."))
}

fn optimize(module: &Module<'_>, target: &TargetMachine) -> Result<()> {
    let options = PassBuilderOptions::create();
    module
        .run_passes("default<O2>", target, options)
        .map_err(llvm)
}

struct Backend<'ctx, 'db> {
    db: &'db dyn Database,
    context: &'ctx Context,
    module: Module<'ctx>,
    /// An integer that is as wide as an address.
    size: IntType<'ctx>,
    pointer: PointerType<'ctx>,
    /// Whether C's callers extend narrow integers to 32 bits, as all do but those of 64-bit
    /// ARM, apart from Apple's.
    extends: bool,
    functions: HashMap<Instance<'db>, FunctionValue<'ctx>>,
    /// Those that are declared, and have no body yet.
    waiting: Vec<(FunctionValue<'ctx>, &'db Function<'db>)>,
    texts: HashMap<Vec<u8>, PointerValue<'ctx>>,
}

impl<'ctx, 'db> Backend<'ctx, 'db> {
    /// What a scalar is in a register.
    fn scalar(&self, scalar: Scalar) -> BasicTypeEnum<'ctx> {
        match scalar {
            Scalar::Int(int) => self.int(int.bits()).into(),
            Scalar::Float(Float::F32) => self.context.f32_type().into(),
            Scalar::Float(Float::F64) => self.context.f64_type().into(),
            Scalar::Bool => self.context.bool_type().into(),
            Scalar::Address => self.pointer.into(),
        }
    }

    /// What it is in memory.
    fn stored(&self, scalar: Scalar) -> BasicTypeEnum<'ctx> {
        match scalar {
            Scalar::Bool => self.int(8).into(),
            _ => self.scalar(scalar),
        }
    }

    fn int(&self, bits: u32) -> IntType<'ctx> {
        match bits {
            8 => self.context.i8_type(),
            16 => self.context.i16_type(),
            32 => self.context.i32_type(),
            _ => self.context.i64_type(),
        }
    }

    fn attribute(&self, name: &str) -> Attribute {
        let kind = Attribute::get_named_enum_kind_id(name);
        self.context.create_enum_attribute(kind, 0)
    }

    /// How C marks a scalar that is an argument or a result.
    fn extension(&self, scalar: Scalar) -> Option<Attribute> {
        match scalar {
            Scalar::Bool => Some(self.attribute("zeroext")),
            Scalar::Int(int) if int.bits() < 32 && self.extends => {
                let name = match int.is_signed() {
                    true => "signext",
                    false => "zeroext",
                };
                Some(self.attribute(name))
            }
            _ => None,
        }
    }

    /// The function for `instance`, which this declares if it is new.
    fn function(&mut self, instance: Instance<'db>) -> FunctionValue<'ctx> {
        if let Some(value) = self.functions.get(&instance) {
            return *value;
        }
        let function = body(self.db, instance).expect(CHECKED);
        // No export has a name with a `.` in it.
        let name = format!("metor.{}", instance.def(self.db).name(self.db));
        let value = self.declare(&name, function, Linkage::Internal);
        self.functions.insert(instance, value);
        self.waiting.push((value, function));
        value
    }

    fn declare(
        &self,
        name: &str,
        function: &Function<'_>,
        linkage: Linkage,
    ) -> FunctionValue<'ctx> {
        let params = function.locals[..function.params].iter();
        let params: Vec<_> = params.map(|local| local.home.scalar()).collect();
        let pointer = BasicMetadataTypeEnum::from(self.pointer);
        let mut types = vec![pointer; 1 + usize::from(function.result.is_some())];
        let first = types.len();
        types.extend(params.iter().map(|scalar| match scalar {
            Some(scalar) => BasicMetadataTypeEnum::from(self.scalar(*scalar)),
            None => pointer,
        }));
        let ty = self.int(32).fn_type(&types, false);
        let value = self.module.add_function(name, ty, Some(linkage));
        value.add_attribute(AttributeLoc::Function, self.attribute("nounwind"));
        let mut homes = function.locals.iter().map(|local| local.home);
        if homes.any(|home| matches!(home, Home::Memory(_))) {
            // What is on its stack would escape the check if this were a part of another.
            value.add_attribute(AttributeLoc::Function, self.attribute("noinline"));
        }
        for (i, scalar) in params.into_iter().enumerate() {
            if let Some(attribute) = scalar.and_then(|scalar| self.extension(scalar)) {
                value.add_attribute(AttributeLoc::Param((first + i) as u32), attribute);
            }
        }
        value
    }

    /// Makes the function that calls `value` with a list. Its parameters are the
    /// context, where the result goes, and the address of a list with the address of each
    /// argument.
    fn emit_listed(
        &self,
        name: &str,
        value: FunctionValue<'ctx>,
        function: &Function<'_>,
    ) -> Result<()> {
        let ty = self.int(32).fn_type(&[self.pointer.into(); 3], false);
        let listed = self.module.add_function(&format!("{name}_call"), ty, None);
        let builder = self.context.create_builder();
        builder.position_at_end(self.context.append_basic_block(listed, ""));
        let param = |i| listed.get_nth_param(i).expect("it has three");
        let (out, list) = (param(1), param(2).into_pointer_value());
        let mut args = vec![param(0).into()];
        if function.result.is_some() {
            args.push(out.into());
        }
        let params = &function.locals[..function.params];
        // An `__init__` fills in its `self`.
        let fills = function.init.is_some() || !params.is_empty() && has_out(params);
        let skipped = usize::from(fills);
        if skipped > 0 {
            args.push(out.into());
        }
        for (i, local) in params[skipped..].iter().enumerate() {
            let at = [self.int(32).const_int(i as u64, false)];
            // SAFETY: this only builds the instruction.
            let at = unsafe { builder.build_gep(self.pointer, list, &at, "")? };
            let arg = builder.build_load(self.pointer, at, "")?;
            args.push(match local.home.scalar() {
                Some(scalar) => {
                    let at = arg.into_pointer_value();
                    emit::load(self, &builder, scalar, at)?.into()
                }
                None => arg.into(),
            });
        }
        let call = builder.build_call(value, &args, "")?;
        let status = call.try_as_basic_value().unwrap_basic();
        builder.build_return(Some(&status))?;
        Ok(())
    }

    /// Where these bytes are, which the module has once.
    fn text(&mut self, bytes: &[u8]) -> PointerValue<'ctx> {
        if let Some(at) = self.texts.get(bytes) {
            return *at;
        }
        let value = self.context.const_string(bytes, false);
        let global = self.module.add_global(value.get_type(), None, "");
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        let at = global.as_pointer_value();
        self.texts.insert(bytes.into(), at);
        at
    }
}

impl Home {
    /// What is in its register, unless that is the address of a value elsewhere.
    fn scalar(self) -> Option<Scalar> {
        match self {
            Home::Register(scalar) => Some(scalar),
            _ => None,
        }
    }
}
