//! A host for compiled modules: what a pack adapter will do, in miniature.

#![allow(dead_code)]

#[cfg(any(feature = "verify", feature = "native"))]
pub mod expected;
/// What metor makes of a pack's systems.
#[path = "../../../metor-fsw-3/src/wasm/lang/system.rs"]
pub mod fsw;
#[cfg(feature = "verify")]
pub mod interpreted;
#[cfg(feature = "native")]
pub mod native;
pub mod oracle;

use metor_lang::Compiler;
use std::cell::RefCell;

use fsw::{Arg, QUEUE_LEN, System, systems};
use metor_lang::manifest::{Class, Manifest, Type};
use wasmi::{Engine, Instance, Linker, Memory, MemoryType, Module, Store, Val};

pub struct Host {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
    pub manifest: Manifest,
    /// The first free byte of memory.
    next: u32,
    /// Where that began.
    heap: u32,
    /// Tables of addresses, which are wider in machine code.
    tables: Vec<std::ops::Range<usize>>,
    /// The same module, run or compiled in other ways to compare.
    #[cfg(feature = "verify")]
    interpreted: Option<interpreted::Interpreted>,
    #[cfg(feature = "native")]
    natives: Vec<native::Native>,
}

/// A compiler that has `metor.fsw`.
pub fn compiler() -> Compiler {
    let mut compiler = Compiler::default();
    let module = include_str!("../../../metor-fsw-3/src/wasm/lang/fsw.py");
    compiler.set_file("metor.fsw", module);
    compiler.set_file(metor_lang::NODES.0, metor_lang::NODES.1);
    compiler
}

/// Imports what `source` uses of metor's and does not import, at the end so that
/// no line moves.
pub fn imported(source: &str) -> String {
    let names = [
        ("@system", "system"),
        ("(Frame)", "Frame"),
        ("(State)", "State"),
        ("Input[", "Input"),
        ("Output[", "Output"),
    ];
    let mut lines = source.lines();
    let there = lines.find(|line| line.starts_with("from metor.fsw import"));
    let there = there.unwrap_or_default();
    let used = names
        .iter()
        .filter(|(used, name)| source.contains(used) && !there.contains(name));
    let names: Vec<_> = used.map(|(_, name)| *name).collect();
    if names.is_empty() {
        return source.into();
    }
    format!("{source}\nfrom metor.fsw import {}\n", names.join(", "))
}

/// Exports every function that can be, so that a test can call it. It takes
/// the line before the function if that is empty, so that few lines move.
pub fn exported(source: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in source.lines() {
        let head = line
            .strip_prefix("def ")
            .and_then(|rest| rest.split('(').next());
        let decorated = lines.last().is_some_and(|line| line.starts_with('@'));
        let lends = line.contains("-> mut[");
        if head.is_some_and(|name| !name.contains('[')) && !decorated && !lends {
            lines.pop_if(|line| line.is_empty());
            lines.push("@export".into());
        }
        lines.push(line.into());
    }
    imported(&(lines.join("\n") + "\n"))
}

/// Compiles files given as `(name, source)`, panicking with what is wrong.
pub fn compile(files: &[(&str, &str)], name: &str) -> Host {
    let mut compiler = compiler();
    for (file, text) in files {
        let text = if *file == name {
            exported(text)
        } else {
            imported(text)
        };
        compiler.set_file(file, text);
    }
    match compiler.compile(name) {
        Ok(module) => {
            #[cfg_attr(not(any(feature = "verify", feature = "native")), expect(unused_mut))]
            let mut host = Host::new(module.wasm, module.manifest.clone());
            #[cfg(feature = "verify")]
            {
                let size = host.memory.data_size(&host.store);
                let other = interpreted::Interpreted::new(&compiler, name, module.manifest, size);
                host.interpreted = Some(other);
            }
            #[cfg(feature = "native")]
            {
                let size = host.memory.data_size(&host.store);
                host.natives =
                    native::Native::both(&compiler, name, module.manifest, size, &|_| None);
            }
            host
        }
        Err(errors) => {
            let errors: Vec<_> = errors.iter().map(ToString::to_string).collect();
            panic!("{}", errors.join("\n"));
        }
    }
}

/// What is wrong with `source`, as `line: message`.
pub fn errors(source: &str) -> Vec<String> {
    let mut compiler = compiler();
    compiler.set_file("test", imported(source));
    let errors = compiler.check();
    errors
        .iter()
        .map(|e| format!("{}: {}", e.line, e.message))
        .collect()
}

/// The source of a design sample.
pub fn sample(name: &str) -> String {
    let path = format!("{}/docs/samples/{name}.py", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).expect("the sample exists")
}

impl Host {
    /// Also runs every call in machine code, where `externs` finds libraries'
    /// functions.
    #[cfg(feature = "native")]
    pub fn add_natives(
        &mut self,
        compiler: &Compiler,
        name: &str,
        externs: &dyn Fn(&str) -> Option<usize>,
    ) {
        let size = self.memory.data_size(&self.store);
        self.natives = native::Native::both(compiler, name, &self.manifest, size, externs);
    }

    pub fn new(wasm: &[u8], manifest: Manifest) -> Host {
        let engine = Engine::default();
        // This also validates it.
        let module = Module::new(&engine, wasm).expect("the module is valid");
        let mut store = Store::new(&engine, ());
        let memory = Memory::new(&mut store, MemoryType::new(32, None)).expect("a memory");
        let mut linker = Linker::new(&engine);
        linker.define("env", "memory", memory).expect("a new name");
        let instance = linker
            .instantiate_and_start(&mut store, &module)
            .expect("the module instantiates");
        let heap = instance
            .get_global(&store, "heap_base")
            .expect("a heap base");
        let next = heap.get(&store).i32().expect("an address") as u32;
        Host {
            store,
            instance,
            memory,
            manifest,
            next,
            heap: next,
            tables: Vec::new(),
            #[cfg(feature = "verify")]
            interpreted: None,
            #[cfg(feature = "native")]
            natives: Vec::new(),
        }
    }

    /// Calls an export, returning its result or the trap's message.
    pub fn call(&mut self, name: &str, args: &[Val]) -> Result<Option<Val>, String> {
        #[cfg(feature = "verify")]
        if self.interpreted.is_some() {
            return self.compare(name, args);
        }
        #[cfg(feature = "native")]
        if !self.natives.is_empty() {
            return self.compare(name, args);
        }
        self.call_wasm(name, args)
    }

    fn call_wasm(&mut self, name: &str, args: &[Val]) -> Result<Option<Val>, String> {
        let func = self.instance.get_func(&self.store, name);
        let func = func.unwrap_or_else(|| panic!("no export is named `{name}`"));
        let mut results = vec![Val::I32(0); func.ty(&self.store).results().len()];
        func.call(&mut self.store, args, &mut results)
            .map_err(|e| e.to_string())?;
        Ok(results.pop())
    }

    /// Calls an export, and checks that the others do the same.
    #[cfg(any(feature = "verify", feature = "native"))]
    fn compare(&mut self, name: &str, args: &[Val]) -> Result<Option<Val>, String> {
        const STACK: usize = 64 * 1024;
        let end = self.next as usize;
        // Padding, and what an optional holds when absent, is whatever the
        // stack held. Find it by calling twice, over different stacks.
        let start = self.memory.data(&self.store)[STACK..end].to_vec();
        self.memory.data_mut(&mut self.store)[16..STACK].fill(0x5A);
        let _ = self.call_wasm(name, args);
        let first = self.memory.data(&self.store)[STACK..end].to_vec();
        let data = self.memory.data_mut(&mut self.store);
        data[STACK..end].copy_from_slice(&start);
        data[16..STACK].fill(0xA5);
        let result = self.call_wasm(name, args);

        let mut used = Vec::new();
        let mut start = self.heap as usize;
        for table in &self.tables {
            used.push(start..table.start);
            start = table.end;
        }
        used.push(start..end);
        if let Some(log) = &self.manifest.log {
            let at = log.at as usize;
            let records = self.read(log.at, 4).try_into().expect("four bytes");
            used.push(at..at + 8 + u32::from_le_bytes(records) as usize);
        }
        let memory = self.memory.data(&self.store);
        let used = used.into_iter().map(|range| expected::Part {
            at: range.start,
            first: &first[range.start - STACK..range.end - STACK],
            second: &memory[range],
        });
        let expected = expected::Expected {
            args,
            result: result.clone(),
            memory: used.collect(),
        };
        // It gives up on what it cannot run, and its memory is then no use.
        #[cfg(feature = "verify")]
        self.interpreted
            .take_if(|other| !other.check(name, &expected));
        #[cfg(feature = "native")]
        for native in &mut self.natives {
            native.check(name, &expected);
        }
        result
    }

    /// Lets machine code round floats in memory differently, as faer does.
    pub fn rounds(&mut self) {
        #[cfg(feature = "verify")]
        if let Some(other) = &mut self.interpreted {
            other.rounds = true;
        }
        #[cfg(feature = "native")]
        for native in &mut self.natives {
            native.rounds = true;
        }
    }

    /// Whether the interpreter still runs what this does.
    #[cfg(feature = "verify")]
    pub fn is_interpreted(&self) -> bool {
        self.interpreted.is_some()
    }

    /// Stops comparing with the others.
    pub fn only_wasm(&mut self) {
        #[cfg(feature = "verify")]
        {
            self.interpreted = None;
        }
        #[cfg(feature = "native")]
        self.natives.clear();
    }

    /// Makes a table of addresses.
    pub fn table(&mut self, slots: usize) -> u32 {
        let at = self.alloc(8 * slots);
        self.tables.push(at as usize..at as usize + 8 * slots);
        at
    }

    /// Writes an address, or 0, to a table.
    pub fn write_pointer(&mut self, table: u32, slot: u32, to: u32) {
        let bytes = to.to_le_bytes();
        let at = (table + 4 * slot) as usize;
        self.memory
            .write(&mut self.store, at, &bytes)
            .expect("in bounds");
        #[cfg(feature = "verify")]
        if let Some(other) = &mut self.interpreted {
            other.write_pointer(table, slot, to);
        }
        #[cfg(feature = "native")]
        for native in &mut self.natives {
            native.write_pointer(table, slot, to);
        }
    }

    pub fn f64(&mut self, name: &str, args: &[f64]) -> f64 {
        let args: Vec<_> = args.iter().map(|x| Val::F64((*x).into())).collect();
        let result = self.call(name, &args).expect("no trap");
        result.and_then(|v| v.f64()).expect("an f64").into()
    }

    pub fn alloc(&mut self, size: usize) -> u32 {
        let at = self.next;
        self.next = (at + size as u32).next_multiple_of(16);
        assert!(self.next as usize <= self.memory.data_size(&self.store));
        at
    }

    /// Copies `bytes` into memory, returning their address.
    pub fn put(&mut self, bytes: &[u8]) -> u32 {
        let at = self.alloc(bytes.len());
        self.write(at, bytes);
        at
    }

    pub fn write(&mut self, at: u32, bytes: &[u8]) {
        self.memory
            .write(&mut self.store, at as usize, bytes)
            .expect("in bounds");
        #[cfg(feature = "verify")]
        if let Some(other) = &mut self.interpreted {
            other.write(at, bytes);
        }
        #[cfg(feature = "native")]
        for native in &mut self.natives {
            native.write(at, bytes);
        }
    }

    pub fn read(&self, at: u32, size: usize) -> Vec<u8> {
        let mut bytes = vec![0; size];
        self.memory
            .read(&self.store, at as usize, &mut bytes)
            .expect("in bounds");
        bytes
    }

    pub fn system(&self, name: &str) -> System {
        let systems = systems(&self.manifest).expect("metor takes them");
        let mut systems = systems.into_iter();
        systems.find(|s| s.name == name).expect("a system")
    }
}

/// What metor refuses in `source`, which has no other error.
pub fn refused(source: &str) -> String {
    let mut compiler = compiler();
    compiler.set_file("test", imported(source));
    let module = compiler.compile("test").expect("no errors");
    systems(module.manifest)
        .expect_err("metor refuses it")
        .to_string()
}

/// One instance of a system.
pub struct Running {
    system: System,
    state: u32,
    memory: u32,
    params: u32,
    /// Where each input's sample is, or its `Input`.
    slots: Vec<u32>,
    /// The samples of each input that reads all of them.
    unread: RefCell<Vec<Vec<Vec<u8>>>>,
    outputs: Vec<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Waiting,
    Silent,
    Wrote(Vec<u8>),
    /// The frames that each output got, for a system that takes outputs.
    WroteEach(Vec<Vec<Vec<u8>>>),
    /// An input or parameter holds a value its type does not have.
    Invalid,
    Trapped,
}

impl Running {
    pub fn new(host: &mut Host, name: &str) -> Running {
        let system = host.system(name);
        let mut state = 0;
        if let Some(found) = &system.state {
            state = host.alloc(found.size as usize);
            let params = defaults(host, &found.constructor, &found.params);
            let mut args = vec![Val::I32(state as i32)];
            args.extend(
                found
                    .params
                    .fields
                    .iter()
                    .map(|field| argument(host, params, field)),
            );
            host.call(&found.constructor, &args).expect("no trap");
        }
        let mut memory = 0;
        if let Some(found) = &system.memory {
            memory = host.alloc(found.size as usize);
            let at = Val::I32(memory as i32);
            host.call(&found.constructor, &[at]).expect("no trap");
        }
        let params = defaults(host, name, &system.params);
        let slots = system
            .inputs
            .iter()
            .map(|i| match i.queue {
                // It takes 16 bytes, of which the first 8 are an address.
                true => host.table(1),
                false => host.alloc(i.frame.size as usize),
            })
            .collect();
        let outputs = system.outputs.iter();
        let outputs = outputs
            .map(|output| host.alloc(output.size as usize))
            .collect();
        Running {
            state,
            memory,
            params,
            unread: RefCell::new(vec![Vec::new(); system.inputs.len()]),
            slots,
            outputs,
            system,
        }
    }

    pub fn set_param(&self, host: &mut Host, name: &str, bytes: &[u8]) {
        let mut params = self.system.params.fields.iter();
        let param = params.find(|p| p.name == name).expect("a parameter");
        host.write(self.params + param.offset, bytes);
    }

    /// Runs one step with a sample, or none, for each input in order.
    pub fn step(&self, host: &mut Host, now: i64, samples: &[Option<&[u8]>]) -> Step {
        assert_eq!(samples.len(), self.slots.len());
        let mut inputs = self.slots.clone();
        let mut waits = false;
        for (i, sample) in samples.iter().enumerate() {
            let input = &self.system.inputs[i];
            if input.queue {
                let more = sample.iter().map(|sample| sample.to_vec());
                self.unread.borrow_mut()[i].extend(more);
                self.put_queue(host, i);
                continue;
            }
            let Some(sample) = sample else {
                inputs[i] = 0;
                waits |= input.required;
                continue;
            };
            let frame = &input.frame;
            assert!(sample.len() >= frame.size as usize);
            if !is_valid(frame, sample) {
                return Step::Invalid;
            }
            host.write(inputs[i], &sample[..frame.size as usize]);
        }
        if waits {
            return Step::Waiting;
        }
        let pointer = |at: u32| Val::I32(at as i32);
        let mut args = Vec::new();
        for (output, at) in self.system.outputs.iter().zip(&self.outputs) {
            if output.name.is_none() {
                args.push(pointer(*at));
            } else {
                host.write(*at, &[0; 8]);
            }
        }
        args.extend(self.system.args.iter().map(|arg| match arg {
            Arg::State => pointer(self.state),
            Arg::Memory => pointer(self.memory),
            Arg::Now => Val::I64(now),
            Arg::Input(i) => pointer(inputs[*i]),
            Arg::Output(i) => pointer(self.outputs[*i]),
            Arg::Param(i) => argument(host, self.params, &self.system.params.fields[*i]),
        }));
        if host.call(&self.system.name, &args).is_err() {
            return Step::Trapped;
        }
        for (i, unread) in self.unread.borrow_mut().iter_mut().enumerate() {
            if self.system.inputs[i].queue {
                let left = count(host, self.slots[i] + QUEUE_LEN) as usize;
                unread.drain(..unread.len() - left);
            }
        }
        let outputs = self.system.outputs.iter().zip(&self.outputs);
        let mut returned = None;
        let mut each: Vec<Vec<Vec<u8>>> = Vec::new();
        for (output, at) in outputs {
            let size = output.frame.size;
            let count = match output.name {
                Some(_) => count(host, *at),
                None if output.optional => host.read(at + size, 1)[0].into(),
                None => 1,
            };
            assert!(output.fits() && count <= output.depth);
            let frame = |i| {
                let mut frame = host.read(at + output.frames_at() + i * size, size as usize);
                if frame[..8] == i64::MIN.to_le_bytes() {
                    frame[..8].copy_from_slice(&now.to_le_bytes());
                }
                frame
            };
            let frames: Vec<_> = (0..count).map(frame).collect();
            match output.name {
                Some(_) => each.push(frames),
                None => returned = frames.into_iter().next(),
            }
        }
        match returned {
            Some(frame) => Step::Wrote(frame),
            None if each.is_empty() => Step::Silent,
            None => Step::WroteEach(each),
        }
    }

    /// Adds a sample for the `i`th input, which reads all of them.
    pub fn send(&self, i: usize, sample: &[u8]) {
        assert!(self.system.inputs[i].queue);
        self.unread.borrow_mut()[i].push(sample.to_vec());
    }

    /// How many samples of the `i`th input are left for the next step.
    pub fn unread(&self, i: usize) -> usize {
        self.unread.borrow()[i].len()
    }

    fn put_queue(&self, host: &mut Host, i: usize) {
        let unread = &self.unread.borrow()[i];
        let samples = host.put(&unread.concat());
        let block = self.slots[i];
        host.write_pointer(block, 0, samples);
        let count = u32::try_from(unread.len()).expect("few samples");
        host.write(block + QUEUE_LEN, &count.to_le_bytes());
    }

    /// How many frames did not fit each output in the last step.
    pub fn dropped(&self, host: &Host) -> Vec<u32> {
        self.outputs.iter().map(|at| count(host, at + 4)).collect()
    }
}

/// Makes a block of parameters, with their defaults.
fn defaults(host: &mut Host, name: &str, block: &fsw::Block) -> u32 {
    let at = host.alloc(block.size as usize);
    if block.defaults > 0 {
        let name = format!("{name}.defaults");
        host.call(&name, &[Val::I32(at as i32)]).expect("no trap");
    }
    at
}

/// How a function takes the parameter in this field of the block at `at`.
fn argument(host: &Host, at: u32, field: &metor_lang::manifest::Field) -> Val {
    let at = at + field.offset;
    let int = |size: usize| {
        let mut bytes = host.read(at, size);
        bytes.resize(8, 0);
        i64::from_le_bytes(bytes.try_into().expect("8 bytes"))
    };
    match &field.ty {
        Type::Scalar(name) => match &**name {
            "i8" => Val::I32((int(1) as i8).into()),
            "i16" => Val::I32((int(2) as i16).into()),
            "i32" | "u32" => Val::I32(int(4) as i32),
            "u8" | "u16" => Val::I32(int(size_of(&field.ty)) as i32),
            "f32" => Val::F32(f32::from_bits(int(4) as u32).into()),
            "f64" => Val::F64(f64::from_bits(int(8) as u64).into()),
            _ => Val::I64(int(8)),
        },
        Type::Bool => Val::I32(int(1) as i32),
        Type::Enum { size: 8, .. } => Val::I64(int(8)),
        Type::Enum { size, .. } => Val::I32(int(*size as usize) as i32),
        _ => Val::I32(at as i32),
    }
}

fn count(host: &Host, at: u32) -> u32 {
    u32::from_le_bytes(host.read(at, 4).try_into().expect("4 bytes"))
}

/// Whether every enum and `bool` in `bytes` has a value its type has.
fn is_valid(frame: &Class, bytes: &[u8]) -> bool {
    let mut fields = frame.fields.iter();
    fields.all(|field| is_valid_at(&field.ty, bytes, field.offset as usize))
}

fn is_valid_at(ty: &Type, bytes: &[u8], at: usize) -> bool {
    match ty {
        Type::Scalar(_) | Type::Tensor { .. } | Type::Text { .. } => true,
        Type::Bool => bytes[at] < 2,
        Type::Enum { size, members } => {
            let bytes = &bytes[at..at + *size as usize];
            let value = bytes
                .iter()
                .rev()
                .fold(0, |sum, b| (sum << 8) | u64::from(*b));
            members.iter().any(|(_, member)| *member == value)
        }
        Type::Array { element, len } => {
            let stride = size_of(element);
            (0..*len as usize).all(|i| is_valid_at(element, bytes, at + i * stride))
        }
        Type::Class(class) => {
            let mut fields = class.fields.iter();
            fields.all(|f| is_valid_at(&f.ty, bytes, at + f.offset as usize))
        }
        ty => panic!("a frame cannot hold {ty:?}"),
    }
}

fn size_of(ty: &Type) -> usize {
    match ty {
        Type::Scalar(name) => match name.as_str() {
            "i8" | "u8" => 1,
            "i16" | "u16" => 2,
            "i32" | "u32" | "f32" => 4,
            _ => 8,
        },
        Type::Tensor { element, shape } => {
            let count: u32 = shape.iter().product();
            size_of(&Type::Scalar(element.clone())) * count as usize
        }
        Type::Bool => 1,
        Type::Text { len } => *len as usize,
        Type::Enum { size, .. } => *size as usize,
        Type::Class(class) => class.size as usize,
        Type::Array { element, len } => size_of(element) * *len as usize,
        ty => panic!("a frame cannot hold {ty:?}"),
    }
}
