//! Emits machine code through LLVM.
//!
//! A function's locals are stack slots, which LLVM turns into registers. Its
//! module is built whole each time, because this is for finished programs;
//! while editing, WASM is what must be fast.
//!
//! See [`native`](crate::native) for how functions are called. Here a trap is
//! a status that every caller passes on, because a machine's trap would stop
//! the whole process.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Once;

use inkwell::attributes::{Attribute, AttributeLoc};
use inkwell::basic_block::BasicBlock;
use inkwell::builder::{Builder, BuilderError};
use inkwell::context::Context;
use inkwell::execution_engine::ExecutionEngine;
use inkwell::intrinsics::Intrinsic;
use inkwell::module::{Linkage, Module};
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple,
};
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType, IntType};
use inkwell::values::{
    BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, IntValue, PointerValue,
};
use inkwell::{AddressSpace, FloatPredicate, IntPredicate, OptimizationLevel};
use salsa::Database;

use crate::db::{Def, Instance, Project, SourceFile, defs};
use crate::entry::{LOG_SIZE, record, step};
use crate::library::NOX;
use crate::link::{is_system, log_site, system};
use crate::lower::{default_params, initial_state, lower};
use crate::manifest::{Log, LogSite, Manifest, RAN, System, VERSION};
use crate::mir::{Arg, Callee, Expr, ExprKind, Function, Local, Op, Place, Scalar, Stmt};
use crate::native::{DIVIDED_BY_ZERO, MANIFEST, OUT_OF_RANGE, STACK_OVERFLOW};
use crate::syntax::{CompareOp, Head};
use crate::types::{Float, signature};

/// What to compile for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    /// Such as `aarch64-unknown-linux-gnu`.
    pub triple: String,
    /// Takes about 20 times as long.
    pub optimize: bool,
}

impl Machine {
    /// The machine this runs on.
    pub fn host(optimize: bool) -> Self {
        let triple = TargetMachine::get_default_triple();
        Machine {
            triple: triple.as_str().to_string_lossy().into_owned(),
            optimize,
        }
    }

    pub(crate) fn target(&self) -> Result<TargetMachine, String> {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            Target::initialize_x86(&InitializationConfig::default());
            Target::initialize_aarch64(&InitializationConfig::default());
        });
        let supported = self.triple.starts_with("x86_64-")
            || self.triple.starts_with("aarch64-")
            || self.triple.starts_with("arm64-");
        if !supported {
            return Err(format!(
                "unsupported target `{}`; only 64-bit little-endian x86_64 and aarch64 are supported",
                self.triple
            ));
        }
        let triple = TargetTriple::create(&self.triple);
        let target = Target::from_triple(&triple).map_err(|e| e.to_string())?;
        let cpu = if self.triple.starts_with("x86_64") {
            "x86-64"
        } else {
            "generic"
        };
        let level = if self.optimize {
            OptimizationLevel::Default
        } else {
            OptimizationLevel::None
        };
        // Code for a shared library.
        let (reloc, model) = (RelocMode::PIC, CodeModel::Default);
        let machine = target.create_target_machine(&triple, cpu, "", level, reloc, model);
        machine.ok_or_else(|| format!("LLVM cannot compile for `{}`", self.triple))
    }
}

/// Machine code, before it is linked.
#[derive(Clone, Debug)]
pub struct Object {
    pub bytes: Vec<u8>,
    pub manifest: Manifest,
    /// The library functions it calls, and the library each is in. nox's are not
    /// here, because the host has them.
    pub externs: BTreeMap<String, String>,
}

/// Machine code in this process.
#[derive(Debug)]
pub struct Jit {
    /// Uses `context`, so it is dropped first.
    engine: std::mem::ManuallyDrop<ExecutionEngine<'static>>,
    context: *mut Context,
    pub manifest: Manifest,
}

impl Jit {
    /// How LLVM writes an export's type, such as `i32 (ptr, ptr, double)`.
    pub fn signature(&self, name: &str) -> Option<String> {
        let function = self.engine.get_function_value(name).ok()?;
        Some(function.get_type().print_to_string().to_string())
    }

    /// The address of an export, for as long as this lives.
    pub fn address(&self, name: &str) -> Option<usize> {
        self.engine.get_function_address(name).ok()
    }
}

impl Drop for Jit {
    fn drop(&mut self) {
        // SAFETY: nothing uses the engine again, and then nothing uses the
        // context, which `Box::into_raw` gave.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.engine);
            drop(Box::from_raw(self.context));
        }
    }
}

/// Compiles `file`'s functions and systems, or, without one, the project's
/// systems. The project must have no errors.
///
/// `check` sees the module before LLVM optimizes it, and can refuse it.
pub(crate) fn object<'db>(
    db: &'db dyn Database,
    file: Option<SourceFile>,
    machine: &Machine,
    check: impl FnOnce(&Built<'_, 'db>) -> Result<(), String>,
) -> Result<Object, String> {
    let context = Context::create();
    let target = machine.target()?;
    let built = build(db, &context, file, machine, &target)?;
    check(&built)?;
    built.optimize(machine, &target)?;
    let bytes = target
        .write_to_memory_buffer(&built.module, FileType::Object)
        .map_err(|e| e.to_string())?;
    Ok(Object {
        bytes: bytes.as_slice().to_vec(),
        manifest: built.manifest,
        externs: built.externs,
    })
}

/// As [`object`], but loaded here. `externs` finds library functions.
pub(crate) fn jit(
    db: &dyn Database,
    file: Option<SourceFile>,
    optimize: bool,
    externs: &dyn Fn(&str) -> Option<usize>,
) -> Result<Jit, String> {
    load(optimize, externs, |context, machine, target| {
        build(db, context, file, machine, target)
    })
}

/// As [`jit`], for a body that is not from any source. It is called `raw`.
#[cfg(all(test, feature = "verify"))]
pub(crate) fn jit_body<'db>(
    db: &'db dyn Database,
    body: Function<'db>,
    def: Def<'db>,
    optimize: bool,
) -> Result<Jit, String> {
    load(optimize, &|_| None, |context, machine, target| {
        build_body(db, context, body, def, machine, target)
    })
}

fn load<'db>(
    optimize: bool,
    externs: &dyn Fn(&str) -> Option<usize>,
    build: impl FnOnce(
        &'static Context,
        &Machine,
        &TargetMachine,
    ) -> Result<Built<'static, 'db>, String>,
) -> Result<Jit, String> {
    struct ContextGuard(*mut Context);

    impl Drop for ContextGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `Box::into_raw` and is freed
                // only when ownership was not transferred to `Jit`.
                drop(unsafe { Box::from_raw(self.0) });
            }
        }
    }

    let machine = Machine::host(optimize);
    let target = machine.target()?;
    let mut guard = ContextGuard(Box::into_raw(Box::new(Context::create())));
    // SAFETY: `guard` outlives `built` and `engine` on error/panic, and
    // transfers ownership to `Jit` on success (where `engine` drops first).
    let built = build(unsafe { &*guard.0 }, &machine, &target)?;
    built.optimize(&machine, &target)?;
    let level = if optimize {
        OptimizationLevel::Default
    } else {
        OptimizationLevel::None
    };
    let engine = built
        .module
        .create_jit_execution_engine(level)
        .map_err(|e| e.to_string())?;
    for name in built.externs.keys() {
        let address = externs(name).ok_or_else(|| format!("nothing provides `{name}`"))?;
        // Optimizing can drop the only call.
        if let Some(function) = built.module.get_function(name) {
            engine.add_global_mapping(&function, address);
        }
    }
    let context = std::mem::replace(&mut guard.0, std::ptr::null_mut());
    Ok(Jit {
        engine: std::mem::ManuallyDrop::new(engine),
        context,
        manifest: built.manifest,
    })
}

/// How the names of the blocks that begin loops start. LLVM adds a number to
/// all but the first.
pub(crate) const LOOP: &str = "loop";

/// A module that LLVM has not optimized yet.
pub(crate) struct Built<'ctx, 'db> {
    pub module: Module<'ctx>,
    pub manifest: Manifest,
    externs: BTreeMap<String, String>,
    #[allow(dead_code, reason = "only what checks the module reads it")]
    pub origin: Origin<'ctx, 'db>,
}

/// Which MIR a module came from.
#[allow(dead_code, reason = "only what checks the module reads it")]
pub(crate) struct Origin<'ctx, 'db> {
    /// Every function that has a body.
    pub units: Vec<Unit<'ctx, 'db>>,
    /// The function of each that is called.
    pub functions: HashMap<Callee<'db>, FunctionValue<'ctx>>,
    /// Whether calls extend narrow integers.
    pub extends: bool,
}

impl Built<'_, '_> {
    fn optimize(&self, machine: &Machine, target: &TargetMachine) -> Result<(), String> {
        if !machine.optimize {
            return Ok(());
        }
        let options = PassBuilderOptions::create();
        let done = self.module.run_passes("default<O2>", target, options);
        done.map_err(|e| e.to_string())
    }
}

fn build<'ctx, 'db>(
    db: &'db dyn Database,
    context: &'ctx Context,
    file: Option<SourceFile>,
    machine: &Machine,
    target: &TargetMachine,
) -> Result<Built<'ctx, 'db>, String> {
    let mut backend = Backend::new(db, context, machine, target);
    let mut systems = Vec::new();
    let files = match file {
        Some(file) => vec![file],
        None => Project::get(db).files(db).to_vec(),
    };
    for def in files.iter().flat_map(|file| defs(db, *file)) {
        if is_system(db, *def) {
            backend.system(*def);
            systems.push(system(db, *def));
        } else if let (Some(_), Head::Function(head)) = (file, def.head(db))
            && head.generics.is_empty()
            && head.external.is_none()
        {
            let function = backend.function(Callee::Def(Instance::plain(db, *def)), *def);
            let name = format!("{}.call", def.name(db));
            function.as_global_value().set_name(&name);
            function.set_linkage(Linkage::External);
        }
    }
    backend.finish(systems)
}

/// Builds a body that is not from any source, called `raw`.
#[cfg(all(test, feature = "verify"))]
pub(crate) fn build_body<'ctx, 'db>(
    db: &'db dyn Database,
    context: &'ctx Context,
    body: Function<'db>,
    def: Def<'db>,
    machine: &Machine,
    target: &TargetMachine,
) -> Result<Built<'ctx, 'db>, String> {
    let mut backend = Backend::new(db, context, machine, target);
    let function = backend.declare("raw", Cow::Owned(body), def, false);
    function.set_linkage(Linkage::External);
    backend.finish(Vec::new())
}

/// Exports the manifest as [`MANIFEST`] describes.
fn embed<'ctx>(context: &'ctx Context, module: &Module<'ctx>, manifest: &Manifest) {
    let json = serde_json::to_vec(manifest).expect("it has only strings and numbers");
    let bytes = [&(json.len() as u64).to_le_bytes(), &json[..]].concat();
    let value = context.const_string(&bytes, false);
    let global = module.add_global(value.get_type(), None, MANIFEST);
    global.set_initializer(&value);
    global.set_constant(true);
    global.set_alignment(8);
}

/// A function and the MIR for its body.
pub(crate) struct Unit<'ctx, 'db> {
    pub value: FunctionValue<'ctx>,
    pub body: Cow<'db, Function<'db>>,
    /// Whose text its log sites are in.
    pub def: Def<'db>,
    /// Its result is its status.
    pub is_step: bool,
    /// The number of its first log site, once it has a body.
    pub first_site: usize,
}

struct Backend<'ctx, 'db> {
    db: &'db dyn Database,
    context: &'ctx Context,
    module: Module<'ctx>,
    /// An integer as wide as a pointer.
    size: IntType<'ctx>,
    /// Whether callers extend narrow integers to 32 bits.
    extends: bool,
    functions: HashMap<Callee<'db>, FunctionValue<'ctx>>,
    extern_decls: HashMap<String, FunctionValue<'ctx>>,
    waiting: VecDeque<Unit<'ctx, 'db>>,
    externs: BTreeMap<String, String>,
    /// nox's functions, in the order of the host's table.
    kernels: Vec<String>,
    /// A name that two libraries export, which cannot be linked.
    clash: Option<String>,
    sites: Vec<LogSite>,
    constants: HashMap<Vec<u8>, PointerValue<'ctx>>,
}

impl<'ctx, 'db> Backend<'ctx, 'db> {
    fn new(
        db: &'db dyn Database,
        context: &'ctx Context,
        machine: &Machine,
        target: &TargetMachine,
    ) -> Self {
        let layout = target.get_target_data();
        let module = context.create_module("metor");
        module.set_triple(&target.get_triple());
        module.set_data_layout(&layout.get_data_layout());
        Backend {
            db,
            context,
            module,
            size: context.ptr_sized_int_type(&layout, None),
            // SysV x86_64 and Darwin aarch64 extend narrow integer parameters;
            // Windows x64 and non-Apple aarch64 do not.
            extends: !machine.triple.contains("windows")
                && (!(machine.triple.starts_with("aarch64")
                    || machine.triple.starts_with("arm64"))
                    || machine.triple.contains("apple")),
            functions: HashMap::new(),
            extern_decls: HashMap::new(),
            waiting: VecDeque::new(),
            externs: BTreeMap::new(),
            kernels: Vec::new(),
            clash: None,
            sites: Vec::new(),
            constants: HashMap::new(),
        }
    }

    /// Emits all that is declared, and all that calls.
    fn finish(mut self, systems: Vec<System>) -> Result<Built<'ctx, 'db>, String> {
        let mut units = Vec::new();
        // Emitting a call can add another function. This is the linker's order,
        // so that both backends number log sites alike.
        while let Some(mut unit) = self.waiting.pop_front() {
            unit.first_site = self.sites.len();
            self.emit(&unit)
                .map_err(|e| format!("in `{}`: {e}", unit.def.name(self.db)))?;
            units.push(unit);
        }
        if let Some(name) = self.clash {
            return Err(format!("two libraries export `{name}`; rename one"));
        }
        let log = (!self.sites.is_empty()).then_some(Log {
            at: 0,
            size: LOG_SIZE,
            sites: self.sites,
        });
        let manifest = Manifest {
            version: VERSION,
            systems,
            log,
            kernels: self.kernels,
        };
        embed(self.context, &self.module, &manifest);
        self.module.verify().map_err(|e| e.to_string())?;
        Ok(Built {
            module: self.module,
            manifest,
            externs: self.externs,
            origin: Origin {
                units,
                functions: self.functions,
                extends: self.extends,
            },
        })
    }

    /// The address of `bytes`, which the module has once.
    fn constant(&mut self, bytes: &[u8]) -> PointerValue<'ctx> {
        if let Some(address) = self.constants.get(bytes) {
            return *address;
        }
        let value = self.context.const_string(bytes, false);
        let name = format!("data.{}", self.constants.len());
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_linkage(Linkage::Private);
        global.set_alignment(1);
        let address = global.as_pointer_value();
        self.constants.insert(bytes.into(), address);
        address
    }

    /// A scalar's type in a register.
    fn scalar(&self, scalar: Scalar) -> BasicTypeEnum<'ctx> {
        match scalar {
            Scalar::Int(int) => match int.bits() {
                8 => self.context.i8_type().into(),
                16 => self.context.i16_type().into(),
                32 => self.context.i32_type().into(),
                _ => self.context.i64_type().into(),
            },
            Scalar::Float(Float::F32) => self.context.f32_type().into(),
            Scalar::Float(Float::F64) => self.context.f64_type().into(),
            Scalar::Bool => self.context.bool_type().into(),
            Scalar::Address => self.pointer(),
        }
    }

    /// Its type in memory.
    fn stored(&self, scalar: Scalar) -> BasicTypeEnum<'ctx> {
        match scalar {
            Scalar::Bool => self.context.i8_type().into(),
            scalar => self.scalar(scalar),
        }
    }

    fn pointer(&self) -> BasicTypeEnum<'ctx> {
        self.context.ptr_type(AddressSpace::default()).into()
    }

    /// How a C compiler and rustc mark a scalar they pass or return.
    fn extension(&self, scalar: Scalar) -> Option<Attribute> {
        let name = match scalar {
            Scalar::Bool => "zeroext",
            Scalar::Int(int) if int.bits() < 32 && self.extends => {
                if int.signed() {
                    "signext"
                } else {
                    "zeroext"
                }
            }
            _ => return None,
        };
        Some(self.attribute(name))
    }

    fn attribute(&self, name: &str) -> Attribute {
        let kind = Attribute::get_named_enum_kind_id(name);
        self.context.create_enum_attribute(kind, 0)
    }

    fn declare(
        &mut self,
        name: &str,
        body: Cow<'db, Function<'db>>,
        def: Def<'db>,
        is_step: bool,
    ) -> FunctionValue<'ctx> {
        let mut params: Vec<BasicMetadataTypeEnum<'ctx>> = vec![self.pointer().into()];
        if body.result.is_some() && !is_step {
            params.push(self.pointer().into());
        }
        let first = params.len();
        for local in &body.locals[..body.params] {
            params.push(match local {
                Local::Scalar(scalar) => self.scalar(*scalar).into(),
                _ => self.pointer().into(),
            });
        }
        let has_memory = body
            .locals
            .iter()
            .any(|local| matches!(local, Local::Memory { .. }));
        let ty = self.context.i32_type().fn_type(&params, false);
        let value = self.module.add_function(name, ty, Some(Linkage::Internal));
        value.add_attribute(AttributeLoc::Function, self.attribute("nounwind"));
        if has_memory {
            // Prevent LLVM from inlining stack-allocated frames into callers
            // and bypassing the per-function stack budget check.
            value.add_attribute(AttributeLoc::Function, self.attribute("noinline"));
        }
        for (i, local) in body.locals[..body.params].iter().enumerate() {
            if let Local::Scalar(scalar) = local
                && let Some(attribute) = self.extension(*scalar)
            {
                value.add_attribute(AttributeLoc::Param((first + i) as u32), attribute);
            }
        }
        self.waiting.push_back(Unit {
            value,
            body,
            def,
            is_step,
            first_site: 0,
        });
        value
    }

    fn function(&mut self, callee: Callee<'db>, caller: Def<'db>) -> FunctionValue<'ctx> {
        if let Some(function) = self.functions.get(&callee) {
            return *function;
        }
        let function = match callee {
            Callee::Def(instance) => {
                let def = instance.def(self.db);
                let body = Cow::Borrowed(&lower(self.db, instance).function);
                let internal_name = format!("metor.fn.{}", def.name(self.db));
                self.declare(&internal_name, body, def, false)
            }
            Callee::Record => self.declare("metor.record", Cow::Owned(record()), caller, false),
            Callee::External { .. } => unreachable!("`external` calls these"),
        };
        self.functions.insert(callee, function);
        function
    }

    fn export_system_fn(
        &mut self,
        system_name: &str,
        suffix: &str,
        body: Cow<'db, Function<'db>>,
        def: Def<'db>,
        is_step: bool,
    ) {
        let name = format!("{system_name}.{suffix}");
        let function = self.declare(&name, body, def, is_step);
        function.set_linkage(Linkage::External);
    }

    /// Exports system entry points (`NAME.params`, optional `NAME.init`, `NAME.step`).
    fn system(&mut self, def: Def<'db>) {
        let db = self.db;
        let name = def.name(db);
        self.export_system_fn(
            name,
            "params",
            Cow::Borrowed(default_params(db, def)),
            def,
            false,
        );
        let sig = signature(db, Instance::plain(db, def));
        if let Some(state) = sig.ctx.as_ref().and_then(|ctx| ctx.state)
            && crate::types::layout(db, state).size.size > 0
        {
            self.export_system_fn(
                name,
                "init",
                Cow::Borrowed(initial_state(db, state)),
                state,
                false,
            );
        }
        let pointer = self.size.get_bit_width() / 8;
        self.export_system_fn(name, "step", Cow::Owned(step(db, def, pointer)), def, true);
    }

    fn emit(&mut self, waiting: &Unit<'ctx, 'db>) -> Result<(), BuilderError> {
        let builder = self.context.create_builder();
        let value = waiting.value;
        builder.position_at_end(self.context.append_basic_block(value, "entry"));
        let function = &*waiting.body;
        let has_out = function.result.is_some() && !waiting.is_step;
        let param = |i: usize| value.get_nth_param(i as u32).expect("it is declared");
        let mut emitter = Emitter {
            function,
            def: waiting.def,
            value,
            is_step: waiting.is_step,
            host: param(0).into_pointer_value(),
            out: has_out.then(|| param(1).into_pointer_value()),
            builder,
            slots: Vec::new(),
            loops: Vec::new(),
            backend: self,
        };
        for local in &function.locals {
            let slot = emitter.slot(local)?;
            emitter.slots.push(slot);
        }
        emitter.check_stack()?;
        for (i, local) in function.locals.iter().enumerate() {
            let slot = emitter.slots[i];
            let start = match local {
                _ if i < function.params => param(i + 1 + usize::from(has_out)),
                Local::Scalar(scalar) => emitter.backend.scalar(*scalar).const_zero(),
                Local::Pointer => emitter.backend.pointer().const_zero(),
                Local::Memory { .. } => continue,
            };
            let scalar = match local {
                Local::Scalar(scalar) => *scalar,
                _ => Scalar::Address,
            };
            emitter.store(scalar, slot, start)?;
        }
        emitter.block(&function.body)?;
        match function.result {
            // Lowering has checked that every path returns.
            Some(_) => emitter.builder.build_unreachable()?,
            None => emitter.status(RAN)?,
        };
        Ok(())
    }
}

type BuildResult<T> = Result<T, BuilderError>;

struct Emitter<'a, 'ctx, 'db> {
    backend: &'a mut Backend<'ctx, 'db>,
    function: &'a Function<'db>,
    def: Def<'db>,
    value: FunctionValue<'ctx>,
    is_step: bool,
    /// The [`native::Context`](crate::native::Context).
    host: PointerValue<'ctx>,
    /// Where a scalar result goes.
    out: Option<PointerValue<'ctx>>,
    builder: Builder<'ctx>,
    /// Where each local is.
    slots: Vec<PointerValue<'ctx>>,
    /// Where `continue` and `break` go in each enclosing loop.
    loops: Vec<(BasicBlock<'ctx>, BasicBlock<'ctx>)>,
}

/// Statements.
impl<'ctx, 'db> Emitter<'_, 'ctx, 'db> {
    fn slot(&self, local: &Local) -> BuildResult<PointerValue<'ctx>> {
        let (ty, align) = match local {
            Local::Scalar(scalar) => {
                return self
                    .builder
                    .build_alloca(self.backend.stored(*scalar), "scalar");
            }
            Local::Pointer => return self.builder.build_alloca(self.backend.pointer(), "pointer"),
            Local::Memory { size, align } => {
                (self.backend.context.i8_type().array_type(*size), *align)
            }
        };
        let slot = self.builder.build_alloca(ty, "memory")?;
        let instruction = slot.as_instruction().expect("it was just built");
        instruction.set_alignment(align).expect("a power of two");
        Ok(slot)
    }

    fn new_block(&self) -> BasicBlock<'ctx> {
        self.backend.context.append_basic_block(self.value, "")
    }

    fn at(&self, block: BasicBlock<'ctx>) {
        self.builder.position_at_end(block);
    }

    fn status(&self, status: i32) -> BuildResult<inkwell::values::InstructionValue<'ctx>> {
        let ty = self.backend.context.i32_type();
        let status = ty.const_int(u64::from(status.cast_unsigned()), false);
        self.builder.build_return(Some(&status))
    }

    /// Stops with `status` unless `test` is true.
    fn stop_unless(&self, test: IntValue<'ctx>, status: i32) -> BuildResult<()> {
        let (stop, go) = (self.new_block(), self.new_block());
        self.builder.build_conditional_branch(test, go, stop)?;
        self.at(stop);
        self.status(status)?;
        self.at(go);
        Ok(())
    }

    /// Checks that the stack has room, in a function that could need much:
    /// one with values in memory, or that calls others.
    fn check_stack(&self) -> BuildResult<()> {
        let sizes = self.function.locals.iter().map(|local| match local {
            Local::Memory { size, .. } => u64::from(*size),
            _ => 0,
        });
        let frame: u64 = sizes.sum();
        if frame == 0 && !calls(&self.function.body) {
            return Ok(());
        }
        let size = self.backend.size;
        let level = self.backend.context.i32_type().const_zero();
        let pointer = self.backend.pointer();
        let here = self.intrinsic("llvm.frameaddress", &[pointer], &[level.into()])?;
        let here = self
            .builder
            .build_ptr_to_int(here.into_pointer_value(), size, "")?;
        let limit = self
            .builder
            .build_load(size, self.host, "")?
            .into_int_value();
        // Check `here >= limit && here - limit >= frame` to avoid wrapping `limit + frame`.
        let above = self
            .builder
            .build_int_compare(IntPredicate::UGE, here, limit, "")?;
        let fits = if frame == 0 {
            above
        } else {
            let room = self.builder.build_int_sub(here, limit, "")?;
            let enough = self.builder.build_int_compare(
                IntPredicate::UGE,
                room,
                size.const_int(frame, false),
                "",
            )?;
            self.builder.build_and(above, enough, "")?
        };
        self.stop_unless(fits, STACK_OVERFLOW)
    }

    fn block(&mut self, stmts: &[Stmt<'db>]) -> BuildResult<()> {
        stmts.iter().try_for_each(|stmt| self.stmt(stmt))
    }

    fn stmt(&mut self, stmt: &Stmt<'db>) -> BuildResult<()> {
        match stmt {
            Stmt::Assign(place, value) => {
                let to = match self.scalar_slot(place) {
                    Some(slot) => slot,
                    None => self.address(place)?,
                };
                let ty = value.ty;
                let value = self.expr(value)?;
                self.store(ty, to, value)?;
            }
            Stmt::Copy { to, from, size } => {
                let (to, from) = (self.address(to)?, self.address(from)?);
                let size = self.backend.size.const_int((*size).into(), false);
                self.builder.build_memmove(to, 1, from, 1, size)?;
            }
            Stmt::Zero { at, size } => {
                let at = self.address(at)?;
                let size = self.backend.size.const_int((*size).into(), false);
                let zero = self.backend.context.i8_type().const_zero();
                self.builder.build_memset(at, 1, zero, size)?;
            }
            Stmt::Move { to, from, size } => {
                let (to, from) = (self.address(to)?, self.address(from)?);
                let size = self.index(size)?;
                self.builder.build_memmove(to, 1, from, 1, size)?;
            }
            Stmt::Point { to, address } => {
                let address = self.expr(address)?;
                self.store(Scalar::Address, self.slots[*to as usize], address)?;
            }
            Stmt::Assert(test) => {
                let test = self.expr(test)?.into_int_value();
                self.stop_unless(test, OUT_OF_RANGE)?;
            }
            Stmt::Call { to, callee, args } => self.call(to.as_ref(), *callee, args)?,
            Stmt::If { test, then, orelse } => {
                let test = self.expr(test)?.into_int_value();
                let blocks = [self.new_block(), self.new_block()];
                let after = self.new_block();
                self.builder
                    .build_conditional_branch(test, blocks[0], blocks[1])?;
                for (block, stmts) in blocks.into_iter().zip([then, orelse]) {
                    self.at(block);
                    self.block(stmts)?;
                    self.builder.build_unconditional_branch(after)?;
                }
                self.at(after);
            }
            Stmt::Loop(body) => {
                let context = self.backend.context;
                let head = context.append_basic_block(self.value, LOOP);
                let after = self.new_block();
                self.builder.build_unconditional_branch(head)?;
                self.at(head);
                self.loops.push((head, after));
                self.block(body)?;
                self.loops.pop();
                self.builder.build_unconditional_branch(head)?;
                self.at(after);
            }
            Stmt::Note(_) => {}
            Stmt::Break | Stmt::Continue => {
                let (head, after) = self.loops.last().expect("lowering refuses one outside");
                let to = if *stmt == Stmt::Break { after } else { head };
                self.builder.build_unconditional_branch(*to)?;
                // Nothing reaches what follows, but it needs somewhere to go.
                self.at(self.new_block());
            }
            Stmt::Return(value) => {
                match value {
                    Some(value) if self.is_step => {
                        let status = self.expr(value)?;
                        self.builder.build_return(Some(&status))?;
                    }
                    Some(value) => {
                        let result = self.expr(value)?;
                        let out = self.out.expect("a scalar result has an address");
                        self.store(value.ty, out, result)?;
                        self.status(RAN)?;
                    }
                    None => {
                        self.status(RAN)?;
                    }
                }
                self.at(self.new_block());
            }
        }
        Ok(())
    }

    fn call(&mut self, to: Option<&Place>, callee: Callee<'db>, args: &[Arg]) -> BuildResult<()> {
        if let Callee::External { library, function } = callee {
            return self.external(to, library, function, args);
        }
        let function = self.backend.function(callee, self.def);
        let mut values: Vec<BasicMetadataValueEnum<'ctx>> = vec![self.host.into()];
        if let Some(to) = to {
            let to = match self.scalar_slot(to) {
                Some(slot) => slot,
                None => self.address(to)?,
            };
            values.push(to.into());
        }
        if callee == Callee::Record {
            let size = self.backend.size;
            let width = u64::from(size.get_bit_width() / 8);
            let log = self.offset(self.host, size.const_int(width, false))?;
            let pointer = self.backend.pointer();
            values.push(self.builder.build_load(pointer, log, "")?.into());
        }
        let first = values.len();
        for arg in args {
            values.push(self.arg(arg)?.into());
        }
        let call = self.builder.build_call(function, &values, "")?;
        for (i, arg) in args.iter().enumerate() {
            if let Arg::Value(value) = arg
                && let Some(attribute) = self.backend.extension(value.ty)
            {
                call.add_attribute(AttributeLoc::Param((first + i) as u32), attribute);
            }
        }
        let status = call.try_as_basic_value().unwrap_basic().into_int_value();
        let (stop, go) = (self.new_block(), self.new_block());
        let ran = status.get_type().const_zero();
        let ran = self
            .builder
            .build_int_compare(IntPredicate::EQ, status, ran, "")?;
        self.builder.build_conditional_branch(ran, go, stop)?;
        self.at(stop);
        self.builder.build_return(Some(&status))?;
        self.at(go);
        Ok(())
    }

    /// Calls a library's function as C would.
    fn external(
        &mut self,
        to: Option<&Place>,
        library: u32,
        function: u32,
        args: &[Arg],
    ) -> BuildResult<()> {
        let library = &Project::get(self.backend.db).libraries(self.backend.db)[library as usize];
        let mut exports = library.exports.iter();
        let export = exports.find(|(_, index)| **index == function);
        let (name, _) = export.expect("`@extern` names an export");
        let mut values: Vec<BasicValueEnum<'ctx>> = Vec::new();
        let mut attributes = Vec::new();
        let result = to.and_then(|to| Some((self.scalar_slot(to)?, self.scalar_type(to)?)));
        if let (Some(to), None) = (to, result) {
            values.push(self.address(to)?.into());
        }
        for arg in args {
            let mut value = self.arg(arg)?;
            if let Arg::Value(arg) = arg {
                if let Some(attribute) = self.backend.extension(arg.ty) {
                    let at = AttributeLoc::Param(values.len() as u32);
                    attributes.push((at, attribute));
                }
                if is_usize(arg.ty) {
                    value = self.widen(value.into_int_value())?.into();
                }
            }
            values.push(value);
        }
        let types: Vec<_> = values.iter().map(|value| value.get_type().into()).collect();
        let ty: FunctionType<'ctx> = match result {
            Some((_, scalar)) => {
                if let Some(attribute) = self.backend.extension(scalar) {
                    attributes.push((AttributeLoc::Return, attribute));
                }
                let ty = if is_usize(scalar) {
                    self.backend.size.into()
                } else {
                    self.backend.scalar(scalar)
                };
                ty.fn_type(&types, false)
            }
            None => self.backend.context.void_type().fn_type(&types, false),
        };
        let address = self.external_address(&library.name, name, ty)?;
        let values: Vec<_> = values.into_iter().map(Into::into).collect();
        let call = self.builder.build_indirect_call(ty, address, &values, "")?;
        call.add_attribute(AttributeLoc::Function, self.backend.attribute("nounwind"));
        for (at, attribute) in attributes {
            call.add_attribute(at, attribute);
        }
        if let Some((slot, scalar)) = result {
            let mut value = call.try_as_basic_value().unwrap_basic();
            if is_usize(scalar) {
                let ty = self.backend.scalar(scalar).into_int_type();
                let narrow = self
                    .builder
                    .build_int_truncate(value.into_int_value(), ty, "")?;
                value = narrow.into();
            }
            self.store(scalar, slot, value)?;
        }
        Ok(())
    }

    /// Finds a library's function: nox's in the host's table, and any other by
    /// its name when this is linked.
    fn external_address(
        &mut self,
        library: &str,
        name: &str,
        ty: FunctionType<'ctx>,
    ) -> BuildResult<PointerValue<'ctx>> {
        let backend = &mut *self.backend;
        if library == NOX.name {
            let known = backend.kernels.iter().position(|other| other == name);
            let index = known.unwrap_or(backend.kernels.len());
            if known.is_none() {
                backend.kernels.push(name.into());
            }
            let (size, pointer) = (backend.size, backend.pointer());
            let width = u64::from(size.get_bit_width() / 8);
            let table = self.offset(self.host, size.const_int(2 * width, false))?;
            let table = self.builder.build_load(pointer, table, "")?;
            let at = size.const_int(index as u64 * width, false);
            let at = self.offset(table.into_pointer_value(), at)?;
            let function = self.builder.build_load(pointer, at, "")?;
            return Ok(function.into_pointer_value());
        }
        let known = backend.externs.insert(name.into(), library.into());
        if known.is_some_and(|known| known != library) {
            backend.clash = Some(name.into());
        }
        let declared = *backend
            .extern_decls
            .entry(name.into())
            .or_insert_with(|| backend.module.add_function(name, ty, None));
        // Two declarations can give one function different types.
        Ok(declared.as_global_value().as_pointer_value())
    }

    fn arg(&mut self, arg: &Arg) -> BuildResult<BasicValueEnum<'ctx>> {
        Ok(match arg {
            Arg::Value(value) => self.expr(value)?,
            Arg::Address(place) => self.address(place)?.into(),
            Arg::Optional { place, tag } => {
                let payload = self.address(place)?;
                let tag_offset = self.backend.size.const_int((*tag).into(), false);
                let tag = self.offset(payload, tag_offset)?;
                let tag = self.load(Scalar::Bool, tag)?.into_int_value();
                let null = payload.get_type().const_null();
                self.builder.build_select(tag, payload, null, "")?
            }
            Arg::Pointer(local) => self.base(*local)?.into(),
            Arg::Null => self.backend.pointer().const_zero(),
            Arg::Site(site) => {
                let site = log_site(self.backend.db, self.def, site);
                let index = self.backend.sites.len() as u64;
                self.backend.sites.push(site);
                self.backend
                    .context
                    .i32_type()
                    .const_int(index, false)
                    .into()
            }
        })
    }
}

/// Places.
impl<'ctx> Emitter<'_, 'ctx, '_> {
    fn scalar_type(&self, place: &Place) -> Option<Scalar> {
        match self.function.locals[place.local as usize] {
            Local::Scalar(scalar) => Some(scalar),
            _ => None,
        }
    }

    /// The slot that is `place`, if it is a scalar local.
    fn scalar_slot(&self, place: &Place) -> Option<PointerValue<'ctx>> {
        self.scalar_type(place)?;
        Some(self.slots[place.local as usize])
    }

    /// The address a local holds, or its own if it is in memory.
    fn base(&self, local: u32) -> BuildResult<PointerValue<'ctx>> {
        let slot = self.slots[local as usize];
        match self.function.locals[local as usize] {
            Local::Memory { .. } => Ok(slot),
            _ => Ok(self.load(Scalar::Address, slot)?.into_pointer_value()),
        }
    }

    fn address(&mut self, place: &Place) -> BuildResult<PointerValue<'ctx>> {
        let mut at = self.base(place.local)?;
        if place.offset != 0 {
            let offset = self.backend.size.const_int(place.offset.into(), false);
            at = self.offset(at, offset)?;
        }
        for index in &place.indices {
            let i = self.expr(&index.index)?.into_int_value();
            if let Some(len) = &index.len {
                let len = self.expr(len)?.into_int_value();
                let inside = self
                    .builder
                    .build_int_compare(IntPredicate::ULT, i, len, "")?;
                self.stop_unless(inside, OUT_OF_RANGE)?;
            }
            let stride = self.backend.size.const_int(index.stride.into(), false);
            let offset = self.widen(i)?;
            let offset = self.builder.build_int_mul(offset, stride, "")?;
            at = self.offset(at, offset)?;
        }
        Ok(at)
    }

    fn offset(
        &self,
        at: PointerValue<'ctx>,
        by: IntValue<'ctx>,
    ) -> BuildResult<PointerValue<'ctx>> {
        let byte = self.backend.context.i8_type();
        // SAFETY: this only builds the instruction, which without `inbounds`
        // gives every result a meaning.
        unsafe { self.builder.build_gep(byte, at, &[by], "") }
    }

    /// Makes a `usize`, which is 32 bits here, as wide as the machine's.
    fn widen(&self, value: IntValue<'ctx>) -> BuildResult<IntValue<'ctx>> {
        self.builder
            .build_int_z_extend_or_bit_cast(value, self.backend.size, "")
    }

    fn index(&mut self, value: &Expr) -> BuildResult<IntValue<'ctx>> {
        let value = self.expr(value)?.into_int_value();
        self.widen(value)
    }

    fn load(&self, ty: Scalar, at: PointerValue<'ctx>) -> BuildResult<BasicValueEnum<'ctx>> {
        let value = self.builder.build_load(self.backend.stored(ty), at, "")?;
        let instruction = value.as_instruction_value().expect("it was just built");
        // A host's address may promise less than the type wants.
        instruction.set_alignment(1).expect("a power of two");
        if ty != Scalar::Bool {
            return Ok(value);
        }
        let zero = self.backend.context.i8_type().const_zero();
        let value = value.into_int_value();
        let set = self
            .builder
            .build_int_compare(IntPredicate::NE, value, zero, "")?;
        Ok(set.into())
    }

    fn store(
        &self,
        ty: Scalar,
        at: PointerValue<'ctx>,
        mut value: BasicValueEnum<'ctx>,
    ) -> BuildResult<()> {
        if ty == Scalar::Bool {
            let byte = self.backend.context.i8_type();
            let value_ = value.into_int_value();
            value = self.builder.build_int_z_extend(value_, byte, "")?.into();
        }
        let store = self.builder.build_store(at, value)?;
        store.set_alignment(1).expect("a power of two");
        Ok(())
    }
}

/// Expressions.
impl<'ctx> Emitter<'_, 'ctx, '_> {
    fn intrinsic(
        &self,
        name: &str,
        types: &[BasicTypeEnum<'ctx>],
        args: &[BasicMetadataValueEnum<'ctx>],
    ) -> BuildResult<BasicValueEnum<'ctx>> {
        let intrinsic = Intrinsic::find(name).expect("LLVM has it");
        let declared = intrinsic.get_declaration(&self.backend.module, types);
        let declared = declared.expect("the types suit it");
        let call = self.builder.build_call(declared, args, "")?;
        Ok(call.try_as_basic_value().unwrap_basic())
    }

    fn expr(&mut self, e: &Expr) -> BuildResult<BasicValueEnum<'ctx>> {
        let ty = self.backend.scalar(e.ty);
        Ok(match &*e.kind {
            ExprKind::Int(value) => match ty {
                BasicTypeEnum::IntType(ty) => {
                    let mask = u64::MAX >> (64 - ty.get_bit_width());
                    ty.const_int(*value as u64 & mask, false).into()
                }
                // The only address that is a number is null.
                ty => ty.const_zero(),
            },
            ExprKind::Float(value) => ty.into_float_type().const_float(value.0).into(),
            ExprKind::Bool(value) => ty.into_int_type().const_int((*value).into(), false).into(),
            ExprKind::Load(place) => {
                let at = match self.scalar_slot(place) {
                    Some(slot) => slot,
                    None => self.address(place)?,
                };
                self.load(e.ty, at)?
            }
            ExprKind::Address(place) => self.address(place)?.into(),
            ExprKind::Data(bytes) => self.backend.constant(bytes).into(),
            ExprKind::NotNull(local) => {
                let address = self.base(*local)?;
                self.builder.build_is_not_null(address, "")?.into()
            }
            ExprKind::Neg(value) => match self.expr(value)? {
                BasicValueEnum::FloatValue(value) => {
                    self.builder.build_float_neg(value, "")?.into()
                }
                value => self
                    .builder
                    .build_int_neg(value.into_int_value(), "")?
                    .into(),
            },
            ExprKind::Not(value) => {
                let value = self.expr(value)?.into_int_value();
                self.builder.build_not(value, "")?.into()
            }
            ExprKind::Binary(op, a, b) => {
                let (left, right) = (self.expr(a)?, self.expr(b)?);
                if let Scalar::Float(_) = e.ty {
                    self.float_op(*op, left, right)?
                } else {
                    let signed = matches!(e.ty, Scalar::Int(int) if int.signed());
                    let (left, right) = (left.into_int_value(), right.into_int_value());
                    self.int_op(*op, signed, left, right)?.into()
                }
            }
            ExprKind::Compare(op, a, b) => {
                let (left, right) = (self.expr(a)?, self.expr(b)?);
                self.compare(*op, a.ty, left, right)?.into()
            }
            ExprKind::And(a, b) => {
                let no = |l: &mut Self| Ok(l.backend.context.bool_type().const_zero().into());
                self.build_conditional(a, e.ty, |l| l.expr(b), no)?
            }
            ExprKind::Or(a, b) => {
                let yes = |l: &mut Self| Ok(l.backend.context.bool_type().const_all_ones().into());
                self.build_conditional(a, e.ty, yes, |l| l.expr(b))?
            }
            ExprKind::If(test, a, b) => {
                self.build_conditional(test, e.ty, |l| l.expr(a), |l| l.expr(b))?
            }
            ExprKind::Convert(value) => self.convert(value, e.ty)?,
            ExprKind::Sqrt(value) => {
                let value = self.expr(value)?;
                self.intrinsic("llvm.sqrt", &[ty], &[value.into()])?
            }
        })
    }

    /// Evaluates one of two expressions.
    fn build_conditional(
        &mut self,
        test: &Expr,
        ty: Scalar,
        then: impl FnOnce(&mut Self) -> BuildResult<BasicValueEnum<'ctx>>,
        orelse: impl FnOnce(&mut Self) -> BuildResult<BasicValueEnum<'ctx>>,
    ) -> BuildResult<BasicValueEnum<'ctx>> {
        let test = self.expr(test)?.into_int_value();
        let (yes, no, after) = (self.new_block(), self.new_block(), self.new_block());
        self.builder.build_conditional_branch(test, yes, no)?;
        // Evaluating either can end in another block.
        let end = |l: &Self| l.builder.get_insert_block().expect("it is at one");
        self.at(yes);
        let a = then(self)?;
        let from_a = end(self);
        self.builder.build_unconditional_branch(after)?;
        self.at(no);
        let b = orelse(self)?;
        let from_b = end(self);
        self.builder.build_unconditional_branch(after)?;
        self.at(after);
        let phi = self.builder.build_phi(self.backend.scalar(ty), "")?;
        phi.add_incoming(&[(&a, from_a), (&b, from_b)]);
        Ok(phi.as_basic_value())
    }

    fn float_op(
        &self,
        op: Op,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
    ) -> BuildResult<BasicValueEnum<'ctx>> {
        let (x, y) = (a.into_float_value(), b.into_float_value());
        let builder = &self.builder;
        Ok(match op {
            Op::Add => builder.build_float_add(x, y, "")?.into(),
            Op::Sub => builder.build_float_sub(x, y, "")?.into(),
            Op::Mul => builder.build_float_mul(x, y, "")?.into(),
            Op::Div => builder.build_float_div(x, y, "")?.into(),
            Op::Min => self.intrinsic("llvm.minimum", &[a.get_type()], &[a.into(), b.into()])?,
            Op::Max => self.intrinsic("llvm.maximum", &[a.get_type()], &[a.into(), b.into()])?,
            _ => unreachable!("lowering gives floats no integer operators"),
        })
    }

    fn int_op(
        &self,
        op: Op,
        signed: bool,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> BuildResult<IntValue<'ctx>> {
        let builder = &self.builder;
        match op {
            Op::Add => builder.build_int_add(a, b, ""),
            Op::Sub => builder.build_int_sub(a, b, ""),
            Op::Mul => builder.build_int_mul(a, b, ""),
            Op::And => builder.build_and(a, b, ""),
            Op::Or => builder.build_or(a, b, ""),
            Op::Xor => builder.build_xor(a, b, ""),
            Op::Shl | Op::Shr => {
                // LLVM gives a larger amount no meaning.
                let ty = b.get_type();
                let most = ty.const_int(u64::from(ty.get_bit_width()) - 1, false);
                let by = builder.build_and(b, most, "")?;
                match op {
                    Op::Shl => builder.build_left_shift(a, by, ""),
                    _ => builder.build_right_shift(a, by, signed, ""),
                }
            }
            Op::FloorDiv | Op::Mod => self.divide(op, signed, a, b),
            Op::Div | Op::Min | Op::Max => {
                unreachable!("lowering gives integers no float operators")
            }
        }
    }

    /// Floor division or its remainder.
    fn divide(
        &self,
        op: Op,
        signed: bool,
        a: IntValue<'ctx>,
        b: IntValue<'ctx>,
    ) -> BuildResult<IntValue<'ctx>> {
        let builder = &self.builder;
        let ty = a.get_type();
        let zero = ty.const_zero();
        let nonzero = builder.build_int_compare(IntPredicate::NE, b, zero, "")?;
        self.stop_unless(nonzero, DIVIDED_BY_ZERO)?;
        if !signed {
            return match op {
                Op::FloorDiv => builder.build_int_unsigned_div(a, b, ""),
                _ => builder.build_int_unsigned_rem(a, b, ""),
            };
        }
        // The lowest integer divided by -1 wraps, but LLVM gives it no meaning.
        let ones = ty.const_all_ones();
        let negates = builder.build_int_compare(IntPredicate::EQ, b, ones, "")?;
        let one = ty.const_int(1, false);
        let divisor = builder.build_select(negates, one, b, "")?.into_int_value();
        let rest = builder.build_int_signed_rem(a, divisor, "")?;
        // Rounding toward zero was wrong if there is a remainder whose sign is
        // not the divisor's.
        let inexact = builder.build_int_compare(IntPredicate::NE, rest, zero, "")?;
        let signs = builder.build_xor(rest, b, "")?;
        let differ = builder.build_int_compare(IntPredicate::SLT, signs, zero, "")?;
        let wrong = builder.build_and(inexact, differ, "")?;
        if op == Op::Mod {
            let more = builder.build_select(wrong, b, zero, "")?.into_int_value();
            return builder.build_int_add(rest, more, "");
        }
        let toward_zero = builder.build_int_signed_div(a, divisor, "")?;
        let less = builder.build_int_z_extend(wrong, ty, "")?;
        let floor = builder.build_int_sub(toward_zero, less, "")?;
        let negated = builder.build_int_neg(a, "")?;
        let result = builder.build_select(negates, negated, floor, "")?;
        Ok(result.into_int_value())
    }

    fn compare(
        &self,
        op: CompareOp,
        ty: Scalar,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
    ) -> BuildResult<IntValue<'ctx>> {
        let signed = matches!(ty, Scalar::Int(int) if int.signed());
        let pick = |yes, no| if signed { yes } else { no };
        let int = match op {
            CompareOp::Eq => IntPredicate::EQ,
            CompareOp::Ne => IntPredicate::NE,
            CompareOp::Lt => pick(IntPredicate::SLT, IntPredicate::ULT),
            CompareOp::Le => pick(IntPredicate::SLE, IntPredicate::ULE),
            CompareOp::Gt => pick(IntPredicate::SGT, IntPredicate::UGT),
            CompareOp::Ge => pick(IntPredicate::SGE, IntPredicate::UGE),
        };
        match (a, b) {
            (BasicValueEnum::FloatValue(a), BasicValueEnum::FloatValue(b)) => {
                let float = match op {
                    CompareOp::Eq => FloatPredicate::OEQ,
                    // Only this is true of NaN.
                    CompareOp::Ne => FloatPredicate::UNE,
                    CompareOp::Lt => FloatPredicate::OLT,
                    CompareOp::Le => FloatPredicate::OLE,
                    CompareOp::Gt => FloatPredicate::OGT,
                    CompareOp::Ge => FloatPredicate::OGE,
                };
                self.builder.build_float_compare(float, a, b, "")
            }
            (BasicValueEnum::PointerValue(a), BasicValueEnum::PointerValue(b)) => {
                self.builder.build_int_compare(int, a, b, "")
            }
            (a, b) => {
                let (a, b) = (a.into_int_value(), b.into_int_value());
                self.builder.build_int_compare(int, a, b, "")
            }
        }
    }

    fn convert(&mut self, value: &Expr, to: Scalar) -> BuildResult<BasicValueEnum<'ctx>> {
        let from = value.ty;
        let value = self.expr(value)?;
        let ty = self.backend.scalar(to);
        let builder = &self.builder;
        let from_signed = matches!(from, Scalar::Int(int) if int.signed());
        Ok(match (from, to) {
            (Scalar::Float(_), Scalar::Float(_)) => builder
                .build_float_cast(value.into_float_value(), ty.into_float_type(), "")?
                .into(),
            (Scalar::Float(_), Scalar::Int(int)) => {
                // These clamp to the limits, and turn NaN into 0.
                let name = if int.signed() {
                    "llvm.fptosi.sat"
                } else {
                    "llvm.fptoui.sat"
                };
                self.intrinsic(name, &[ty, value.get_type()], &[value.into()])?
            }
            (_, Scalar::Float(_)) => {
                let (value, ty) = (value.into_int_value(), ty.into_float_type());
                if from_signed {
                    builder.build_signed_int_to_float(value, ty, "")?.into()
                } else {
                    builder.build_unsigned_int_to_float(value, ty, "")?.into()
                }
            }
            (Scalar::Int(_) | Scalar::Bool, Scalar::Int(_)) => builder
                .build_int_cast_sign_flag(
                    value.into_int_value(),
                    ty.into_int_type(),
                    from_signed,
                    "",
                )?
                .into(),
            _ => value,
        })
    }
}

fn is_usize(ty: Scalar) -> bool {
    ty == Scalar::Int(crate::types::Int::Usize)
}

/// Whether this calls anything.
fn calls(stmts: &[Stmt<'_>]) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Call { .. } => true,
        Stmt::If { then, orelse, .. } => calls(then) || calls(orelse),
        Stmt::Loop(body) => calls(body),
        _ => false,
    })
}
