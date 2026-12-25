//! Runs machine code beside WASM, and checks that they agree.

use metor_lang::manifest::Manifest;
use metor_lang::native::{Context, STACK_OVERFLOW, describe};
use metor_lang::{Compiler, Jit};
use wasmi::Val;

/// The same module as machine code, with memory laid out as the WASM one's.
pub struct Native {
    jit: Jit,
    memory: Vec<u128>,
    context: Context,
    /// Whether floats can differ by rounding.
    pub rounds: bool,
}

/// What WASM did, to compare with.
pub struct Expected<'a> {
    pub args: &'a [Val],
    pub result: Result<Option<Val>, String>,
    /// The parts of its memory that must match.
    pub memory: Vec<Part<'a>>,
}

/// Part of WASM's memory after two calls. Where they differ, the program does
/// not decide what is there.
pub struct Part<'a> {
    pub at: usize,
    pub first: &'a [u8],
    pub second: &'a [u8],
}

impl Native {
    /// Compiles without and with optimization.
    pub fn both(compiler: &Compiler, name: &str, manifest: &Manifest, size: usize) -> Vec<Native> {
        let one = |optimize| {
            let jit = compiler.jit(name, optimize, &|_| None);
            let jit = jit.expect("LLVM compiles it");
            assert_eq!(jit.manifest.systems, manifest.systems);
            let sites = |manifest: &Manifest| manifest.log.clone().map(|log| log.sites);
            assert_eq!(sites(&jit.manifest), sites(manifest));
            let mut memory = vec![0_u128; size / 16];
            let log = manifest.log.as_ref().map_or(0, |log| log.at as usize);
            let log = memory.as_mut_ptr().cast::<u8>().wrapping_add(log);
            let context = Context::new(&jit.manifest, log).expect("nox has them");
            Native {
                jit,
                memory,
                context,
                rounds: false,
            }
        };
        vec![one(false), one(true)]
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
        let (export, plain) = match self.jit.address(name) {
            Some(address) => (address, name.to_owned()),
            None => {
                let name = format!("{name}.call");
                let address = self.jit.address(&name);
                (address.expect("the same exports"), name)
            }
        };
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
                Val::F32(_) | Val::F64(_) => floats.push(f64::from_bits(self::bits(arg, base, ty))),
                _ => ints.push(self::bits(arg, base, ty)),
            }
        }
        // SAFETY: on x86-64, integers and floats are passed apart, the first
        // few in registers. So this passes any mix of up to 6 and 8, and then
        // more integers on the stack.
        let status = unsafe {
            assert!(cfg!(target_arch = "x86_64") && ints.len() <= 10 && floats.len() <= 8);
            ints.resize(10, 0);
            floats.resize(8, 0.0);
            let (i, f) = (&ints, &floats);
            let function: Call = std::mem::transmute(export);
            function(
                i[0], i[1], i[2], i[3], i[4], i[5], f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7],
                i[6], i[7], i[8], i[9],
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
) -> i32;

/// A value as a register holds it. A WASM address becomes one of ours.
fn bits(value: &Val, base: u64, ty: &str) -> u64 {
    match value {
        Val::I32(0) => 0,
        Val::I32(x) if ty == "ptr" => base + u64::from(x.cast_unsigned()),
        Val::I32(x) => u64::from(x.cast_unsigned()),
        Val::I64(x) => x.cast_unsigned(),
        Val::F32(x) => u64::from(x.to_bits()),
        Val::F64(x) => x.to_bits(),
        value => panic!("{value:?} is not passed"),
    }
}

/// Whether 8 bytes are floats that match to within rounding.
fn near(ours: &[u8], theirs: &[u8]) -> bool {
    let (Ok(a), Ok(b)) = (ours.try_into(), theirs.try_into()) else {
        return false;
    };
    let (a, b) = (f64::from_le_bytes(a), f64::from_le_bytes(b));
    (a - b).abs() <= 1e-11 * b.abs().max(1.0)
}

/// Whether 8 bytes match, given that NaNs differ and so do addresses.
fn same_word(ours: &[u8], theirs: &[u8], base: u64) -> bool {
    if ours == theirs {
        return true;
    }
    let (Ok(a), Ok(b)) = (ours.try_into(), theirs.try_into()) else {
        return false;
    };
    let (a, b) = (u64::from_le_bytes(a), u64::from_le_bytes(b));
    let halves = [(a as u32, b as u32), ((a >> 32) as u32, (b >> 32) as u32)];
    let nan = |x| f32::from_bits(x).is_nan();
    a == base + (b & 0xffff_ffff)
        || f64::from_bits(a).is_nan() && f64::from_bits(b).is_nan()
        || halves.iter().all(|(a, b)| a == b || nan(*a) && nan(*b))
}
