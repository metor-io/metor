//! Runs machine code beside WASM, and checks that they agree.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use libloading::Library;
use metor_lang::manifest::Manifest;
use metor_lang::native::{Context, STACK_OVERFLOW, describe};
use metor_lang::{Compiler, Jit, Machine};
use wasmi::Val;

use super::expected::{Expected, bits, near, same_word};

/// The same module as machine code, with memory laid out as the WASM one's.
pub struct Native {
    jit: Jit,
    /// What a pack ships, if this runs that. `jit` then only says what types
    /// functions have.
    shipped: Option<Library>,
    memory: Vec<u128>,
    context: Context,
    /// Whether floats can differ by rounding.
    pub rounds: bool,
}

impl Native {
    /// Compiles without and with optimization, and as a pack does: to an object
    /// that is linked and loaded. That goes through another part of LLVM than
    /// code that is made in place.
    pub fn both(
        compiler: &Compiler,
        name: &str,
        manifest: &Manifest,
        size: usize,
        externs: &dyn Fn(&str) -> Option<usize>,
    ) -> Vec<Native> {
        let one = |optimize, shipped| {
            let jit = compiler.jit(name, optimize, externs);
            let jit = jit.expect("LLVM compiles it");
            assert_eq!(jit.manifest.functions, manifest.functions);
            assert_eq!(jit.manifest.constructors, manifest.constructors);
            let sites = |manifest: &Manifest| manifest.log.clone().map(|log| log.sites);
            assert_eq!(sites(&jit.manifest), sites(manifest));
            let mut memory = vec![0_u128; size / 16];
            let log = manifest.log.as_ref().map_or(0, |log| log.at as usize);
            let log = memory.as_mut_ptr().cast::<u8>().wrapping_add(log);
            let context = Context::new(&jit.manifest, log).expect("nox has them");
            Native {
                jit,
                shipped,
                memory,
                context,
                rounds: false,
            }
        };
        let object = compiler.compile_native(name, &Machine::host(true));
        let object = object.expect("LLVM compiles it");
        let mut all = vec![one(false, None), one(true, None)];
        // Linking another library in is up to the host.
        if object.externs.is_empty() {
            all.push(one(true, Some(link(&object.bytes))));
        }
        all
    }

    fn address(&self, name: &str) -> Option<usize> {
        let Some(shipped) = &self.shipped else {
            return self.jit.address(name);
        };
        // SAFETY: only its address is taken, which `check` calls while the
        // library is loaded.
        let symbol = unsafe { shipped.get::<*const ()>(name.as_bytes()) };
        symbol.ok().map(|symbol| (*symbol).addr())
    }

    fn bytes(&mut self) -> &mut [u8] {
        let len = self.memory.len() * 16;
        // SAFETY: these are the vector's own bytes.
        unsafe { std::slice::from_raw_parts_mut(self.memory.as_mut_ptr().cast(), len) }
    }

    fn base(&mut self) -> u64 {
        self.memory.as_mut_ptr().addr() as u64
    }

    pub fn write(&mut self, at: u32, bytes: &[u8]) {
        self.bytes()[at as usize..][..bytes.len()].copy_from_slice(bytes);
    }

    /// Writes an address, or null, to a slot of a table of them.
    pub fn write_pointer(&mut self, table: u32, slot: u32, to: u32) {
        let to = if to == 0 {
            0
        } else {
            self.base() + u64::from(to)
        };
        self.write(table + 8 * slot, &to.to_le_bytes());
    }

    /// Calls `name`, and checks that it does what WASM did.
    pub fn check(&mut self, name: &str, expected: &Expected<'_>) {
        let plain = format!("{name}.call");
        let export = self.address(&plain).expect("the same exports");
        let signature = self.jit.signature(&plain).expect("a function");
        let params = signature.split_once('(').expect("a list").1;
        let params: Vec<_> = params.trim_end_matches(')').split(", ").collect();
        let rounds = self.rounds;
        let base = self.base();
        // All that is not written stays the opposite of what is expected.
        let bits = match &expected.result {
            Ok(Some(result)) => bits(result, base, "i32"),
            _ => 0,
        };
        let mut out = !bits;
        let has_out = params.len() == expected.args.len() + 2;
        let mut ints = vec![self.context.enter().addr() as u64];
        if has_out {
            ints.push(std::ptr::from_mut(&mut out).addr() as u64);
        }
        let mut floats = Vec::new();
        for (arg, ty) in expected.args.iter().zip(&params[ints.len()..]) {
            match arg {
                Val::F32(_) | Val::F64(_) => {
                    floats.push(f64::from_bits(super::expected::bits(arg, base, ty)))
                }
                _ => ints.push(super::expected::bits(arg, base, ty)),
            }
        }
        // SAFETY: on x86-64, integers and floats are passed apart, the first
        // few in registers. So this passes any mix of up to 6 and 8, and then
        // more integers on the stack.
        let status = unsafe {
            assert!(cfg!(target_arch = "x86_64") && ints.len() <= 22 && floats.len() <= 8);
            ints.resize(22, 0);
            floats.resize(8, 0.0);
            let (i, f) = (&ints, &floats);
            let function: Call = std::mem::transmute(export);
            function(
                i[0], i[1], i[2], i[3], i[4], i[5], f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7],
                i[6], i[7], i[8], i[9], i[10], i[11], i[12], i[13], i[14], i[15], i[16], i[17],
                i[18], i[19], i[20], i[21],
            )
        };
        match &expected.result {
            Err(trap) => {
                assert!(status > 1, "{name}: only WASM trapped: {trap}");
                if status == STACK_OVERFLOW {
                    return;
                }
            }
            Ok(Some(result)) if !has_out => {
                assert_eq!(Some(status), result.i32(), "{name}: {:?}", describe(status));
            }
            Ok(result) => {
                assert_eq!(status, 0, "{name}: {:?}", describe(status));
                if let Some(result) = result {
                    let same = match result {
                        Val::F64(x) if f64::from(*x).is_nan() => f64::from_bits(out).is_nan(),
                        Val::F32(x) if f32::from(*x).is_nan() => {
                            f32::from_bits(out as u32).is_nan()
                        }
                        _ => [1, 2, 4, 8].iter().any(|size| {
                            let written = u64::MAX >> (64 - 8 * size);
                            out == (bits & written) | (!bits & !written)
                        }),
                    };
                    assert!(same, "{name}: {result:?}, but {out:#x}");
                }
            }
        }
        for part in &expected.memory {
            let ours = &mut self.bytes()[part.at..][..part.second.len()];
            // Later calls can copy the undecided bytes, so make them the same.
            for (i, (first, second)) in part.first.iter().zip(part.second).enumerate() {
                if first != second {
                    ours[i] = *second;
                }
            }
            let theirs = part.second;
            for (i, (a, b)) in ours.chunks(8).zip(theirs.chunks(8)).enumerate() {
                assert!(
                    same_word(a, b, base) || rounds && near(a, b),
                    "{name}: at {}, {a:x?} but WASM has {b:x?}",
                    part.at + 8 * i
                );
            }
        }
    }
}

/// Links and loads an object as `metor pack dev` does.
fn link(object: &[u8]) -> Library {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("shipped-{}-{next}", std::process::id()));
    let (from, to) = (base.with_extension("o"), base.with_extension("so"));
    std::fs::write(&from, object).expect("writes");
    let mut cc = Command::new("cc");
    cc.args(["-shared", "-Wl,-z,defs", "-o"]);
    let linked = cc.arg(&to).arg(&from).output().expect("a C compiler");
    let said = String::from_utf8_lossy(&linked.stderr);
    assert!(linked.status.success(), "{said}");
    // SAFETY: it has no code that runs when it is loaded.
    let library = unsafe { Library::new(&to) }.expect("it loads");
    // It stays loaded without them.
    std::fs::remove_file(&from).expect("it is ours");
    std::fs::remove_file(&to).expect("it is ours");
    library
}

type Call = unsafe extern "C" fn(
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    f64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
) -> i32;

/// Proves that LLVM is given what the program says, for two machines that pass
/// arguments differently.
#[cfg(feature = "verify")]
pub fn prove(compiler: &Compiler, name: &str) {
    for triple in ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] {
        let machine = metor_lang::Machine {
            triple: triple.into(),
            optimize: false,
        };
        let proven = compiler.compile_proven(name, &machine);
        let (_, proof) = proven.unwrap_or_else(|why| panic!("{why:?}"));
        assert_eq!(proof.unproven, [], "{} proven", proof.proven.len());
    }
}
