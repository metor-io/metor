# Machine code

How `metor-lang-next` is to make machine code, which is step 8. Status, 2027-01-01: steps 1 and 2 of [the order](#order) are built, and not reviewed yet: the JIT runs every program of the tests.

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
| `llvm/jit.rs` | Loads it into this process. What makes an `Object` comes with step 3 |
| `native.rs` | The `Context`, and why a call can stop. It needs no LLVM, so a host without it has this too |

All of it is behind the feature `native`, which the panel never turns on. It reads the same MIR as `wasm`, after the same inliner. It is 950 lines so far, and the goal is 1,200 with the ABI, against 1,330 in the original.

```rust
impl Compiler {
    pub fn compile_native(&self, machine: &Machine) -> Result<Object, NativeError>;
    pub fn jit(&self, optimize: bool, externs: &dyn Fn(&str) -> Option<usize>)
        -> Result<Jit, NativeError>;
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

## Calling by a list

Each export `f` has a second function, `f_call(context, out, args)`, where `args` is a list with the address of each argument. A host that only learns at run time what `f` takes can call that, through `Jit::call`. The tests and a REPL need it, and so will metor for packs. An object file for a Rust crate or for firmware will leave it out.

## Externs

An extern is an undefined symbol, with the C signature in `externs.md`. It gets no `Context` and returns no status, so it cannot stop the program. Whoever links the object provides it: a Rust crate by depending on `metor-lang-std`, and a `Jit` through the function that it is given. `metor_lang_std::address` finds all that the library of the language calls.

## Once for both backends

Signed `//` and `%` round down, as in Python, and both WASM and LLVM round toward zero. The prelude has that rule now, in `_floor_div`, which the inliner puts in place. So a backend only has a plain division, which never sees -1, and 65 lines of the WASM backend are gone.

In wasmi this costs 2 to 5 ns more for each division by a variable, and about the same as before for one by a constant.

## Tests

- **The harness runs each program both ways.** Nearly every integration test calls `Program::int` or `Program::traps`. With `native`, these run the JIT as well and compare, so the whole suite covers LLVM without new tests.
- **The random programs** compare the interpreter, WASM, and the JIT, with and without optimizing.
- **LLVM's verifier** runs on every module.
- **aarch64 and ARM** are compiled in tests. They run under qemu where that is installed.

## How fast it is

For one round of a loop, in nanoseconds, on x86-64. Both give the same results:

| | wasmi | Machine code |
|---|---|---|
| Add two `Vec3` and scale | 54 | 0.4 |
| `Quat` times `Quat` | 61 | 2.7 |
| Rotate a `Vec3` | 149 | 9.0 |
| `f @ p @ transpose(f)`, 6x6 | 1,848 | 131 |
| An f-string with a number | 337 | 35 |

Compiling these programs takes 11 to 26 ms, with LLVM's `O2`.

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

1. **Scalars, control flow, and the JIT**, with the random scalar programs. *Built 2027-01-01.*
2. **Values in memory, calls, the stack check, and externs**, with the whole suite in the harness. *Built 2027-01-01.*
3. **Object files**, for x86-64, aarch64, and ARM, and the Rust module that `host.md` describes.
4. **A static LLVM for releases.**
5. **Packs**: how to link them, and `detumble_call`.

The old crate's native code goes when `metor-fsw-3` moves over.

## To decide

- **Whether the prelude's small matrix products come back.** An extern costs 20 ns to call from wasmi, and far less from machine code, but LLVM cannot see into it. This is for measuring after step 2.
- **Whether to tell LLVM what the borrow checker knows**: that nothing else overlaps with what a `mut` points to. It could make loops over arrays faster. Rust does this, and it took years to find all of LLVM's bugs with it. I would leave it out until a measurement asks for it.
