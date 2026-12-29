//! Places functions in a module, with the entry points a host calls.

use std::collections::HashMap;

use salsa::{Database, SalsaValue};
use wasm_encoder::{
    CodeSection, ConstExpr, CustomSection, DataSection, ElementSection, Elements, ExportKind,
    ExportSection, Function, FunctionSection, GlobalSection, GlobalType, ImportSection, MemoryType,
    Module, RefType, TableSection, TableType, TypeSection, ValType,
};

use crate::compiler::{Diagnostic, locate};
use crate::db::{Def, Project, SourceFile};
use crate::describe::log_site;
use crate::entry::{EntryCode, LOG_HEADER, LOG_SIZE, entries};
use crate::library::{self, RelocEncoding, Target};
use crate::manifest::{self, Log, LogSite, Manifest, SECTION, VERSION};
use crate::mir::Callee;
use crate::syntax::Error;
use crate::wasm::{
    CALL_GAP, Code, LOG, STACK_GUARD, STACK_SIZE, Type, code, default_fields_code,
    default_memory_code, default_params_code, record_code,
};

/// Where libraries' data starts, after the log.
const FIRST_ADDRESS: u32 = LOG + LOG_HEADER + LOG_SIZE;
const PAGE: u32 = 64 * 1024;
/// Global index exported as `heap_base` (global 0 is `__stack_pointer`).
const HEAP_BASE_GLOBAL: u32 = 1;

/// A module and what a host needs to know to run it.
#[derive(Debug, PartialEq, SalsaValue)]
pub(crate) struct Linked {
    pub wasm: Vec<u8>,
    pub manifest: Manifest,
    /// Functions whose own locals do not fit the stack, so that every call
    /// would trap.
    pub oversized_frames: Vec<Diagnostic>,
}

/// Links what `@export` marks in `file`, and all that calls. The project must have
/// no errors.
#[salsa::tracked]
pub(crate) fn link(db: &dyn Database, file: SourceFile) -> Linked {
    link_files(db, &[file])
}

/// Links what `@export` marks in the whole project, in the order of its files.
#[salsa::tracked]
pub(crate) fn link_project(db: &dyn Database, project: Project) -> Linked {
    link_files(db, project.files(db))
}

fn link_files(db: &dyn Database, files: &[SourceFile]) -> Linked {
    let mut linker = Linker::default();
    let entries = entries(db, files);
    for entry in entries.all {
        let index = match entry.code {
            EntryCode::Function(instance) => linker.callee(db, Callee::Def(instance)),
            EntryCode::Defaults(of) => linker.code(default_params_code(db, of), of.def(db)),
            EntryCode::Fields(of) => linker.code(default_fields_code(db, of), of.def(db)),
            EntryCode::Memory(of) => linker.code(default_memory_code(db, of), of.def(db)),
        };
        let exports = &mut linker.exports;
        exports.export(&entry.name, ExportKind::Func, index);
    }
    linker.functions_described = entries.functions;
    linker.constructors = entries.constructors;
    linker.finish(db)
}

/// Links a body that is not from any source, exported as `raw`.
#[cfg(all(test, feature = "native", feature = "verify"))]
pub(crate) fn link_body<'a, 'db: 'a>(
    db: &'db dyn Database,
    code: &'a Code<'db>,
    def: Def<'db>,
) -> Linked {
    let mut linker = Linker::default();
    let body = linker.code(code, def);
    linker.exports.export("raw", ExportKind::Func, body);
    linker.finish(db)
}

#[derive(Clone, Copy)]
struct PlacedData {
    library: u32,
    index: u32,
    address: u32,
}

struct Linker<'a, 'db> {
    types: TypeSection,
    type_ids: HashMap<(Vec<Type>, Option<Type>), u32>,
    functions: FunctionSection,
    exports: ExportSection,
    /// Function bodies by index. Those with code still have gaps to fill.
    bodies: Vec<Body<'a, 'db>>,
    placed: HashMap<Callee<'db>, u32>,
    functions_described: Vec<manifest::Function>,
    constructors: Vec<manifest::Function>,
    sites: Vec<LogSite>,
    /// Functions that a pointer can call, in the order of the table. Null is 0.
    pointers: Vec<u32>,
    /// Libraries' data items placed into linear memory.
    data: Vec<PlacedData>,
    addresses: HashMap<(u32, u32), u32>,
    /// Constants in functions, and where they go.
    constants: Vec<(&'a [u8], u32)>,
    constant_addresses: HashMap<&'a [u8], u32>,
    /// Next free linear-memory address for static data.
    next_data_addr: u32,
}

impl Default for Linker<'_, '_> {
    fn default() -> Self {
        Linker {
            types: TypeSection::new(),
            type_ids: HashMap::new(),
            functions: FunctionSection::new(),
            exports: ExportSection::new(),
            bodies: Vec::new(),
            placed: HashMap::new(),
            functions_described: Vec::new(),
            constructors: Vec::new(),
            sites: Vec::new(),
            pointers: Vec::new(),
            data: Vec::new(),
            addresses: HashMap::new(),
            constants: Vec::new(),
            constant_addresses: HashMap::new(),
            next_data_addr: FIRST_ADDRESS,
        }
    }
}

enum Body<'a, 'db> {
    /// And the definition it comes from.
    Code(&'a Code<'db>, Def<'db>),
    /// And its library's index.
    External(&'a library::Function, u32),
    /// [`Callee::Record`].
    Record,
}

impl<'a, 'db: 'a> Linker<'a, 'db> {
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

    fn place(&mut self, params: Vec<Type>, result: Option<Type>, body: Body<'a, 'db>) -> u32 {
        let ty = self.ty(params, result);
        self.functions.function(ty);
        self.bodies.push(body);
        self.bodies.len() as u32 - 1
    }

    fn code(&mut self, code: &'a Code<'db>, def: Def<'db>) -> u32 {
        self.place(code.params.clone(), code.result, Body::Code(code, def))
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
            relocation
                .encoding
                .write(&mut bytes[relocation.at..], value);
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
            .next_data_addr
            .checked_next_multiple_of(data.align)
            .expect("linked library data address overflow");
        self.next_data_addr = address
            .checked_add(data.size)
            .expect("linked library data size overflow");
        self.addresses.insert((library, index), address);
        self.data.push(PlacedData {
            library,
            index,
            address,
        });
        address
    }

    fn constant(&mut self, bytes: &'a [u8]) -> u32 {
        if let Some(address) = self.constant_addresses.get(bytes) {
            return *address;
        }
        let address = self.next_data_addr;
        self.next_data_addr = u32::try_from(bytes.len())
            .ok()
            .and_then(|len| address.checked_add(len))
            .expect("constant address overflow");
        self.constant_addresses.insert(bytes, address);
        self.constants.push((bytes, address));
        address
    }

    fn finish(mut self, db: &'db dyn Database) -> Linked {
        let mut section = CodeSection::new();
        let libraries = Project::get(db).libraries(db);
        let mut data = DataSection::new();
        let (mut next, mut next_data) = (0, 0);
        let mut oversized_frames = Vec::new();
        // Placing a callee or data can add another body or more data to visit.
        while next < self.bodies.len() || next_data < self.data.len() {
            if next == self.bodies.len() {
                let placed = self.data[next_data];
                next_data += 1;
                let init = &libraries[placed.library as usize].data[placed.index as usize].init;
                if !init.bytes.is_empty() {
                    let bytes = self.relocate(db, placed.library, init);
                    data.active(
                        0,
                        &ConstExpr::i32_const(placed.address.cast_signed()),
                        bytes,
                    );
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
                    if code.frame > STACK_SIZE - STACK_GUARD {
                        oversized_frames.push(too_large(db, def, code.frame));
                    }
                    let locals = code.locals.iter().map(|ty| ValType::from(*ty));
                    let mut bytes = code.bytes.clone();
                    for (gap, callee) in &code.calls {
                        fill(
                            &mut bytes,
                            *gap,
                            RelocEncoding::Unsigned,
                            self.callee(db, *callee),
                        );
                    }
                    for (gap, site) in &code.sites {
                        fill(
                            &mut bytes,
                            *gap,
                            RelocEncoding::Signed,
                            self.sites.len() as u32,
                        );
                        self.sites.push(log_site(db, def, site));
                    }
                    for (gap, constant) in &code.data {
                        fill(
                            &mut bytes,
                            *gap,
                            RelocEncoding::Signed,
                            self.constant(constant),
                        );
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
            STACK_SIZE
        } else {
            self.next_data_addr.next_multiple_of(16)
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
        let top = ConstExpr::i32_const(STACK_SIZE.cast_signed());
        globals.global(global(true), &top);
        globals.global(global(false), &ConstExpr::i32_const(heap.cast_signed()));
        self.exports
            .export("heap_base", ExportKind::Global, HEAP_BASE_GLOBAL);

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
            functions: self.functions_described,
            constructors: self.constructors,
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
            oversized_frames,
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
            STACK_SIZE / 1024
        ),
    };
    let file = def.file(db);
    locate(file.name(db), file.text(db), def.start(db), &error)
}

fn fill(bytes: &mut [u8], gap: usize, encoding: RelocEncoding, index: u32) {
    encoding.write(&mut bytes[gap..gap + CALL_GAP], index);
}
