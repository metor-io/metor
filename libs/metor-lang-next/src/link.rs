//! Puts functions in a module, with what a host needs to know to call them.

use std::collections::HashMap;

use salsa::Database;
use wasm_encoder::{
    CodeSection, ConstExpr, CustomSection, ExportKind, ExportSection, Function, FunctionSection,
    GlobalSection, GlobalType, ImportSection, MemoryType, Module, TypeSection, ValType,
};

use crate::describe::describe;
use crate::host::{Entry, Runs};
use crate::manifest::SECTION;
use crate::types::Instance;
use crate::wasm::{Code, GAP, code, defaults_code};

/// Where memory that the host can use begins. Below it is room for a stack.
pub(crate) const HEAP_BASE: u32 = 64 * 1024;

/// Links these functions, and all that they call. Nothing may be wrong with
/// any of them.
pub(crate) fn link<'db>(db: &'db dyn Database, entries: &[Entry<'db>]) -> crate::Module {
    let manifest = describe(db, entries);
    let mut exports = ExportSection::new();
    let mut linker = Linker {
        db,
        all: Vec::new(),
        indices: HashMap::new(),
    };
    for entry in entries {
        let index = match entry.runs {
            Runs::Body(instance) => linker.index(instance),
            Runs::Defaults(def) => {
                let code = defaults_code(db, def).as_ref();
                linker
                    .all
                    .push(code.expect("only what is checked is linked"));
                linker.all.len() as u32 - 1
            }
        };
        exports.export(&entry.name, ExportKind::Func, index);
    }
    exports.export("heap_base", ExportKind::Global, 1);

    let (mut types, mut functions) = (TypeSection::new(), FunctionSection::new());
    let mut bodies = CodeSection::new();
    // Filling a gap can add another function to go through.
    let mut next = 0;
    while let Some(code) = linker.all.get(next).copied() {
        functions.function(next as u32);
        let (params, result) = (value_types(&code.params), code.result.map(ValType::from));
        types.ty().function(params, result);
        let mut bytes = code.bytes.clone();
        for (at, callee) in &code.calls {
            fill(&mut bytes[*at..at + GAP], linker.index(*callee));
        }
        let mut body = Function::new_with_locals_types(value_types(&code.locals));
        body.raw(bytes);
        bodies.function(&body);
        next += 1;
    }

    // The host provides the memory, so that it can limit it.
    let mut imports = ImportSection::new();
    let memory = MemoryType {
        minimum: 1,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    };
    imports.import("env", "memory", memory);
    let mut globals = GlobalSection::new();
    // The end of the stack that is free, and then where the heap begins.
    for mutable in [true, false] {
        let ty = GlobalType {
            val_type: ValType::I32,
            mutable,
            shared: false,
        };
        globals.global(ty, &ConstExpr::i32_const(HEAP_BASE as i32));
    }

    let mut module = Module::new();
    module.section(&types).section(&imports).section(&functions);
    module.section(&globals).section(&exports).section(&bodies);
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
    /// Every function in the module, by index.
    all: Vec<&'db Code<'db>>,
    indices: HashMap<Instance<'db>, u32>,
}

impl<'db> Linker<'db> {
    /// The index of a function, which this adds if it is new.
    fn index(&mut self, instance: Instance<'db>) -> u32 {
        *self.indices.entry(instance).or_insert_with(|| {
            let code = code(self.db, instance).as_ref();
            self.all.push(code.expect("only what is checked is linked"));
            self.all.len() as u32 - 1
        })
    }
}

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
