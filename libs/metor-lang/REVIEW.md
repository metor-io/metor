# Review of metor-lang

- **Date:** 2026-12-26
- **Scope:** `cd06d235..369de0c0`, the three metor-lang commits (`bd9ebb9f`, `aee133ca`, `369de0c0`). The GPS/SDR work underneath them was not reviewed.
- **Verdict:** the architecture is sound, but this shouldn't merge yet. Some valid programs compile to wrong answers, and the prover can accept wrong LLVM IR.

Paths are relative to `libs/metor-lang`, and line numbers refer to `369de0c0`.

How each finding was checked:

- **✓** means the lead reviewer reproduced it or confirmed it in the source.
- **(read only)** means it comes from reading the code and no failing program was run.
- Unmarked findings come from sub-reviewers, who generally ran a failing program. The lead reviewer did not repeat them.

## Contents

1. [Fix before merging](#1-fix-before-merging)
2. [Fix soon](#2-fix-soon)
3. [Smaller findings](#3-smaller-findings)
4. [Design](#4-design)
5. [Rust style](#5-rust-style)
6. [Names](#6-names)
7. [Comments](#7-comments)
8. [Checks run](#8-checks-run)

## 1. Fix before merging

### Wrong answers from valid source (`src/lower/`)

| # | Program | Result | Location |
|---|---|---|---|
| 1 ✓ | `xs.append(next(c))` | Appends 0 or a stale value, not 1 | `sequences.rs:465` |
| 2 ✓ | `case O(inner=i) as o: i.a = 50` | Also changes `o`; with non-`Copy` types it allows use after move | `statements.rs:324`, `patterns.rs:235` |
| 3 | `ls[i.n][bump(i)]` | Bounds-checked against the wrong list, so it can read unwritten bytes | `sequences.rs:215-227, 317-333` |
| 4 | `ls[i.n].append(bump(i))` | Appends to the wrong list | `list_method` in `sequences.rs` |
| 5 ✓ | `def g[T: (f64, i32)](x: T, k: T = 0.5)`, called as `g(7)` | The invalid default silently becomes 0 | `mod.rs:196`, `calls.rs:295` |
| 6 ✓ | `sub(b=next(c), a=next(c))` | Arguments run in parameter order: 12, where Python gives 21 | `calls.rs:291, 532` |
| 7 ✓ | `mk(c).rows` | The call never happens | `tensors.rs:380` |

Causes and suggested fixes:

1. `mark` is taken before the argument is lowered, so `settle` inserts the read before the call. Take the mark afterwards. The interpreter should also reject reads of unset scalar locals, which would have caught this.
2. The `match` temporary is adopted by a capture while another capture still refers to it. Adopt it only for a single capture of the whole value, copy `Copy` inner captures, and refuse overlapping ones.
3. The list's `len` keeps an unsettled copy of the outer index. Settle the base's indices once, before cloning the place.
4. The receiver is never settled. `finish_args` already does this correctly.
5. `check_values` checks only the first instance of a generic, and `elsewhere` discards the resulting error. Check every `checked_as` instance.
6. Lower the arguments in source order, then arrange them in parameter order.
7. The receiver is only probed for its type. Evaluate it when it can have side effects.

### Native code (`src/llvm.rs`)

- ✓ **The stack limit can be bypassed (`:648-672`).** Each function checks only its own frame, but LLVM inlines callees. Sixteen nested 60 KB frames got past the 256 KiB limit, and 30 levels on a 1 MiB thread crashed the process. Mark functions with memory locals `noinline`, or check after inlining.
- ✓ **Extern names can clash with dialect functions (`:909`).** `external_address` looks the symbol up by name in the module, so it can find a dialect function instead. In the test, the function called itself and returned 0. Keep a map of extern declarations, and give internal functions names that source code can't spell.
- **Parameters are stored before the stack check (`:557-572`).** Unoptimized code can crash before the check runs.

### Prover (`src/verify/`)

- ✓ **It accepts wrong IR (`paths.rs:121-127`).** `join` merges `locals` by position, but `emitted.rs` also pushes results and phi values there. A function returning the wrong value was reported as proven. Keep the result in its own field of `State`, merge phis separately, and assert equal lengths.
- ✓ **z3 answers can shift (`solver.rs:86-93`).** The process is kept after an unexpected reply, so the next answer can belong to the previous question. No source program is known to trigger this. Drop the process on any unexpected reply and add a deadline; there is no wall-clock limit today.
- ✓ **Differences only warn (`prove.rs:117, 178, 194`).** IR the prover can't follow, including IR with a dropped stack check, becomes `Unknown`. `libs/metor-fsw-3/src/cli/pack_lang.rs:167` then warns and still builds the pack, though `design.md` says it fails the build. Of 1,916 deliberately spoiled IR files, 1,507 failed, 400 only warned and 9 were proven.
- **Non-ASCII names fail (`ir.rs:391`).** A function named `größe` can't be built as a native pack, because `\XX` escapes aren't decoded.

### Host (`libs/metor-fsw-3`)

- **A trap can publish false telemetry (`src/lower/logs.rs:97-108`).** The record is reserved before its fields are evaluated. If a field traps, the host publishes a line holding the previous record's values. Evaluate the fields first.
- **Reserved frame names aren't refused (`lang.rs`, `system_def`).** A frame class named `Status` or `Log` builds, but the pack can't be loaded.

## 2. Fix soon

### Compiler crashes and hangs

- **Borrow checking is cubic (`borrow.rs:259`).** In a debug build, 100 `if`s took 0.25 s, 200 took 2.0 s, 300 took 8.1 s and 500 took over 20 s. Likely causes (read only): a LIFO worklist, cloned states, and loans kept for dead holders.
- **A default that calls its own function overflows the stack (`expressions.rs:162`).** The `expanding` guard covers only constants.
- **Large inputs abort.** Expressions of about 2,000 terms and matches of about 2,000 cases overflow the stack.
- **Polymorphic recursion doesn't finish** (`generics.rs`, `MAX_WEIGHT`). The example is contrived.
- **Offsets overflow on huge nested arrays** (`sequences.rs:324`). `MAX_SIZE` saturates silently.

### Libraries

- ✓ `set_library("nox", ..)` replaces the built-in kernels, and the compiler then panics at `lower/generics.rs:197`. Reserve the name.
- `library.rs:132-140, 196-203, 325` accepts modules that can't be linked correctly: missing `reloc.CODE` or `reloc.DATA`, ill-typed bodies, and out-of-range exports that panic at `generics.rs:263`. Run `wasmparser::Validator` and require relocations.

### Matrix limits on WASM

The checker accepts sizes that trap at run time. Refuse them at compile time, or enlarge the scratch space.

| Operation | `f64` works / traps | `f32` works / traps |
|---|---|---|
| Matrix product | 60 / 64 | 88 / 92 |
| Inverse | 80 / 84 | 116 / 120 |
| Cholesky | 80 / 84 | 120 / 124 |

### Source accepted without an error

- ✓ Duplicate imports; the first one wins.
- ✓ A definition that shadows an import; the definition wins.
- ✓ Class keywords such as `class C(metaclass=int)`.

### Host (`libs/metor-fsw-3`)

- One invalid sample logs a fault every cycle until a new one arrives (`step.rs:216`).
- `metor watch` watches the whole enclosing workspace for Python packs, 53 crates here (`watch.rs:80`), but misses `ExternLibrary::Module` files (`watch.rs:109`, read only).
- `pack_lang.rs:95` installs the WASM before the native build, so a failed native build leaves mismatched artifacts.
- The manifest version is checked only after full deserialization (`lang.rs:77`, `native.rs`).

## 3. Smaller findings

### Lowering

- `xs.append(head(xs)[0])` breaks the `Changed` note.
- Some traps are skipped: `append(a // b)` on a full list, a bare `a // b` statement, and log fields when the log is full.
- Passing an `A` to a read-only `A | B` parameter moves it and gives a misleading error (`calls.rs:478`).
- `a = ls[0]` moves the whole list, and `a, b = p` is wrongly refused.
- `10 // (len(v) - 3)` is refused when `N=3` (`expressions.rs:349`).
- `-(-128)` as an `i8` wraps silently.
- `type B = A` fails when `A` is a size alias.
- Positional-only parameters accept keywords.
- Tuple elements can be assigned.

### Front end

- A syntax error in one module causes false "`a` has no `k`" errors in the modules that import it.
- Cold name lookup is quadratic: 1,000 distinct callees take 15 ms and 4,000 take 161 ms.
- `Definition` names encode methods as the string `Class.method`. A structured name would be safer.

### Backend

- `def heap_base()` produces a duplicate export (`link.rs:51, 314`).
- Large frames overflow the frame arithmetic (`wasm.rs:151-152, 174`).
- Externs are identified by index, not by name (`llvm.rs:823-825`).
- `Machine` accepts `i686` and `aarch64_be` (`llvm.rs:62`).
- `entry.rs:80, 90, 104` uses 0 for missing sizes and offsets instead of failing.
- The `export` closure is duplicated (`llvm.rs:519, 530`).
- `examples/object.rs` prints errors with `{error:?}`.

### Prover and interpreter

- Attributes on declarations are ignored (`ir.rs:122`), and those on intrinsic calls are dropped (`emitted.rs:326`).
- Alignment on scalar slots isn't checked (`emitted.rs:429-449`).
- Lines starting with `@` are skipped.
- A missing stack check isn't reported for functions that call only library code.
- The prover trusts the backend's `Origin` data (`prove.rs:64-85`). Document this as an assumption.
- A z3 `sat` is reported as "not compiled correctly", but memory and floats are uninterpreted, so it may be a false alarm.
- Interpreter memory handling is quadratic: 4,000 calls take 0.56 s and 16,000 take 6.7 s.

### Host

- `PackConfig` allows contradictory states (`cargo.rs:332`). Use an enum such as `PackSource { Crate { .. }, Python { .. } }`.
- `CC="gcc -O2"` fails (`pack_lang.rs:208`).
- Building with `host` alone gives an unused warning for `library_build`.
- Each log line makes five allocations, though the style guide asks for none in steady state.
- An out-of-range index on WASM is reported only as "unreachable".
- `LangStep::new` is about 70 lines long.
- `cargo.rs` contains unrelated test reformatting.

## 4. Design

The query structure, shared MIR, single semantics definition and host-owned rings are good choices. These parts should change:

1. **Evaluation order depends on hand-paired `mark`/`settle` calls.** That caused miscompiles 1, 3 and 4. Use one helper that lowers and settles a list of operands.
2. **Dropped errors become zeros.** `elsewhere` discards errors on the assumption that they were reported somewhere else. Make it assert that.
3. **Generic sizes are magic numbers from 4,000,000,000 up.** ✓ `STAND_IN` in `types.rs` is replaced by text substitution in `compiler.rs`, so a plain literal `4000000000` in a generic function gives "N does not fit `i32`". Use an enum of known and parameter sizes.
4. **Agreement between backends doesn't show that an answer is right.** They share the same MIR, so they were all wrong together here. Generate programs whose expected results are computed independently, and make the generator reach aliasing cases more often.
5. **Test coverage can disappear unnoticed.**
   - The prover tests that were run pass with `METOR_Z3=/nonexistent`.
   - `tests/common/mod.rs:177` drops the interpreter without failing, though no current test triggers this.
   - `tests/externs.rs` runs only on WASM.
   - No CI config was found, and nothing checks for a stale `kernels.wasm`. The file is current today.
6. **z3 may not be worth keeping.** By the design document's own account no test needs it, yet it is behind one of the prover bugs.

## 5. Rust style

- **Public types:**
  - `NativeError` has no `Display` or `Error`.
  - `Diagnostic` has no `Error`.
  - `Compiler` has no `Debug`.
  - `set_library` returns `Result<(), String>`; give it an error type.
- **Unsafe code:**
  - `native::manifest` and `LangPack::from_library` trust raw memory, so they should be `unsafe fn` (read only).
  - Two unsafe blocks have no safety comment (`kernels/src/kernels.rs:79, 103`).
- **Panics:**
  - `verify/mod.rs:97, 132, 138, 144` need `# Panics` sections.
  - Some fsw-3 code lacks the "PANIC Safety" comments its style guide requires.
- **Large files:** split `llvm.rs` (1,327 lines), `types.rs` and `lower/mod.rs`.
- **Functions over 100 lines:** `library.rs:271`, `link.rs:238`, `lower/sequences.rs:415`, `types.rs:596`, `verify/ir.rs:208`, `wasm.rs:263`.
- **Documentation:** `cargo doc` gives two link warnings, one of them at `native.rs:16`. The crate has no README.
- **Pedantic Clippy:** 327 warnings, mostly unreachable `pub`, missing field docs and truncating casts. The casts are worth a look.

## 6. Names

| Area | Now | Suggested |
|---|---|---|
| `library.rs` | `what` | `describe_symbol` |
| | `bad` | `parse_error` |
| | `fixed` | `unlinkable_reason` |
| | `spread_fixed` | `propagate_unlinkable` |
| | `pieces` | `split_data` |
| `llvm.rs` | `Result_` | `BuildResult` |
| | `pick` | `build_conditional` |
| `wasm.rs` | `pin` / `pinned` / `unpin` | `save_address` / `push_saved_address` / `release_address` |
| | `wide_` | `if_64` |
| `lower/` | `ask` / `Asked` | `lower_pattern` / `PatternTests` |
| | `otherwise` | `finish_case` |
| | `part` | `narrow_to_class` |
| | `elsewhere` | `in_file_scope` |
| | `loc` / `load` / `read` | `lower_place` / `lower_loaded` / `value_at` |
| | `only` | `single_argument` |
| `verify/` | `Claims::check` / `claim` | `require_follows` / `ask_solver` |
| | `paths::Names` | `CalleeNames` |
| | `Walk::count` | `number_loops_and_sites` |
| | `Solver::known` | `answers` |
| Other | `Logs::alone` | `at_start` |
| | `Machine::point` | `write_address` |
| | `fill` / `filled` | `call_initializer` / `alloc_initialized` |
| | `LogPort::lost` | `add_dropped` |
| | `value::text` | `format_value` |

## 7. Comments

The main problem is a riddling style: "what it…" clauses, vague pronouns, and code that "knows", "says" or "promises" things. Name the subject and state the fact.

| Now | Better |
|---|---|
| "What depends on what the stack held is what nothing wrote." | "Bytes that vary with stack contents were never written." |
| "Memory that knows who may use it." | "Memory that tracks borrows and initialization." |
| "Checks what the checks rest on" | "Tests the MIR semantics, prover, and term simplifier." |
| "a test calls each of these" (an `expect` message) | "the bundled nox library exports this kernel" |

Wrong, stale or incomplete:

- `module.rs:330` says Python packs have no native library. They can have one.
- `kernels/src/lib.rs:213` says "is empty between calls".
- `run.rs:585`, `tests/dl.rs:55`, `generated.rs:188` and `llvm.rs:1010` don't match the code.
- The "Pinned exactly" note in `Cargo.toml` sits above `inkwell`, not the ruff crates it describes.
- `Stmt::Copy` in `mir.rs` should state its overlap rules.
- `design.md` overstates what the interpreter and prover cover.

## 8. Checks run

| Check | Result |
|---|---|
| metor-lang tests, default features | Pass |
| metor-lang tests, `native,verify` | Pass |
| fsw-3 tests `dl`, `lang`, `pack_dev`, `wasm_alloc` with `lang-native` | Pass |
| fsw-3 unit tests (1,015), `slot`, `wasm` | Pass |
| Clippy, metor-lang | No warnings |
| Clippy, fsw-3 | Warnings, including 10 in the library tests |
| `cargo fmt --check` | metor-lang clean; diffs in fsw-3, including five files these commits touch |

The rustfmt diffs may predate these commits; that wasn't checked.

Other fsw-3 failures seen:

- `test_alarm_edges_over_links`, `test_refuse_peer_past_limit`, and `pack dev` with `host` alone also fail on `cd06d235`, so these commits didn't cause them.
- `compile_fail` has two mismatches, attributed to the toolchain. The base commit wasn't run to confirm that.
- `test_wasm_pack_dev_stages_async_pack` failed because the review used a target directory outside the workspace. There is no clean result for it.

Not covered: running on aarch64, Miri, macOS linking, a z3 process that hangs, the generated golden `lang_pack.py`, the ty and ruff checks on the docs, a spelling check, and the matrix code in depth.
