# What metor needs from a small compiled Python dialect

Read of this repo at `cd06d235` plus its uncommitted working tree, 2026-12-24. Nothing in the repo was changed.
**[V]** = read in source or run here. **[I]** = inferred or a design judgement. Abbreviations: `EXPR` = `libs/metor-expr`, `FSW` = `libs/metor-fsw-3`, `CFG` = `FSW/python/metor-config/metor_config`, `ADCS` = `examples/adcs-fsw3`.

## 0. Conclusions

1. metor already has two Python surfaces with a decorator-and-dataclass look, and they do not share a line of code. `metor-expr` compiles `@system` bodies to wasm. `target.py` runs under CPython and emits JSON. Rust `#[system]` packs are the third surface, where flight code actually lives.
2. **Share a front end with metor-expr, do not grow from it.** Its manifest, resolver, completion, robustness tests and wasm splicing are worth keeping. Its checker lowers the AST straight into an IR whose values are fixed addresses, so structs with C layout, references, allocation and native targets all fail at that point.
3. **One language, two phases.** Config is a comptime interpreter over the same typed IR; bodies are compiled. The config phase manipulates an aliased, mutable object graph and should not be borrow-checked or sent to a native backend.
4. **The first product should be a dialect-compiled `@system` running on the vehicle**, over a small `extern "C"` ABI with Rust driving the rings. Replacing `target.py` comes later: evaluation costs under 0.1 s, so it buys less than it looks.
5. **FFI rule: pass pointers, never structs by value, and never put a pointer in a shared record.** `repr(C)` data with fixed-width fields has the same layout on x86-64, aarch64 and wasm32. By-value calling conventions do not match.
6. metor-expr has a **silent wrong-answer bug** today (§1.6), caused by static placement. It is evidence for not extending that model.

---

## 1. metor-expr

### 1.1 Pipeline and size [V]

| Stage | File (`EXPR/src/`) | Lines | Job |
|---|---|---|---|
| Parse | `ruff_python_parser =0.0.8` | external | AST with error recovery; pinned exactly, weekly 0.0.x releases (`EXPR/Cargo.toml:11-15`) |
| Declarations | `lang.rs` | 1191 | Reduces three source forms to one `SystemDecl`; resolves names to component paths |
| Type check and lower | `check.rs` | 3379 | The only validation gate; AST directly to typed IR |
| IR | `ir.rs` | 572 | Structured expression tree plus `Place` buffers; no CFG, no SSA |
| Emit | `codegen.rs` | 1253 | IR to wasm opcodes |
| Splice | `template.rs` | 547 | Appends to prebuilt `prelude.wasm` (22,938 bytes), dropping unreachable functions |
| Contract | `manifest.rs`, `state.rs`, `resolve.rs` | 501 | Host-facing description, state migration, name lookup |
| Editor | `complete.rs`, `builtins.rs`, `diag.rs` | 907 | Completion, builtin table, spans |
| Crate root | `lib.rs` | 217 | |

About 8.6k lines excluding tests, plus 336 lines of `no_std` prelude (libm wrappers, tensor kernels, FFT, RNG).

### 1.2 Language subset [V]

**Accepted**
- Module level: `Frame` and `State` classes, `@system` functions, plain annotated `def`s, `name = expr` bindings, `name = resample_zoh(src, hz)`.
- Statements: assignment, `if/elif/else`, `while`, `for i in range(...)`, `break`, `continue`, `return`, tensor element assignment.
- Expressions: arithmetic, chained comparison, `and/or/not`, conditional expression, calls, indexing, `@`, `**`, list literals as tensors.
- `return Frame(field=...)` with exactly one keyword per field (`check.rs:1220`).
- About 47 builtins, including the stateful `window`, `delta`, `deltat`, `random`.

**Refused, each with a span**: keyword arguments to ordinary calls (`check.rs:2088`), defaults (`:138`), non-`range` iteration (`:1324`), imports (`:3354`), strings (`:3371`), dicts (`:3364`), tuples (`:3376`), classes as general values (`:3346`), closures, comprehensions, slicing, bitwise operators, `match`, `try`, `raise`, `assert`, `with`.

The brief guessed "no structs/loops/strings". Loops exist. Structs exist only as `Frame`/`State` port shapes, not as values. Strings do not exist.

**Types**: `f64`, `i64`, `bool`, and `Tensor[f64, shape]` with literal positive dims and rank up to 4 (`check.rs:27`, `:723`). `i64` widens to `f64` implicitly; the reverse needs `int(x)`. Conditions must be `bool` (`:1412`), so there is no truthiness. Integers wrap, `/` is true division, `//` and `%` floor.
**Inference** is local and forward only. No generics, unions, `Optional`, narrowing or user types.

### 1.3 Layout [V]

- Every tensor, frame, state slot and temporary has a compile-time address above `__heap_base` (`codegen.rs:52-67`). No guest allocator.
- Every element takes eight bytes, including `bool` (`manifest.rs:32`). **This is not `repr(C)`**, so the panel converts each port sample element by element (`metor-panel/src/dynamic/ops/program.rs`, `PortLayout::fill`).
- Host protocol: `<sys>_arg_ptr(i)`, `<sys>_state_ptr(i)`, `<sys>_eval(now)`, `<sys>_ret_ptr()`. The postcard manifest is embedded in the module.
- State is keyed `(system, field, type)` and survives an edit when the triple matches (`state.rs`). That is a good hot-reload rule.

### 1.4 Compile time [V, measured here]

Release build in a scratch crate, Rust 1.98.0 on this machine. `tests/measure.rs` was read but **not run**; my probe calls the same `compile` entry point.

| Source | Median | Wasm out |
|---|---|---|
| 2-line function | 202 µs | 5.1 KB |
| 125 lines | 376 µs | 7.3 KB |
| 1,000 lines | 1.50 ms | 23.5 KB |
| 5,000 lines | 6.50 ms | 100 KB |
| 9,995 lines | 12.8 ms | 198 KB |

Roughly 200 µs fixed plus about 1.3 µs per line, near 0.8M lines/s. The source is synthetic (repeated 5-line scalar functions). Spawning the 64 MiB parse thread accounts for about 30 µs of the fixed part; the rest is probably re-parsing the prelude per compile **[I]**. The crate's own budget is 1 ms for a one-liner (`measure.rs`). This is the bar the new compiler will be compared with. An LLVM path will not meet it for interactive edits **[I]**.

### 1.5 Consumers [V]

- **metor-panel only.** `ops/program.rs` compiles, instantiates under wasmi with 1M fuel per evaluation (`:19`), and drives systems. `resolver.rs` answers names from a db snapshot. `inspector/rows/expression.rs` and `completion.rs` use completion.
- **Not fsw-3.** `FSW` has no dependency on metor-expr. Its `wasm/` module runs Rust packs compiled to wasm, with a different ABI. The crate docs' premise that "the panel and the vehicle should run the same artifact" (`EXPR/src/lib.rs:3`) is not implemented.
- `FSW/TODO.md:152` plans fault-injection layers installed from target files "through metor-expr or WASM".
- The panel binds one component per port and refuses multi-field input frames (`program.rs:363`).

### 1.6 A live miscompile [V, reproduced]

```python
def f(n: i64) -> f64:
    v = [float(n), float(n)]
    if n <= 0:
        return 0.0
    r = f(n - 1)
    return v[0] + r
```

`f(3)` returns **0**; the right answer is 6. `v` has one static address, so the recursive call overwrites it. `tensor_cycles` exists to refuse this, but skips any function whose *signature* has no tensor (`check.rs:657`). Tensor locals behind a scalar signature get through. A likely fix is to test whether a function owns any tensor buffer. Not fixed here: the task was read only.

### 1.7 What carries over

| Piece | Verdict | Why |
|---|---|---|
| ruff parser use, recovery, stack isolation | Carry | Works. Note it relies on `std::thread` and unwinding, so it will not run unchanged inside a browser wasm build or under `panic=abort` **[I]** |
| `Resolver` trait | Carry | The right seam: the compiler asks a host once, and the manifest stores full paths |
| Manifest idea, postcard-embedded | Carry, widen | Needs real struct types, C offsets, units, enums |
| Completion engine, builtin table with drift test | Carry | Independent of codegen |
| `template.rs` splicing | Carry for the wasm backend | No linker and very fast |
| Robustness corpus, differential tests against nox | Carry | Strong test design |
| State migration rule | Carry | |
| `check.rs` | Rewrite | Typing, coercion, buffer allocation and kernel choice are one pass; there is no typed AST to share |
| `ir.rs` | Replace | `Expr::buffer()` assumes every aggregate has a constant home; no references, CFG or drops |
| 8-byte slots | Drop | Contradicts the C-layout requirement |
| Closed module, zero imports | Keep as a profile | Rust FFI needs imports; panel expressions should still have none |

**Recommendation [I].** Build the new front end (parse, resolve, type check to a typed tree, then a MIR). Move metor-expr's checks onto it as a restricted profile: no allocation, no imports, static places. Retire `check.rs`/`ir.rs` once the existing tests pass on the new path. Growing it in place means rewriting the largest file while the panel depends on it. Replacing it outright throws away the tested contract.

### 1.8 Constraints to carry over [V for existence, I for priority]

1. No toolchain where the code is authored or loaded (`lib.rs:8-9`).
2. The compiler never panics on any input (`lib.rs:191`, `tests/robustness.rs`).
3. Bounded execution. In wasm this is wasmi fuel. **Native code has no equivalent**, so native targets need a decision: provably bounded loops, inserted back-edge counters, or trust.
4. Small closed modules as a profile.
5. One validation gate; codegen trusts the IR.
6. Pinned name resolution, so a new component cannot change a saved program.
7. Bit-reproducible maths: libm, not platform `sin`. `--deterministic` replay depends on it.
8. No wasm SIMD by default. `ADCS/systems/seqs/src/lib.rs:130` records that faer's SIMD wasm is refused by the module runtime.

---

## 2. Configuration today

### 2.1 Flow [V]

```
Rust pack ── metor pack dev ──► .so/.wasm + generated typed Python stubs
target.py ── subprocess: python3 ──► JSON (config_version 2) ── resolve ──► Coordinator
```

- `metor` spawns `$METOR_PYTHON`, the venv's python, or `python3` (`FSW/src/cli/run.rs:555-595`). **CPython is a child process, not embedded.** No PyO3 dependency exists.
- `metor-config` emits from an `atexit` hook, with `sys.excepthook` replaced so a failed script emits nothing (`CFG/_deployment.py:34,168`).
- What crosses is JSON: clock, namespaces, per-system `id`, `ty`, `params`, `inputs`, `outputs`, `grants`, adapter, plus a `{file,line}` found by walking `sys._getframe` (`CFG/_model.py:305`).
- Flight needs no Python: `metor run` accepts the resolved `.json`.

**Target side**, `ADCS/target.py:51-98` (abridged):

```python
class Gnc(NamedTuple):
    nav: Nav
    commission: Commission
    ctrl: Ctrl

@composite
def gnc(s: Scope, *, sensors: SensorsPort, gps: GpsPort, wheels: WheelsPort) -> Gnc:
    nav = s.add("nav", Nav(sensors=sensors, gps=gps, meas_sigma=0.02))
    ...
    s.add("est_body", Mux(
        body=Body(q_b_eci=nav.attitude_estimate.q_hat_b_eci, ...),
        on=nav.attitude_estimate, max_age=0.5))
    return Gnc(nav, commission, ctrl)

torque = plant.loop(TorqueCmd)          # feedback edge, connected later
...
torque.connect(ctrl_cmds.port(g.ctrl.torque_cmd))
```

**System side**, `ADCS/systems/adcs/src/mode.rs` and `lib.rs`:

```rust
#[derive(Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct ModeParams { #[serde(default = "default_mode")] pub mode: Mode }

#[system]
pub fn mode(#[state] state: &mut ModeSystem, now: Timestamp, mode_cmd: &mut Output<ModeCmd>) {
    let _ = mode_cmd.write(&state.0.stamped(now));
}
// in pack():
table.register("mode", mode::mode(), ModeSystem::new).expect("valid records");
```

### 2.2 Pain and duplication

| Problem | Evidence |
|---|---|
| Wiring and parameters repeated across setups | [V] `sim.py` (112 lines) and `target.py` (204) repeat the plant's full parameter block and nav/ctrl params. The team's own note says so: `git show HEAD:FSW/docs/hardware-config.md`, "Problem". That is partly a structuring issue `@composite` can already fix |
| Defaults written in Rust and again in Python | [V] `q_weight=5.0`, `r_weight=8.0`, `k_desat`, `k_detumble` are defaults in `contracts/src/params.rs` and spelled out in both target files |
| Each Rust default needs a free function | [V] 23 `fn default_*` in `params.rs` |
| Frame boilerplate | [V] 15 frames plus one nested struct in `frames.rs` repeat six or more derives, `repr(C)`, a name attribute and a timestamp attribute |
| Hand-written padding | [V] `_pad: [u8; 7]` at `frames.rs:169,216,356` |
| Enums degrade to bytes in frames | [V] `Mode` is an enum, then `TryFrom<u8>`, then a private `mode: u8` plus accessor (`frames.rs:269-370`) |
| Python cannot see enum values | [V] The stub generator maps every string schema to `str` (`FSW/src/cli/module.rs:662`), so a bad `Mode(mode="...")` fails at build, not in the editor |
| Units are documentation | [V] `#[fsw(unit=...)]` reaches telemetry metadata, but nothing in the stub generator, `frame_fields.rs` or `mux/plan.rs` mentions units, so a mismatched mapping is accepted |
| Machinery | [V] 2,743 lines of recorder, about 2,370 of stub generation and templates, 169 of wheel backend, plus an empty `metor-fsw-abi` package to pin versions |
| Behaviour hidden in interpreter features | [V] `atexit`, `excepthook`, `_getframe`, `__getattr__` (`_target.py:69`), `inspect.signature` (`_composite.py:38`) |

**What is not a problem [V].** Evaluating a 101-system target against the repo's test stub took 70-90 ms wall including interpreter start, on uv's CPython 3.14. Changing a Rust system means a Cargo rebuild, which I did not time but is almost certainly the slow step **[I]**. The compile-time win is in system bodies, not in config.

### 2.3 Features needed to replace `target.py`

| Feature | Need | Used at |
|---|---|---|
| Keyword-only args and defaults | Must | every system constructor |
| Typed handles with fields | Must | `nav.attitude_estimate.q_hat_b_eci` |
| Functions returning records of handles | Must | `Gnc(NamedTuple)` |
| Lists, tuples, dicts, comprehensions, `for`, `if` | Must | groups; `HEAD:docs/hardware-config.md` tables |
| Strings and f-strings | Must | `target.py:169,188,198` |
| Imports of project files and of pack manifests | Must | all targets |
| Build failure with source location | Must | `raise ValueError` in `gps-bench/bench.py` |
| Comptime environment reads, recorded as inputs | Must | `METOR_DEPLOY_PORTS`, `METOR_GPS_BENCH` |
| Late-bound feedback edges | Must | `loop()` / `connect()` |
| `@composite`, `@group` | Must, as compiler-known decorators | `target.py:57,101,115` |
| Float maths at comptime | Must | `math.radians` |
| Protocols, unions with `isinstance` narrowing | Should | planned hardware slots |
| Generics | Library-internal first | `OutPort[T]`, `Sources[T]`, `Composite[R]` |
| Units | Should; new value | absent today |
| General decorators, metaclasses, `__getattr__`, frame introspection | No | replaced by compiler support |

### 2.4 One language, two phases? Yes [I]

- **Comptime phase**: interpret the typed IR at build time. Allowed: allocation, strings, dicts, growth, failure. Not allowed: undeclared I/O. Output: the existing `DeploymentConfig` JSON, so the coordinator, `show`, `graph` and deploy resolution stay unchanged.
- **Compiled phase**: `@system` bodies. Restricted: bounded, no allocation after init, borrow rules apply.

They share syntax, types, structs, imports, consts and pure functions. The payoff is that `Ctrl(k_desat=...)` in config and `ctrl` in the body refer to one definition, so stub generation, JSON Schema and duplicate defaults disappear for dialect-authored systems.

Two consequences:
- `fsw.add(...)` mutates `fsw` while earlier handles into it are live, and `Loop.connect` mutates an object already passed elsewhere. A Rust-style checker would reject today's idiom. Make handles **copyable typed ids** into a builder-owned arena.
- `metor` needs an evaluator in the binary, not a native backend, to load config. That keeps config working wherever the compiler front end runs.

Keeping the syntax parseable as Python preserves pyright and ruff in the interim, and lets the same `target.py` run under CPython as an oracle during migration.

---

## 3. Rust FFI

### 3.1 ABI surfaces that exist [V]

| Surface | Layout rule | Evidence |
|---|---|---|
| Fixed frame | `repr(C)`, `zerocopy` `IntoBytes + FromBytes + KnownLayout + Immutable`; so no implicit padding, and `bool`/enums are carried as integers. Align ≤ 16, exactly one timestamp | `FSW/src/frame.rs:13`; `docs/records-and-frames.md` |
| Frame identity | FNV-1a of the unrooted vtable; field paths and units as metadata | `FSW/src/record.rs:82` |
| Dynamic frame | Fixed prefix plus trailer; each map is `{off: u32, byte_len: u32}` | `FSW/src/frame_map.rs:1-12` |
| Message | postcard bytes with an embedded `OwnedNamedType` schema | `FSW/src/record.rs:95-115` |
| Ring region | Offsets only, fixed-width, 16-byte records, 32/64-bit interoperable by design | `FSW/ring/src/region.rs:129`; `lib.rs:66` |
| Ring ownership | `RawOwner { context, retain, release }` | `FSW/ring/src/owner.rs:17` |
| Pack ABI v16 | Eight `extern "C"` functions; `RawSlice {ptr,len}` by value; JSON descriptors; `u32` status; panics caught | `FSW/src/pack/mod.rs:30,512`; `raw.rs:18` |
| Pack in wasm | Same exports with 32-bit mirror structs, const-asserted; imports only 32-bit `env.memory`; rings copied each cycle | `raw.rs:170-223`; `wasm/guest.rs:124`; `wasm/pack.rs:29` |
| metor-expr module | Static buffers, 8-byte slots, postcard manifest | §1.3 |
| postcard-c | Generates C++ from a RON `OwnedNamedType`, the same schema type messages embed | `libs/postcard-c/codegen/src/lib.rs:45` |

The host pattern is consistent: version check first, self-description second, data by pointer, never unwind. Follow it.

### 3.2 Layout facts checked here [V]

I compiled const assertions with rustc 1.98 for `x86_64-unknown-linux-gnu` and `wasm32-unknown-unknown`. aarch64 was **not** compiled (target not installed); its fixed-width layout is expected to match **[I]**.

- A struct of `u8, f64, i64, u16` is 32 bytes with the same offsets on both.
- A struct containing `usize` differs: `{u8, usize, u64}` is 24 bytes versus 16.
- `repr(C) enum {A(u8), B}` is 8 bytes; `repr(C, u8)` is 2. Always name the tag type.
- **By-value structs are lowered differently.** x86-64 passes `{ptr,len}` in two registers; wasm32 passes a pointer and returns through a hidden pointer. A compiler that emits its own calls has to reimplement each psABI to match Rust. Passing pointers avoids all of it.

### 3.3 Type mapping [I]

| Dialect | Rust | Rule |
|---|---|---|
| `@dataclass class T` (C layout by default) | `#[repr(C)] struct T` | Declaration order |
| `@frame class T` | adds zerocopy derives and `Frame` | Compiler rejects or inserts named zeroed padding; `usize` and pointers refused |
| `f64, i64, u8, ...` | same | Fixed width only in records |
| `bool` | `bool` in calls, `u8` in frames | A foreign byte other than 0/1 is invalid for Rust `bool` |
| `Array[f64, 3]` | `[f64; 3]` | Row-major for tensors; confirm nox's guarantee |
| `Enum` | `#[repr(u8)] enum` | Reads from a frame yield `T \| Unknown`, replacing the `TryFrom` boilerplate |
| Union of variants | `#[repr(C, u8)] enum` | Tag plus union, defined by the Rust Reference |
| `T \| None` | `#[repr(C, u8)]` option in structs; nullable pointer for references | Do not rely on niches elsewhere |
| `Result[T, E]` | `u32` status return, `*mut T` out, error out | Matches the pack ABI |
| `Slice[T]`, `str` | `#[repr(C)] {ptr, len}` | Borrowed for the call only; pass by pointer; UTF-8 checked on entry |
| Bounded string or list | `{len: u32, data: [u8; N]}` | The only string allowed in a frame |
| Owned opaque value | `*mut Opaque` plus exported `drop` | Whoever allocates frees; never cross allocators |
| Shared region | `RawOwner` style retain/release | Reuse the existing shape |

### 3.4 Each direction [I]

**Dialect calls Rust.** `@extern("C")` stub with a signature. Native: link a symbol, or take a function table from the host. Wasm: an import under a declared module name, only outside the closed profile. A Rust attribute macro wraps the function in `catch_unwind` and returns a status, because an uncaught panic in a plain `extern "C"` function aborts the process.

**Rust calls the dialect.** `@export def f(...)` emits a C symbol; every fallible function returns status. A dialect fault becomes a status and a fault record, never an unwind. In wasm it is a trap, already handled as `EndReason::Panicked`.

**Handles across the boundary.** If generational references are chosen, a Rust-held handle can be `{index: u32, generation: u32}`, which is eight bytes everywhere and safe to check on return. Borrows end when the call returns; a retained reference must be an owned handle.

**Systems.** Do not have the dialect implement the ring. It has Kani, Loom and Miri coverage, and a second implementation loses that. Instead:

```c
uint32_t sys_step(void *state, int64_t now_us,
                  const void *const *inputs,  /* null = no sample */
                  void *const *outputs, uint32_t *written_mask);
```

A Rust adapter implementing the existing `Step` trait reads rings, calls this, writes outputs and maps the status. This gives a third `PackKind` beside `Dylib` and `Wasm` (`FSW/src/dl/pack_ref.rs:16`). First-version limits: newest sample per input, cyclic systems, fixed frames. No `drain`, `Cap`, sequences or alarms.

### 3.5 Sharing definitions

| Option | Assessment |
|---|---|
| **Common manifest** (recommended) | Both sides emit and read one schema: nominal struct, field, type, offset, size, align, unit, doc, enum values. `PackDef` is most of the way there, but its frame schema is flattened to leaves, so nested type names such as `ReactionWheel` are lost [V, `RecordSchema::Frame`] |
| Rust to dialect: derive macro | Extend `Fields`/`Frame` to emit the nominal type and `offset_of!` values. Layout then comes from rustc. Needs a build, which `metor pack dev` already does |
| Dialect to Rust: generated `.rs` | From `build.rs` or a checked-in file, with derives and assertions. Makes the dialect the source of truth for contracts |
| rustdoc JSON | Reject. Still documented as unstable and version-churning, nightly in practice |
| Parsing Rust source, as cbindgen does | Reject as source of truth. No derive expansion without `cargo expand`, unreliable names. Fine for emitting C headers |

Start with Rust to dialect: 15 frames already exist in Rust. Add dialect to Rust when a contracts file is first written in the dialect.

**Layout assertions, both ways.** Generated Rust carries `const _: () = assert!(size_of::<T>() == N && offset_of!(T, f) == K);`. The repo already does this for its wasm mirrors (`raw.rs:207-223`). At load, compare a layout hash the way `Record::layout` is compared.

**Pointer width.** Records have none. Descriptors use the target's width; the compiler computes layout per target and never lets `usize` into a record. wasm64 is out of scope because the host refuses 64-bit memory (`guest.rs:124`).

### 3.6 Prior art

| Tool | Take | Leave |
|---|---|---|
| PyO3 | Attribute-macro ergonomics | Needs a CPython runtime |
| cbindgen | Free C headers later | C, C++ and Cython output only; source parsing limits |
| Diplomat | Opaque types by pointer only, FFI-safe slice/option/result types. Closest match in spirit | One-way, Rust as the library |
| UniFFI | Status out-parameter plus `catch_unwind` | Serialises complex values; wrong for frames |
| WIT / component model | Vocabulary (`record`, `variant`, `option`, `result`); same in-order layout for records | Not first: strings and lists go through an allocator, and wasmi has it only through third-party layers per an old issue |
| crABI | Watch | Tracking issue open; RFC and implementation boxes unchecked, last comment July 2026 |
| stabby / abi_stable | Load-time layout checks | Imposes Rust-specific types on the other side |

Sources: [crABI](https://github.com/rust-lang/rust/issues/111423), [Rust type layout](https://doc.rust-lang.org/reference/type-layout.html), [cbindgen docs](https://github.com/mozilla/cbindgen/blob/master/docs.md), [Canonical ABI](https://github.com/WebAssembly/component-model/blob/main/design/mvp/CanonicalABI.md), [Diplomat opaque types](https://rust-diplomat.github.io/book/opaque.html), [UniFFI rust calls](https://mozilla.github.io/uniffi-rs/latest/internals/rust_calls.html), [stabby](https://docs.rs/stabby/latest/stabby/), [cargo-semver-checks goal](https://goals.rust-lang.org/2026/cargo-semver-checks.html), [wasmi #897](https://github.com/wasmi-labs/wasmi/issues/897), [PyO3 features](https://pyo3.rs/main/features). Diplomat, UniFFI, stabby, PyO3 and wasmi rows rest on search summaries, not a full read.

---

## 4. Requirements

### Must

| # | Requirement | Evidence |
|---|---|---|
| M1 | Dataclass structs with exact `repr(C)` layout, asserted on both sides | `FSW/src/frame.rs:13`, `raw.rs:207` |
| M2 | Frames: explicit padding, fixed-width fields, align ≤ 16, one timestamp | `ADCS/contracts/src/frames.rs:169,216,356`; `ring/src/lib.rs:66` |
| M3 | Integer widths `u8`-`u64`, `i32`, `f32`, not only `f64/i64/bool` | `frames.rs:164,215`; `metor-component/src/array.rs` (`Element`) |
| M4 | Fixed arrays and small tensors, nested structs | `frames.rs:195` (`Wheels`) |
| M5 | Enums with an unknown case on read | `frames.rs:269-370` |
| M6 | Optional values with narrowing; every system body branches on "no sample yet" | `ADCS/systems/adcs/src/ctrl.rs`, `health.rs` |
| M7 | Pointer-based C ABI both ways, status returns, no unwinding | `FSW/src/pack/mod.rs:30-120` |
| M8 | Persistent state, statically sized, no allocation while stepping | `FSW/docs/architecture.md` §3 |
| M9 | Bounded execution on wasm, and a stated policy for native | `wasm/step.rs`; `program.rs:19` |
| M10 | Compiler never panics; spans on every error; several errors per run | `EXPR/src/lib.rs:191`, `tests/robustness.rs` |
| M11 | Interactive wasm compile: under 1 ms small, tens of ms at 10k lines | §1.4 |
| M12 | Compile without an external toolchain, at least to wasm | `EXPR/src/lib.rs:8` |
| M13 | Embedded self-description, versioned | `EXPR/src/manifest.rs`, `pack/def.rs` |
| M14 | Wasm output limited to what wasmi 1.1 is configured to accept: 32-bit memory, no SIMD | `guest.rs:124`; `seqs/src/lib.rs:130` |
| M15 | Reproducible floats across targets: fixed libm, no fast-math or silent FMA | `EXPR/src/lib.rs` "Numerics" |

### Should

| # | Requirement | Evidence |
|---|---|---|
| S1 | Comptime phase that emits `DeploymentConfig` v2 JSON | `FSW/src/deploy/config.rs:14` |
| S2 | Keyword args, defaults, strings, dicts, comprehensions, imports at comptime | §2.3 |
| S3 | Parameters as dataclasses with defaults and validation, no `default_*` functions | `ADCS/contracts/src/params.rs` |
| S4 | Units on fields and ports, checked at wiring | `docs/records-and-frames.md`; not checked today |
| S5 | Host-supplied name resolution and completion | `EXPR/src/resolve.rs`, `complete.rs` |
| S6 | State migration across reload | `EXPR/src/state.rs` |
| S7 | Import pack manifests as typed modules, replacing `.py` stubs | `FSW/src/cli/module.rs` |
| S8 | Stay parseable as Python 3.11+ | `python/metor-config/pyproject.toml` |

### Later

| # | Requirement | Evidence |
|---|---|---|
| L1 | Sequences (`async`, waits, abort cleanup): needs coroutine lowering | `seqs/src/lib.rs` |
| L2 | Alarms, logging with formatting, `drain`, I/O capabilities | `health.rs`, `gps.rs` |
| L3 | postcard messages, `FrameMap` | `record.rs:109`, `frame_map.rs` |
| L4 | Hardware-slot protocols and unions | `HEAD:docs/hardware-config.md` |
| L5 | Refinement types: finite, non-negative and range checks are hand-written now | `seqs/src/lib.rs` (`TryFrom<CommissionParams>`), `ModeCmd` |

---

## 5. First use cases, by value over effort

1. **Dialect systems on the vehicle, wasm first.** A `.py` file with frames and cyclic `@system`s, compiled in milliseconds and run by a new pack kind through the adapter in §3.4. Good first ports: `mode.rs` (30 lines), a sun-sensor split, the arithmetic in `mtq.rs`, a simple controller. *Value:* the edit loop skips Cargo, and the panel and vehicle finally run one artifact. *Needs:* M1-M15, no heap, no borrow checker beyond "inputs are read-only". *Risk:* wasmi is an interpreter, so 120 Hz loops with heavy maths may need native later.
2. **Contracts file as single source.** `frames.rs` and `params.rs` written as dialect dataclasses, generating Rust, telemetry schema and config types. *Value:* removes padding, enum and default boilerplate and gives units a home. *Needs:* front end, layout and a Rust emitter, **no codegen backend**. It exercises FFI early and is useful alone. Low technical risk, but it asks authors to accept generated Rust.
3. **`target.py` replacement.** Same syntax, evaluated in `metor`, output diffed against CPython's JSON for `adcs-fsw3` and `gps-bench`. *Value:* no venv, no stub generator, unit and enum checks, one definition per system. *Effort:* highest, since it needs strings, dicts, generics-lite, imports and good errors. Do it after 1 and 2.

1 and 2 can run in parallel once the front end produces typed structs. `ctrl.rs`, `nav.rs` and `plant.rs` are poor early targets: they lean on `metor-adcs`, nox quaternions and 600-850 lines of Rust, and should stay Rust behind FFI.

---

## 6. Questions for the owner

1. **Native bounds.** Is trusted native dialect code acceptable without a fuel limit, as Rust packs are today, or must loops be provably bounded?
2. **On-vehicle compilation.** Must the vehicle compile dialect source, or only load artifacts? "On the vehicle" plus LLVM is a large dependency; "artifacts only" makes the backend choice much freer.
3. **Source of truth for contracts.** Will teams accept Rust generated from dialect files, or must Rust stay canonical?
4. **Python compatibility.** Must a `target.py` keep running under CPython after the switch, or is "parses as Python" enough?
5. **metor-expr.** May the panel's expression language change (C layout, manifest version) when it moves to the shared front end, and are there saved expressions to migrate?
6. **Units.** Checked types that reject `rad` + `deg`, or metadata compared only at wiring?
7. **Comptime I/O.** Which reads are allowed: environment only, or files such as calibration certs too?
8. **Scope of flight code.** Is the aim that sequences and drivers eventually move to the dialect, or do they stay Rust? Sequences decide whether coroutines are in the language.

## 7. Not verified

- aarch64 layout and code; `metor-expr`'s own test suite; a real `target.py` run with built packs; Cargo rebuild times.
- nox's row-major storage as a guarantee.
- Current wasmi support for the component model.
- The prior-art rows marked as search-based.
