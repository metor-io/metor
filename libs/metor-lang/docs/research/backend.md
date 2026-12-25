# Codegen backend for the Python dialect

Date: 2026-12-24. Claims that carry weight are tagged **[M]** measured here, **[S]** sourced (URL in §9), or **[I]** inferred.

## 1. Recommendation

1. **Cranelift for native (x86-64, aarch64), a direct `wasm-encoder` emitter for WASM, both fed by one structured MIR that the project owns.**
2. **Put inlining, bounds-check removal, layout and C ABI classification in the MIR layer**, not in a backend. Provide explicit SIMD vector types in the language, because Cranelift will not autovectorize.
3. **Keep LLVM as an optional, later, release-only backend.** Prefer textual IR handed to an external `clang`, so the compiler never links LLVM. Do not build it until a real kernel needs it.

The LLVM preference is right about runtime: LLVM O2 code was 1.0–3.5x faster than unassisted Cranelift. It is wrong for the top two requirements: LLVM O2 took 20–25x longer to compile, and made the compiler about 10x bigger. Two small MIR-level measures recovered most of the largest gaps (§4).

**Check first: is Cortex-M a target?** The repo's `rust-toolchain.toml` installs `thumbv7em-none-eabihf`. Cranelift has no 32-bit ARM backend [M: `src/isa` listing of 0.139.1]. If the dialect must run on those parts, that target needs LLVM or C output.

## 2. Settled: Cranelift cannot emit WASM

- `isa::lookup_by_name("wasm32-unknown-unknown")` in cranelift-codegen 0.139.1 returns `Unsupported` [M]. In Wasmtime, WASM is Cranelift's *input*.
- So a Cranelift design **needs a second emitter from our own MIR**. It is small: the toy WASM emitter is 20 dense lines (3.2 KB) against 42 (5.7 KB) for CLIF and 40 (6.2 KB) for LLVM [M]. A real one is bigger: `metor-expr` has 1,253 lines in `codegen.rs`, much of it tensor and buffer handling, plus 547 in `template.rs` for splicing into a prebuilt prelude [M].
- WASM needs structured control flow. If the MIR keeps `while`/`if`/`break` as trees, emission is a walk. If the MIR is an arbitrary CFG, a relooper/stackifier is needed [I].
- **LLVM's WASM path** emits a relocatable object that must go through a linker. I used `wasm-ld`; the link succeeded with no imports [M]. That is one more tool to ship. Wild 0.11 (Oct 2026) is reported to link WASM by default [S1, search summary only].
- `wasm-encoder` writes a finished module directly, with no linker. Calling Rust code from it needs either imports or a prelude splice as `metor-expr` does.

## 3. Setup

- Ryzen AI MAX+ 395, NixOS, rustc 1.98, `powersave` governor. The machine was not isolated. Compile and run measurements were pinned to one core.
- LLVM 21.1.8 through inkwell 0.11, statically linked. Cranelift 0.139.1. wasm-encoder 0.264. Wasmtime crate 52.
- One toy structured MIR and one deterministic generator produce 1,000 synthetic functions of six shapes plus six kernel functions, averaging 56 CLIF instructions. All emitters take the same MIR.
- Timings are medians of 5–30 in-process runs from MIR to object bytes. Verifiers are off. Kernel times are best of 9. All outputs gave matching kernel checksums.
- Baseline x86-64 features (SSE2-era), strict floating point, no fast-math.

## 4. Measurements [M]

### Compile time, 1,006 functions, one thread

| Path | Total | Per function | vs LLVM O2 | Text size |
|---|---:|---:|---:|---:|
| wasm-encoder (emit only) | 0.75 ms | 0.7 µs | ~1,500x | 243 KB module |
| Cranelift none, single_pass regalloc | 25 ms | 25 µs | ~45x | 793 KB |
| Cranelift none | 36–38 ms | 36 µs | ~31x | 375 KB |
| **Cranelift speed** | **54–56 ms** | **55 µs** | **20–25x** | 362 KB |
| LLVM O0 | 60–64 ms | 62 µs | ~18x | 490 KB |
| LLVM O1 | 890–977 ms | 0.9 ms | ~1.2x | 210 KB |
| **LLVM O2** | **1,107–1,389 ms** | **1.1–1.4 ms** | 1 | 204 KB |

- **Optimized Cranelift compiles slightly faster than LLVM O0.** The case for Cranelift is "optimized code at debug-build cost", not "much faster than LLVM O0".
- `opt -O2` plus `llc -O2` as separate processes took 673 + 883 ms, and clang -O2 on equivalent C took 1.7 s, so the inkwell figure is not a harness artefact.
- Scaling is linear from 100 to 4,000 functions: 218 ms for Cranelift speed against 5.0 s for LLVM O2 at 4,006.
- For 7 functions, whole process: 2 ms Cranelift, 4 ms LLVM O0, 19 ms LLVM O2. LLVM start-up cost is negligible (<0.5 ms).
- WASM module to native through Wasmtime: 136 ms at speed and 97 ms at none, against 55 ms for direct CLIF. I did not profile the difference. Host-call trampolines for 1,006 exports are a likely part. Winch took 45 ms.
- Text IR to `llc -O0` took 139 ms, about twice in-process O0.

### Runtime of kernels (ms, lower is better)

| | matmul 256² | scalar PID loop | branchy (Collatz) | struct array + calls | vec3 normalise |
|---|---:|---:|---:|---:|---:|
| LLVM O2 | 1.94 | 54.7 | 22.4 | 7.8 | 2.37 |
| LLVM O1 | 3.63 | 54.5 | 22.3 | 6.9 | 4.80 |
| LLVM O0 | 19.1 | 144.6 | 43.9 | 41.9 | 8.28 |
| Cranelift none | 10.3 | 55.5 | 35.0 | 27.6 | 4.87 |
| **Cranelift speed** | 5.26 | 55.9 | 36.2 | 27.2 | 4.86 |
| + 25-line MIR inliner | 5.2 | 55.8 | 36.2 | **10.1** | 4.85 |
| + explicit f64x2 in source | **2.22** | 55.8 | 35.7 | 10.1 | 4.86 |
| WASM (ours) on Wasmtime | 5.45 | 56.3 | 40.3 | 25.5 | 4.85 |
| WASM (LLVM O2) on Wasmtime | 4.14 | 55.7 | 35.9 | 9.5 | 4.82 |
| WASM (ours) on Winch | 28.0 | 144.6 | 50.5 | 66.3 | 10.4 |
| C through tcc | 20.9 | 144.4 | 42.0 | 62.0 | 8.9 |

Cranelift speed relative to LLVM O2: 2.7x, 1.0x, 1.6x, 3.5x and 2.1x slower (geomean 2.0x). With MIR inlining and explicit SIMD in matmul: 1.1x, 1.0x, 1.6x, 1.3x and 2.1x (geomean 1.4x).

Where the gaps come from:
- **Scalar float recurrences: no gap.** This is the shape of a control law.
- **Calls:** almost all missing inlining. The inliner cost about 3 ms for 1,006 functions and raised Cranelift time from 55 to 64 ms.
- **Matmul:** autovectorization. Explicit two-lane vectors closed it.
- **vec3:** LLVM's gain appears only at O2, consistent with SLP vectorization [I].
- **Branchy:** consistent with LLVM using a conditional move [I; assembly not inspected]. The MIR could emit `select` for this shape.

Caveats: these are five microbenchmarks on one x86 machine. **No aarch64 code was run**, only emitted. With AVX2/FMA enabled, LLVM's vector lead should grow, because Cranelift's SIMD types map to 128-bit registers in practice [I].

### Size and build cost

| | Stripped compiler | Clean build of dependency |
|---|---:|---|
| wasm-encoder only | 0.56 MB | under 3 s |
| Cranelift (x86-64 + aarch64) | 5.8 MB | 45 s on 32 threads, 52 s with `-j4`; 41 s without LTO |
| Wasmtime embedded | 11.1 MB | 53 s |
| LLVM static, 3 targets, minimal source build | 57.5 MB | **4 min 22 s wall at `-j24`, 99 CPU-minutes**, plus 6 s for the Rust side |
| LLVM static, nixpkgs archives | 76.8 MB | prebuilt; needed libffi, zlib and libxml2 on the linker path |
| LLVM shared library | 188–192 MB `libLLVM.so` | prebuilt |

LLVM setup on this host was not a blocker: with Nix it linked on the second attempt. The cost falls on every non-Nix user and on each release platform.

Both Cranelift and LLVM O2 produced byte-identical objects across three runs [M].

## 5. C ABI: struct by value

**We own classification with either LLVM or Cranelift.** This is commonly assumed to be LLVM's job; it is not.

Clang rewrites signatures before LLVM sees them [M, clang 21]:

| C type | x86-64 SysV | aarch64 | wasm32 |
|---|---|---|---|
| `{i32,i32}` | one `i64` | one `i64` | pointer |
| `{f32,f32,f32}` | `<2 x float>, float` | `[3 x float]` | pointer |
| `{f64 x4}` | `byval` pointer | `[4 x double]` in registers | pointer |
| `{i64,f64}` | `i64, double` | `[2 x i64]` | pointer |

- LLVM supplies `byval`, `sret` and array-in-register lowering. The frontend chooses the types.
- Cranelift has no aggregate types [S2]. It offers `StructArgument` and `StructReturn`. **On aarch64 `StructArgument` panics with "not supported on arm64. Use regular pointer arguments instead"** [M, 0.139.1 source]. The frontend must split structs into scalar register arguments.
- `rustc` 1.98 on wasm32 passes `{i32,i32}` by pointer, a single-`f64` struct as a scalar, and returns structs through a pointer [M]. This is the standard C ABI; Rust moved to it from a non-standard one [S3].
- QBE is the exception: it implements struct passing itself [S4].

Suggested plan: day one, allow only scalars and pointers across the FFI boundary, with `repr(C)` layout. That needs no classification. Then add a classifier of a few hundred lines [I], tested by round-tripping generated structs against `rustc`/`clang` on each target. aarch64 homogeneous float aggregates (vec3, quaternion) matter most here.

## 6. Comparison

| | Compile speed | Runtime | WASM | Size / build | ABI structs | Debug info | Unwinding | Verdict |
|---|---|---|---|---|---|---|---|---|
| **Cranelift** | ~LLVM O0, optimized | 1.0–3.5x slower than O2 | No | 5.8 MB / 45 s | Us | Source locations; we write DWARF with gimli | `try_call`; embedder supplies the unwinder [S5] | **Native default** |
| **wasm-encoder** | ~1 µs/fn | Set by the engine | Yes | 0.56 MB | Simple rules | Custom sections, by hand | WASM exceptions | **WASM default** |
| **LLVM linked** | O2 ~20x slower | Best | Yes + linker | 57–77 MB / 99 CPU-min | Us | Best: DIBuilder | Full | Too heavy as default |
| **LLVM text → clang** | O2 slower still (process, parse) | Best | Yes + linker | 0 linked; user needs clang | Us | Metadata text | Full | **Optional release path** |
| WASM → Wasmtime AOT | 2.5x direct CLIF | ≈ Cranelift | Yes | 11.1 MB | Poor fit, see §7B | Via WASM DWARF | Traps | Good for sandboxing only |
| WASM → wasm2c | Needs a C compiler | Depends on it | Yes | Tiny | Poor fit | Weak | — | No |
| Emit C | tcc 15–29 ms, clang -O2 1.7 s | tcc ≈ O0, clang best | Via clang | Needs compiler | **C compiler does it** | `#line` | No | Fallback for Cortex-M |
| QBE | Not measured | Aims at 70% of industrial compilers [S4] | No | Tiny, C | Built in | Limited | No | No WASM; C tool, no Rust API |
| MIR (vnmakarov) | 278 µs vs GCC -O2 12 ms, one benchmark [S6] | Not checked | Listed only as future *input* | Small, C | Not covered | — | — | JIT-oriented; no object output described |
| TPDE | 8–24x faster than LLVM O0 [S7] | ≈ LLVM O0; 1.5–1.8x slower than O1 | No | C++ | Us | — | — | ELF only [S7]. Watch as a debug tier |
| Copy-and-patch | Very fast | Baseline tier | No | Templates built with clang | Us | Hard | Hard | JIT technique, wrong shape for AOT |
| Hand-written | Fastest possible | Years of work | — | Tiny | Us | Us | Us | See Zig below |
| Emit Rust / feed rustc | Slowest | Best | Yes | Needs rustc | rustc does it | Maps to Rust | Yes | Fails goal 1; useful as a test oracle |

Other axes:
- **SIMD:** Cranelift has explicit vector types but no autovectorizer. LLVM has both.
- **Parallelism:** Cranelift functions are self-contained and compile independently [S2], so per-function threading is straightforward [I]. LLVM needs one context and module per thread, which costs cross-module inlining [I].
- **JIT:** `cranelift-jit` shares the CLIF emitter, useful for tests and a REPL [I]. LLVM has ORC.
- **Linking:** objects from both linked with the system linker, LLD, mold and Wild: roughly 31–48 ms for LLD, Wild and the default through the `cc` driver, 73–187 ms for mold [M, three noisy runs each]. With Cranelift at 2 ms for a small module, **the linker dominates small rebuilds**. A static library handed to cargo, or JIT in development, avoids it.
- **Cross-compiling:** both emitted aarch64 objects on x86 with no extra tools [M]. Linking still needs a target linker and sysroot.

### API churn

- Cranelift releases monthly with Wasmtime. Every twelfth Wasmtime major is supported for 24 months [S8]. Crate 0.139 pairs with Wasmtime 52, so LTS 48 should be 0.135 [I; 0.135 has 13 patch releases on crates.io, consistent with that]. **Pin to the LTS line and upgrade yearly.**
- Writing this experiment from memory of recent APIs hit breaks in Cranelift (`finalize` now takes a config argument) and wasm-encoder (`MemArg` changed) [M]. Both were one-line fixes. LLVM's builder API needed none.
- LLVM majors arrive twice a year. inkwell hides much of that, but each version needs a matching installed LLVM.

## 7. Architectures

### A. Own MIR, two thin emitters (recommended)

```
ty-checked AST → structured MIR → borrow check → inline / fold / bounds / select → ┬ CLIF → .o / JIT
                                                                                  ├ wasm-encoder → .wasm
                                                                                  └ (later) LLVM IR text → clang -O2
```

- **MIR shape: typed, structured control flow, mutable locals, not SSA.** All three emitters in the experiment consumed exactly this. Cranelift's `FunctionBuilder` builds SSA from variables; LLVM's SROA/mem2reg does the same from allocas; WASM has locals natively.
- Allow `while`, `if`, labelled `break`/`continue` and early return; no goto. Python syntax cannot produce irreducible flow. A borrow checker can run dataflow over the tree, or over a CFG view derived from it [I].
- **We own:** inlining, checked-arithmetic and bounds semantics, layout, ABI, monomorphisation, drops.
- **Cranelift owns:** GVN, LICM, constant folding, redundant-load removal, instruction selection, register allocation [S9].
- Cost: two emitters must agree. Use one differential test suite that runs each program through both.

### B. WASM as the only output; Wasmtime for native

- One emitter; `metor-expr` already proves the route in this repo.
- Runtime matched direct Cranelift in most kernels [M].
- **It fails the Rust interop goal.** Code sees a linear memory, not host addresses, so a Rust `&T` cannot be passed directly; structs must live in or be copied to guest memory [I]. The runtime also ships with the program.
- Good for plugins and untrusted code. Architecture A gives this as one of its outputs.

### C. LLVM for everything

- One emitter, best code, best debug info, and Cortex-M support.
- MIR can be a plain CFG with allocas; LLVM owns inlining and optimization. We still own the ABI.
- Costs: O2 at over 1 ms per function, a 57 MB binary, an LLVM build per platform, and a WASM linker. O0 development builds match Cranelift on compile time but ran 1.2–3.6x slower than Cranelift speed across the five kernels.
- Choose this if Cortex-M or peak vector performance outranks compile time and weight.

## 8. What would change the recommendation

- **Cortex-M is required:** add C or LLVM text output early, or go to C.
- **Real flight kernels** (EKF update, attitude control, FFT) run more than ~1.5x slower than LLVM O2 *on the aarch64 flight computer* after MIR inlining and SIMD types: build the LLVM release path. Port two or three before finalizing; this is the most useful next experiment.
- **Source-level debugging is needed on day one:** LLVM's lead there is large. rustc's Cranelift backend still listed debug info as a major missing feature in 2025H2 [S10].
- **A struct-by-value ABI is needed immediately across all targets:** emitting C becomes more attractive.
- **TPDE gains Mach-O and a Rust API:** consider it for a debug tier.

## 9. Sourced context

- **Independent check of our ratios.** Engelke and Schwarz, CGO 2024, database queries on x86-64: compile times 0.06 s for their single-pass DirectEmit, 1.07 s Cranelift, 1.63 s LLVM-cheap, 11.36 s LLVM-opt; execution 4.83, 4.62, 5.23 and 4.12 s. That is 10.6x faster compile than LLVM-opt, with 12% slower execution. https://home.cit.tum.de/~engelke/pubs/2403-cgo.pdf
- **rustc + Cranelift gains are modest.** About 20% less codegen time and 5% less clean-build time on large projects [S10]; 5–12% faster incremental builds on Zed in February 2026: https://goals.rust-lang.org/2026/improve-cg_clif-performance.html. The baseline there is debug LLVM, matching our O0 result, and most of the build is not codegen.
- **Zig** made its own x86-64 backend the debug default on 8 June 2025; building the compiler fell from 75 s to 20 s. https://ziglang.org/devlog/2025/ In 0.16 (April 2026) its aarch64 backend "crashes when running the behavior tests" and LLVM remains the reference backend. https://ziglang.org/download/0.16.0/release-notes.html Lesson: large gains, but too much work for a small team.
- **Roc** has separate dev, LLVM and wasm backend modules in a 2026 repository index: https://www.greptile.com/grepository/roc-lang/roc. I found no primary statement of its reasons.

References: [S1] https://phoronix.com/news/Wild-0.11-Released (page returned 403; search summary only) · [S2] https://github.com/bytecodealliance/wasmtime/blob/main/cranelift/docs/compare-llvm.md (its "no mid-level optimizations" remark is out of date; see S9) · [S3] https://blog.rust-lang.org/2025/04/04/c-abi-changes-for-wasm32-unknown-unknown/ · [S4] https://c9x.me/compile/ and https://c9x.me/compile/doc/abi.html · [S5] https://cfallin.org/blog/2025/11/06/exceptions/ and https://docs.rs/cranelift-codegen/latest/src/cranelift_codegen/ir/exception_table.rs.html (search summary) · [S6] https://github.com/vnmakarov/mir · [S7] https://arxiv.org/abs/2505.22610 (May 2025), https://github.com/tpde2/tpde · [S8] https://docs.wasmtime.dev/stability-release.html · [S9] https://www.cfallin.org/blog/2026/04/09/aegraph · [S10] https://goals.rust-lang.org/2025h2/production-ready-cranelift.html. Cranelift also has an inlining transform, with the policy left to the embedder: https://fitzgen.com/2025/11/19/inliner.html

Entries in §6 for DWARF, unwinding, copy-and-patch, wasm2c and rustc carry no tag where they are general knowledge I did not test.

## 10. Reproducing

Code is under `<scratch>/backend/ws` (`mir`, `clif`, `llvm`, `wasm`, `host`, `runner.c`). Source `<scratch>/backend/env.sh` first. Example: `INL=60 SIMD=1 clif/target/release/clif 1000 speed backtracking 15 out/x.o`. The scratchpad is temporary; copy it if it should be kept.
