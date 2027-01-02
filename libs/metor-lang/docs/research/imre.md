# Imre: design lessons for a small compiled Python dialect

Source: `<scratch>/imre/src`, commit `ab39bb1` (2026-12-22, v0.2.2+). Paths are relative to that root; `C/` = `crates/imre-compiler/src/`, `R/` = `crates/imre-runtime/src/`.

Evidence tags: **[code]** read in source or measured here; **[doc]** claimed in repo docs/changelog, not reproduced; **[inf]** my inference. Nothing was built or run. LoC is raw `wc -l` over git-tracked `.rs`, including inline tests, comments and blanks.

## 1. Pipeline and size

```
source
 -> ruff parser + ty database (salsa)          C/analysis.rs, C/analysis/
 -> closed import graph + reachability         C/modules.rs, C/modules/
 -> class layouts, whole-program inference,
    AST -> typed tree IR ("checked lowering")  C/classes*, C/types.rs, C/frontend*
 -> about 18 IR->IR specialisation passes      C/lib.rs:637-680
 -> analyses at emission: borrows, effects,
    integer regions, ranges                    C/llvm.rs:481-494
 -> textual LLVM IR, one string per module     C/llvm.rs, C/llvm/units.rs
 -> `clang -O<n> -c -x ir -` subprocesses      C/build_cache.rs:327-364
 -> link via the clang driver, with the Rust
    runtime staticlib                          C/main.rs:467-545
```
[code] `process_program` (C/lib.rs:332-370) is the spine.

**There is one Imre IR, and it is not a conventional MIR.** [code] It is a typed *tree*: `Function { params, returns, locals: Vec<Type>, body: Vec<Statement> }` (C/ir.rs:646-651). Statements are nested and structured (`If`, `While`, `For`, `Try`, `Scope`; C/ir.rs:3381-). Expressions are `Expr { ty, kind }` trees (C/ir.rs:719, 1151). Locals are numbered mutable slots. There are no basic blocks, no CFG and no SSA. LLVM's mem2reg does the SSA work (C/llvm.rs, comment on `nullable_pointer_helpers`).
- Ownership is mostly implicit: `Move`/`Clear`/`Scope{clear}` exist, but retain/release is decided in the emitter.
- `ir::Type` has about 113 variants, including `CsvReader`, `SqliteConnection`, `LogManager`, `Popen` and `ZipFile` (C/ir.rs:57-222). `ir::Builtin` has about 579 variants (C/ir.rs:1549-2500, regex count). **The stdlib is baked into the IR.**
- A verifier runs after each pass in debug/test builds (C/lib.rs:683-697). It checks types and shapes, not borrow or bounds proofs (docs/design.md:89-92). [doc]

| Component | Rust LoC |
|---|---:|
| **imre-compiler** | **181,153** |
| - frontend (checking, inference, AST->IR) | 89,646 (`frontend.rs` alone 16,223) |
| - llvm emitter | 30,655 (`llvm.rs` alone 15,115) |
| - mid-level specialisation passes | 11,767 |
| - module graph | 11,616 |
| - ty/ruff host (`analysis`) | 10,491 |
| - ir + verify | 5,472 |
| - classes | 4,534 |
| - ranges + borrows | 3,848 |
| - driver, cache, watch, wheel | 3,736 |
| - types / contracts / effects | 2,396 / 1,924 / 697 |
| **imre-runtime** | **110,434** |
| imre-ast (shared helpers, not an AST) | 5,158 |
| imre-regex | 2,331 |
| imre-runtime-jemalloc | 7 |
| Bundled Python stdlib (`crates/imre-compiler/stdlib`) | 5,723 lines incl. stubs |
| Python under `tests/` | ~71,400 |

About 299k lines of Rust in `crates/`. The rows are the main groups and do not sum exactly to the crate total.

## 2. Use of ruff and ty

**Pinning [code]:** the manifest asks for exact crates.io versions (`=0.0.15`), then `[patch.crates-io]` redirects 25 `ruff_*`/`ty_*` crates to one ruff git rev, `091d4521d657eaf85659b8f20830507f99bb532c` (Cargo.toml:17-31, 59-). The URL is upstream `astral-sh/ruff`, not a fork, and nothing is vendored. `salsa` and `salsa-macro-rules` are pinned to exact matching versions. Toolchain is Rust 1.98.1, edition 2024.

**Direct dependencies:** parser, AST, codegen, trivia, source_file, text_size, stdlib, `ruff_db`, `ty_python_semantic`, `ty_python_core`, `ty_module_resolver`, `ty_site_packages`, `ty_vendored`, `salsa` (crates/imre-compiler/Cargo.toml).

**Asked of ty [code]:** ordinary diagnostics (`check_file`), inferred expression types (`SemanticModel`, `HasType`), definitions and scopes (`semantic_index`), reachability constraints, import resolution. Imre implements ty's `Db` itself on an in-memory filesystem (C/analysis.rs:75-85, 885-).

**Decided by Imre itself [code]:** native layouts, exact (invariant) types, whole-program signature inference from call sites, class fields, container element types, definite assignment. It has its own interned type universe (C/types.rs) and a 3,446-line inference engine (C/frontend/inference.rs). ty is a checker and hint oracle; it is not the source of codegen types. docs/subset.md:89 says the same. [doc]

**Friction (all [code]):**
- Salsa cycle iteration can grow types without bound. Imre counts iterations in a salsa event callback and *unwinds with a panic* after 16 (C/analysis.rs:66-73, 870-879).
- ty can materialise exponentially wide tuples, so a pre-pass proves widths first (C/analysis/tuple_displays.rs:1) and another caps shapes at 16,384 slots (C/analysis/inferred_shapes.rs:9-13).
- Match cases, exception handlers and short-circuits are capped because ty snapshots flow state for each (C/analysis.rs:4473, 4558, 4712). Expression depth is capped at 96 because ruff's indexing is recursive (C/analysis.rs:4520-4524).
- Constructor scopes are pre-inferred in order to avoid deep recursion on field chains (C/analysis.rs:3161-3166).
- `float` means `float | int` in ty, so Imre must re-tighten it (C/analysis.rs:2156). **This matters for any dialect with machine types.**
- Four ty lints are disabled and re-checked by Imre (C/analysis.rs:1012-1023).
- Workarounds are tied to ty 0.0.14 bugs (C/analysis.rs:4212; C/modules/namedtuple_fields.rs:9).
- Stubs for hashlib, subprocess, shutil, inspect and others are overridden by injecting `.pyi` files (C/analysis.rs:900-1000).

[inf] The parser is a cheap dependency. ty is an expensive one: roughly 10k lines of adapter against an unstable API, even with the authors in the same organisation.

## 3. Backend

- **LLVM 18, out of process, as text.** [code] No inkwell or llvm-sys. IR is built with `write!` into strings and piped to `clang` on stdin (C/build_cache.rs:327-364), up to 4 workers, largest unit first (:299-303).
- **Shipping:** Linux archives carry `clang`, `ld.lld`, their shared libraries, crt objects and linker scripts, collected from Ubuntu packages and rewritten with patchelf (scripts/bundle-linux-toolchain.py). macOS needs the Xcode CLT. glibc 2.39+ is required (dist-workspace.toml).
- **Download size, 0.2.2 (HTTP Content-Length, checked today):** Linux x86-64 **139.0 MB**, Linux arm64 **137.1 MB**, macOS arm64 without clang **30.9 MB**, all compressed. The changelog says the toolchain added about 76 MB in 0.1.2 (CHANGELOG.md:198). [doc]
- **Debug/fast builds:** there is no second backend. Default is `-O3` (docs/subset.md, "Build and validate"). `--opt-level 0` still runs Imre's own passes; `--plain-native` disables those (docs/design.md:86-88). [doc]
- **Linking:** always the clang driver; bundled LLD on Linux; `--gc-sections` or `-dead_strip`; full RELRO; optional cross-language ThinLTO with import/inline limits raised to 1000 (C/main.rs:467-532). [code] Every program links the runtime staticlib.
- **WASM: none.** [code] Release targets are linux x86-64/arm64 and macOS arm64. The runtime asserts 64-bit `usize` (R/lib.rs, `const _: () = assert!(size_of::<usize>() == 8 ...)`) and depends on libc, rustix, signals, sockets and corosensei stack switching. `--target` "does not expand the supported runtime platforms" (docs/subset.md). A wasm32 port would mean a new runtime. [inf]

## 4. Memory management

- **Non-atomic reference counting, no collector, no moving.** [code] `Allocation<T> { value, strong: Cell<usize>, weak }` (R/shared.rs:29-36). One execution thread; there is no GIL and no threading (R/lib.rs module docs).
- **Cycles are rejected at compile time.** [code] "cyclic heap types are unsupported; class fields must form an acyclic ownership graph" (C/frontend.rs:449-456). `children: list["Node"]` and `parent: "Node | None"` in `Node` are both rejected even if unused (docs/subset.md:1935). So trees and linked lists by direct reference cannot be written. One consequence: refcounting alone is complete.
- **Borrow inference, not a borrow checker.** [code] C/borrows.rs (1,178 lines plus helpers) computes which callees preserve heap edges, to a fixpoint over the call graph, and lets locals carry unowned words when the root is unchanged. Failure to prove means "retain", never an error. Users see no ownership concept.
- **ABI convention:** arguments borrow, results transfer ownership (R/lib.rs docs; the emitted IR header says the same).
- **Mutable aliasing** follows Python: aliases share storage and see mutation. Safety comes from acquiring the replacement before dropping the old value, retaining element reads, and never letting a storage reference escape (docs/subset.md:2203-2219). [doc] Containers are invariant so aliases agree on layout.
- **No arenas** in the user-visible model. There is a small thread-local cache of empty string slots (R/shared.rs). [code]
- **Per-operation effect contracts** (C/contracts.rs): each builtin must declare `may_raise` and `PreservesLists | PreservesOwners | Unknown`, through an exhaustive match. [code]

## 5. Semantics

| Topic | Behaviour |
|---|---|
| `int` | Arbitrary precision. 63-bit tagged small int, heap `BigInt` otherwise (R/lib.rs:1-10, MIN/MAX_SMALL). [code] Range analysis removes checks when proved (C/ranges.rs, 2,504 lines). No fixed-width integer types for users. |
| `float` | Unboxed f64, no fast-math. An *optional* float is heap-boxed (docs/subset.md:2215). [doc] |
| `str` | Refcounted UTF-8 with cached index metadata; code point semantics (R/string_*.rs). [code] |
| Exceptions | Checked result plus thread-local pending state after each fallible call; no unwinding (R/lib.rs docs; docs/subset.md:2223). Effect analysis drops redundant checks. |
| Generics | **None for users.** `def f[T]` is rejected (C/frontend.rs:1684-1689), as are method type parameters (C/classes.rs:1012). [code] An unannotated function gets one signature; calls with `int` and `str` are an error (docs/subset.md:122-126). [doc] No function monomorphisation; only built-in containers are parameterised. |
| Closures | Callable values may be functions, bound methods or non-capturing lambdas. Capturing nested functions work for direct calls and sort keys only. Callables cannot be stored in fields or containers (docs/subset.md:300-314). [doc] |
| Dispatch | Static by default. Where a base admits several concrete records, closed-world dispatch over known subclasses (C/frontend/dispatch.rs:1-). [code] No open vtables, no metaclasses, one concrete base. |
| Unions | `T | None`, `str | bytes`, `bool | int` and a few others; no general tagged unions (docs/subset.md:855-866). [doc] |
| Unsupported code | Compile error, no interpreter fallback. The earlier boxed runtime was **removed in 0.2.0** (CHANGELOG.md:47). |

## 6. Compile time

All [doc]; not reproduced.

| Case | Time | Source |
|---|---:|---|
| Small single script, uncached (table merges / substring) | 225 / 250 ms | benchmarks/oss/README.md:626 |
| Seven-module Ruff reporter, clean (0.1.1) | 1.81 s | CHANGELOG.md:273 |
| Same, unchanged (executable cache hit) | 15 ms | CHANGELOG.md:273 |
| Same, one module edited, LLD vs BFD (0.1.2) | 0.88 / 1.22 s | CHANGELOG.md:211-212 |
| uv catalog finder, edit entry script (0.2.1) | 1.02 -> 0.51 s | CHANGELOG.md:38-39 |

No per-phase breakdown is published, so the split between ty, Imre, clang and link is unknown.

**Caching [code]:** two levels. An executable manifest is checked by input stamps, and per-module objects are keyed by a blake3 hash of the *emitted LLVM text* (C/build_cache.rs:270-283). This is simple and robust, but **every edit re-checks and re-lowers the whole program** (docs/subset.md, "Incremental builds"). Salsa reuse exists only in-process, for `check --watch`. The function-body reuse cache handles only edits to literal scalar defaults (C/frontend/caller_cache.rs:1-2). Lowering also restarts from scratch when it discovers a missing implicit method (C/frontend.rs:599-622).

[inf] Whole-program inference is what blocks real incrementality. Mandatory signatures at function boundaries would remove the need for it.

## 7. FFI and extensions

- **C:** a 232-line Imre-specific `Python.h` (crates/imre-runtime/include/Python.h) covering a small CPython API subset. Extensions are recompiled to a static `.imre.a` with a `.pyi` beside it and linked in. [code] Accepted types are limited to None, int, str, bytes, `list[int]`, float arrays, memoryviews and `Callable[[int], int]` (docs/extensions.md:171-174). [doc]
- **Wheels:** own ABI tag `imre314-imre1-<platform>`; setuptools and scikit-build-core adapters; CPython binary wheels do not work (docs/extensions.md). [doc]
- **Rust:** no documented story. I found no mention of pyo3 or Rust extensions in docs, README or example docs. [code: grep] A Rust staticlib exporting `PyInit_*` should work in principle. [inf]
- **C-layout structs: none.** `@imre.struct` is the nearest feature: final, immutable, only `float`/`bool` fields, eight bytes per field, "This layout is private to Imre" (docs/subset.md:1939-1984). There are no raw pointers and no `extern` declarations.
- The internal runtime ABI is about 1,379 `extern "C"` functions, hand-declared as text in `write_declarations` and compared with rustc's output by tests/runtime_abi.py. [code count; doc for the test]

## 8. Stdlib strategy

Mostly **Rust runtime plus compiler special-casing**, with 5.7k lines of Python source.
- Runtime: a rough split puts core objects (ints, strings, containers, records, exceptions) at ~39k lines, leaving ~70k for stdlib-like modules, extensions and helpers. [code, by filename; approximate]
- Compiler: ~31k of the 89.6k frontend lines sit in files named after stdlib modules (argparse 1,859, processes 1,691, json 1,616, regex 1,176, unittest 1,170 ...). This undercounts, because `frontend.rs` and `llvm.rs` also contain stdlib cases. [code, by filename; approximate]
- [inf] By that split, roughly a third of all Rust (~100k of 299k lines) is stdlib emulation; likely more given the undercount.
- Return on it: 26 of 100 pre-selected upstream scripts compile, up from 3 (benchmarks/oss/README.md:411-422). [doc] Chasing compatibility is expensive and still mostly fails.

## 9. Verdict

### Code quality
Better than "AI-written" might suggest locally: doc comments state invariants, unsafe blocks must be documented (`undocumented_unsafe_blocks = deny`), about 1,250 Rust tests plus large differential suites against CPython at O0 and O3, and a verifier between passes. [code]

Poor as a base to maintain:
- 16k- and 15k-line files; single functions of ~840 lines (`lower_graph`) and ~395 (`emit_program`).
- Many passes match one source idiom. `digit_sums.rs` recognises the Luhn checksum shape (C/digit_sums.rs:1-7); others cover JSON rows, numbered keys, split fields and pair tables. [inf] They look benchmark-driven.
- Churn of +54k/-17k lines over 49 commits in 10 days, one committer, PR numbers above 9,200. [code: git]
- The README disclaims future development and maintenance (README.md:5-11).

### Copy
1. Ruff's parser and AST, pinned to one git rev.
2. Closed world, compile error instead of a dynamic fallback. They tried the fallback and deleted it.
3. Borrowed arguments / owned results as the internal calling convention.
4. Exceptions as checked results, no unwinding. This also suits WASM.
5. Exhaustive per-operation effect contracts, and an IR verifier after every pass.
6. Object cache keyed on emitted IR; reachable-only builds; a "no optional passes" mode for differential testing.
7. Acyclic *owning* graph as a compile-time rule, but add a non-owning handle (generational reference) for parents, graphs and back edges. Imre has no answer for that case.

### Avoid
1. Tree IR without a CFG. A borrow checker needs a CFG with explicit moves, borrows and drops. Imre's analyses are written as tree walks and special cases instead.
2. Stdlib types and operations as IR enum variants. Put them in library code over a small intrinsic set.
3. Whole-program signature inference. Require annotations on function boundaries.
4. Bignum `int` by default. It drives the tagging, range analysis and fast-path code. Use fixed-width integers.
5. ty as a codegen dependency. If used at all, use it as an editor/lint layer over dialect stubs, and keep a small in-house checker as the authority. **This cuts against the "types based on ty" goal and needs the user's decision.**
6. Clang as a subprocess for the dev loop, and a ~138 MB download. Consider Cranelift for dev builds and WASM, with LLVM optional for release.
7. Idiom-matching passes written for benchmarks.

### Fork or depend?
**Neither is realistic.** Depending: the library API exposes check/compile entry points that return LLVM text, but no usable IR, and there is no maintenance promise. Forking: ~299k lines, most of it for things the team lists as anti-goals, while the actual goals (C-layout structs, Rust FFI, borrow checking or generational references, WASM, fixed-width types, generics) are missing and conflict with the IR, integer model and runtime. The licence (MIT/Apache-2.0, with PSF-licensed parts in the runtime) does allow lifting pieces.

Worth reading before designing: `C/contracts.rs`, `C/borrows.rs`, `C/build_cache.rs`, `C/analysis.rs:860-1050` (how to host ty), `R/shared.rs`.

### Open
- Real compile-time split by phase; needs a build or the release binary.
- Whether ty can be hosted for a dialect with fixed-width integers without fighting its `int`/`float` rules. Imre does not test this, since it keeps Python's numeric types.
