//! What the tests share: a host for compiled modules.

#![allow(dead_code)]

#[cfg(feature = "native")]
pub mod machines;
#[cfg(feature = "native")]
pub mod native;

use std::hash::{DefaultHasher, Hash, Hasher};

use metor_lang_next::Compiler;
use wasmi::{Config, Engine, Instance, Linker, Memory, MemoryType, Module, Store, TrapCode, Val};

pub struct Host {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
    /// The first byte that nothing has yet.
    free: usize,
}

/// Adds functions for `@extern` to a linker, which work on this memory.
pub type Externs = fn(&mut Linker<()>, &mut Store<()>, Memory);

/// Adds what the library of the language calls.
pub fn library(linker: &mut Linker<()>, store: &mut Store<()>, memory: Memory) {
    let added = metor_lang_std::add_to_linker(linker, store, memory);
    added.expect("each has another name");
}

impl Host {
    /// Runs a module that has no more than `fuel`, or without a limit.
    pub fn new(wasm: &[u8], fuel: Option<u64>) -> Host {
        Host::with(wasm, fuel, library)
    }

    /// Runs a module that can import what `externs` adds.
    pub fn with(wasm: &[u8], fuel: Option<u64>, externs: Externs) -> Host {
        let mut config = Config::default();
        config.consume_fuel(fuel.is_some());
        let engine = Engine::new(&config);
        let module = Module::new(&engine, wasm).expect("the module is valid");
        let mut store = Store::new(&engine, ());
        if let Some(fuel) = fuel {
            store.set_fuel(fuel).expect("it counts fuel");
        }
        let memory = module
            .imports()
            .find_map(|import| import.ty().memory().copied());
        let memory = Memory::new(&mut store, memory.expect("it needs one"));
        let memory = memory.expect("there is room");
        let mut linker = Linker::new(&engine);
        linker
            .define("env", "memory", memory)
            .expect("it is the only one");
        externs(&mut linker, &mut store, memory);
        let instance = linker.instantiate_and_start(&mut store, &module);
        let instance = instance.expect("all that it imports is there");
        let heap = instance
            .get_global(&store, "heap_base")
            .expect("it has one");
        let free = heap.get(&store).i32().expect("it is an address") as usize;
        Host {
            instance,
            store,
            memory,
            free,
        }
    }

    /// Puts bytes where nothing else is, and returns their address.
    pub fn put(&mut self, bytes: &[u8]) -> usize {
        let at = self.free.next_multiple_of(16);
        self.free = at + bytes.len();
        let missing = self.free.saturating_sub(self.memory.data_size(&self.store));
        let pages = missing.div_ceil(1 << 16) as u64;
        self.memory
            .grow(&mut self.store, pages)
            .expect("there is room");
        let written = self.memory.write(&mut self.store, at, bytes);
        written.expect("it was just added");
        at
    }

    pub fn read(&self, at: usize, size: usize) -> Vec<u8> {
        self.memory.data(&self.store)[at..at + size].to_vec()
    }

    /// Calls `name`, and returns the bits of its result, or why it trapped.
    /// `None` means that it ran out of fuel or stack.
    pub fn call(&mut self, name: &str, args: &[Val]) -> Result<Option<Val>, Option<TrapCode>> {
        let func = self
            .instance
            .get_func(&self.store, name)
            .expect("it is exported");
        let count = func.ty(&self.store).results().len();
        let mut results = vec![Val::I32(0); count];
        match func.call(&mut self.store, args, &mut results) {
            Ok(()) => Ok(results.pop()),
            Err(error) => Err(match error.as_trap_code() {
                Some(TrapCode::OutOfFuel | TrapCode::StackOverflow) => None,
                Some(code) => Some(code),
                None => panic!("{error}"),
            }),
        }
    }
}

/// The value of the type that is called `ty` that has these bits.
pub fn from_bits(ty: &str, bits: u64) -> Val {
    match ty {
        "i64" | "u64" => Val::I64(bits as i64),
        "f32" => Val::F32(f32::from_bits(bits as u32).into()),
        "f64" => Val::F64(f64::from_bits(bits).into()),
        _ => Val::I32(bits as i32),
    }
}

/// The bits of `value`, whose type is called `ty`. Every NaN has the same.
pub fn to_bits(ty: &str, value: &Val) -> u64 {
    match value {
        Val::I32(value) if ty.starts_with('i') => i64::from(*value) as u64,
        Val::I32(value) => u64::from(*value as u32),
        Val::I64(value) => *value as u64,
        Val::F32(value) => canonical(ty, value.to_bits().into()),
        Val::F64(value) => canonical(ty, value.to_bits()),
        other => panic!("{other:?} is no scalar"),
    }
}

/// Makes every NaN the same, as nothing says which one an operation makes.
pub fn canonical(ty: &str, bits: u64) -> u64 {
    match ty {
        "f32" if f32::from_bits(bits as u32).is_nan() => f32::NAN.to_bits().into(),
        "f64" if f64::from_bits(bits).is_nan() => f64::NAN.to_bits(),
        _ => bits,
    }
}

/// Exports every function that only takes and returns scalars, so that a test can
/// call it.
pub fn exported(source: &str) -> String {
    let mut text = String::new();
    // The host could not tell versions apart, and it has the externs itself.
    let mut is_marked = false;
    for line in source.lines() {
        if !is_marked && line.starts_with("def ") && !line.contains(" = ") && takes_scalars(line) {
            text += "@export\n";
        }
        is_marked = line == "@overload" || line.starts_with("@extern");
        text += line;
        text += "\n";
    }
    text
}

/// Whether all that `def f(a: x, b: y) -> z:` takes and returns is scalar.
fn takes_scalars(line: &str) -> bool {
    let types = line.split([':', '>']).skip(1);
    let mut types = types.map(|ty| ty.split([',', ')']).next().unwrap_or_default().trim());
    types.all(|ty| {
        let number = ty.strip_prefix(['i', 'u', 'f']);
        let number = number.is_some_and(|bits| bits.parse::<u32>().is_ok());
        number || matches!(ty, "bool" | "None") || !ty.starts_with(char::is_alphabetic)
    })
}

/// What is wrong with `source`, as `line: message`.
pub fn errors(source: &str) -> Vec<String> {
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    let errors = compiler.check();
    errors
        .iter()
        .map(|e| format!("{}: {}", e.line, e.message))
        .collect()
}

/// A program that runs in WASM and, with the feature `verify`, in the interpreter
/// too. With `native`, so does its machine code.
pub struct Program {
    host: Host,
    #[cfg(feature = "native")]
    native: Vec<native::Native>,
    #[cfg_attr(not(feature = "verify"), expect(dead_code, reason = "nothing runs it"))]
    compiler: Compiler,
    #[cfg_attr(not(feature = "verify"), expect(dead_code, reason = "nothing runs it"))]
    externs: Externs,
}

impl Program {
    pub fn new(source: &str) -> Program {
        #[cfg_attr(not(feature = "native"), expect(unused_mut, reason = "it has all"))]
        let mut program = Program::with(source, library);
        #[cfg(feature = "native")]
        {
            program.native = native::Native::both(&program.compiler);
        }
        program
    }

    /// A program that can use what `externs` adds. That is only for WASM and the
    /// interpreter.
    pub fn with(source: &str, externs: Externs) -> Program {
        let source = exported(source);
        let mut compiler = Compiler::default();
        compiler.set_file("test", &*source);
        Program {
            host: compile_with(&source, externs),
            #[cfg(feature = "native")]
            native: Vec::new(),
            compiler,
            externs,
        }
    }

    /// Calls `name` with `i32`s, and returns the integer or `bool` it gives.
    pub fn int(&mut self, name: &str, args: &[i32]) -> i64 {
        let values: Vec<_> = args.iter().map(|x| Val::I32(*x)).collect();
        let result = self.host.call(name, &values).expect("no trap");
        let result = match result.expect("a result") {
            Val::I32(value) => value.into(),
            Val::I64(value) => value,
            other => panic!("not an integer: {other:?}"),
        };
        #[cfg(feature = "verify")]
        {
            use metor_lang_next::verify::{Arg, call_provided};
            let args: Vec<_> = args.iter().map(|x| Arg::Scalar(*x as u64)).collect();
            let provide = &|name: &str, args: &mut [Arg]| provide(self.externs, name, args);
            let again = call_provided(&self.compiler, name, &args, 100_000, provide);
            let again = again.expect("no trap").scalar;
            assert_eq!(again, Some(result as u64), "{name}{args:?}");
        }
        #[cfg(feature = "native")]
        for native in &self.native {
            let again = native.scalar(name, &bits(args)).expect("no trap");
            assert_eq!(again, Some(result as u64), "{name}{args:?}");
        }
        result
    }

    /// Whether calling `name` traps.
    pub fn traps(&mut self, name: &str, args: &[i32]) -> bool {
        let values: Vec<_> = args.iter().map(|x| Val::I32(*x)).collect();
        let traps = self.host.call(name, &values).is_err();
        #[cfg(feature = "verify")]
        {
            use metor_lang_next::verify::{Stop, call};
            let args: Vec<_> = args.iter().map(|x| u64::from(*x as u32)).collect();
            let stop = call(&self.compiler, name, &args, 100_000).err();
            assert_eq!(stop == Some(Stop::Trap), traps, "{name}{args:?}");
        }
        #[cfg(feature = "native")]
        for native in &self.native {
            let stop = native.scalar(name, &bits(args)).err();
            assert_eq!(stop.is_some(), traps, "{name}{args:?}");
        }
        traps
    }
}

/// The bits of each, extended.
#[cfg(feature = "native")]
fn bits(args: &[i32]) -> Vec<u64> {
    args.iter().map(|arg| *arg as u64).collect()
}

/// Runs the body of a function of an `n: i32` for each case, which says what it returns.
pub fn run_all(head: &str, cases: &[(&str, i64)], n: i32) {
    let mut source = head.to_string();
    for (i, (body, _)) in cases.iter().enumerate() {
        let body = body.replace('\n', "\n    ");
        source += &format!("def f{i}(n: i32) -> i32:\n    {body}\n\n");
    }
    let mut program = Program::new(&source);
    for (i, (body, want)) in cases.iter().enumerate() {
        assert_eq!(program.int(&format!("f{i}"), &[n]), *want, "{body}");
    }
}

/// Checks that each of these [is marked right](is_marked_right).
pub fn check_all(head: &str, sources: &[impl AsRef<str>]) {
    let all = sources.iter().map(AsRef::as_ref);
    let wrong = all.filter(|source| !is_marked_right(head, source));
    assert_eq!(wrong.count(), 0);
}

/// Whether each line with `# ERR` has the error that is after it, and there are
/// no others. Shows what is wrong if not.
pub fn is_marked_right(head: &str, source: &str) -> bool {
    let offset = head.lines().count() + 1;
    let marked = source.lines().enumerate();
    let expected: Vec<_> = marked
        .filter_map(|(i, l)| Some((offset + i, l.split_once("# ERR ")?.1)))
        .collect();
    let whole = format!("{head}{source}");
    let found = errors(&whole);
    if found.is_empty() {
        save(&whole);
    }
    let same = |(error, (line, text)): (&String, &(usize, &str))| {
        error.contains(text) && error.starts_with(&format!("{line}: "))
    };
    let right = found.len() == expected.len() && found.iter().zip(&expected).all(same);
    if !right {
        println!("{source}\nshould have {expected:?}, but has {found:#?}\n");
    }
    right
}

/// Writes `source`, which has nothing wrong with it, to where `typeshed/check.sh`
/// has ty check it. That does not know what an `__apply__` allows.
pub fn save(source: &str) {
    if source.contains("__apply__") {
        return;
    }
    if let Ok(dir) = std::env::var("METOR_ACCEPTED") {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        let path = format!("{dir}/{:x}.py", hasher.finish());
        std::fs::write(path, source).expect("it can be written");
    }
}

/// Compiles `source`, which has nothing wrong with it.
pub fn compile(source: &str) -> Host {
    compile_with(source, library)
}

/// Compiles `source`, which can use what `externs` adds.
pub fn compile_with(source: &str, externs: Externs) -> Host {
    save(source);
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    match compiler.compile() {
        Ok(module) => Host::with(&module.wasm, None, externs),
        Err(errors) => {
            let errors: Vec<_> = errors
                .iter()
                .map(|e| format!("{}:{}: {e}", e.line, e.column))
                .collect();
            panic!("{}", errors.join("\n"));
        }
    }
}

/// Calls what `externs` adds for the interpreter, whose memory is no WASM one. So
/// this gives it one that has only the arguments.
#[cfg(feature = "verify")]
pub fn provide(
    externs: Externs,
    name: &str,
    args: &mut [metor_lang_next::verify::Arg],
) -> Option<u64> {
    use metor_lang_next::verify::Arg;
    let engine = Engine::default();
    let mut store = Store::new(&engine, ());
    let memory = Memory::new(&mut store, MemoryType::new(16, None)).expect("there is room");
    let mut linker = Linker::new(&engine);
    externs(&mut linker, &mut store, memory);
    let func = linker.get(&store, "env", name);
    let func = func.and_then(wasmi::Extern::into_func);
    let func = func.unwrap_or_else(|| panic!("nothing provides `{name}`"));
    let ty = func.ty(&store);
    let mut free = 16;
    let mut put = |store: &mut Store<()>, bytes: &[u8]| {
        let at = free;
        memory.write(store, at, bytes).expect("there is room");
        free = (at + bytes.len()).next_multiple_of(16);
        at
    };
    let mut passed = Vec::new();
    for (arg, ty) in args.iter().zip(ty.params()) {
        passed.push(match (arg, ty) {
            (Arg::Scalar(bits), wasmi::ValType::I64) => Val::I64(*bits as i64),
            (Arg::Scalar(bits), wasmi::ValType::F32) => from_bits("f32", *bits),
            (Arg::Scalar(bits), wasmi::ValType::F64) => from_bits("f64", *bits),
            (Arg::Scalar(bits), _) => Val::I32(*bits as i32),
            (Arg::None, _) => Val::I32(0),
            (Arg::Value(bytes), _) => Val::I32(put(&mut store, bytes) as i32),
            (Arg::Slice(bytes, len), _) => {
                let mut view = (put(&mut store, bytes) as u64).to_le_bytes().to_vec();
                view.extend(len.to_le_bytes());
                Val::I32(put(&mut store, &view) as i32)
            }
        });
    }
    let mut results = vec![Val::I32(0); ty.results().len()];
    func.call(&mut store, &passed, &mut results)
        .expect("no trap");
    for (arg, at) in args.iter_mut().zip(passed) {
        if let (Arg::Value(bytes), Val::I32(at)) = (arg, at) {
            memory
                .read(&store, at as usize, bytes)
                .expect("it is there");
        }
    }
    results.pop().map(|value| match value {
        Val::I32(value) => value as u64,
        Val::I64(value) => value as u64,
        Val::F32(value) => value.to_bits().into(),
        Val::F64(value) => value.to_bits(),
        other => panic!("{other:?} is no scalar"),
    })
}

/// What the tests with random programs pick with.
pub struct Random(pub u64);

impl Random {
    pub fn next(&mut self) -> u64 {
        // SplitMix64, whose nearby seeds have nothing in common.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let x = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    pub fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())]
    }
}

/// The number in the environment variable `name`.
pub fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |text| text.parse().expect("it is a number"))
}

/// The source with what is in `mode[..]` in place of that.
pub fn without(source: &str, mode: &str) -> String {
    let open = format!("{mode}[");
    let mut parts = source.split(&open);
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let mut depth = 1;
        let end = part.find(|c| {
            depth += i32::from(c == '[') - i32::from(c == ']');
            depth == 0
        });
        let (inside, rest) = part.split_at(end.expect("each is closed"));
        out += inside;
        out += &rest[1..];
    }
    out
}
