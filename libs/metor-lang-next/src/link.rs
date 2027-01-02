//! Puts functions in a module, with what a host needs to know to call them.

use std::collections::HashMap;

use salsa::Database;
use wasm_encoder::{
    CodeSection, ConstExpr, CustomSection, DataSection, EntityType, ExportKind, ExportSection,
    Function, FunctionSection, GlobalSection, GlobalType, ImportSection, MemoryType, Module,
    TypeSection, ValType,
};

use crate::describe::describe;
use crate::host::{Entry, Runs};
use crate::manifest::SECTION;
use crate::types::Instance;
use crate::wasm::{Code, GAP, code, defaults_code};

/// How much room there is for a stack, which is where memory begins. After it are the
/// bytes that are a part of the program, and then what the host can use.
pub(crate) const STACK_SIZE: u32 = 64 * 1024;

/// Links these functions, and all that they call. Nothing may be wrong with
/// any of them.
pub(crate) fn link<'db>(db: &'db dyn Database, entries: &[Entry<'db>]) -> crate::Module {
    let manifest = describe(db, entries);
    let mut linker = Linker {
        db,
        externs: Vec::new(),
        functions: Vec::new(),
        places: HashMap::new(),
        data: Vec::new(),
        texts: HashMap::new(),
    };
    let entries: Vec<_> = entries
        .iter()
        .map(|entry| {
            let place = match entry.runs {
                Runs::Body(instance) => linker.place(instance),
                Runs::Defaults(def) => linker.add(defaults_code(db, def).as_ref()),
            };
            (&entry.name, place)
        })
        .collect();
    let mut next = 0;
    while let Some(code) = linker.functions.get(next).copied() {
        for (_, callee) in &code.calls {
            linker.place(*callee);
        }
        for (_, text) in &code.data {
            linker.text(text);
        }
        next += 1;
    }

    // What is imported has the first indices, so all of that is known by now.
    let index = |place: Place| match place {
        Place::Extern(at) => at,
        Place::Function(at) => linker.externs.len() as u32 + at,
    };
    let mut exports = ExportSection::new();
    for (name, place) in entries {
        exports.export(name, ExportKind::Func, index(place));
    }
    exports.export("heap_base", ExportKind::Global, 1);
    let (mut types, mut functions) = (TypeSection::new(), FunctionSection::new());
    let mut imports = ImportSection::new();
    for (i, (name, code)) in linker.externs.iter().enumerate() {
        let (params, result) = (value_types(&code.params), code.result.map(ValType::from));
        types.ty().function(params, result);
        imports.import("env", name, EntityType::Function(i as u32));
    }
    let mut bodies = CodeSection::new();
    for code in &linker.functions {
        functions.function(types.len());
        let (params, result) = (value_types(&code.params), code.result.map(ValType::from));
        types.ty().function(params, result);
        let mut bytes = code.bytes.clone();
        for (at, callee) in &code.calls {
            fill(&mut bytes[*at..at + GAP], index(linker.places[callee]));
        }
        for (at, text) in &code.data {
            fill(&mut bytes[*at..at + GAP], linker.texts[&text[..]]);
        }
        let mut body = Function::new_with_locals_types(value_types(&code.locals));
        body.raw(bytes);
        bodies.function(&body);
    }

    let heap_base = (STACK_SIZE + linker.data.len() as u32).next_multiple_of(16);
    // The host provides the memory, so that it can limit it.
    let memory = MemoryType {
        minimum: heap_base.div_ceil(1 << 16).into(),
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    };
    imports.import("env", "memory", memory);
    let mut globals = GlobalSection::new();
    // The end of the stack that is free, and then where the heap begins.
    for (value, mutable) in [(STACK_SIZE, true), (heap_base, false)] {
        let ty = GlobalType {
            val_type: ValType::I32,
            mutable,
            shared: false,
        };
        globals.global(ty, &ConstExpr::i32_const(value as i32));
    }

    let mut module = Module::new();
    module.section(&types).section(&imports).section(&functions);
    module.section(&globals).section(&exports).section(&bodies);
    if !linker.data.is_empty() {
        let mut data = DataSection::new();
        let at = ConstExpr::i32_const(STACK_SIZE as i32);
        data.active(0, &at, linker.data.iter().copied());
        module.section(&data);
    }
    let json = serde_json::to_vec(&manifest).expect("it has only strings and numbers");
    module.section(&CustomSection {
        name: SECTION.into(),
        data: json.into(),
    });
    crate::Module {
        wasm: module.finish(),
        manifest,
    }
}

struct Linker<'db> {
    db: &'db dyn Database,
    /// What the module imports, by name. Only the types of its code matter.
    externs: Vec<(String, &'db Code<'db>)>,
    /// Every function that is in the module.
    functions: Vec<&'db Code<'db>>,
    places: HashMap<Instance<'db>, Place>,
    /// The bytes that are a part of the program, and the address of each text in them.
    data: Vec<u8>,
    texts: HashMap<&'db [u8], u32>,
}

/// Which of the [`Linker`]'s functions one is.
#[derive(Clone, Copy)]
enum Place {
    Extern(u32),
    Function(u32),
}

impl<'db> Linker<'db> {
    /// Finds a function, which this adds if it is new.
    fn place(&mut self, instance: Instance<'db>) -> Place {
        if let Some(place) = self.places.get(&instance) {
            return *place;
        }
        let code = code(self.db, instance).as_ref();
        let place = match instance.external(self.db) {
            Some(name) => {
                self.externs.push((name, code.expect(CHECKED)));
                Place::Extern(self.externs.len() as u32 - 1)
            }
            None => self.add(code),
        };
        self.places.insert(instance, place);
        place
    }

    /// Finds room for a text, unless it is there already.
    fn text(&mut self, text: &'db [u8]) {
        if !self.texts.contains_key(text) {
            let at = STACK_SIZE + self.data.len() as u32;
            self.texts.insert(text, at);
            self.data.extend_from_slice(text);
        }
    }

    fn add(&mut self, code: Option<&'db Code<'db>>) -> Place {
        self.functions.push(code.expect(CHECKED));
        Place::Function(self.functions.len() as u32 - 1)
    }
}

const CHECKED: &str = "only what is checked is linked";

fn value_types(types: &[crate::wasm::Type]) -> impl ExactSizeIterator<Item = ValType> {
    types.iter().copied().map(ValType::from)
}

/// Writes `index` as a LEB128 that takes up all of `gap`.
fn fill(gap: &mut [u8], index: u32) {
    let last = gap.len() - 1;
    for (i, byte) in gap.iter_mut().enumerate() {
        let more = if i < last { 0x80 } else { 0 };
        *byte = (index >> (7 * i)) as u8 & 0x7f | more;
    }
}
