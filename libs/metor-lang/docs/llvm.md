# Machine code

How `metor-lang-next` is to make machine code, which is step 8. Status, 2027-01-01: steps 1 to 3 of [the order](#order) are built, and not reviewed yet.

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
| `llvm/jit.rs` | Loads it into this process |
| `llvm/object.rs` | Which machines there are, and makes an object file for one |
| `metor-lang-std/src/native.rs` | The `Context`, why a call can stop, and `Optional`. A program that links an object needs these, and no compiler |

All of it is behind the feature `native`, which the panel never turns on. It reads the same MIR as `wasm`, after the same inliner. It is about 1,040 lines, and the goal is 1,200 with the ABI, against 1,330 in the original.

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

Each export `f` has a second function, `f_call(context, out, args)`, where `args` is a list with the address of each argument. A host that only learns at run time what `f` takes can call that, through `Jit::call`. The tests and a REPL need it, and so does metor for packs. A shared library has it, and an object file leaves it out.

## Externs

An extern is an undefined symbol, with the C signature in `externs.md`. It gets no `Context` and returns no status, so it cannot stop the program. Whoever links the object provides it: a Rust crate by depending on `metor-lang-std`, and a `Jit` through the function that it is given. `metor_lang_std::address` finds all that the library of the language calls.

## Once for both backends

Signed `//` and `%` round down, as in Python, and both WASM and LLVM round toward zero. The prelude has that rule now, in `_floor_div`, which the inliner puts in place. So a backend only has a plain division, which never sees -1, and 65 lines of the WASM backend are gone.

In wasmi this costs 2 to 5 ns more for each division by a variable, and about the same as before for one by a constant.

## Tests

- **The harness runs each program both ways.** Nearly every integration test calls `Program::int` or `Program::traps`. With `native`, these run the JIT as well and compare, so the whole suite covers LLVM without new tests.
- **The random programs** compare the interpreter, WASM, and the JIT, with and without optimizing.
- **LLVM's verifier** runs on every module.
- **A program in C** links an object and calls each kind of function, so a C compiler checks the convention too. Then it does the same with 200 random programs at once.
- **For aarch64 and a Cortex-M4 too**, if `zig` and `qemu-user` are on the path. The code for the Cortex-M runs as a program for Linux. Without those, the tests only make the object files. `nix develop .#native` does not have them, as they are large.

## Machines

`Machine::new` takes the name that Rust has for a machine, which in a `build.rs` is `TARGET`. It knows Linux and macOS on x86-64 and 64-bit ARM, and the Cortex-M family, and refuses all else. It picks the oldest CPU that the name allows, and `cpu` can say another:

| Machine | CPU |
|---|---|
| `x86_64-..` | `x86-64` |
| `aarch64-..` | `generic` |
| `thumbv6m-..`, `thumbv7m-..` | `cortex-m0`, `cortex-m3` |
| `thumbv7em-..` | `cortex-m4`, whose FPU has no `f64`. A Cortex-M7 is `cortex-m7` |
| `thumbv8m.main-..` | `cortex-m33` |

Each function of an object has its own section, so the linker drops what nothing calls.

**Firmware links today.** In a trial, bare-metal Rust for a Cortex-M4F called a program with an f-string. All of it was 8.6 KB, with the formatting of numbers. It has not run on a chip. Only the matrix functions of `metor-lang-std` need an allocator, for large ones, so they are behind its feature `matrix`.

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

An object file is enough for a Rust crate and for firmware, since cargo links those. It is not enough for a pack that metor loads, which is a shared library. `Compiler::shared_library` makes one for the machine that it runs on, behind the feature `shared`.

- **On Linux, `wild` links it.** It is a linker written in Rust, and we use it as a crate, `libwild`. So users need no C toolchain. It knows 64-bit ELF only, which is all that we need it for.
- **On macOS, Apple's linker does**, through `cc`, since `wild` does not support macOS yet. It comes with Xcode's command line tools. This has not run on a Mac yet.
- **LLVM's `lld` would do both**, but it is C++ that is not in LLVM's own libraries and has no C API.

What is in such a library:

- **Each export `f`, and `f_call`**, as a host that loads it only learns then what `f` takes.
- **What it uses of `metor-lang-std`.** The `build.rs` of `metor-lang-next` compiles that to a static library, and it becomes a part of the compiler. The linker drops what a program does not use, and hides the rest, so two packs can have the same names. The example programs make a library of 19 KB.
- **Rust of its own, if it needs any.** `shared_library` takes static libraries, in which the linker looks too. Those can use `std`. A crate that depends on `metor-lang-std` needs its feature `matrix` for this, or there would be two of some functions, which the linker refuses.
- **Any other extern is for the host.** `Object::externs` lists them, so that a tool can warn of one that it does not know. If the host does not have one, the library does not load, and the loader names it.

`metor_log` is such an extern. A program in Rust does not show its functions to a library, so a host has to ask for that in its own `build.rs`. Cargo does not let a dependency do it:

```rust
for name in ["metor_log", "metor_log_enabled"] {
    println!("cargo::rustc-link-arg-bins=-Wl,--export-dynamic-symbol={name}");
}
```

With `-rdynamic` instead, it would show all that it has, and grow by about 1 MB. On macOS the flag should be `-Wl,-exported_symbol,_NAME`, which is not tried.

`metor-lang-std-static` is the crate that this compiles. It does without `std`, which would add about 0.3 MB to each library, mostly to print a backtrace. So it has a panic handler, and an allocator that calls `aligned_alloc`. Only matrices too large for the stack need that.

A release can have this library in its package for each platform, so that only work in this repository compiles it. Cargo's artifact dependencies would do that without a `build.rs`, once they are stable.

## Order

1. **Scalars, control flow, and the JIT**, with the random scalar programs. *Built 2027-01-01.*
2. **Values in memory, calls, the stack check, and externs**, with the whole suite in the harness. *Built 2027-01-01.*
3. **Object files**, for x86-64, aarch64, and ARM. Then the Rust module that `host.md` describes. *Built 2027-01-01.*
4. **A static LLVM for releases.**
5. **Shared libraries**, each with `detumble_call`. *Built 2027-01-02, for Linux. macOS is not tried.*
6. **Packs** in `metor-fsw-3`, which load them.
7. **`metor-lang run`, and executables.**

The old crate's native code goes when `metor-fsw-3` moves over.

## To decide

- **Whether the prelude's small matrix products come back.** An extern costs 20 ns to call from wasmi, and far less from machine code, but LLVM cannot see into it. This is for measuring after step 2.
- **Whether to tell LLVM what the borrow checker knows**: that nothing else overlaps with what a `mut` points to. It could make loops over arrays faster. Rust does this, and it took years to find all of LLVM's bugs with it. I would leave it out until a measurement asks for it.
