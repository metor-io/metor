# Memory-safety models for the Python-syntax dialect

2026-12-24. Labels: **[S]** sourced, **[M]** measured here, **[I]** my inference or design proposal.

## 1. Recommendation

Adopt **model A**: single ownership, borrows that cannot be stored, and generational handles for stored references.

- Parameters are read-only borrows by default. `Mut[T]` is an exclusive borrow. `Own[T]` takes ownership.
- A borrow may live in a local or be returned as a view of an argument. It may never enter a dataclass field, a container, or an escaping closure.
- Anything that must be stored and may alias or cycle goes in a fixed-capacity `Pool[T]`, referenced by a copyable `Handle[T]`.
- **Every accepted program should behave as it does under CPython.** So `b = a` on a mutable struct is a move and never a silent copy. I call this the erasure rule.

The model needs no lifetime annotations. Its main cost is that view-carrying structs (parsers, zero-copy messages) cannot be written on day one. Section 5 argues that case and gives a non-breaking way out.

Ranking: **A, then B (inferred origins, Mojo/Rust style), then D (elided reference counting), then C (generational references everywhere)**.

## 2. What prior art shows

| System | What it does | Lesson |
|---|---|---|
| Rust NLL / Polonius | Region inference over MIR. Polonius alpha averages +1.4% compile time on 20,000 crates, 2.5x on the worst functions [S1]. As of 16 Dec 2026 a stabilization PR was planned but not opened [S1]. | Precise, but soundness bugs were still being found this year in NLL as well as Polonius [S1]. |
| Mojo | `imm` (default), `mut`, `var`, `ref`, `out`, `deinit`. No call-site marker for `mut`. Values die at last use [S2, S4]. A `ref` result **must** carry an origin specifier [S3]. | The closest Python-syntax relative. Origins return as soon as references are returned or stored. |
| Hylo | Second-class references. `subscript` yields a projection instead of returning one [S5]. README: under active development; site: not ready for use [S6]. | The purest form of A. Its projections are coroutines. |
| Swift | `borrowing`/`consuming`, `~Copyable`, then `~Escapable` (6.2) so `Span` and iterators can hold pointers without escaping [S7, S8]. | Started with `inout` only and later needed non-escaping view types. |
| Vale | Generational references: 10.84% overhead against 25.29% for naive RC, on one terrain benchmark, compared with Vale's own unsafe mode [S9]. Regions removed the checks in one prototype program [S10]. | **Archived.** Successor Valen uses group borrowing, and its generational references are "temporarily disabled" [S11, S12]. |
| Group borrowing | Allows mutable aliases and invalidates only references into contents that may be destroyed [S13]. | Promising, but the author called it "all theoretical" in Aug 2025; Valen is still experimental. |
| Austral | Linear types, borrows with explicit regions. The checker is 778 lines of OCaml [M]; its author says about 700 [S14]. | A linear checker with lexical borrows is tiny. |
| Inko | Single ownership. Borrows are counted and dropping a borrowed value panics [S15]. | Failure is deterministic for a given input, but it is still a runtime failure. |
| Lobster | Ownership analysis removes about 95% of RC operations; two source changes were needed across dozens of programs [S16]. | Best annotation-free result. The analysis is interwoven with type checking and specializes functions by ownership. |
| Koka / Perceus (Lean uses related reuse) | Precise RC with in-place reuse. Within 10% of C++ `std::map` on one tree benchmark; more than 2x slower without the optimizations [S17]. | Fits immutable data. Benefit drops when data is shared. |
| Cyclone | Region types for C. About 8% of ported code changed, 6% of those changes being region annotations; up to 3x slower on compute-bound code [S18]. | Defaults and inference hide most regions, though not in libraries. |
| June | Groups allocations by lifetime (local, parameter, return) [S19]. The checker is 837 lines [M]. Archived June 2024 after losing funding [S20]. | Simple and Python-like, but memory grows until the group dies. |
| Zest | Tried second-class references. The April 2026 demo allows references in tuples and returns, checked by stack-held counts [S21]. | Direct evidence of pressure to relax pure second-class rules. |
| Verona / Pyrona | Region ownership for Python, enforced by *dynamic* checks. The team judged Rust's model too restrictive for existing Python code [S22]. | That constraint does not bind us: we have no legacy code to accept. |
| `slotmap` | Versioned keys, 4 bytes per slot. Versions wrap after 2^31 reuses of a slot; still memory-safe [S23]. | A stale handle is a logic error and never memory corruption. |

Graydon Hoare wanted `&` to be a "second-class parameter-passing mode" and calls that "the sweet spot". He also says what pushed Rust off it: "exterior iterators and library-provided containers" [S24].

## 3. Measurements made for this report

**Handle dereference [M]**, Ryzen AI Max+ 395, rustc 1.98 release, 64-byte nodes, best of 15 runs, two passes. One microbenchmark on one CPU, not a workload.

| Access pattern | Nodes | Raw | Bounds check | Bounds + generation |
|---|---|---|---|---|
| Scan through handles | 256 | 0.29-0.31 ns | 0.35 | 0.39 |
| Scan through handles | 65,536 | 0.45 | 0.47-0.48 | 0.82-0.83 |
| Scan through handles | 4M | 3.1-3.2 | 3.9-4.0 | 6.4-6.5 |
| Pointer chase | 256 | 1.17 | 1.16-1.17 | 1.26-1.27 |
| Pointer chase | 4M | 156-157 | 155-160 | 159 |

The 65,536-node chase was too noisy to use. In cache, a check costs under 0.4 ns. On a large random scan it doubled the time. I did not measure WASM or aarch64.

**Borrow-check share of rustc [M]**, `-Ztime-passes`, dev profile, leaf crate only, one run each. The pass may also include MIR construction it triggers, so treat these as upper bounds.

| Crate | Lines | `MIR_borrow_checking` | Total | Share |
|---|---|---|---|---|
| `metor-expr` | 13,678 | 0.290 s | 1.310 s | 22% |
| `metor-fsw-3-ring` | 3,973 | 0.031 s | 0.231 s | 13% |

**Checker sizes [M]**, lines including comments:

| Implementation | Lines |
|---|---|
| Austral `LinearityCheck.ml` | 778 |
| June `lifetime_checker.rs` | 837 |
| Hylo ownership + lifetime + borrow-closing passes | 944 |
| Inko `refs.rs` + `escape.rs` | 1,527 |
| Valen `borrow_checker/` | 4,076 |
| rustc `rustc_borrowck` | 37,155 (14,993 of them diagnostics) |

**Tooling [M].** With `type Mut[T] = Annotated[T, "mut"]`, stock **ty 1.5.0** sees through the marker: attribute access works and wrong argument types are reported. Model A's sample passes `ty check` cleanly and runs on CPython 3.14. Model B's `RefMut[T, O]` classes are opaque to ty: it reports missing attributes and "not iterable".

## 4. Candidate models

All samples parse under Python 3.14.6 [M]. They cover: (1) mutating an argument, (2) returning a view, (3) storing a reference, (4) cycles, (5) iterating while mutating, (6) a buffer to Rust and back.

### Model A: borrows you cannot store, plus handles

**Rules a user learns [I].** Every mutable object has one owner. Passing it to a function lends it: read-only unless the parameter says `Mut`, for good if it says `Own`. While something is lent for writing, nobody else may touch it; while lent for reading, nobody may change it. A local such as `x = xs[i]` is a loan that ends at its last use. Loans cannot be saved in objects. To remember something, put it in a `Pool` and save its `Handle`; looking it up can give `None`.

```python
from dataclasses import dataclass, field
from dialect import Handle, Mut, Own, Pool, Ref, retain


@dataclass
class Imu:
    rate: float
    bias: float


# 1. mutate a struct passed in
def zero(imu: Mut[Imu]) -> None:
    imu.bias += imu.rate
    imu.rate = 0.0


# 2. return a view into a list
def worst(xs: list[Imu]) -> Ref[Imu]:
    best = 0
    for i in range(len(xs)):
        if xs[i].rate > xs[best].rate:
            best = i
    return xs[best]


# 3 + 4. stored references and cycles: handles, never borrows
@dataclass
class Node:
    value: float
    watchers: list[Handle["Node"]] = field(default_factory=list)


def publish(nodes: Mut[Pool[Node]], src: Handle[Node], value: float) -> None:
    node = nodes.get_mut(src)
    if node is None:
        return
    node.value = value
    for i in range(len(node.watchers)):
        node = nodes.get(src)
        if node is None:
            return
        h = node.watchers[i]  # handles are plain values: this is a copy
        target = nodes.get_mut(h)  # `node` is dead here, so this is allowed
        if target is not None:
            target.value += value


# 5. iterate while mutating: elements yes, the container no
def decay(xs: Mut[list[Imu]]) -> None:
    for x in xs:
        x.rate *= 0.5
        # xs.append(x)      error: `xs` is borrowed by the loop
    retain(xs, lambda x: x.rate > 0.1)


# 6. move a buffer to Rust and back (stands in for an extern "C" import)
def rust_scale(buf: Own[list[float]], k: float) -> list[float]:
    for i in range(len(buf)):
        buf[i] *= k
    return buf


def main() -> None:
    a = Imu(3.0, 0.0)
    zero(a)
    assert (a.rate, a.bias) == (0.0, 3.0)
    b = a  # move: `a` is dead from here
    b.rate = 1.0
    xs = [b, Imu(7.0, 0.0), Imu(0.1, 0.0)]
    w = worst(xs)
    assert w.rate == 7.0  # read-only: `worst` took `xs` read-only
    xs[1].rate = 8.0
    decay(xs)
    assert [x.rate for x in xs] == [0.5, 4.0]
    nodes: Pool[Node] = Pool(4)
    n, m = nodes.insert(Node(1.0)), nodes.insert(Node(2.0))
    assert n is not None and m is not None
    nn = nodes.get_mut(n)
    assert nn is not None
    nn.watchers.append(m)
    mm = nodes.get_mut(m)
    assert mm is not None
    mm.watchers.append(n)
    publish(nodes, n, 5.0)
    mm = nodes.get(m)
    assert mm is not None and mm.value == 7.0
    _ = nodes.remove(m)
    assert nodes.get(m) is None
    buf = [1.0, 2.0]
    buf = rust_scale(buf, 2.0)
    assert buf == [2.0, 4.0]


main()
print("model A samples ok")
```

`dialect.py` is a 47-line CPython shim. The compiler would supply these names itself.

**Details that make it work [I]**

| Construct | Rule | Why it matches CPython |
|---|---|---|
| `b = a`, mutable struct | Move. Using `a` later is an error that suggests `b` or `copy(a)`. | `a` cannot be observed afterwards. |
| `b = a`, scalar or `frozen=True` dataclass | Copy | Aliasing immutable data is unobservable once `is` is banned. |
| `x = xs[i]`, `x = a.inner` | Loan of that place, as mutable as its source | `x` is an alias in CPython too. |
| `xs[i] = p`, `xs.append(p)`, `a.f = p` | Moves `p` in | As for `b = a`. |
| `xs[1:3]` | **Read-only** view | CPython copies. The loan blocks writes, so the difference cannot be seen. |
| Mutable slice | Explicit call, e.g. `view_mut(xs, 1, 3)` | Plain slice syntax would silently differ from CPython. |
| `for x in xs` | Lends `xs` for the loop | Elements can change; the container cannot. |

**Returned views without annotations [I].** A `Ref[T]` result is treated as borrowing from *every* borrowed argument. The callee is checked to return only something derived from its parameters. This is sound and needs no lifetime names. The price is false conflicts when a function takes two borrows and returns a view of one.

- **Annotation burden:** markers only on parameters that mutate or consume, and on functions returning views. No lifetime names, no call-site markers. Use PEP 695 aliases over `Annotated`, not decorators, because the convention belongs to a parameter.
- **Python expectations broken:** `b = a; b.x = 1; print(a.x)` is a compile error. This is noticeable but never silently wrong. Other casualties: `xs[i], xs[j] = xs[j], xs[i]` on mutable elements needs `swap(xs, i, j)`; moving out of a field needs `take`/`replace`; mutable globals are banned.
- **Machinery:** a typed CFG IR, liveness for loan ends, one forward dataflow over (moved, loans), and place-overlap tests on field paths. No region variables. The checker is per-function and uses only callee signatures, so it can run in parallel and be cached. Estimate: **1,500-3,000 lines of Rust** with diagnostics, plus about 500 for `Pool`. The table in section 3 supports the order of magnitude.
- **Compile cost:** no direct measurement. I expect it to be well below rustc's share, because there is no region inference.
- **Runtime cost:** none for borrows. One check per handle lookup, then the resulting loan is free to use.
- **Failure mode:** static error for borrows. `None` for a stale handle, or a trap if the user writes `pool[h]`. Forgotten pool entries are a bounded leak that ends as "pool full".
- **Refinements:** the best fit; see section 6.

### Model B: first-class borrows with inferred origins

**Rules.** As A, but borrows can be stored. A type that holds a borrow has an origin parameter, and the holder cannot outlive or conflict with the origin.

```python
from dataclasses import dataclass


class Origin: ...


class Ref[T, O: Origin]: ...


class RefMut[T, O: Origin]: ...


@dataclass
class Imu:
    rate: float


def zero[O: Origin](imu: RefMut[Imu, O]) -> None:
    imu.rate = 0.0


def worst[O: Origin](xs: Ref[list[Imu], O]) -> Ref[Imu, O]: ...


@dataclass
class Cursor[O: Origin]:
    src: Ref[bytes, O]
    pos: int


def next_byte[O: Origin, S: Origin](c: RefMut[Cursor[O], S]) -> int | None: ...


@dataclass
class Node:
    value: float
    watchers: list[int]  # cycles still need indices or handles


def decay[O: Origin](xs: RefMut[list[Imu], O]) -> None:
    for x in xs:
        x.rate *= 0.5
        # xs.append(...)    error: `xs` is mutably borrowed by the loop


def rust_scale(buf: list[float], k: float) -> list[float]: ...
```

- **Annotation burden:** low in leaf code, high in library code. PEP 695 parameters parse, but origins spread through every type containing a view. Mojo, with inference, still requires a specifier on `ref` results [S3].
- **Python expectations broken:** the same as A.
- **Machinery:** A's plus origin inference, subtyping or outlives constraints, variance, and origin-generic structs. Estimate **5,000-10,000 lines [I]**. Valen's partial checker is 4,076 and rustc's is 37,155.
- **Cost:** no runtime checks for borrows. The extra compile-time work is what A avoids.
- **Failure mode:** static error. Cycles still need handles, so B adds to A's design and does not replace it.
- **FFI:** the most faithful mapping of `&'a T`, including Rust structs with lifetimes.

### Model C: generational references everywhere (Vale style)

**Rules.** Every object has one owner. Any other reference may be stored anywhere. Each use checks that the target is still alive and traps if not.

```python
from dataclasses import dataclass, field
from typing import Annotated

type Weak[T] = Annotated[T, "generational"]


@dataclass
class Imu:
    rate: float


def zero(imu: Weak[Imu]) -> None:
    imu.rate = 0.0  # generation check, then store


def worst(xs: Weak[list[Imu]]) -> Weak[Imu]:
    return max(xs, key=lambda x: x.rate)


@dataclass
class Controller:
    imu: Weak[Imu]  # any reference can be stored


@dataclass
class Node:
    value: float
    watchers: list[Weak["Node"]] = field(default_factory=list)


def publish(node: Weak[Node], value: float) -> None:
    node.value = value
    for w in node.watchers:
        w.value += value  # traps if `w` was destroyed


def decay(xs: Weak[list[Imu]]) -> None:
    for x in xs:
        x.rate *= 0.5
        xs.append(Imu(0.0))  # accepted; must trap or re-check on every step


def rust_scale(buf: list[float], k: float) -> list[float]: ...
```

- **Annotation burden:** near zero.
- **Python expectations broken:** few. `b = a` can yield a weak alias, but the program traps if the owner dies first.
- **Machinery:** small static part. The effort moves to check elimination, which needed Vale's regions and years of work.
- **Runtime cost:** 10.84% on one benchmark before regions [S9].
- **Failure mode:** trap at any dereference. In metor-fsw-3 a panic or WASM trap ends that system and the rest keep running [S25], so a trap is contained but costs you the system.
- **Decisive problems for this project:**
  - Every target needs a generation next to it. That conflicts with C layout and with memory handed over by Rust.
  - A check may read the generation of memory that was already freed. The authors expect LLVM could treat that as undefined behaviour [S10]. They also note that WASM has no virtual memory, so freed pages cannot go back to the OS and fragmentation can be worse [S26]. A typed `Pool` avoids the first problem and bounds the second.
  - Aliased mutation gives no data-race freedom and weak refinements.

Inko's variant counts borrows and panics on drop instead. It has the same layout problem but fails at a more predictable place.

### Model D: reference counting with compile-time elision (Lobster / Perceus)

**Rules.** Write Python. Objects are shared and counted, and the compiler removes most counting.

```python
from dataclasses import dataclass, field


@dataclass
class Imu:
    rate: float


def zero(imu: Imu) -> None:
    imu.rate = 0.0


def worst(xs: list[Imu]) -> Imu:
    return max(xs, key=lambda x: x.rate)  # +1 reference count


@dataclass
class Controller:
    imu: Imu  # shared, counted


@dataclass
class Node:
    value: float
    watchers: list["Node"] = field(default_factory=list)  # a cycle leaks


def decay(xs: list[Imu]) -> None:
    for x in xs:
        x.rate *= 0.5
        xs.append(x)  # accepted, as in Python


def rust_scale(buf: list[float], k: float) -> list[float]: ...
```

- **Annotation burden:** none. **Python expectations broken:** none; `b = a; b.x = 1` aliases exactly as in Python. This is D's real advantage.
- **Machinery:** Lobster interleaves the analysis with type checking and specializes functions by ownership [S16], which works against a small compiler and fast builds [I].
- **Runtime cost:** hard to predict from source. Atomic counts are reported to slow programs by up to 50% [S17]. Dropping one reference can free a whole graph at an arbitrary point.
- **Failure mode:** cycles leak silently. That is poor for long-running flight software.
- **FFI:** objects need a count header, so C-layout structs become a second kind of type. Passing `&mut T` to Rust needs a runtime uniqueness check.

### Comparison

| | A: borrows + handles | B: origins | C: generational | D: elided RC |
|---|---|---|---|---|
| Lifetime annotations | None | In libraries | None | None |
| `b = a; b.x = 1`, then read `a` | Static error | Static error | Works | Works |
| Failure mode | Static error / `None` | Static error | Trap | Leak |
| C layout unchanged | Yes | Yes | No | No |
| Predictable latency | Yes | Yes | Mostly | No |
| Checker size [I] | 1.5-3k | 5-10k | ~1k + optimizer | 2-4k, entangled |
| Refinement-ready | Yes | Yes | Weak | Frozen data only |

A sibling option, **arenas** (June, Cyclone), is not a good base because memory grows until the group dies. A per-cycle scratch arena (`with scratch(4096) as tmp:`) fits inside A: its allocations are loans tied to the block.

### Rust FFI, threads, async, WASM under model A [I unless marked]

| Dialect | Rust | Notes |
|---|---|---|
| `x: T` | `&T` | Same `repr(C)` layout. |
| `x: Mut[T]` | `&mut T` | Exclusivity is proved at the call site, which is what `noalias` needs. |
| `xs: Slice[T]` | pointer + length, rebuilt as `&[T]` | Empty slices need a non-null, aligned pointer. |
| `x: Own[Box[T]]` | `Box<T>` | Must be freed by the allocator that made it. |
| `x: Own[Buffer[T]]` | `{ptr, len, cap, drop_fn}` | The drop function travels with the buffer. I compiled and tested this shape [M]. |
| `-> Ref[T] \| None` | `Option<&T>` | Null means `None`. |
| `Handle[T]` | `#[repr(C)] struct {u32, u32}` | Can cross any boundary, including shared memory. |

- **What cannot be checked:** Rust code that keeps a pointer after returning, invalid `bool`/enum bit patterns, and Rust callers passing aliased `&mut`. Generate both sides' signatures from one definition to reduce mistakes.
- **Threads:** stored data never contains a borrow, so any owned dialect value can move to another thread. Only opaque Rust types need a `Send` flag. Scoped threads can come later.
- **Async:** a borrow may cross an `await` only when the callee is awaited in place. Spawned tasks take owned values and handles. Completion-based I/O must take `Own` buffers and return them: dropping a future does not cancel the kernel's write [S27].
- **WASM:** the static rules need nothing from the target. A pool check is an ordinary compare on in-bounds memory. If host and guest have separate memories, borrows across that boundary become copies. `memory.grow` invalidates host-side views.

## 5. Do second-class borrows plus handles give most of the benefit?

**Yes for this language, provided views can be returned.** The purest version, with parameters only, is too weak: `ring.latest()`, slicing and `pool.get()` all return views. Allowing locals and returned views adds one loan set per local and no annotations.

### For

- Most Rust references are function arguments, and references in structs are rare, by Borretti's estimate from reading large codebases [S14b]. That is an informed opinion and not a count.
- Borrow checking becomes local. There are no outlives constraints to infer or explain.
- Existing metor systems already look like this: `state: &mut S`, `&mut Input<T>`, `&mut Output<T>`, with records borrowed from a ring for one call [S25].
- Handles are plain data. They can be logged, serialized, replayed and sent over FFI. Pointers cannot.
- Fixed pools match the project rule that allocation happens only at initialization [S25].

### Against

1. **View-carrying structs are impossible.** A lexer holding its source, a decoded message pointing into a packet, or a result with two slices must store offsets and re-slice. This is the biggest loss for telemetry parsing.
2. **History points the other way.** Rust dropped second-class `&`, Swift added `~Escapable`, and Zest moved to allow references in tuples and returns. Expect the same pressure.
3. **Handles spread the pool.** Every function that follows a handle needs the pool, often as `Mut`. Changing two nodes at once needs `get2_mut` or copying. The `publish` sample looks up `src` on every iteration for this reason.
4. **Handles move errors to runtime.** A stale handle is `None`, which someone must handle. A borrow checker would have rejected some of those programs.
5. **Generics get a seam.** `list[Ref[T]]` is illegal while `Ref[T] | None` must be legal. The compiler needs a "may not be stored" property on types, as Swift found.
6. **The all-arguments rule over-rejects** for functions such as `find(haystack, needle) -> Ref[T]`, where `needle` stays borrowed for no reason.

### Iterators, closures and slices

| Feature | What works | What breaks |
|---|---|---|
| Iterators | `for` over containers. Generators with `yield`, whose frame is itself a loan and lives on the stack. `zip`/`enumerate`/`map` as generators. | Storing an iterator in a struct. Pulling from it across calls. |
| Closures | Non-escaping lambdas passed to calls (`retain`, `sort(key=...)`) may capture loans. | Stored callbacks may capture only owned values, copies and handles. `bus.on(self.handle)` becomes a function plus a handle. |
| Slices | Pass, return, sub-slice, iterate. | Storing in a field or list. Two mutable slices need `split_at`. |

### The way out

If point 1 hurts, add **`@view` dataclasses**: structs that may hold loans and are themselves loans. A view's loan set is the union of its constructor arguments' loan sets, so no lifetime parameter appears. This accepts more programs and rejects none, so it is not a breaking change. It covers lexers, cursors and zero-copy messages. If that is still too weak, named origins can be added the same way, which arrives at model B.

## 6. Refinement types later

Flux relies on Rust's aliasing guarantees. Exclusive ownership lets it change a variable's refined type after a write ("strong update"). Through `&mut T` it may only preserve `T`'s invariant ("weak update"), and a separate strong reference carries a changed type back to the caller [S28].

For refinements to be sound here [I]:

1. Predicates mention only immutable values, or places with no live mutable alias.
2. A `Mut[T]` callee must restore `T`'s refinement on return. A later `ensures` form can describe changes.
3. Data reached through a handle carries only its type's invariant. "Handle `h` is live" is forgotten after any call that takes `Mut[Pool]`.
4. Predicates are pure and total, and integer semantics (wrap or trap) are fixed before any solver sees them.
5. Values arriving from Rust or a ring are validated or explicitly trusted.
6. No unchecked escape hatch creates mutable aliases.

Model A meets 1, 2, 3 and 6 by construction. Decision 4 should be made on day one even though refinements come later. Liquid Haskell mostly avoids aliasing because its data is pure; its known hazard is laziness, which we do not have [I].

## 7. Day-one subset and what can wait

**Day one**

- Mutable dataclasses move; scalars and frozen dataclasses copy. `copy(x)` is explicit.
- Default borrow, `Mut[T]`, `Own[T]`, and `Ref[T]`/`Mut[T]` results tied to all borrowed arguments.
- Loans end at last use. Destructors run at end of scope, in reverse order.
- Field-path disjointness: `f(a.x, a.y)` is fine. `xs[i]` and `xs[j]` always conflict.
- `Pool[T]` with capacity fixed at construction, `Handle[T]` as two `u32`s, `get`/`get_mut`/`remove`. Retire a slot when its generation runs out. Use counters and not random generations, so replay stays deterministic.
- Read-only slices, built-in `for` loops, non-escaping lambdas.
- FFI: `&T`, `&mut T`, slices and owned buffers.
- No mutable globals, no `is` on structs, no storing loans.

**Can be added without breaking programs**

- User generators, `@view` structs, named origins
- Disjoint index borrows, `split_at`, `get2_mut`
- Scoped threads, scratch arenas, a shared `Rc`-like type
- Refinements and `ensures` clauses

**Must be decided now, because changing them later breaks code**

| Decision | Proposal |
|---|---|
| Meaning of `b = a` for mutable structs | Move, never copy |
| Default parameter convention | Read-only borrow |
| Slice syntax | Read-only view |
| Destructor timing | End of scope (Mojo chose last use) |
| Default result origin | All borrowed arguments |
| Integer overflow | Pick wrap or trap |
| Pool lookup | `get` returns `None`; `pool[h]` traps |

## 8. Open risks

- No prototype checker was built. The line estimates rest on other projects.
- The view-struct gap should be tested first: port one real telemetry parser and one metor system to paper samples before committing.
- The erasure rule has known exceptions: fixed-width integers, destructor timing and trap behaviour.
- Error messages decide whether this feels like Python. "`a` was moved into `b` on line 12; use `b` or `copy(a)`" matters more than checker precision.

## Sources

- S1 Polonius goal tracker, updates of Jul and Dec 2026: https://github.com/rust-lang/rust-project-goals/issues/118
- S2 Mojo ownership (1.3.0): https://docs.modular.com/mojo/manual/values/ownership
- S3 Mojo lifetimes and origins: https://docs.modular.com/mojo/manual/values/lifetimes
- S4 Mojo destruction: https://docs.modular.com/mojo/manual/lifecycle/death
- S5 Hylo subscripts: https://docs.hylo-lang.org/language-tour/subscripts ; mutable value semantics: https://arxiv.org/abs/2106.12678
- S6 Hylo repository: https://github.com/hylo-lang/hylo (site status via search summary; I did not confirm it on the page)
- S7 SE-0446: https://github.com/swiftlang/swift-evolution/blob/main/proposals/0446-non-escapable.md ; SE-0377: https://github.com/swiftlang/swift-evolution/blob/main/proposals/0377-parameter-ownership-modifiers.md
- S8 SE-0456 (Span properties): https://github.com/swiftlang/swift-evolution/blob/main/proposals/0456-stdlib-span-properties.md
- S9 Vale generational references: https://verdagon.dev/blog/generational-references
- S10 Vale regions prototype: https://verdagon.dev/blog/first-regions-prototype
- S11 Vale home page, archive notice: https://vale.dev/
- S12 Valen announcement, 17 Sep 2026: https://verdagon.dev/blog/golden-spike-reviving-vale-valen
- S13 Group borrowing: https://verdagon.dev/blog/group-borrowing
- S14, S14b Borretti, Second-Class References: https://borretti.me/article/second-class-references ; source: https://github.com/austral/austral
- S15 Inko memory management: https://github.com/inko-lang/inko/blob/main/docs/source/getting-started/memory-management.md
- S16 Lobster memory management: https://aardappel.github.io/lobster/memory_management.html
- S17 Perceus technical report: https://www.microsoft.com/en-us/research/uploads/prod/2020/11/perceus-tr-v1.pdf (the 50% figure is its citation of Ungar et al.)
- S18 Cyclone regions: https://www.cs.umd.edu/projects/cyclone/papers/cyclone-regions.pdf
- S19 June design: https://www.sophiajt.com/search-for-easier-safe-systems-programming/
- S20 June archived: https://www.sophiajt.com/following-new-paths-ahead/
- S21 Zest: https://scattered-thoughts.net/writing/borrow-checking-without-type-checking ; https://www.scattered-thoughts.net/writing/ruminating-about-mutable-value-semantics
- S22 Pyrona: https://microsoft.github.io/verona/pyrona.html
- S23 slotmap 1.1.1: https://docs.rs/slotmap/latest/slotmap/
- S24 Hoare, The Rust I Wanted Had No Future: https://graydon2.dreamwidth.org/307291.html (read through the Internet Archive)
- S25 This repo: `libs/metor-fsw-3/README.md`, `CLAUDE.md`, `docs/architecture.md`, `docs/packs-wasm-slots.md`, `docs/ring.md`
- S26 Vale hybrid-generational memory: https://verdagon.dev/blog/hybrid-generational-memory
- S27 Notes on io-uring: https://without.boats/blog/io-uring/
- S28 Flux paper: https://arxiv.org/abs/2207.04034 ; tutorial: https://github.com/flux-rs/flux/blob/main/book/src/tutorial/02-ownership.md
