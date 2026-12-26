//! Runs MIR beside WASM, checks that they agree, and that the program is sound.

use metor_lang::Compiler;
use metor_lang::manifest::Manifest;
use metor_lang::native::STACK_OVERFLOW;
use metor_lang::verify::{Program, Stop};
use wasmi::Val;

use super::expected::{Expected, bits, near, same_word};

pub struct Interpreted {
    program: Program,
    log: u32,
    /// Whether floats can differ by rounding.
    pub rounds: bool,
}

impl Interpreted {
    pub fn new(compiler: &Compiler, name: &str, manifest: &Manifest, size: usize) -> Interpreted {
        let program = Program::new(compiler, name, size as u32);
        Interpreted {
            program: program.expect("the module is there"),
            log: manifest.log.as_ref().map_or(0, |log| log.at),
            rounds: false,
        }
    }

    pub fn write(&mut self, at: u32, bytes: &[u8]) {
        // The log is above the stack, and all else is the host's.
        match at.checked_sub(self.log) {
            Some(inside) if self.log != 0 && inside < 4096 => self.program.write_log(inside, bytes),
            _ => self.program.write(at, bytes),
        }
    }

    pub fn write_pointer(&mut self, table: u32, slot: u32, to: u32) {
        self.program.write_pointer(table + 8 * slot, to);
    }

    /// Calls `name`, and checks that it does what WASM did. Returns whether it
    /// could run.
    pub fn check(&mut self, name: &str, expected: &Expected<'_>) -> bool {
        let args: Vec<_> = expected.args.iter().map(|arg| bits(arg, 0, "")).collect();
        match (self.program.call(name, &args), &expected.result) {
            (Err(Stop::Fault(why)), _) => panic!("{name}: {why}"),
            (Err(Stop::Steps | Stop::Extern(_)), _) => return false,
            (Err(Stop::Trap(STACK_OVERFLOW)), Err(_)) => return true,
            (Err(Stop::Trap(_)), Err(_)) => {}
            (Ok(ours), Ok(Some(result))) => {
                let ours = ours.unwrap_or_else(|| panic!("{name}: only WASM returns something"));
                let theirs = bits(result, 0, "");
                let nan = match result {
                    Val::F64(x) => f64::from(*x).is_nan() && f64::from_bits(ours).is_nan(),
                    Val::F32(x) => f32::from(*x).is_nan() && f32::from_bits(ours as u32).is_nan(),
                    _ => false,
                };
                // WASM extends narrow integers.
                let narrow = |size: &u32| theirs & (u64::MAX >> (64 - size)) == ours;
                assert!(
                    nan || [8, 16, 32, 64].iter().any(narrow),
                    "{name}: {result:?}, but the interpreter has {ours:#x}"
                );
            }
            (Ok(None), Ok(None)) => {}
            (ours, theirs) => panic!("{name}: {ours:?}, but WASM has {theirs:?}"),
        }
        let base = self.program.base();
        for part in &expected.memory {
            let is_log = self.log != 0 && part.at == self.log as usize;
            let ours = if is_log {
                self.program.read_log(part.second.len())
            } else {
                self.program.read(part.at as u32, part.second.len())
            };
            let words = ours.chunks(8).zip(part.second.chunks(8)).enumerate();
            for (i, (ours, theirs)) in words {
                let known: Vec<_> = ours
                    .iter()
                    .zip(theirs)
                    .map(|(a, b)| a.unwrap_or(*b))
                    .collect();
                assert!(
                    same_word(&known, theirs, base) || self.rounds && near(&known, theirs),
                    "{name}: at {}, {ours:x?} but WASM has {theirs:x?}",
                    part.at + 8 * i
                );
            }
            // What depends on what the stack held is what nothing wrote.
            let firsts = part.first.iter().zip(part.second).zip(&ours);
            for (i, ((first, second), ours)) in firsts.enumerate() {
                assert!(
                    first == second || ours.is_none(),
                    "{name}: at {}, WASM has what its stack held",
                    part.at + i
                );
            }
        }
        true
    }
}
