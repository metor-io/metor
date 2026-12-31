//! What the tests share: a host for compiled modules.

#![allow(dead_code)]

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

impl Host {
    /// Runs a module that has no more than `fuel`, or without a limit.
    pub fn new(wasm: &[u8], fuel: Option<u64>) -> Host {
        let mut config = Config::default();
        config.consume_fuel(fuel.is_some());
        let engine = Engine::new(&config);
        let module = Module::new(&engine, wasm).expect("the module is valid");
        let mut store = Store::new(&engine, ());
        if let Some(fuel) = fuel {
            store.set_fuel(fuel).expect("it counts fuel");
        }
        let memory = Memory::new(&mut store, MemoryType::new(1, None)).expect("there is room");
        let mut linker = Linker::new(&engine);
        linker
            .define("env", "memory", memory)
            .expect("it is the only one");
        let instance = linker.instantiate_and_start(&mut store, &module);
        let instance = instance.expect("it imports nothing else");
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
    let mut is_version = false;
    for line in source.lines() {
        // The host could not tell versions apart.
        if !is_version && line.starts_with("def ") && !line.contains(" = ") && takes_scalars(line) {
            text += "@export\n";
        }
        is_version = line == "@overload";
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
/// too.
pub struct Program {
    host: Host,
    #[cfg_attr(not(feature = "verify"), expect(dead_code, reason = "nothing runs it"))]
    compiler: Compiler,
}

impl Program {
    pub fn new(source: &str) -> Program {
        let source = exported(source);
        let mut compiler = Compiler::default();
        compiler.set_file("test", &*source);
        Program {
            host: compile(&source),
            compiler,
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
            use metor_lang_next::verify::call;
            let args: Vec<_> = args.iter().map(|x| *x as u64).collect();
            let again = call(&self.compiler, name, &args, 100_000).expect("no trap");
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
        traps
    }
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
/// has ty check it.
pub fn save(source: &str) {
    if let Ok(dir) = std::env::var("METOR_ACCEPTED") {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        let path = format!("{dir}/{:x}.py", hasher.finish());
        std::fs::write(path, source).expect("it can be written");
    }
}

/// Compiles `source`, which has nothing wrong with it.
pub fn compile(source: &str) -> Host {
    save(source);
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    match compiler.compile() {
        Ok(module) => Host::new(&module.wasm, None),
        Err(errors) => {
            let errors: Vec<_> = errors
                .iter()
                .map(|e| format!("{}:{}: {e}", e.line, e.column))
                .collect();
            panic!("{}", errors.join("\n"));
        }
    }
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
