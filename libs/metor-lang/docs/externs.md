# Externs

How `metor-lang-next` calls Rust. This is built for WASM since 2026-12-31. Machine code comes with step 8.

## Where the original ended up

`@extern("nox.inverse")` names a library and one of its functions. The library is a WASM file that the compiler reads. Our own linker copies the function into the module, with all that it calls.

- `library.rs` is 728 lines, which cut a WASM file into functions and data that can be moved. `link.rs` puts them in place.
- `kernels.wasm` is 380 KB in the repository, and a script rebuilds it.
- The kernels need an allocator, which is 229 lines and reserves 1 MiB of each program's memory.
- nox runs in wasmi like the rest, so an interpreter does the matrix work.
- `kernels.rs` calls faer itself, with a copy of what nox does around it.

## The design

**An extern is a C function that something else provides.** The compiler knows its name and its signature, as Rust does for `extern "C"`. It never sees the code.

```python
@extern("nox_inverse")
def inverse[T: (f32, f64), N: u32](m: ref[Array[T, N, N]], /) -> Array[T, N, N] | None: ...
```

The name says whose function it is, as `nox_` does here, so that it clashes with nothing in a linked program. A name without that is an error.

- **In WASM, the module imports it**, as `env.nox_inverse_f64`. The host provides a Rust function, which runs as machine code.
- **In machine code, it is an undefined symbol.** The linker finds the same Rust function. This comes with LLVM, in step 8.

So there are no libraries to read, move, or bundle, and no allocator.

### What it costs to call

In wasmi, for one round of a loop, in nanoseconds:

| `f64` | Original | In the prelude before | Imported |
|---|---|---|---|
| `inverse`, 3x3 | 251 | 1,520 | 58 |
| `inverse`, 6x6 | 27,900 | 8,100 | 850 |
| `m @ m`, 3x3 | 621 | 360 | 72 |
| `m @ m`, 6x6 | 2,157 | 1,560 | 102 |
| `m @ v`, 3x3 | 388 | 66 | 64 |
| `m @ v`, 6x6 | | 231 | 75 |

The call itself is about 20 ns. The matrices of the original were others, but none of these depends much on its values.

## The calling convention

It is what functions of the language use between themselves, and what a host uses for an export. [The host boundary](host.md) has all of it.

| Written | C |
|---|---|
| A scalar | The scalar |
| Anything else, `ref[T]` and `mut[T]` | A pointer |
| `-> T`, not a scalar | A pointer `out`, which is first |
| `-> T \| None` | The same, to `struct { bool is_there; T value; }`, which is a Rust `enum` with `#[repr(C, u8)]`. `metor_lang_std::Optional` is one |
| `N: u32`, `Up: bool` | The scalar, after the other arguments, in order |
| `T: (f32, f64)` | A function for each, as in `nox_inverse_f32` and `nox_inverse_f64` |

Only the last two rows are new. The original returned a `bool` for `T | None`, which was a second convention.

These are errors where the function is defined:

- A result that is lent, since nothing says for how long.
- A type parameter that is not a constant or a list of numbers, as there would be no end of functions to provide.
- A parameter that has a `Slice` in it. One that is a `Slice` by itself is fine, and is a pointer to its address, in 8 bytes, and its length.
- A method, and a function that is also exported.
- A body other than `...`.

The declaration is a promise, as in Rust. The borrow checker believes the `ref` and `mut` in it.

## In the compiler

| Where | What it does |
|---|---|
| `types/read.rs` | Reads `@extern("name")` into the signature |
| `host.rs` | Refuses the above |
| `lower` | An extern is a function with parameters and no body. A call passes its constants last |
| `inline.rs` | Such a call always stays one. It does not keep the function around it from being put in place |
| `link.rs` | Finds every function first, since imports have the first indices, and adds an import for each extern |
| `verify` | Calls what a test provides, with copies of what it can read |

A module's imports already say what it needs, so the manifest does not repeat them. What a program compiles to depends only on its source, so there is nothing new for Salsa to follow.

## The functions

The crate `metor-lang-std` has the Rust side:

- **Matrices:** `nox_inverse`, `nox_cholesky`, and `nox_matmul`, which nox does. The product is for integers too.
- **`math`:** `metor_sin`, `metor_atan2`, and the like, from `libm`, which the original uses too.
- **Text:** formatting and parsing numbers, when that step comes.

Each is a safe function on slices and numbers. Macros make the `extern "C"` function of it, and with the feature `wasmi`, the one for a `Linker`. `add_to_linker` adds them all. The one for wasmi checks that each address is inside the module's memory, or else it traps.

All three work on the stack, since a step of flight software may not allocate. For `f64` that holds up to 21x21 for `inverse`, at least 24x24 for `cholesky`, and 16x16 for a product, where faer begins to allocate. A test counts it. nox has `lu_inverse` for this, which works on slices.

Without `wasmi` the crate has no `std`, and it compiles for a Cortex-M4F. Whether faer fits there, or is fast, is not known.

### What stays in the prelude

| nox | Prelude |
|---|---|
| `inverse`, `cholesky` | `+ - * /`, `dot`, `norm`, `cross`, `outer`, `transpose` |
| `m @ m` and `m @ v` | `Quat`, with trigonometry from `math` |

A call costs about 20 ns, which is what adding two `Vec3` takes in all. So small work on each element stays in place. This is to be measured again with LLVM, where a call costs far less, but a small product could be written out.

`floor`, `ceil`, `trunc`, and `copysign` are externs as well. WASM has an instruction for each, which would be faster, but each would be one more thing in the compiler.

## In a browser

The panel's browser build is WASM, with wasmi compiled into it. So its Rust functions are WASM as well, and are compiled in with the rest of the panel. They go in the same `Linker` with the same call, and no JavaScript is involved. The browser compiles them to machine code, while wasmi interprets the program that calls them.

Measured in V8, which is Chrome's engine, in nanoseconds. This was a trial, whose functions knew each size when they were compiled:

| `f64` | wasmi, prelude | wasmi, imported | V8 without wasmi, prelude |
|---|---|---|---|
| `inverse`, 3x3 | 1,863 | 42 | 56 |
| `inverse`, 6x6 | 10,647 | 890 | 338 |
| `m @ m`, 3x3 | 504 | 57 | 14 |
| `m @ m`, 6x6 | 2,125 | 145 | 91 |
| `Vec3` add | 33 | | 4 |

The last column gives our module to the browser itself, which can come later. Then an import is either a JavaScript function or an export of another WASM module. Three things need an answer first:

- **Memory.** A function in the panel sees only the panel's memory, and the program has its own. `metor-lang-std` could be built as a small WASM module that uses the program's memory.
- **Fuel.** A browser has none. An endless loop would hang the tab, unless the program runs in a worker that can be stopped.
- **Tiny functions.** The table suggests that the prelude can be as fast as nox there, so which functions are imported could be looked at again.

## What we give up

- **A module does not run by itself.** A host has to provide what it imports. wasmi says so when the module is loaded, and also if a signature is wrong.
- **A mistake in a declaration is found later**, when the module is loaded and not when it is compiled. A test loads everything that the library declares.
- **The last bits can depend on the machine.** The original's kernels were WASM, which gives the same everywhere. faer as machine code can differ between x86-64 and aarch64. With nox's `std` feature it also picks instructions by the CPU, so two x86-64 machines could differ. Without that feature, they should not. This matters if a replay on a laptop has to match a flight computer bit for bit. `libm` is not affected in the same way, as it is plain Rust.
- **Fuel does not count this work.** It always ends, and memory limits how large a matrix can be. If that is not enough, a function can use up fuel by its size.
- **A mistake in one of these functions is no longer contained.** It runs outside the sandbox. So they should be few, and safe Rust. A panic in one is a panic in the host.

## A user's own Rust

| Who | How |
|---|---|
| A Rust program that embeds `metor-lang`, firmware included | Provides the function, as it does ours |
| A pack as machine code | `shared_library` takes it as a static library |
| A pack as WASM | Not possible |

The original can do the last one, with `[tool.metor.pack.libraries]`. metor itself is already built, so it cannot have a pack's own function in it, and it should not run one outside the sandbox. Only tests use this today.

If a pack needs it, the module can stay as it is: a separate tool could take a finished module and fill its imports from a WASM library. `library.rs` does most of that. The compiler would not know.

## Decided

- **A pack as WASM does without its own Rust**, until one needs it.
- **The last bits of a matrix may differ** between kinds of machine.
