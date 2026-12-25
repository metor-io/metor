# Prior art: compiled Python subsets and dialects

Researched 2026-12-24. Informs two decisions: (A) stay syntax-compatible with Python or deviate; (B) support Python's stdlib or ship our own.

**Evidence labels**
- **[S]** sourced: project docs, source, design docs, papers or maintainers' posts.
- **[M]** measured by me: shallow clones on 2026-12-24, or small experiments (section 5). Line counts are raw lines, including blanks and comments, so treat them as orders of magnitude.
- **[I]** my inference.

## 1. Recommendation

**A. Keep Python's grammar; own the semantics.** [I] Every file should parse with an unmodified Python 3.14 parser. Do not promise that CPython gives the same results. Use a distinct file extension or a mandatory marker so nobody mistakes the file for ordinary Python.
- Ownership, borrows, mutability, C-layout structs, fixed-width ints, externs and unsafe blocks have all been spelled in valid Python by shipping projects (section 3).
- What is lost is mostly sugar: a postfix move (`x^`), `struct`/`let` keywords, `where` clauses, `raises` clauses, typed multi-line lambdas.
- New syntax means owning a parser, formatter, highlighter and LSP front end (section 4).

**B. Ship a small library of our own, written in the dialect.** [I] Do not chase Python's stdlib. Reuse a Python name only where behaviour matches; otherwise use a different name or module. mypyc's `librt` is the best model; Codon, Shed Skin and Monty show the cost of the alternative.

**What would change A:** if explicit moves and borrow expressions at call sites turn out to be frequent, not occasional, `move(x)` may become too noisy. Test this by writing a few hundred lines of real metor configuration and one driver before freezing the grammar.

## 2. The projects

### 2.1 Summary

| Project | Status (Dec 2026) | Backend | Syntax stance | Memory | Stdlib |
|---|---|---|---|---|---|
| Mojo | 1.0 on 2026-08-11, 1.3 on 2026-12-17; compiler open-sourced Aug 2026; Modular owned by Qualcomm since 2026-07-29 | MLIR/LLVM | New syntax, Python family | Ownership, origins | Own |
| SPy | Very active, no official release as of Mar 2026 | C via gcc/clang/zig | Python plus `var`/`const` | Boehm GC, raw pointers | Own, small, Python names |
| Codon | v0.20.9, 2026-12-13 | Own IR, LLVM | Python plus a few extensions | Boehm GC | Reimplements Python's, plus NumPy |
| mypyc | Active, part of mypy | C, CPython C API | Strict Python | CPython refcounts | CPython's, plus small `librt` |
| Static Python (CinderX) | In production at Meta; "experimental" for others | Bytecode, JIT | Strict Python, "no new syntax" | CPython | CPython's |
| LPython | Alpha; last commit 2025-12-11 | ASR IR to LLVM, C, others | Strict Python | Not examined | Small, partial |
| Guppy | Active | HUGR (quantum IR) | Strict Python, embedded | Linear/affine types, borrows | Own |
| PythoC | Active, small (247 stars) | LLVM IR | Strict Python, embedded | Manual, optional linear types | libc bindings |
| Numba | Active | LLVM JIT | Strict Python, embedded | Refcounts | NumPy subset |
| Taichi / Warp | Taichi unmaintained per its fork; Warp active | LLVM, SPIR-V / C++, CUDA | Strict Python, embedded | Arrays and fields | Domain library |
| Cython | 3.3.2, Nov 2026 | C | `.pyx` language, plus a pure-Python mode | CPython | CPython's, plus libc declarations |
| RPython | Used for PyPy | C | Python 2.7 subset | Own GCs | `rlib` |
| Shed Skin | Active, tiny | C++ | Strict Python | Boehm GC | 36 partial modules |
| Nuitka | Active | C | Full Python | CPython | CPython's |
| Erg | Quiet; last commit 2025-12-04 | Python bytecode | New syntax | CPython | Python's via typed declarations (from memory) |
| Starlark | Widely used, stable | Interpreters (Go, Java, Rust) | Python-like subset, own spec | Host GC, freezing | Almost none |
| Monty (new, 2026) | Very active | Rust interpreter | Strict Python 3.15 subset | Refcounts | Growing reimplementation |

Dates come from repository heads, release APIs and release notes [M]. Cells for RPython's GCs and Numba's memory are from general knowledge, not re-checked.

### 2.2 Mojo: the most instructive history

**Stance.** Mojo launched as an intended superset. Its archived docs said the goal was "to make Mojo compatible with existing Python programs" ([quoted on HN, May 2026](https://news.ycombinator.com/item?id=48066304)). The current roadmap says: "Mojo may or may not evolve into a full superset of Python, and it's okay if it doesn't" ([roadmap](https://mojolang.org/docs/roadmap/)). [S]

**Why it retreated.** Chris Lattner, 2025-11-30: dynamic `object` support was built before the type system was ready, giving "an unending stream of bug reports and things we just couldn't fix". Focusing avoids "exposing a false promise of compatibility" ([forum](https://forum.modular.com/t/mojo-as-a-python-superset/2490)). In the same thread Lattner still calls an "effective superset" a long-term goal. [S]

**Compatibility features removed one by one** [S], all in [`Mojo/proposals`](https://github.com/modular/modular/tree/main/Mojo/proposals) or the release notes:

| Change | Reason given |
|---|---|
| `let` removed (proposal Dec 2023) | Named immutable locals are new to Python users and not a core concept |
| Mutable `def` arguments removed (Jun 2025) | Kept for Python compatibility; caused many compiler bugs |
| `/` on `Int` truncates (Jan 2026) | "Semantic compatibility with Python numerics is not a goal" |
| `fn` retired, `def` no longer implies `raises` (accepted Feb 2026) | Two keywords without a real difference confused adopters |
| Negative indexing removed (1.0.0b1, May 2026) | Listed under default bounds checking |
| Bare `x = 0` declarations deprecated (1.0, Aug 2026) | `var` now required |

`inout`, `owned`, `borrowed`, `alias` and `@value` were also renamed or replaced. The [mojo-syntax skill](https://github.com/modular/skills/blob/main/mojo-syntax/SKILL.md) lists more than 25 removed forms.

**Lesson [I].** Mojo ended close to where a systems language would start: `def`, explicit `var`, immutable borrows by default. The expensive part was the promise and the churn. We should decide the argument conventions first and never advertise compatibility.

**Size [M].** Compiler libraries ~245k lines, of which the parser and semantic layer (`MojoParser`) is ~78k; stdlib ~129k.

### 2.3 SPy: closest in spirit

- By Antonio Cuni, a PyPy veteran paid full time by Anaconda. Explicitly a *variant*, not a subset: programs live in `.spy` files "to make the distinction between the two worlds very clear" ([part 1, 2025-10-29](https://antocuni.eu/2025/10/29/inside-spy-part-1-motivations-and-goals/)). [S]
- It warns that the subset approach often yields "Java with Python syntax". Its answer is compile-time evaluation: `@blue` functions run at compile time and serve as generics and macros. [S]
- An interpreter and a compiler are meant to give identical results. That replaces "run it under CPython" as the fast development loop. [S]
- Emits C for "time to market" and easy debugging ([part 2, 2026-03-25](https://antocuni.eu/2026/03/25/inside-spy-part-2-language-semantics/)). [S]
- `int` is `i32`. `@struct` values are immutable and passed by value; heap structs are mutable through `raw_ptr`/`gc_ptr` ([memory doc](https://github.com/spylang/spy/blob/main/docs/src/explanation/low-level-memory.md)). [S]
- All imports are resolved statically, and module globals freeze after import. [S]
- `raise` currently becomes a panic; `try` is not yet supported ([roadmap, 2026-04-17](https://github.com/spylang/spy/blob/main/ROADMAP.md)). [S]
- Size: ~37k lines of Python excluding tests, ~4k lines of stdlib [M].

### 2.4 Codon: compatibility as a treadmill

- "Not a drop-in replacement" although it "supports nearly all of Python's syntax" ([FAQ](https://github.com/exaloop/codon/blob/develop/docs/start/faq.md)). `int` is 64-bit. Floor division follows Python by default, with `-numerics=c` to opt out. [S]
- It launched with ASCII strings. HN readers objected at once ([2023](https://news.ycombinator.com/item?id=35167076)), as they did to 64-bit ints ([same thread](https://news.ycombinator.com/item?id=35167406)). Full Unicode arrived in v0.20 ([changelog](https://github.com/exaloop/codon/blob/develop/docs/start/changelog.md)). [S]
- One commenter: it is "trivially easy" to write a program that runs in both and behaves differently "in a way that is not considered a bug in either language" ([2023](https://news.ycombinator.com/item?id=35868117)). [S]
- Extensions break Python parsing: `from C import sqrt(float) -> float`, pipes, `@llvm` bodies. It keeps its own 888-line PEG grammar adapted from CPython's. [S/M]
- Size: ~77k lines of C++ headers, sources and grammar; ~99k lines of stdlib, of which NumPy is 44k [M]. The roadmap still lists missing modules such as `struct`.

### 2.5 Guppy: ownership inside unmodified Python

Quantum bits cannot be copied or silently dropped, so Guppy needed linear types and borrows. It embeds them in Python 3.12 syntax ([guide](https://docs.quantinuum.com/guppy/language_guide/ownership.html)). [S]
- Arguments are borrowed by default. `q: qubit @ owned` takes ownership.
- Borrowing one qubit twice in a call is a compile error, with diagnostics showing both sites.
- Array elements cannot be proven distinct statically, so a runtime check panics on double borrow.
- `mem_swap` covers swaps the subscript rules forbid.
- Size: ~33k lines of compiler internals, ~11k for the user package [M].

This is the best existing proof that a borrow discipline fits Python's grammar. It is narrower than ours: I did not find references stored in structs or named lifetimes.

### 2.6 mypyc and Static Python: strict syntax, real production use

**mypyc** [S]
- `i64`, `u8` and similar are value types when compiled. Interpreted, they are plain `int`: `u8(255) + 1` is 256, and `u8(-1)` is -1 ([int docs](https://github.com/python/mypy/blob/master/mypyc/doc/int_operations.rst)).
- Its [differences page](https://github.com/python/mypy/blob/master/mypyc/doc/differences_from_python.rst) is a model: early binding, no monkey patching, generator expressions silently turned into lists, no stack-overflow check.
- `librt` first reached PyPI on 2025-09-14 [M]. It is "a small, focused library. The goal is not to reimplement the Python standard library, but to address specific gaps" ([docs](https://github.com/python/mypy/blob/master/mypyc/doc/librt.rst)). Six submodules, usable from interpreted code too.

**Static Python** [S]
- "Cython-level performance with no new syntax" ([overview](https://github.com/facebookincubator/cinderx/blob/main/cinderx/website/docs/StaticPython/index.md)). Primitives such as `int64` come from a `__static__` module.
- Instagram saw 3.7% more requests per second at maximum CPU load. Formalising it exposed 21 significant issues, five of them soundness bugs ([paper](https://arxiv.org/abs/2206.13831)).
- Rough edges sit at the primitive/object boundary: `cbool` and `bool` cannot mix in an `and`/`or` expression, and overflow is undefined ([tutorial](https://github.com/facebookincubator/cinderx/blob/main/cinderx/website/docs/StaticPython/tutorial.md)).

### 2.7 Starlark: the configuration-language precedent

The [design document](https://github.com/bazelbuild/starlark/blob/master/design.md) is the most useful short read for our eventual config role. It removes Python features because they caused bugs in real build files: [S]
- implicit string concatenation (missing commas), strings iterable as characters, duplicate dict keys, unparenthesised 1-tuples;
- `bool` as an `int`, `is`, chained comparisons;
- exceptions, unbounded loops, reassignment of globals.

Modules freeze after evaluation, which makes caching and parallel loading safe.

Starlark dropped types because existing code could not be migrated; types are now being retrofitted. Buck2's starlark-rust checks annotations at runtime ([docs](https://github.com/facebook/starlark-rust/blob/main/docs/types.md)); Bazel's version is still behind an experimental flag ([docs](https://bazel.build/rules/language)). Starting typed avoids that. [S/I]

### 2.8 The rest, briefly

- **LPython.** Goal: compile a subset "yet be fully compatible with it". A 772-line [`lpython.py`](https://github.com/lcompilers/lpython/blob/main/src/runtime/lpython/lpython.py) shim lets the same source run under CPython. Markers include `InOut[T]`, `Const[T]`, `CPtr`, `@ccall`, `@packed`. Activity has slowed; I found no stated reason. [S/M]
- **PythoC** (created Nov 2025). C semantics in Python syntax with `ptr[T]`, `@union`, `defer(...)`, optional `linear` proof tokens and `refined[predicate]` types ([README](https://github.com/1flei/PythoC)). Its refinement form, `for x in refine(p, is_nonnull): ... else: ...`, is legal Python but bends `for`. Relevant to our later refinement types. [S]
- **Numba.** Silent surprises: integers become fixed-width and can wrap, globals freeze at compile time, unassigned variables read as zero instead of raising ([semantics](https://numba.readthedocs.io/en/stable/reference/pysemantics.html)). [S]
- **Taichi.** Its fork Quadrants (June 2025) states that "the original Taichi is no longer being maintained" ([README](https://github.com/Genesis-Embodied-AI/quadrants)). Last release July 2025. The fork added plain `dataclass` structs. [S]
- **Warp.** Documents divergences exactly: C++ `%`, rounding away from zero, reads of unassigned variables undefined, no exceptions, no struct inheritance ([limitations](https://github.com/NVIDIA/warp/blob/main/docs/user_guide/limitations.rst)). [S]
- **Cython pure mode.** Uses annotations, `@cython.cclass`, `cython.pointer[...]`, `cython.const[...]`. The docs say you are "more or less restricted to code that can be expressed (or at least emulated) in Python", and that `.pyx` is typically preferred ([docs](https://cython.readthedocs.io/en/latest/src/tutorial/pure.html)). The runtime emulation is 1,172 lines [M]. Evidence that dual syntaxes persist once created. [S]
- **RPython.** Defined as "everything that our translation toolchain can accept", with "tons of special cased restrictions" ([docs](https://rpython.readthedocs.io/en/latest/rpython.html)). Its FAQ tells users not to write ordinary programs in it. Avoid an implementation-defined subset. [S]
- **Shed Skin.** Supports 36 partial modules; inference stops scaling beyond several thousand lines ([docs](https://github.com/shedskin/shedskin/tree/master/docs)). Its library is ~62k lines excluding vendored Boost, against ~22k for the compiler [M]. [S]
- **Nuitka.** Aims at full compatibility via CPython. Not a model for us. [S]
- **Erg.** New syntax with a rich type system, transpiled to Python bytecode. ~118k lines of Rust [M]. Its FAQ says the planned interpreter lagged "far behind" ([FAQ](https://github.com/erg-lang/erg/blob/main/doc/EN/faq_general.md)). [S]
- **Monty.** A Python subset sandbox for AI-written code, built on published `ruff_python_parser` crates. It targets exact CPython 3.15 behaviour, so its module authors must match error messages "byte-for-byte" ([module guide](https://github.com/pydantic/monty/blob/main/crates/monty/src/modules/AGENTS.md)). ~34k lines of modules and ~68k of built-in types [M]. [S]
- **F Prime's FPP.** NASA/JPL's flight framework replaced XML with a separate modelling language ([guide](https://nasa.github.io/fpp/fpp-users-guide.html)). I found no published rationale for rejecting Python. Coverage of other Python-embedded system-configuration DSLs (ROS 2 launch files, Amaranth, Pulumi) is a gap here.

## 3. Question 1: expressing systems concepts in valid Python

### 3.1 Forms in use

**Ownership and borrows**
```python
# Guppy: borrow by default, `@ owned` takes ownership
def teleport(src: qubit @ owned, tgt: qubit) -> None: ...
```
Source: [Guppy README](https://github.com/quantinuum/guppylang).

**Mutable parameters**
```python
# LPython
def reserve(a: InOut[list[i32]], b: i32):
    a.append(b)
```
Source: [`integration_tests/func_01.py`](https://github.com/lcompilers/lpython/blob/main/integration_tests/func_01.py).

**Value structs and generics**
```python
# SPy
@struct
class Point:
    x: int
    y: int

@struct
class MyNamedList[T]:
    name: str
    data: list[T]
```
Source: [memory doc](https://github.com/spylang/spy/blob/main/docs/src/explanation/low-level-memory.md), [generics how-to](https://github.com/spylang/spy/blob/main/docs/src/howto/generics.md).

**Const generics**
```python
# Guppy: value parameter in PEP 695 brackets
def apply_dagger[n: nat](qs: array[qubit, n]) -> None: ...
```
Source: [`test_modifier_py312.py`](https://github.com/quantinuum/guppylang/blob/main/tests/integration/test_modifier_py312.py). Codon uses `n: Literal[int]` parameters; PythoC uses `array[T, N]`.

**Extern functions**
```python
# Codon, valid Python form
@C
@pure
def abs(value: i32) -> i32:
    pass

# Guppy, methods of a WASM module
@wasm_module(wasm_file)
class MyWasm:
    @wasm
    def add(self: "MyWasm", x: int, y: int) -> int: ...
```
Source: [Codon C++ docs](https://github.com/exaloop/codon/blob/develop/docs/integrations/cpp/cpp-from-codon.md), [`test_wasm.py`](https://github.com/quantinuum/guppylang/blob/main/tests/integration/test_wasm.py).

**Pointers and unsafe**
```python
# SPy: raw operations live in an `unsafe` module
from unsafe import raw_ptr, raw_alloc
p1: raw_ptr[Point] = raw_alloc[Point](1)
p1.x = 1
```

**Linear resources**
```python
# PythoC
def lmalloc(size: i32) -> struct[ptr[i8], linear]:
    return malloc(size), linear()
```

### 3.2 Which modern syntax covers what

| Need | Python spelling | Works with today's tools? |
|---|---|---|
| C struct | `@struct class P:` plus `@dataclass_transform` (PEP 681) | Yes; ty accepted the synthesised constructor [M] |
| Fixed-width ints | `x: u8` | Parses; checkers do not range-check `u8 = 300` if `u8` aliases `int` [M] |
| Own / mut / ref | `Own[T]`, `Mut[T]`, `Ref[T]` as PEP 695 aliases, or `Annotated[T, Own]` | Yes, but checkers see plain `T` [M] |
| Same, shorter | `T @ own` | Parses and runs; ty and mypy reject it today [M] |
| Generics | `def f[T](...)`, `class C[T]` | Yes |
| Const generics | `class Mat[R: int, C: int]`, `Mat[3, 4]` | Parses; checkers read `R` as a type and demand `Literal[3]` [M] |
| Arithmetic on const parameters | `Mat[R + 1, 4]` | Parses; checkers reject [M] |
| Extern | `@extern("C") def f(x: i32) -> i32: ...` | Parses; ty and mypy flag the empty body [M] |
| Unsafe region | `with unsafe:` | Yes |
| Immutable local | `x: Final = 1` | Yes |
| Tagged unions | `type R = Ok \| Err` plus `match` | Yes |
| Explicit move | `move(x)` | Yes, as a call |
| Compile-time templates | t-strings (PEP 750, 3.14) | Yes |

**PEP 649/749** (final, 3.14) matter most. Annotations are not evaluated at definition time, so names and expressions with no runtime meaning are harmless until something inspects them. I confirmed `def g[N: int](n: N + 1)` defines cleanly on 3.14 and only fails when `__annotations__` is read [M].

**Watch PEP 835** (draft, June 2026, for 3.16): it proposes `T @ M` as shorthand for `Annotated[T, M]` ([PEP](https://peps.python.org/pep-0835/)). If accepted, `buf: Buffer @ own` becomes standard Python that checkers understand. Guppy already uses this spelling. **PEP 849** (draft, Sept 2026) would allow any expression in annotations ([PEP](https://peps.python.org/pep-0849/)). Both are drafts; do not depend on them.

### 3.3 What needs new syntax

Confirmed as CPython 3.14 syntax errors [M]: `let x = 1`, `f(a^)`, `def f(mut a: T)`, `x = &a`, `struct P:`, `unsafe:`, `def f() raises -> int`, `where` clauses, typed lambda parameters, postfix `?`.

Each has a workable substitute except these [I]:
- **Anonymous multi-statement closures.** Use a nested `def`.
- **Declaring versus reassigning a local.** Python cannot distinguish them without an annotation. SPy and Mojo both ended up adding `var`. We can require an annotation for reassignable locals, or make rebinding a different type an error.
- **Postfix error propagation.** `x = try_(f())` works but is clumsy; exceptions with inferred `raises` sets avoid the need.
- **References inside expressions** (`&mut a.b`). Inferable from the callee's signature, at the cost of an invisible mutation at the call site.

## 4. Question 2: what breaking syntax costs

| Cost | Evidence |
|---|---|
| Formatter | Mojo maintains [`mblack`](https://github.com/modular/modular/tree/main/Mojo/tools/mblack), an in-tree fork of Black with its own lib2to3 grammar: ~27k lines of Python [M]. |
| Parser workaround | SPy added only `var` and `const`. It needs [`magic_py_parse.py`](https://github.com/spylang/spy/blob/main/spy/magic_py_parse.py), which opens "This is a hack": it rewrites `var x` to one identifier containing U+00B7, parses, then undoes it. `spy format` repeats the trick around ruff. |
| Own grammar | Codon keeps an 888-line PEG grammar plus generated-tree code [M]. |
| LSP | Mojo ships its own server (~5k lines on top of its parser) and VS Code extension [M]. The [roadmap](https://mojolang.org/docs/roadmap/) still marks both in progress. |
| Existing tools | ruff 0.17.8 reports 10 syntax errors on a 7-line Mojo file and cannot format it; two for SPy's `var`/`const`; two for Codon's `from C import` [M]. |
| LLM generation | See below. |
| CPython tests | Lost entirely. mypyc, LPython and Cython keep it. SPy replaces it with its own interpreter. |

**LLM evidence**
- On HumanEval-Mojo (Oct 2024), GPT-4o scored 25.5% pass@1 and Claude 3.5 Sonnet 39.8%. One failure was plain Python returned for a Mojo request ([MojoBench](https://arxiv.org/abs/2410.17736)).
- On Gleam and MoonBit (June 2026 paper), the best model reached 1% on the hardest benchmark without help ([paper](https://arxiv.org/abs/2606.16827)).
- Modular ships an [800-line skill](https://github.com/modular/skills/blob/main/mojo-syntax/SKILL.md) as a "correction layer" because "pretrained models generate obsolete syntax".

**Limits of this evidence.** These studies compare whole languages, not syntax alone, and the Mojo figures use 2024 models. No study I found isolates "Python grammar, different semantics". Our risk is different: models will write plausible Python that breaks our ownership and numeric rules, so diagnostics matter more. [I]

**Compatibility is not free either.** Strict-syntax projects still need a runtime shim for CPython (LPython 772 lines, Cython 1,172 lines) and checkers will not know our rules. If ty is reused as a library, it needs changes for const generics, bare int type arguments, extern bodies and `@` markers. [M/I]

## 5. My experiments

ruff 0.17.8, ty 1.5.0, mypy 2.5.0, CPython 3.14. Scratch files, not kept as artefacts.
- A dialect-style file with `@struct`, `Mut[T]`, `Own[T]`, `Ref[Array[T, N]]`, `u8` and `@extern("C")` parsed in all tools and ran under CPython 3.14 with exit code 0.
- That run also accepted `x: u8 = 300` and calling `eat(s)` twice on an owned value. **CPython can test logic; it cannot test ownership or overflow.**
- `Array[f64, 3]` was rejected by ty and mypy, which suggest `Literal[3]`.
- `Qubit @ owned` was rejected by ty and mypy as an invalid type form, though it runs.

## 6. Question 3: "looks like Python but behaves differently"

Modular calls this "the most confusing part" of embedded DSLs ([2025-03-26](https://www.modular.com/blog/democratizing-ai-compute-part-7-what-about-triton-and-python-edsls)).

**Divergences that hurt, roughly worst first** [ranking is I]
1. **Silent aliasing changes.** `b = a; b.x = 9` changes `a` in Python but not for value structs. SPy and Codon avoid the trap by making value structs immutable. Mojo requires `.copy()` or `^` for non-trivial types.
2. **Silent integer wrap.** Codon, mypyc native ints, RPython and Static Python all differ from Python here.
3. **Reads of unassigned variables.** Numba gives zero; Warp gives undefined behaviour.
4. **Division, modulo and rounding.** Warp follows C++. Mojo's `/` truncates ints but folds `7 / 2` to 3.5 for literals ([tips](https://github.com/modular/modular/blob/main/Mojo/docs/site/manual/python-to-mojo.mdx)). Codon keeps Python's rule by default.
5. **String model.** Codon's ASCII strings drew complaints until v0.20.
6. **Compile-time versus runtime confusion.** In NVIDIA's CuTe DSL, appending to a list in a runtime loop appends once, at compile time ([limitations](https://docs.nvidia.com/cutlass/media/docs/pythonDSL/limitations.html)).
7. **Loud rejections** (no `eval`, no monkey patching, no heterogeneous lists). Annoying but safe.

**Mitigations that work**
- Turn silent differences into compile errors. Mojo now rejects `x[-1]`; Starlark rejects implicit concatenation.
- Keep Python's meaning for an operator or do not offer it.
- Rename types whose behaviour differs (`i32`, not `int`).
- Publish one exact differences page (mypyc, Warp, Monty).
- Use a different file extension (SPy, Mojo).
- Test interpreter and compiler against each other (SPy).
- State plainly that it is not Python. Mojo and Codon both paid reputationally for ambiguity.

**Proposed rules for us** [I]
- No bare `int` in struct fields. Decide whether `int` means `i64` or is an error elsewhere.
- Overflow traps by default; wrapping is an explicit method.
- `//` and `%` keep Python's floor semantics; `/` on ints is an error.
- Assigning a non-copyable struct moves it, and later use is an error. Copyable structs are immutable or require `.copy()`.
- Reading a possibly unassigned variable is a compile error.
- Adopt Starlark's literal rules: no implicit concatenation, no duplicate keys, strings not iterable.

## 7. Question 4: stdlib strategies

| Strategy | Example | Size [M] | Outcome |
|---|---|---|---|
| Almost none; host injects functions | Starlark | Small spec | Stable for years, several implementations |
| Small, gap-driven, own names | mypyc `librt` | 6 modules | Contained by an explicit non-goal |
| Small, in the language, Python names | SPy | ~4k lines | Contained so far; the roadmap adds `socket`, `json`, `argparse`, `datetime` |
| Own systems library | Mojo | ~129k lines | Large, funded team, heavy renaming churn |
| Partial reimplementation | Shed Skin | ~62k lines without vendored Boost, 36 modules | Library dwarfs the compiler |
| Python's stdlib plus NumPy | Codon | ~99k lines | Still incomplete |
| Exact CPython parity | Monty | ~34k modules, ~68k types | High ongoing cost; new modules need prior agreement |
| Use CPython's | mypyc, Cython, Static Python | None | Requires CPython and its memory model, which our goals exclude |

**Pattern [I].** Size follows the promise. "It behaves like Python's `json`" commits a project to Python's whole behaviour. "It is our `json`" does not. Libraries stayed small when a written non-goal existed or the host supplied capabilities.

**Suggested scope [I]**
- Core: fixed-width ints, floats, `bool`, `str` view and owned string, `Array[T, N]`, slice, `list`, `dict`, `Option`, `Result`.
- Modules: `math`, `mem`, `fmt`, and a `units`/`time` module for metor.
- Everything else (files, network, JSON, regex) through Rust FFI crates or host-supplied functions.
- Offer `math` under Python's name because its behaviour can match. Avoid `os`, `sys`, `re`, `datetime`, `threading` and `asyncio`.
- Ship a CPython shim package for the core types so logic tests can run under Python.

## 8. Gaps and weak evidence

- Python-embedded system-configuration DSLs other than Starlark are thinly covered.
- No controlled study isolates the cost of syntax changes. Section 4 is project artefacts plus LLM benchmarks.
- User complaints come largely from Hacker News and forums, which are not representative.
- Line counts are raw; some directories may include vendored or generated code.
- Compile-time speed of these projects was not measured.
- Guppy is the only strict-syntax project here with enforced borrow rules, and its domain is narrow.
