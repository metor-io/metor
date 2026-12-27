# TODO

What `metor-lang` is missing, as of 2026-12-26. `docs/design.md` describes what exists.

- Items marked **✓** were confirmed by compiling a small program. The rest come from reading the code and docs.
- Items marked **decide** need a language decision before any code.
- Sections 1 to 3 are in suggested order.

## 1. Gaps that block ordinary systems

- [ ] ✓ **Time arithmetic.** A `Timestamp` can be compared and stored, but not subtracted, converted, or built from a number. A system cannot compute `dt` or a timeout.
- [ ] ✓ **Several outputs from one system.** The design says a dataclass of frames; the compiler refuses it. The `step` ABI already has an output table and a written mask, but the manifest holds one `output`, and the host allocates one.
- [ ] ✓ **Integer operators:** `<<`, `>>`, `~`, and `^` on `bool`. The stubs already declare the shifts, so ty accepts code that we refuse.
- [ ] ✓ **Conversions:** enum to and from integer, `bool` to integer, and `f64` to `f32` for a whole array.
- [ ] ✓ **Bytes:** `from_be_bytes`, `to_le_bytes`, `to_be_bytes`, and floats from bytes or bits. Only `from_le_bytes` on integers exists, so a driver can parse some protocols but not write them.

## 2. Language

### Loops and sequences

- [ ] ✓ `range(start, stop)`, a step, and a counter that is not `usize`.
- [ ] ✓ Loop over elements that are not `Copy`. `enumerate` and `zip`.
- [ ] ✓ `FixedList`: `pop` and `insert`.
- [ ] ✓ `==` and `in` on slices of anything but bytes, which have both.
- [ ] ✓ `Mut[Slice[T]]`, to fill part of a buffer.

### Optionals, unions, and `match`

- [ ] ✓ Narrow a field: `if a.x is not None: return a.x` is refused, and needs a local first.
- [ ] ✓ `case x` after `case None` still has the optional type.
- [ ] ✓ Move a value out of a `match` on a variable.
- [ ] ✓ Tuple patterns, and names inside a `|` pattern.
- [ ] ✓ `Slice[T] | None` as a result, and slices inside a returned tuple.
- [ ] ✓ `Mut` of a scalar or an optional.
- [ ] `Ref[T]`, a returned view of one value. It is designed but refused.

### Classes and functions

- [ ] ✓ Generic classes and generic `type` aliases.
- [ ] ✓ Methods on enums.
- [ ] ✓ Operators on user classes (`__add__` and so on). **decide**
- [ ] ✓ `assert`. The design's own test sample needs it. **decide:** whether it traps in flight.

### Arrays

- [ ] ✓ Blocks: reading and assigning `p[0:3, 3:6]`. `v[0:3]` is a `Slice`, so arithmetic does not take it.
- [ ] ✓ `solve`, `det`, `trace`, `sum`, and the largest element of an array.
- [ ] ✓ Sizes computed from others, such as `2 * N`, and reading a size parameter as a value.

### Small conveniences

- [ ] ✓ `**`, unary `+`, `0.0 < x < 1.0`, `//` and `%` on floats, and negative constant indices.
- [ ] ✓ Declaring a local without a value, `a = b = 1.0`, and `while .. else`.
- [ ] ✓ `auto()` and negative values in enums.
- [ ] ✓ Logging a dataclass or an optional.
- [ ] ✓ Text from bytes: a `Slice[u8]` does not become a `str` yet. **decide:** what to do with bytes that are not UTF-8.
- [ ] Give each refusal of valid Python a message that says what to write instead. Several only say "not supported yet".

## 3. Systems and packs

- [ ] **Say where a trap happened.** MIR records no locations, so an index out of range gives no line on either backend. This matters most for debugging in flight.
- [ ] **Testing.** `metor.testing` and `run` exist only as stubs, ✓ so `test_systems.py` does not compile. It needs an implementation and a command that finds and runs tests.
- [ ] **Read every sample, not only the newest.** The host latches one per input, so a fast producer loses samples. **decide:** the syntax.
- [ ] Sequences and async systems. The host runs every dialect system as cyclic.
- [ ] Device access: capabilities and I/O. Dialect systems declare no `grants`.
- [ ] Alarms, and message records other than `log`.
- [ ] Units. The design calls them telemetry metadata, but there is ✓ no syntax and the manifest has no field for them.
- [ ] ✓ `FixedList`, optionals, and unions inside a frame. Rust needs a matching layout for each.
- [ ] ✓ Optional system parameters.
- [ ] Packages: subdirectories of a pack's `source` are ignored, and relative imports and `import module` are refused.
- [ ] Our own errors in the editor. ty shows only its own; ownership errors appear on `metor pack dev`.

## 4. Later milestones, from `docs/design.md`

- [ ] **Native (4).** Build for another machine, test aarch64 on hardware and not only qemu, run native packs on macOS, and Cortex-M.
- [ ] **Native safety.** Nothing stops an endless loop, and a wrong `@extern` can corrupt the process. **decide:** whether to add a watchdog.
- [ ] **Shared definitions (5).** Generate Rust from contracts written in the dialect. Today `contracts.py` repeats the Rust frames by hand.
- [ ] **Config (6).** Run `target.py` in the dialect. It needs:
  - [ ] a heap, `list`, a `str` that owns its text, and statements at the top level of a file
  - [ ] `metor.config` in Rust, and imports with dots
  - [ ] ports as typed handles, with the error in `rejected_config.py`
  - [ ] stubs generated from Rust packs, like `adcs_pack.pyi`
  - [ ] a test that it resolves to the same config as today's `target.py`
- [ ] **Bundles (7).** `metor build` writes them and `metor run` accepts them. This does not depend on the language.
- [ ] `Pool[T]` and `Handle[T]`. They wait until something needs them.
- [ ] `Quat.integrate_body` and `angular_distance`, which nox has.
- [ ] Inline small functions such as `cross` on WASM.

## 5. Checks and upkeep

- [ ] **CI** runs clippy and the tests. It does not run the rest of `scripts/check.sh`: the kernel check, the longest tests, the other feature sets, and the docs.
- [ ] Add ty, ruff, and `docs/check/test_samples.py` to `scripts/check.sh`. It runs none of them.
- [ ] Test that the stubs and the compiler agree on builtins. ty accepts shifts, `**`, `list`, `str`, and `//` on floats, which we refuse.
- [ ] Refuse, when compiling, matrices that always trap on WASM. By the design doc, an `f64` `inverse` works to about 72×72 and is refused from about 90×90. ✓ 86×86 compiles.
- [ ] Replace the hand-paired `mark` and `settle` calls in `src/lower/`, which caused several miscompiles (`VERIFICATION_PLAN.md`, workstream 2).
- [ ] Fuzz the host's log reader. The other three planned fuzz targets exist.
- [ ] Prove or otherwise check the WASM backend. It is the default for flight, but only native code is proven.
- [ ] Delete or update `REVIEW.md` and `VERIFICATION_PLAN.md`. Much of both is done, and `REVIEW.md` still says not to merge.
- [ ] Write a README, and choose the final name. `metor-lang` is a placeholder.
