# Automated Bug Prevention & Verification Plan (`metor-lang` + `metor-fsw-3`)

This document is a concrete engineering backlog for preventing and automatically detecting the classes of bugs surfaced during the `metor-lang` branch review. Each workstream is self-contained and ordered roughly by return on investment.

All commands below assume the repo root `/home/sphw/code/metor-lang` and the Nix native shell (`nix develop .#native --command ...`) when LLVM 21, `wasm32-unknown-unknown`, or `z3` is required.

---

## Bug-Class Coverage Matrix

| Bug class | Root cause | Prevent by construction | Find automatically |
|---|---|---|---|
| **Lowering / evaluation order** (`xs.append(next(c))`, keyword arg order, `ls[i.n][bump(i)]`, `mk(c).rows`, mark-shift bug) | All backends share `lower/` MIR; retroactive `out.insert(mark.at, ...)` shifts indices | Workstream 2 (remove raw `mark`/`settle` splicing) + Workstream 3 (`mir::verify`) | Workstream 1 (**CPython 3.14 differential oracle** on `tests/generated.rs`) |
| **Unsafe / FFI / ABI / UB** (`Guest::instantiate` drop-order UAF, `Context` Stacked Borrows, unaligned kernel pointers, LLVM inlining past stack check) | Raw pointers, manual drop order, LLVM optimization vs stack budget | `unsafe fn` boundaries, `offset_of!` const asserts, `unsafe_op_in_unsafe_fn`, `clippy::undocumented_unsafe_blocks` | Workstream 4 (**Miri** on `kernels` & `Context`, **ASan/UBSan** + small-stack threads) |
| **Prover soundness holes** (`State.locals` overloaded for `out`/phis, `Unknown` masking IR bugs, Z3 desync, non-ASCII names) | Weakly typed symbolic state, permissive error classification | Typed `State.out`, strict `Differs` vs `Unknown`, SMT-LIB2 quoting | Workstream 5 (**Strict IR mutation tests** + mock-Z3 chaos tests) |
| **Untrusted binary / manifest parsing** (unvalidated `.wasm`, nested-array OOM, 0-dim tensor, enum overflow, corrupt log header) | Trusting external bytes/JSON before bounding allocations | Parse-don't-validate boundary (`wasmparser::Validator` + leaf/byte budgets) | Workstream 6 (**`cargo-fuzz`** on `Library::read`, manifest/frame/params, `Logs::drain`, compiler) |
| **Algorithmic blowups & silent limits** (cubic `borrow.rs`, quadratic `Memory::sweep`, deep AST stack overflow, `MAX_SIZE` clamping) | LIFO worklist, $O(N^2)$ sweep, unbounded recursion | Typed `Dim`/`SizeError` enums, bounded recursion depth, checked offset newtypes | Workstream 7 (**Deterministic op-count & deep-AST tests**) |
| **Feature, API & artifact drift** (`kernels.wasm` staleness, `host`-only warnings, `METOR_Z3` silently absent, `Result<_, String>`) | No CI gate enforcing matrix, freshness, or public API | Crate lints (`unreachable_pub`, `missing_debug_implementations`, `missing_docs`) | Workstream 8 (**CI / Nix flake checks**, `kernels.wasm` freshness check, `public-api` diff) |

---

## Workstream 1: CPython 3.14 Differential Oracle for `tests/generated.rs` (Highest ROI)

**Problem:** `libs/metor-lang/tests/generated.rs` compares WASM, LLVM JIT, and the MIR interpreter, all of which execute the same MIR produced by `src/lower/`. Any lowering miscompile causes all three to agree on the wrong answer.

**Tasks:**
1. Create a small Python runtime shim (e.g., `libs/metor-lang/tests/common/python_oracle.py`) implementing the exact dialect semantics needed by `tests/generated.rs`:
   - Wrapping integer types (`i8`, `u8`, `i16`, `u16`, `i32`, `u32`, `i64`, `u64`, `usize`) with Python floor-div / mod / `INT_MIN // -1` wrapping and zero-division trap detection.
   - `f32` / `f64` (using `struct.pack`/`unpack` for `f32` rounding and saturating float-to-int casts matching Rust `as`).
   - `FixedList[T, N]` (with `append`, `extend`, `remove_prefix`, `clear`, `len`, indexing, slicing), `Slice[T]`, `copy()`, `Mut[T]` / `Own[T]` type aliases, `@derive(Copy)`, `@mut`, `@own`.
2. In `libs/metor-lang/tests/generated.rs`, run each accepted generated program under `python3` (batching programs per subprocess invocation for speed) and assert that the return value (or trap/exception vs non-trap) matches WASM, LLVM, and the MIR interpreter.
3. Expand the random program generator in `libs/metor-lang/tests/generated.rs` to generate high-risk constructs that previously escaped coverage:
   - Out-of-order keyword arguments with side effects: `f(b=next(c), a=next(c))`.
   - Side-effecting arguments inside `xs.append(...)`, `xs.extend(...)`, and `xs.remove_prefix(...)`.
   - Nested mutable indexing with side-effecting indices: `ls[i.n][bump(i)]` and `ls[i.n].append(bump(i))`.
   - `match` patterns combining field captures and `as` bindings (`case O(inner=i) as o:`).
   - Side-effecting receivers on `.rows` / `.cols` / `len(...)`.
   - Ternary expressions whose arms return `None` with side effects.
   - Generic functions with defaults across `OneOf` bounds.
4. Remove silent skipping of the interpreter in `libs/metor-lang/tests/common/mod.rs` (around line 177) so coverage regressions fail loudly.

**Acceptance criteria:**
- `cargo test -p metor-lang --features native,verify --test generated` runs 200+ seeds against CPython, WASM, LLVM (opt & unopt), and MIR interpreter with 0 mismatches.
- Intentionally reverting any of the `REVIEW.md` §1 lowering fixes causes `generated.rs` to fail.

---

## Workstream 2: Eliminate Raw `mark()` / `self.out.insert()` Splicing in `src/lower/`

**Problem:** Multiple miscompiles (including `xs.append(next(c))`, `ls[i.n][bump(i)]`, `ls[i.n].append(bump(i))`, and the `arg_mark` index-shift bug caught by unset-local tracking) stemmed from hand-paired `mark()` / `settle()` calls that retroactively splice statements into `self.out` by `usize` index.

**Target files:**
- `libs/metor-lang/src/lower/mod.rs`
- `libs/metor-lang/src/lower/calls.rs`
- `libs/metor-lang/src/lower/sequences.rs`
- `libs/metor-lang/src/lower/expressions.rs`
- `libs/metor-lang/src/lower/statements.rs`
- `libs/metor-lang/src/lower/logs.rs`
- `libs/metor-lang/src/lower/tensors.rs`

**Tasks:**
1. Replace ad-hoc `mark()`/`settle()` calls with a single structured operand-lowering helper (e.g., `lower_operands` / ANF-style eager evaluation into temporaries whenever subsequent operands or the operation itself may have side effects).
2. Remove retroactive `self.out.insert(mark.at, ...)` / `self.out.splice(mark.at..mark.at, ...)` completely if feasible, or encapsulate it inside a single `OperandList` builder that owns all marks and enforces descending-order settlement by construction so callers cannot hold stale `Mark` indices.
3. Also tighten `elsewhere` / `in_file_scope` in `src/lower/mod.rs`: instead of silently discarding errors, assert that any dropped error was already reported by `check_file` / `check_instances`, or propagate it explicitly.

**Acceptance criteria:**
- No direct `self.out.insert` / `self.out.splice` calls scattered across lowering submodules.
- Full `metor-lang` test suite (`--features native,verify`) and `metor-fsw-3` tests pass with no performance regression in generated WASM/LLVM code.

---

## Workstream 3: Add a Fast `mir::verify` Structural Sanity Pass

**Problem:** Adding unset-local detection to `src/verify/interpret.rs` immediately caught both a real lowering bug (seed 303) and an uninitialized-local bug in `src/verify/tests.rs`. Static MIR invariants should be checked on *every* compiled function in debug/test builds, not only on executed paths.

**Target files:**
- `libs/metor-lang/src/mir.rs` (or new `libs/metor-lang/src/mir_verify.rs`)
- `libs/metor-lang/src/lower/mod.rs` (invoke under `#[cfg(debug_assertions)]` when `errors.is_empty()`)
- `libs/metor-lang/src/entry.rs` (verify synthesized `step`/`record` MIR as well)

**Checks to implement:**
1. Every `Place.local`, `Arg::Pointer`, `ExprKind::NotNull`, `Stmt::Point.to` is in bounds of `function.locals`.
2. Definite assignment for `Local::Scalar` and `Local::Pointer` (no read before write along any control-flow path).
3. Scalar type consistency across `Stmt::Assign`, `ExprKind::Binary`, `Compare`, `If`, `Return`, and `Call` argument/result types.
4. `Stmt::Break` and `Stmt::Continue` only appear inside `Stmt::Loop`.
5. No `ExprKind::Float(v)` with `v.is_nan()` (protects Salsa `PartialEq` memoization).
6. `Place` offsets + index strides do not overflow `u32`, and `Local::Memory` alignments are non-zero powers of two.
7. `Stmt::Copy` size does not exceed enclosing local size when base is a known `Local::Memory` without dynamic indices.

**Acceptance criteria:**
- Runs automatically in `debug_assertions` on every error-free lowered function with negligible overhead.
- All `metor-lang` and `metor-fsw-3` tests pass.

---

## Workstream 4: Miri, Sanitizers (ASan/UBSan), and Constrained-Stack Tests

**Problem:** Pure-Rust UB (`Context` Stacked Borrows, unaligned slice references in `kernels.rs`, drop-order UAF in `Guest::instantiate`) and native stack-limit bypasses are invisible to normal `cargo test`.

**Tasks:**
1. **Miri test suite:**
   - Add unit tests in `libs/metor-lang/kernels/` exercising `Arena` (reclamation, alignment padding, out-of-order frees, OOM) and `matmul`/`transpose`/`inverse`/`cholesky` (`f32` and `f64`) on **intentionally misaligned buffers** (e.g., `&mut buf[1..]`), singular matrices, and zero dimensions.
   - Add unit tests in `libs/metor-lang/src/native.rs` exercising `Context::new`, `Context::enter`, moving `Context`, reading fields through `*mut Context`, and `Drop`.
   - Verify clean under `cargo +nightly miri test -p metor-lang-kernels` and `cargo +nightly miri test -p metor-lang --no-default-features --features run --lib native`.
2. **ASan / UBSan + small-stack thread tests:**
   - Run `tests/native.rs` and `metor-fsw-3 --test lang` under `-Zsanitizer=address` (where supported by LLVM/wasmi).
   - In `libs/metor-lang/tests/native.rs`, run `stack_overflow_not_bypassed_by_inlining` (and a deeper 32-level nesting test) inside `std::thread::Builder::new().stack_size(512 * 1024)` so any regression in `noinline` or `check_stack()` triggers an immediate deterministic crash/trap instead of silently succeeding on an 8 MiB default stack.
3. **Run `tests/externs.rs` on native JIT as well as WASM:**
   - Extend `libs/metor-lang/tests/externs.rs` so external library tests exercise both the WASM linker and the LLVM JIT/native path.
4. **Enforce unsafe lints:**
   - Enable `unsafe_op_in_unsafe_fn` and `clippy::undocumented_unsafe_blocks` in `libs/metor-lang/src/lib.rs` (and `libs/metor-lang/kernels/src/lib.rs`).

**Acceptance criteria:**
- Miri passes with zero UB diagnostics on `kernels` and `native::Context`.
- Small-stack native tests deterministically return `Err(STACK_OVERFLOW)`.

---

## Workstream 5: Tighten Prover Mutation Testing & Z3 Failure-Mode Tests

**Problem:** `spoiled_ir_is_not_proven` previously allowed `Unknown` to count as rejection, letting 400 of 1,916 broken IR variants pass with only a warning in `metor pack dev`. Additionally, Z3 hangs/crashes/garbage replies were untested, and prover tests could silently pass with `METOR_Z3=/nonexistent`.

**Target files:**
- `libs/metor-lang/src/verify/tests.rs`
- `libs/metor-lang/src/verify/solver.rs`
- `libs/metor-lang/src/verify/prove.rs`
- `libs/metor-fsw-3/src/cli/pack_lang.rs`

**Tasks:**
1. **Tighten `spoiled_ir_is_not_proven`:**
   - Assert that structural/behavioral spoilers produce `Err(...)` (i.e., `Failure::Differs` / parse error / walk error), **not** `Ok(Proof { unproven: [..] })`.
   - Add targeted IR mutation tests covering every invariant we hardened:
     - Removing the stack check in a function with `Local::Memory` or a library call.
     - Removing `noinline` from a function with `Local::Memory`.
     - Changing `load`/`store` alignment on a slot or memory access (`align 1` → `align 8`).
     - Omitting the store to `*out` on a normal return path.
     - Hoisting a memory load ahead of a memory store (stale `Read.memory`).
     - Corrupting a `declare` signature or intrinsic attributes.
     - Mutating an internal function's ABI extension vs an exported function's ABI extension.
2. **Mock-`METOR_Z3` reliability unit tests (in `verify/solver.rs`):**
   - Spawn a tiny shell/Python helper via `METOR_Z3` that simulates:
     - Unexpected output (e.g., `(error "boom")`) on query 1, followed by `unsat` on query 2 → verify `Solver` kills the bad process and returns `Holds` on query 2 (no shifted replies).
     - Early EOF / process crash → verify clean error + recovery on next query.
     - Hanging process (sleeps past `time + WALL_GRACE_MS` with a short test timeout) → verify process is killed and `Ok(Answer::Unknown)` is returned without hanging the test suite.
     - Symbol names containing `|`, `\`, `"`, `%`, spaces, and non-ASCII UTF-8 → verify real `z3` parses the SMT-LIB2 script cleanly without syntax errors.
3. **Eliminate silent Z3 absence in CI:**
   - Add a test under `#[cfg(feature = "verify")]` that asserts `Solver::holds` actually talks to `z3` on a non-trivial query (not simplified away by `terms.rs`) and gets `Ok(Answer::Holds)` / `Ok(Answer::Fails)`.
4. **Consider making `unproven` configurable or fatal in `pack_lang.rs`:**
   - Decide whether `metor pack dev` should fail (or require an explicit `--allow-unproven` flag) when `proof.unproven` is non-empty, matching `docs/design.md`.

**Acceptance criteria:**
- All targeted IR mutations fail with hard errors (not `Unknown`).
- Mock-Z3 tests verify crash, garbage, and hang recovery in < 5 seconds.

---

## Workstream 6: Structure-Aware Fuzzing (`cargo-fuzz`) on Untrusted Boundaries

**Problem:** Both `metor-lang` (`Library::read`, compiler frontend) and `metor-fsw-3` (`parse_manifest`, `PortFrame::new`, `Logs::new`, `Logs::drain`, `encode_params`) parse untrusted bytes or JSON and had multiple OOM/panic/UB bugs.

**Tasks:**
Create a `fuzz/` crate (or `libs/metor-lang/fuzz` + `libs/metor-fsw-3/fuzz`) with `libfuzzer-sys` + `arbitrary` covering 4 targets:
1. `fuzz_library`: calls `Compiler::default().set_library("fuzz", data)` on arbitrary bytes. Must never panic or OOM.
2. `fuzz_manifest`: derives/constructs `Arbitrary` `Manifest` (and raw JSON bytes) and feeds them to `parse_manifest`, `PortFrame::new`, `Logs::new`, `Logs::at_start`, `value::schema`, and `value::encode_params`. Enforce a strict memory cap (`-rss_limit_mb=512`) so exponential/nested-array OOM regressions fail immediately.
3. `fuzz_log_drain`: feeds arbitrary byte slices as guest log memory into `Logs::drain` against valid `LogSite` descriptors. Must never panic or corrupt counters on invalid headers/records.
4. `fuzz_compiler`: feeds arbitrary UTF-8 (plus grammar-mutated Python seeds from `tests/`) into `Compiler::set_file` + `compile` + `compile_proven`. Must never panic, hit stack overflow, or trigger `mir::verify` assertions.

**Acceptance criteria:**
- Each target runs 60 seconds cleanly with zero crashes, panics, or RSS limit violations, and seeds are committed under `fuzz/corpus/`.

---

## Workstream 7: Deterministic Complexity & Recursion-Depth Guardrails

**Problem:** `borrow.rs` had cubic $O(N^3)$ blowup on sequential `if`s, `Memory::sweep()` was $O(N^2)$, and `REVIEW.md` §2 notes that ~2,000-term expressions and ~2,000-case `match` statements still overflow the compiler's Rust stack.

**Tasks:**
1. **Bound AST/type/lowering recursion depth:**
   - Add an explicit nesting depth limit (e.g., `MAX_DEPTH = 256`) in `syntax.rs`, `types.rs`, and `lower/` returning a clean `Diagnostic` ("expression/statement nesting is too deep") instead of aborting with a stack overflow on pathological inputs.
   - Add regression tests with 2,500-term binary expressions and 2,500-arm `match` statements verifying clean error or completion without stack overflow.
2. **Deterministic operation-count tests (non-flaky in CI):**
   - In `libs/metor-lang/src/borrow.rs`, expose a `#[cfg(test)]` counter for worklist iterations and assert linear/near-linear work on 500 sequential `if`s and nested loops.
   - In `libs/metor-lang/src/verify/memory.rs`, add a unit test allocating and sweeping 20,000 borrows to lock in $O(N)$ scaling.
3. **Checked byte-offset/size arithmetic in layout & linker modules:**
   - Consider enabling `#[warn(clippy::cast_possible_truncation)]` or introducing checked `ByteOffset`/`ByteSize` helpers in `types.rs`, `wasm.rs`, `link.rs`, `entry.rs`, and `metor-fsw-3/src/wasm/lang/` to prevent silent `u32` wraparound.
4. **Compile-time matrix scratch-space checks on WASM:**
   - `REVIEW.md` §2 noted that WASM matrix operations trap at runtime for large dimensions (`f64` matmul at 64×64, inverse/cholesky at 84×84; `f32` at 92 / 120 / 124). Either enlarge the WASM kernel arena or enforce the exact compile-time dimension caps in `lower/tensors.rs` and add boundary tests for both sides of the limit.

**Acceptance criteria:**
- 2,500-term expressions and 2,500-case matches do not abort the compiler.
- `borrow.rs` and `memory.rs` scaling tests pass deterministically in debug builds.

---

## Workstream 8: CI Gate Matrix, Artifact Freshness & Public API Snapshots

**Problem:** There is currently no CI workflow checking feature combinations, `kernels.wasm` freshness, rustdoc, clippy, or public API hygiene.

**Tasks:**
1. **Artifact freshness check (`kernels.wasm` and `tests/library.wasm`):**
   - Add a CI step (or integration test gated by `#[ignore]` / CI env var) that runs `libs/metor-lang/scripts/regen-kernels.sh` into a temporary output directory and asserts `cmp` equality against committed `libs/metor-lang/src/kernels.wasm` (and `tests/library.wasm`).
2. **Feature-matrix CI workflow (`.github/workflows/metor-lang.yml` or `flake.nix` checks):**
   - `cargo test -p metor-lang --features native,verify` (with `z3` installed and verified)
   - `cargo test -p metor-lang` (default features)
   - `cargo check -p metor-lang --no-default-features`
   - `cargo check -p metor-lang --no-default-features --features run`
   - `cargo check -p metor-fsw-3 --no-default-features --features host`
   - `cargo test -p metor-fsw-3 --features lang-native --lib wasm::lang --lib cli::watch --lib cli::cargo`
   - `cargo test -p metor-fsw-3 --features lang-native --test lang --test dl --test pack_dev --test wasm_alloc`
   - `cargo clippy -p metor-lang --no-deps --all-targets --features native,verify -- -D warnings`
   - `RUSTDOCFLAGS="-D warnings" cargo doc -p metor-lang --features native,verify --no-deps`
   - `cargo fmt -p metor-lang -- --check`
3. **Cross-architecture matrix:**
   - Run `tests/native.rs` and `verify::tests` on `aarch64-unknown-linux-gnu` (via native runner or QEMU user-mode) and macOS (`-dynamiclib` linker flags in `pack_lang.rs`).
4. **Public API snapshot:**
   - Add a `cargo-public-api` (or `public-api` crate) test for `metor-lang` (both `--no-default-features` and `--features native,verify`) so accidental `Result<_, String>`, missing `Error`/`Debug` impls, or leaked internal items fail PR review automatically.
5. **Python docs/samples checks:**
   - Include the `docs/design.md` Python checks in CI: `uvx ty@1.5.0 check`, `uvx ruff check`, and `uvx ruff format --check` on `libs/metor-lang/docs/samples` (once present).

---

## Recommended Execution Order for Another Agent

1. **Quick wins first (1–2 PRs):** Workstream 3 (`mir::verify`), Workstream 5 (strict `spoiled_ir_is_not_proven` + mock-Z3 tests), and Workstream 8 (`kernels.wasm` freshness + CI workflow).
2. **Highest bug-finding leverage:** Workstream 1 (CPython 3.14 differential oracle + expanded `generated.rs`).
3. **Memory-safety & hardening:** Workstream 4 (Miri + small-stack tests + `unsafe_op_in_unsafe_fn`) and Workstream 6 (`cargo-fuzz` targets).
4. **Structural refactors:** Workstream 2 (eliminate raw `mark`/`settle` splicing) and Workstream 7 (recursion depth limits + WASM matrix scratch bounds).
