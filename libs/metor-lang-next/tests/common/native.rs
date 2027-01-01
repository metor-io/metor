//! Runs machine code, which has to do what WASM does.

use metor_lang_next::native::{Context, Trap};
use metor_lang_next::{Compiler, Jit};

/// How much of the stack a program can use.
const STACK: usize = 256 * 1024;

pub struct Native(Jit);

impl Native {
    /// A program as it is, and optimized.
    pub fn both(compiler: &Compiler) -> Vec<Native> {
        let one = |optimize| {
            let jit = compiler.jit(optimize, &metor_lang_std::address);
            Native(jit.expect("LLVM compiles it"))
        };
        [false, true].map(one).into()
    }

    /// Calls a function with the address of each argument. What it returns has `size`
    /// bytes.
    pub fn call(&self, name: &str, size: usize, args: &[*const u8]) -> Result<Vec<u8>, Trap> {
        let mut out = aligned(&vec![0xaa; size]);
        // SAFETY: the tests pass what the manifest says.
        unsafe {
            let out = out.as_mut_ptr().cast();
            self.0.call(name, &Context::new(STACK), out, args)?;
        }
        Ok(bytes(&out, size))
    }

    /// Calls a function with the bits of scalars, and returns those of its result, which
    /// is a scalar too, if it has any.
    pub fn scalar(&self, name: &str, args: &[u64]) -> Result<Option<u64>, Trap> {
        let functions = &self.0.manifest.functions;
        let function = functions.iter().find(|function| function.name == name);
        let function = function.expect("it is exported");
        let mut out = 0_u64;
        let list: Vec<_> = args
            .iter()
            .map(|arg| std::ptr::from_ref(arg).cast())
            .collect();
        // SAFETY: each scalar fits in 8 bytes, where the first have its lowest bits.
        unsafe {
            let out = std::ptr::from_mut(&mut out).cast();
            self.0.call(name, &Context::new(STACK), out, &list)?;
        }
        Ok(function.returns.map(|id| {
            let ty = self.0.manifest.ty(id);
            let unused = 64 - 8 * ty.size;
            match ty.name.starts_with('i') {
                true => ((out << unused) as i64 >> unused) as u64,
                false => out,
            }
        }))
    }
}

/// These bytes, where any type can be.
pub fn aligned(bytes: &[u8]) -> Vec<u128> {
    let parts = bytes.chunks(16).map(|part| {
        let mut all = [0; 16];
        all[..part.len()].copy_from_slice(part);
        u128::from_ne_bytes(all)
    });
    parts.collect()
}

/// The first `size` bytes of what is [`aligned`].
pub fn bytes(all: &[u128], size: usize) -> Vec<u8> {
    let bytes = all.iter().flat_map(|part| part.to_ne_bytes());
    bytes.take(size).collect()
}
