# Reusing ruff/ty for a compiled Python dialect

Labels: **[V]** verified here (read in source, or run), **[S]** sourced from the web/maintainers, **[I]** inferred.
Paths: `R/` = `<scratch>/ty/ruff/crates/` (HEAD c43b2afd, 2026-12-23), `T/` = `R/ty_python_semantic/src/`,
`IM/` = `<scratch>/imre/src/`, `ME/` = `./libs/metor-expr/`, spike = `<scratch>/tyspike/`.

## Recommendation
**Structure (b).** Use the published parser/AST crates, write our own small checker that emits a typed IR, and ship a custom typeshed so the same programs also pass ty in editors and CI. No fork. No salsa on day one; keep passes as pure functions keyed by module/function so a cache can be added.

The reason is not that ty is unavailable: it is published, embeds in ~100 lines of glue, and is fast. The reason is that ty answers a different question. Layout, literal ranges, one type per variable, monomorphized bodies, ownership and const arithmetic would still be ours, and the structured facts a compiler wants (type args, fields, signatures, literal values) are private.

## 1. Parser and AST
- **[V]** Published since 2026-06-23 (crates.io API). Latest 0.0.25, 2026-12-17; 24 working releases in ~25 weeks, about weekly.
- **[V]** Policy: "no stability guarantees", `0.0.x`, patch bumped every Ruff release whether or not the crate changed (`R/../docs/versioning.md:16-18`).
- **[V]** MSRV may change in any release, never newer than N-2 (`docs/versioning.md:67-72`). It moved 1.94 → 1.98 in six months. Metor's `rust-toolchain.toml` is on 1.98.0, so 0.0.25 builds; the comment at `ME/Cargo.toml:11-12` about a 1.94 pin is out of date.
- **[V]** Weight: parser-only spike has 47 packages in the normal tree including itself, 7.3 s clean release build, 2.6 MB unstripped binary. No salsa in parser or AST by default.
- **[V]** Speed: 12,004 lines parse in 3.8-4.5 ms.
- **[V]** Recovery: `parse_unchecked_source` always returns a tree plus errors (`R/ruff_python_parser/src/lib.rs:295,406`). Six bad lines in a 13-line file still gave a full statement list. Every node has a `TextRange`; tokens are retained. metor-expr already uses this for checking and completion (`ME/src/check.rs:85`, `ME/src/complete.rs:102`).

**Syntax already accepted without a fork [V, parsed in the spike]:** `x: i32 = 5`; `def h[T: Copy, N: u32 = 4](t: Tensor[T, N, 2 * N])`; `Ref[T, "a"]`; `n: 3`; `type Pos = Annotated[int, lambda v: v > 0]`; `with region() as r:`; `a @ b`. Decorators cover struct layout, export and extern. PEP 695 syntax needs target version 3.12+ (defaults 3.13+) or it is reported as "unsupported".

**Rejected [V]:** `&mut T`, `let y = 3`, `struct Foo:`, `5i32`.

**Fork cost.** AST nodes are generated from `R/ruff_python_ast/ast.toml` (634 lines); the parser is about 21k lines of source. A new keyword or expression is a modest patch **[I]**, but it means carrying ~5 crates across weekly releases, and ty, ruff format and every Python editor plugin stop working on our files. The last cost is the decisive one **[I]**. Stay with valid Python syntax.

## 2. ty as a library
**Published [V]:** `ty_python_semantic`, `ty_python_core`, `ty_module_resolver`, `ty_site_packages`, `ty_static`, `ty_combine`, `ty_vendored`, `ruff_db`.
**Git only [V]:** `ty_project` (17.8k LoC) and `ty_ide` (86k LoC) are `publish = false`; so is `ty_server`.

**Maintainer position [S].** In November 2025: "none of this is supported for external use, or planned for release as a crate" (carljm, ty#1572). Publication came in June 2026 (ruff#26271, ruff#26323), still marked internal. No plugin system: "We currently have no plans to build a plugin system for ty" (carljm, 2025-05, ty#291).

**Size [V].** Source lines including in-source tests: ty_python_semantic 251k, ty_python_core 25.6k, ty_module_resolver 12.1k, ruff_db 18.6k. The spike's normal tree is 164 packages including itself. The packaged ty_python_semantic grew from 2.1 MB to 3.8 MB in six months.

**Salsa coupling [V].** Total. Every `Type<'db>` is a handle into a salsa database; the consumer implements five `#[salsa::db]` traits (`T/db.rs`). ~400 salsa attribute/macro sites in ty_python_semantic. The workspace enables salsa's `salsa_unstable` feature.

### What the public API gives
| Need | Status |
|---|---|
| Type of an expression | Public: `HasType::inferred_type(&SemanticModel)` (`T/semantic_model.rs:987-993`) |
| Diagnostics | Public: `check_file` (`T/lib.rs`) |
| Match on `Type` variants | Public enum (`T/types.rs:2194`), payloads mostly opaque |
| Assignability | Public: `is_assignable_to` (`T/types/relation.rs:543`) |
| Call resolution | Public through IDE helpers: `resolved_call_signature`, `resolved_call_definition` (`T/types/ide_support.rs:1657,1672`). Parameters are public; `return_ty` is `pub(crate)` (`T/types/signatures.rs:711`), but the call expression's own type gives the result |
| Union members | Public field, `UnionType::elements` (`T/types/set_theoretic.rs:29`) |
| Class and type args of `Point[f64]` | **Private.** `NominalInstanceType::class` is `pub(super)` (`T/types/instance.rs:260`); `ClassType::specialization` is `pub(crate)` (`T/types/class.rs:1345`). `known_specialization` works only for ty's built-in `KnownClass` list (`T/types.rs:3091`) |
| Dataclass fields | **Private.** `own_fields` is `pub(crate)` (`T/types/class/static_literal.rs:3019`) |
| Function signature | **Private** (`T/types/function.rs:1962`) |
| Value of an int literal | **Private** (`T/types/literal.rs:252`) |

A probe calling these private methods failed with E0624 on `class`, `name`, `as_static`, `signature`, `as_int`. By count, ty_python_semantic has 208 `pub fn` against 2,527 `pub(crate)`/`pub(super)`. The workspace guideline is "prefer narrow visibility by default because this workspace is generally its own consumer" (`R/../AGENTS.md:245`).

Workarounds are the AST (walk to the definition and read annotations), type display strings, or probing with `is_assignable_to`.

### What Imre does [V]
- Uses ty as checker and as a source of hints: "Ruff parses Python, and ty supplies semantic queries and diagnostics" (`IM/docs/design.md:11`). The bridge, `analysis.rs`, is 4,940 lines; about 17 files reference ty/ruff_db.
- Keeps its own type representation and a stricter contract: ty checks ordinary Python typing first, then "Imre additionally enforces exact types, definite assignment, fixed bindings, and every container write" (`IM/docs/subset.md:89`).
- Maps types to layouts by probing five known classes with equality or assignability (`analysis.rs`, `scalar_layout`, ~2145-2180).
- Defends against ty: catches panics and aborts inference after 16 cycle iterations because a loop can grow a nested tuple type at each step (`analysis.rs:67-69`, `inferred_operand_type`); disables four lints (`analysis.rs:1017-1024`); shadows several typeshed stubs (`analysis.rs:930-996`).
- Pins `=0.0.15` **and** patches 25 crates to one git revision (`IM/Cargo.toml:51-76`). That revision is one commit on top of Ruff 0.16.9, "Separate class-private names by lexical owner", dated 2026-11-18. So Astral's own experiment is ten releases behind and carries a patched ty **[V]**.

### Churn, measured [V]
The same spike source was compiled against older releases, each with its matching salsa. It compiled unchanged on 0.0.24; on 0.0.15, 0.0.20, 0.0.22 and 0.0.23 the only error was the `Db::project_root` method, which those versions do not have. `ruff_db::files::Files` also stopped being `Clone` somewhere after Imre's version. So churn on this *narrow* surface is mild; a wide surface like Imre's was not tested.
One trap: `salsa` 0.28.5 resolved `salsa-macro-rules` to 0.28.7, and `ruff_db` then failed to compile. Pin the salsa companion crates or commit a lockfile (Imre notes the same, `IM/Cargo.toml:28`).

## 3. Fit with a compiled dialect
Observed in the spike with a custom typeshed:

| Construct | ty's answer | Consequence |
|---|---|---|
| `n + 1`, `n: i32` | `i32` | Good |
| `n + big`, i32 + i64 | error, result `Unknown` | Good |
| `p.id = "no"`, field `u8` | error | Good |
| `Point[f64](x=1.0, ...)` | `Point[f64]` | Good |
| `Point(1.0, 2.0, 3)` | `Point[float*]` | Literal type leaks into the generic argument; we need a default |
| `first([n, n])` | `i32`, list is `list[i32]` | Good |
| `Tensor[f64, Literal[3]]` vs `Literal[4]` | mismatch reported | Const generics by equality work |
| `Tensor[f64, 3]` | error: did you mean `Literal[3]`? | Bare int dims are not accepted |
| `x: u8 = 300`, `x: i32 = 99999999999` | accepted | No range check; must be ours |
| `s = 0`, then `s = s + i`, `i: u64` | `Literal[0]`, later `u64` | Type per occurrence, not per variable; needs a join |
| `n if c else 1.5` | `i32 \| float*` | No single layout |
| `o` after `is not None` | `i32 & ~None` | Narrowing is useful, needs intersection handling |
| Generic body `a + b`, `T: (i32, f64)` | `T` | Bodies are typed once, generically. Monomorphization has to substitute and re-type itself |
| Unannotated `def un(a, b)` | `Unknown`, **no diagnostic** | A compiler must reject every `Unknown` |

**Custom builtins: yes [V].** `SearchPathSettings::custom_typeshed` (`R/ty_module_resolver/src/settings.rs:25`), also user-facing as `environment.typeshed` (`R/ty_project/src/metadata/options.rs:1118-1129`). ty tests against a tiny one (`R/ty_python_semantic/resources/mdtest/mdtest_custom_typeshed.md`). Mine is 7 modules. Omissions fail quietly: a missing `NoneType` in `_typeshed` or old-style generics turned types into `Unknown`.

**Literal coercion.** Against stock typeshed, with `i32` etc. as ordinary classes, `small: u8 = 300`, `t.at(1)` and `Point[f64](x=1.0, id=3)` are all rejected because `int`/`float` are not assignable to our classes. My custom typeshed instead declares
`class int(i8, i16, i32, i64, u8, u16, u32, u64, float)` and `class float(f32, f64)`. Literals then coerce to every width while `i32 + i64` still errors. The hole: a *variable* annotated `int` also passes as `i32`. This works only if `int` means "compile-time integer" in the dialect, or our checker rejects it as a storage type.

**Ownership.** `Annotated[T, ...]` metadata is ignored by design (`resources/mdtest/annotations/annotated.md`), so `Mut[T]`/`Own[T]` aliases are transparent to ty: fields and calls resolve through them and ty never complains. ty will not check moves or borrows; that is an MIR pass of ours. `Type::TypeAlias` does show the alias name at a parameter, but it is not a dependable carrier after inference **[I]**.

**Const arithmetic is rejected [V].** `Tensor[f64, 2 * N]` parses, but ty reports `invalid-type-form` ("Invalid binary operator `*` in a parameter annotation") and `unsupported-operator`. So any shape-computing signature is a false error in the editor under (b) and a hard blocker under (a). Options: only allow equality between dims in signatures, check computed dims in the body, or disable those rules in the shipped ty config (which also hides real errors).

**Refinements.** `Annotated[i32, lambda v: v > 0]` parses and ty ignores the metadata, so a later refinement pass can read predicates from the AST without breaking editors. In every structure that pass runs on our typed IR, since ty has no hook for it.

## 4. Spike
Built from crates.io 0.0.25 on rustc 1.98.0, 32 threads, x86-64 Linux. In-memory filesystem, single-threaded check, one or two runs each, so treat as indicative.

| | ty spike | parser only |
|---|---|---|
| Clean release build | 69 s wall, 446 s CPU | 7.3 s wall, 30 s CPU |
| Clean debug build | 47 s | not measured |
| Rebuild after touching main.rs (debug) | 1.1 s | not measured |
| Binary (unstripped / stripped) | 45.1 / 33.0 MB | 2.6 MB / not measured |
| Packages in tree | 164 | 47 |

| Check | Time |
|---|---|
| 41-line file, whole process setup + cold check + types of 144 expressions | 7.4 ms (custom typeshed), 18.6 ms (stock) |
| Same file, warm, no change | ~2 µs |
| Same file, append a function | 0.7-1.4 ms |
| 12,004 lines in one file, cold | 98-104 ms; peak RSS 78 MB |
| Same, append one function | 117-127 ms, **no faster than cold** |
| 200 modules, 12,997 lines, cold | 107-113 ms |
| Same, body edit in the module all others import | 13-14 ms |
| Same, signature edit in that module | 10.5 ms, 204 errors correctly reported in dependents |

ty's incrementality is therefore good across files and weak inside one: `parsed_module` and `semantic_index` are per-file and `no_eq` (`R/ruff_db/src/parsed.rs:36`, `R/ty_python_core/src/lib.rs:83`).

No wall was hit for expression types. The wall is structured access to generics, fields and signatures (section 2). Not tested: ty's CLI/LSP against this typeshed, parallel checking, a wasm32 build of the spike (upstream does have `ty_wasm`).

## 5. Structures compared
| | (a) ty as the checker | (b) own checker + stubs for ty | (c) fork | 
|---|---|---|---|
| We still write | typed IR, layout, join, range checks, ownership, monomorphization, plus a bridge and an `Unknown` gate | the same, plus name resolution and expression typing | as (a), with private access |
| Dependency | 164 packages, 33 MB, salsa | 47 packages, 2.6 MB | ~250k+ LoC owned |
| Breakage risk | weekly unstable crate, inference changes can change codegen | parser only | permanent merge work |
| Errors | Python-typing wording, two sources of truth | ours, one source | ours if we change it |
| Main risk | types we cannot extract; `Unknown` leaking | our checker and ty disagree | team size |
| Incremental | salsa included, file-grained | ours to choose, can be function-grained | as (a) |
| Refinements later | on our IR | on our IR, constraints generated in our checker | possible inside ty, at high cost |

**(b) in size terms.** metor-expr is the precedent: `check.rs` 3,379 lines + `lang.rs` 1,191 lines for f64/i64/bool/tensors, single gate, typed IR out (`ME/src/lib.rs:70-79`). A checker with structs, generics, traits/protocols and ownership is perhaps 10-20k lines **[I]**. Keep it small by requiring annotated signatures, inferring locals only, and rejecting unions other than `T | None` and tagged enums.

**Controlling drift in (b).** Run every accepted test program through `ty check` with our typeshed in CI, at a pinned ty version. Rule: our checker may reject more than ty, and ty must not reject what we accept. Pinning means a ty release breaks CI on our schedule, not a user's compile.

**(d) salsa or not.** Salsa is independent of ty and usable alone, but it shapes every signature with `'db`, and had 0.27 → 0.29 within 2026-06 to 2026-12. Parsing 12k lines takes 4 ms, so a whole-program recheck should be cheap; codegen is more likely the cost worth caching **[I]**. Start without it: pure passes, stable `DefId`s, function bodies checked against signatures only, results keyed by content hash. That gives per-function caching of checking and codegen, and salsa can wrap those functions if an in-process LSP later needs it.

## 6. What would change this
- **Towards (a):** Astral supports a typed query API (class + specialization, fields, signatures) with some stability; or the dialect's goal becomes checking *existing* annotated Python, as Imre does; or our checker passes ~20k lines and is mostly re-deriving Python typing.
- **Towards (a) as a stopgap:** a throwaway prototype where getting codegen running matters more than the checker. Expect a large bridge.
- **Towards (c):** only the parser, and only if the syntax decision requires non-Python tokens.
- **Towards salsa:** measured edit-to-check latency above ~50 ms on real projects after hash caching.
- **Against shipping ty in editors:** if const-generic arithmetic or ownership spellings cannot be expressed in stubs without constant false errors. Test this early, with the real `ty server`.

## 7. Suggested first steps
1. Bump metor-expr's parser pin to 0.0.25 (toolchain already allows it).
2. Freeze the spelling of `i32`-family, `Ref/Mut/Own`, dims and struct decorators, and check each in stubs under real `ty server`. Starting stubs: spike `ts/stdlib/`.
3. Decide what `int` means. Compile-time-only is what makes literals work.
4. Start the checker from metor-expr's shape: parse → resolve → check → typed IR → MIR (borrow, monomorphize) → backend.

## Web sources
- https://docs.astral.sh/ruff/versioning/
- https://github.com/astral-sh/ty/issues/1572, https://github.com/astral-sh/ty/issues/291
- https://github.com/astral-sh/ruff/issues/10417, https://github.com/astral-sh/ruff/pull/26271, https://github.com/astral-sh/ruff/pull/26323
- https://crates.io/crates/ruff_python_parser, https://crates.io/crates/ty_python_semantic, https://crates.io/crates/salsa
