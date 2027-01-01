# Machine code

How `metor-lang-next` is to make machine code, which is step 8. Status, 2027-01-01: LLVM through inkwell is decided. The rest is a proposal, and nothing is built.

[The host boundary](host.md) already settles what an export looks like in C, and [externs](externs.md) what a call to Rust looks like. This is about the backend between them, and how LLVM reaches whoever uses it.

## Decided: inkwell

The other choice was to write LLVM's IR as text. Both link LLVM's library into our own binary, so neither asks a user to install clang. Text would read like what it makes. But inkwell knows LLVM's syntax, follows its versions for us, and lets Rust catch a float where an integer belongs. With text, each of those is ours to get wrong.

## What it adds

```
MIR ─► inline, unroll ─┬─► wasm ─► link ─► Module
                       └─► llvm ─┬─► Object
                                 └─► Jit
```

| Where | What it does |
|---|---|
| `llvm/mod.rs` | Declares functions, constants, and externs, and makes the module |
| `llvm/emit.rs` | One function's statements, places, and expressions |
| `llvm/number.rs` | Arithmetic, comparisons, and conversions |
| `llvm/target.rs` | Which machine, and from a module to an `Object` or a `Jit` |

All of it is behind the feature `native`, which the panel never turns on. It reads the same MIR as `wasm`, after the same inliner. The goal is 1,200 lines with the ABI, against 1,330 in the original.

```rust
impl Compiler {
    pub fn compile_native(&self, machine: &Machine) -> Result<Object, NativeError>;
    pub fn jit(&self, externs: &dyn Fn(&str) -> Option<usize>) -> Result<Jit, NativeError>;
}
```

The module is built whole each time. Only WASM has to be fast while someone edits.

## How a function looks

- **Each local is a stack slot**, which LLVM turns into a register where it can. So we write no `phi` by hand, except for an `If` that is an expression.
- **The first parameter is the `Context`**, then `out` if there is a result, then the rest, as `host.md` has it.
- **It returns an `i32`**, which is 0 if it ran. Any other is why it stopped, and every caller passes it on at once. A machine's own trap would end the whole process.
- **Exports have C's names and linkage.** All others are internal, so LLVM can inline or drop them.

### What differs from WASM

| | WASM | Machine code |
|---|---|---|
| Dividing by zero, a failed check | Traps by itself | A branch that returns a status |
| `//` for the lowest integer and -1 | A branch of ours | The same, as LLVM gives it no meaning |
| A shift by too much | WASM takes the amount modulo the width | We mask it |
| A float to an integer | Clamps, with more code for 8 and 16 bits | `llvm.fptosi.sat`, for any width |
| Narrow integers | An `i32` that we wrap | Their own type, so nothing to wrap |
| An address in a value | 4 of its 8 bytes | 8, or 4 of them on a Cortex-M |

Floats give the same bits as in WASM, apart from NaN's: LLVM reorders or fuses nothing unless asked to, and we don't ask. Matrices can differ in the last bits, as `externs.md` says.

### Alignment

The original tells LLVM that every address may be unaligned, in case a host's is. `host.md` now promises C's layout, so the new one says what each type needs. A Cortex-M faults on an unaligned `f64`, so there this is not only about speed.

### The stack

As in the original, a function with values in memory, or that calls others, compares where it is with the limit in the `Context`, and returns a status if there is too little left. A function with values in memory is not inlined by LLVM, since its frame would then skip that check. Our own inliner runs before, so small ones are in place already.

This counts what MIR puts in memory, and not what LLVM adds to save registers. So the host keeps a margin below the limit.

## The `Context`

```rust
#[repr(C)]
pub struct Context {
    /// The lowest address that the stack may reach.
    stack_limit: usize,
}
```

The original's has a log and a table of nox's functions as well. Neither is needed: logs are a call to `metor_log`, and nox's functions are symbols like any other extern. That also makes it small enough for firmware.

## Externs

An extern is an undefined symbol, with the C signature in `externs.md`. It gets no `Context` and returns no status, so it cannot stop the program. Whoever links the object provides it: a Rust crate by depending on `metor-lang-std`, and a `Jit` through the function that it is given.

## Once for both backends

Signed `//` and `%` round down, and both WASM and LLVM round toward zero. The WASM backend corrects that in about 65 lines, and the original's LLVM backend does it again in 30. I would try to have `lower` write the correction once, so that a backend only divides. If that turns out longer, each backend keeps its own.

## Tests

- **The harness runs each program both ways.** Nearly every integration test calls `Program::int` or `Program::traps`. With `native`, these run the JIT as well and compare, so the whole suite covers LLVM without new tests.
- **The random programs** compare the interpreter, WASM, and the JIT, with and without optimizing.
- **LLVM's verifier** runs on every module in tests and in debug builds.
- **aarch64 and ARM** are compiled in tests. They run under qemu where that is installed.

## How LLVM reaches a user

**For developers**, `nix develop .#native` has it as a shared library, so our own builds link fast.

**For a release**, it is linked into the `metor` binary. I tried this with LLVM 21 from Nix, in a program that reads IR, runs `O2`, and writes an object file:

| Targets | Adds | Compressed |
|---|---|---|
| x86-64 | 55 MB | 18 MB |
| x86-64, aarch64, ARM | 69 MB | 22 MB |

It compiled sample modules for all three without clang. It still loaded `libstdc++`, `libxml2`, and `libffi` from the system. So a release wants a build of LLVM of our own, with three targets and without those, for each platform that we ship. That is not tried yet, nor is macOS.

**The version stays at LLVM 21** while the old crate is in the workspace, as it uses that too, and Cargo would otherwise turn on two versions of one inkwell. Inkwell supports 23 already.

## Linking

An object file is enough for a Rust crate and for firmware, since cargo links those. It is not enough for a pack that metor loads, which is a shared library. The original runs `cc` for that, which would leave users needing a C toolchain, if not clang.

| | For | Against |
|---|---|---|
| Ship LLVM's linker, `lld` | Makes an ordinary shared library | A bigger download, and a little C++ to call it. A Mac may need more than the linker |
| Load the object file ourselves | No linker at all | Code of ours that patches addresses, for each machine and file format |
| Keep `cc` | Nothing to build | What we want to be rid of |

I lean to `lld`. A pack with Rust of its own needs cargo in any case, and so has a linker. This is to be decided when packs move over, after a trial.

## Order

1. **Scalars, control flow, and the JIT**, with the random scalar programs.
2. **Values in memory, calls, the stack check, and externs**, with the whole suite in the harness.
3. **Object files**, for x86-64, aarch64, and ARM, and the Rust module that `host.md` describes.
4. **A static LLVM for releases.**
5. **Packs**: how to link them, and `detumble_call`.

The old crate's native code goes when `metor-fsw-3` moves over.

## To decide

- **Whether the prelude's small matrix products come back.** An extern costs 20 ns to call from wasmi, and far less from machine code, but LLVM cannot see into it. This is for measuring after step 2.
- **Whether to tell LLVM what the borrow checker knows**: that nothing else overlaps with what a `mut` points to. It could make loops over arrays faster. Rust does this, and it took years to find all of LLVM's bugs with it. I would leave it out until a measurement asks for it.
