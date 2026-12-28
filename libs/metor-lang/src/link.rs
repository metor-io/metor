//! Places functions in a module, with the entry points a host calls.

use std::collections::HashMap;

use salsa::{Database, SalsaValue};
use wasm_encoder::{
    CodeSection, ConstExpr, CustomSection, DataSection, ElementSection, Elements, ExportKind,
    ExportSection, Function, FunctionSection, GlobalSection, GlobalType, ImportSection, MemoryType,
    Module, RefType, TableSection, TableType, TypeSection, ValType,
};

use crate::compiler::{Diagnostic, locate};
use crate::db::{Def, Instance, Project, SourceFile, defs};
use crate::entry::{LOG_HEADER, LOG_SIZE};
use crate::library::{self, Form, Target};
use crate::lower::system_params;
use crate::manifest::{
    Field, FieldType, Frame, Input, Log, LogSite, Manifest, Output, SECTION, System, VERSION,
};
use crate::mir::{Callee, Site};
use crate::syntax::{ClassKind, Error, Head};
use crate::types::{Class, Ty, class, is_frame, is_quat, layout, outputs, signature};
use crate::wasm::{
    CALL_GAP, Code, LOG, STACK, STACK_END, Type, code, default_params_code, initial_state_code,
    record_code, step_code,
};

/// Where libraries' data starts, after the log.
const FIRST_ADDRESS: u32 = LOG + LOG_HEADER + LOG_SIZE;
const PAGE: u32 = 64 * 1024;

/// A module and what a host needs to know to run it.
#[derive(Debug, PartialEq, SalsaValue)]
pub struct Linked {
    pub wasm: Vec<u8>,
    pub manifest: Manifest,
    /// Functions whose own locals do not fit the stack, so that every call
    /// would trap.
    pub cramped: Vec<Diagnostic>,
}

/// Links every function in `file`, and all they call. The project must have
/// no errors.
#[salsa::tracked]
pub fn link(db: &dyn Database, file: SourceFile) -> Linked {
    let mut linker = Linker::default();
    for def in defs(db, file) {
        if is_system(db, *def) {
            linker.system(db, *def);
        } else if let Head::Function(head) = def.head(db)
            && head.generics.is_empty()
            && head.external.is_none()
        {
            let body = linker.function(db, *def);
            linker.exports.export(def.name(db), ExportKind::Func, body);
        }
    }
    linker.finish(db)
}

/// Links every system in the project, in the order of its files.
#[salsa::tracked]
pub fn link_systems(db: &dyn Database, project: Project) -> Linked {
    let mut linker = Linker::default();
    for file in project.files(db) {
        for def in defs(db, *file).iter().filter(|def| is_system(db, **def)) {
            linker.system(db, *def);
        }
    }
    linker.finish(db)
}

/// Links a body that is not from any source, exported as `raw`.
#[cfg(all(test, feature = "native", feature = "verify"))]
pub(crate) fn link_body<'db>(db: &'db dyn Database, code: &'db Code<'db>, def: Def<'db>) -> Linked {
    let mut linker = Linker::default();
    let body = linker.code(code, def);
    linker.exports.export("raw", ExportKind::Func, body);
    linker.finish(db)
}

pub(crate) fn is_system<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    matches!(def.head(db), Head::Function(head) if head.system)
}

struct Linker<'db> {
    types: TypeSection,
    type_ids: HashMap<(Vec<Type>, Option<Type>), u32>,
    functions: FunctionSection,
    exports: ExportSection,
    /// Function bodies by index. Those with code still have gaps to fill.
    bodies: Vec<Body<'db>>,
    placed: HashMap<Callee<'db>, u32>,
    systems: Vec<System>,
    sites: Vec<LogSite>,
    /// Functions that a pointer can call, in the order of the table. Null is 0.
    pointers: Vec<u32>,
    /// Libraries' data by library and index there, and where it goes.
    data: Vec<(u32, u32, u32)>,
    addresses: HashMap<(u32, u32), u32>,
    /// Constants in functions, and where they go.
    constants: Vec<(&'db [u8], u32)>,
    constant_addresses: HashMap<&'db [u8], u32>,
    /// Where the next data can go.
    end: u32,
}

impl Default for Linker<'_> {
    fn default() -> Self {
        Linker {
            types: TypeSection::new(),
            type_ids: HashMap::new(),
            functions: FunctionSection::new(),
            exports: ExportSection::new(),
            bodies: Vec::new(),
            placed: HashMap::new(),
            systems: Vec::new(),
            sites: Vec::new(),
            pointers: Vec::new(),
            data: Vec::new(),
            addresses: HashMap::new(),
            constants: Vec::new(),
            constant_addresses: HashMap::new(),
            end: FIRST_ADDRESS,
        }
    }
}

enum Body<'db> {
    /// And the definition it comes from.
    Code(&'db Code<'db>, Def<'db>),
    /// And its library's index.
    External(&'db library::Function, u32),
    /// [`Callee::Record`].
    Record,
}

impl<'db> Linker<'db> {
    fn ty(&mut self, params: Vec<Type>, result: Option<Type>) -> u32 {
        let key = (params, result);
        if let Some(ty) = self.type_ids.get(&key) {
            return *ty;
        }
        let ty = self.types.len();
        let params = key.0.iter().map(|ty| ValType::from(*ty));
        self.types.ty().function(params, key.1.map(ValType::from));
        self.type_ids.insert(key, ty);
        ty
    }

    fn place(&mut self, params: Vec<Type>, result: Option<Type>, body: Body<'db>) -> u32 {
        let ty = self.ty(params, result);
        self.functions.function(ty);
        self.bodies.push(body);
        self.bodies.len() as u32 - 1
    }

    fn code(&mut self, code: &'db Code<'db>, def: Def<'db>) -> u32 {
        self.place(code.params.clone(), code.result, Body::Code(code, def))
    }

    fn function(&mut self, db: &'db dyn Database, def: Def<'db>) -> u32 {
        self.callee(db, Callee::Def(Instance::plain(db, def)))
    }

    fn callee(&mut self, db: &'db dyn Database, callee: Callee<'db>) -> u32 {
        if let Some(index) = self.placed.get(&callee) {
            return *index;
        }
        let index = match callee {
            Callee::Def(instance) => self.code(code(db, instance), instance.def(db)),
            Callee::External { library, function } => {
                let all = Project::get(db).libraries(db);
                let function = &all[library as usize].functions[function as usize];
                let body = Body::External(function, library);
                self.place(function.params.clone(), function.result, body)
            }
            Callee::Record => self.place(vec![Type::I32; 3], Some(Type::I32), Body::Record),
        };
        self.placed.insert(callee, index);
        index
    }

    /// Returns a copy of a library's code, with what it refers to in place.
    fn relocate(&mut self, db: &'db dyn Database, library: u32, code: &library::Code) -> Vec<u8> {
        let mut bytes = code.bytes.clone();
        for relocation in &code.relocations {
            let value = match &relocation.target {
                Target::Function(function) => self.external(db, library, *function),
                Target::Pointer(function) => {
                    let index = self.external(db, library, *function);
                    let known = self.pointers.iter().position(|other| *other == index);
                    let slot = known.unwrap_or(self.pointers.len());
                    if known.is_none() {
                        self.pointers.push(index);
                    }
                    slot as u32 + 1
                }
                Target::Address(data, at) => self.address(db, library, *data).wrapping_add(*at),
                Target::Type(params, result) => self.ty(params.clone(), *result),
            };
            relocation.form.write(&mut bytes[relocation.at..], value);
        }
        bytes
    }

    fn external(&mut self, db: &'db dyn Database, library: u32, function: u32) -> u32 {
        self.callee(db, Callee::External { library, function })
    }

    /// Returns where some of a library's data goes.
    fn address(&mut self, db: &'db dyn Database, library: u32, index: u32) -> u32 {
        if let Some(address) = self.addresses.get(&(library, index)) {
            return *address;
        }
        let data = &Project::get(db).libraries(db)[library as usize].data[index as usize];
        let address = self
            .end
            .checked_next_multiple_of(data.align)
            .expect("linked library data address overflow");
        self.end = address
            .checked_add(data.size)
            .expect("linked library data size overflow");
        self.addresses.insert((library, index), address);
        self.data.push((library, index, address));
        address
    }

    fn constant(&mut self, bytes: &'db [u8]) -> u32 {
        if let Some(address) = self.constant_addresses.get(bytes) {
            return *address;
        }
        let address = self.end;
        self.end = u32::try_from(bytes.len())
            .ok()
            .and_then(|len| address.checked_add(len))
            .expect("constant address overflow");
        self.constant_addresses.insert(bytes, address);
        self.constants.push((bytes, address));
        address
    }

    /// Describes a system, and exports what a host needs to run a system: `NAME.init(state)`,
    /// `NAME.params(params)`, and `NAME.step`.
    fn system(&mut self, db: &'db dyn Database, def: Def<'db>) {
        self.systems.push(system(db, def));
        let name = def.name(db);
        let export = |linker: &mut Self, what: &str, index| {
            let name = format!("{name}.{what}");
            linker.exports.export(&name, ExportKind::Func, index);
        };
        let params = self.code(default_params_code(db, def), def);
        export(self, "params", params);
        let state = signature(db, Instance::plain(db, def))
            .ctx
            .as_ref()
            .and_then(|ctx| ctx.state);
        if let Some(state) = state
            && layout(db, state).size.size > 0
        {
            let init = self.code(initial_state_code(db, state), state);
            export(self, "init", init);
        }
        let step = self.code(step_code(db, def), def);
        export(self, "step", step);
    }

    fn finish(mut self, db: &'db dyn Database) -> Linked {
        let mut section = CodeSection::new();
        let libraries = Project::get(db).libraries(db);
        let mut data = DataSection::new();
        let (mut next, mut next_data) = (0, 0);
        let mut cramped = Vec::new();
        // Placing a callee or data can add another body or more data to visit.
        while next < self.bodies.len() || next_data < self.data.len() {
            if next == self.bodies.len() {
                let (library, index, address) = self.data[next_data];
                next_data += 1;
                let code = &libraries[library as usize].data[index as usize].code;
                if !code.bytes.is_empty() {
                    let bytes = self.relocate(db, library, code);
                    data.active(0, &ConstExpr::i32_const(address.cast_signed()), bytes);
                }
                continue;
            }
            match &self.bodies[next] {
                Body::Record => {
                    let code = record_code();
                    let locals = code.locals.iter().map(|ty| ValType::from(*ty));
                    let mut function = Function::new_with_locals_types(locals);
                    function.raw(code.bytes);
                    section.function(&function);
                }
                Body::External(external, library) => {
                    let (external, library) = (*external, *library);
                    let bytes = self.relocate(db, library, &external.code);
                    let locals = external.locals.iter();
                    let locals = locals.map(|(count, ty)| (*count, ValType::from(*ty)));
                    let mut function = Function::new(locals);
                    function.raw(bytes);
                    section.function(&function);
                }
                Body::Code(code, def) => {
                    let (code, def) = (*code, *def);
                    if code.frame > STACK - STACK_END {
                        cramped.push(too_large(db, def, code.frame));
                    }
                    let locals = code.locals.iter().map(|ty| ValType::from(*ty));
                    let mut bytes = code.bytes.clone();
                    for (gap, callee) in &code.calls {
                        fill(&mut bytes, *gap, Form::Unsigned, self.callee(db, *callee));
                    }
                    for (gap, site) in &code.sites {
                        fill(&mut bytes, *gap, Form::Signed, self.sites.len() as u32);
                        self.sites.push(log_site(db, def, site));
                    }
                    for (gap, constant) in &code.data {
                        fill(&mut bytes, *gap, Form::Signed, self.constant(constant));
                    }
                    let mut function = Function::new_with_locals_types(locals);
                    function.raw(bytes);
                    section.function(&function);
                }
            }
            next += 1;
        }
        for (bytes, address) in &self.constants {
            let at = ConstExpr::i32_const(address.cast_signed());
            data.active(0, &at, bytes.iter().copied());
        }
        let no_data = self.data.is_empty() && self.constants.is_empty();
        let heap = if self.sites.is_empty() && no_data {
            STACK
        } else {
            self.end.next_multiple_of(16)
        };
        // The host provides the memory, so that it can limit it.
        let mut imports = ImportSection::new();
        let memory = MemoryType {
            minimum: u64::from(heap.div_ceil(PAGE).max(1)),
            maximum: None,
            memory64: false,
            shared: false,
            page_size_log2: None,
        };
        imports.import("env", "memory", memory);
        let mut globals = GlobalSection::new();
        let global = |mutable| GlobalType {
            val_type: ValType::I32,
            mutable,
            shared: false,
        };
        let top = ConstExpr::i32_const(STACK.cast_signed());
        globals.global(global(true), &top);
        globals.global(global(false), &ConstExpr::i32_const(heap.cast_signed()));
        self.exports.export("heap_base", ExportKind::Global, 1);

        let mut module = Module::new();
        module
            .section(&self.types)
            .section(&imports)
            .section(&self.functions);
        let slots = self.pointers.len() as u64 + 1;
        if slots > 1 {
            let mut tables = TableSection::new();
            tables.table(TableType {
                element_type: RefType::FUNCREF,
                minimum: slots,
                maximum: Some(slots),
                table64: false,
                shared: false,
            });
            module.section(&tables);
        }
        module.section(&globals).section(&self.exports);
        if slots > 1 {
            let mut elements = ElementSection::new();
            let functions = Elements::Functions(self.pointers.into());
            elements.active(None, &ConstExpr::i32_const(1), functions);
            module.section(&elements);
        }
        module.section(&section);
        if !data.is_empty() {
            module.section(&data);
        }
        let log = Log {
            at: LOG,
            size: LOG_SIZE,
            sites: self.sites,
        };
        let manifest = Manifest {
            version: VERSION,
            systems: self.systems,
            log: (!log.sites.is_empty()).then_some(log),
            kernels: Vec::new(),
        };
        let json = serde_json::to_vec(&manifest).expect("it has only strings and numbers");
        module.section(&CustomSection {
            name: SECTION.into(),
            data: json.into(),
        });
        Linked {
            wasm: module.finish(),
            manifest,
            cramped,
        }
    }
}

fn too_large<'db>(db: &'db dyn Database, def: Def<'db>, frame: u32) -> Diagnostic {
    let error = Error {
        span: def.name_span(db),
        message: format!(
            "`{}` needs {} KiB of stack for its values, and WebAssembly has {}",
            def.name(db),
            frame.div_ceil(1024),
            STACK / 1024
        ),
    };
    let file = def.file(db);
    locate(file.name(db), file.text(db), def.start(db), &error)
}

fn fill(bytes: &mut [u8], gap: usize, form: Form, index: u32) {
    form.write(&mut bytes[gap..gap + CALL_GAP], index);
}

pub(crate) fn log_site<'db>(db: &'db dyn Database, def: Def<'db>, site: &Site) -> LogSite {
    let file = def.file(db);
    let at = (def.start(db) + site.span.start) as usize;
    let before = file.text(db).get(..at).unwrap_or_default();
    LogSite {
        level: site.level,
        message: site.message.clone(),
        file: format!("{}.py", file.name(db)),
        line: before.matches('\n').count() as u32 + 1,
        size: site.size,
        fields: site.fields.clone(),
    }
}

/// Describes a system.
pub(crate) fn system<'db>(db: &'db dyn Database, def: Def<'db>) -> System {
    let sig = signature(db, Instance::plain(db, def));
    let inputs = sig
        .params
        .iter()
        .filter(|param| is_frame(db, &param.ty) || matches!(param.ty, Ty::Input(_)));
    let state = sig.ctx.as_ref().and_then(|ctx| ctx.state);
    let (params, params_layout) = system_params(db, def);
    let fields = params.iter().zip(&params_layout.offsets);
    System {
        name: def.name(db).into(),
        doc: def.doc(db).into(),
        inputs: inputs
            .map(|param| Input {
                name: param.name.clone(),
                required: !matches!(param.ty, Ty::Option(_) | Ty::Input(_)),
                queue: matches!(param.ty, Ty::Input(_)),
                frame: frame(db, &param.ty),
            })
            .collect(),
        outputs: outputs(db, sig)
            .into_iter()
            .map(|output| Output {
                name: output.name.map(String::from),
                depth: output.depth,
                frame: frame(db, output.frame),
            })
            .collect(),
        state_size: state.map_or(0, |state| layout(db, state).size.size),
        params_size: params_layout.size.size,
        params: fields
            .map(|(param, offset)| Field {
                name: param.name.clone(),
                offset: *offset,
                ty: field_type(db, &param.ty),
                required: param.default.is_none(),
            })
            .collect(),
    }
}

/// Describes the frame in `ty`: a frame, an optional one, or an input's.
fn frame<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> Frame {
    match ty {
        Ty::Option(inner) | Ty::Input(inner) => frame(db, inner),
        Ty::Struct(def) => {
            let layout = layout(db, *def);
            Frame {
                name: def.name(db).into(),
                size: layout.size.size,
                align: layout.size.align,
                fields: fields(db, class(db, *def), &layout.offsets),
            }
        }
        _ => Frame::default(),
    }
}

fn fields<'db>(db: &'db dyn Database, class: &Class<'db>, offsets: &[u32]) -> Vec<Field> {
    let fields = class.fields.iter().zip(offsets);
    fields
        .map(|(field, offset)| Field {
            name: field.name.clone(),
            offset: *offset,
            ty: field_type(db, &field.ty),
            required: field.default.is_none() && class.kind != ClassKind::Frame,
        })
        .collect()
}

pub(crate) fn field_type<'db>(db: &'db dyn Database, ty: &Ty<'db>) -> FieldType {
    match ty {
        Ty::Bool => FieldType::Bool,
        Ty::Array(element, dims) => {
            let shape = dims.iter().map(|dim| dim.known().unwrap_or(1));
            if element.is_number() {
                return FieldType::Tensor {
                    element: element.display(db),
                    shape: shape.collect(),
                };
            }
            shape
                .rev()
                .fold(field_type(db, element), |element, len| FieldType::Array {
                    element: Box::new(element),
                    len,
                })
        }
        Ty::FrameStr(len) => FieldType::Text {
            len: len.known().unwrap_or(1),
        },
        // One component, as nox's `Quaternion` is in a Rust frame.
        Ty::Struct(def) if is_quat(db, *def) => FieldType::Tensor {
            element: "f64".into(),
            shape: vec![4],
        },
        Ty::Enum(def) => {
            let class = class(db, *def);
            FieldType::Enum {
                size: class.repr().bits() / 8,
                members: class
                    .members
                    .iter()
                    .map(|(name, value)| (name.clone(), *value as u64))
                    .collect(),
            }
        }
        Ty::Struct(def) => FieldType::Struct {
            size: layout(db, *def).size.size,
            fields: fields(db, class(db, *def), &layout(db, *def).offsets),
        },
        // Rust and telemetry see the microseconds.
        Ty::Duration => FieldType::Scalar("i64".into()),
        ty => FieldType::Scalar(ty.display(db)),
    }
}
