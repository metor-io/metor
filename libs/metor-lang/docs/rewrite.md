# Rewriting metor-lang

Status, 2026-12-31: steps 1 to 4 are built, in `libs/metor-lang-next`. Step 1 is reviewed, and the others wait for review.

The goal is a compiler that a person can review and trust. The language stays as [`design.md`](design.md) and [`nodes.md`](nodes.md) describe it. This is about how it is built.

## The main change

Today one pass, `lower/`, finds types, writes MIR, and records borrow events. The rewrite has one step for each, and each step only reads what the one before it made.

```
source ─► ruff's tree ─► typed tree ─► MIR ─► borrow check
          (syntax, db)   (check/)    (lower/)  (flow)
                                        │
                                        ├─► wasm + link
                                        ├─► llvm
                                        └─► interpreter
```

There is no syntax tree of our own. `db` gives each definition its part of ruff's, and `check` reads that.

| Step | Reports | Never does |
|---|---|---|
| `check` | Type errors, missing cases, use of an optional that may be `None`, node rules | Write MIR, or think about evaluation order |
| `lower` | Nothing. Its input has no errors | Look up names, infer types |
| `flow` | Moves, loans, use of what is not set | Look at syntax or the typed tree |
| Backends | A stack frame that is too large | Anything about the language |

If any step reports an error, the next does not run for that function. So `lower` needs no stand-ins for errors.

## The typed tree

Each expression has its type and a kind. All that source leaves unsaid is written out: conversions, wrapping in an optional, default arguments, which version of a generic function is called, whether a use copies, moves, or borrows, and which memory slot a node call has.

```rust
struct Expr<'db> { ty: Ty<'db>, span: Span, kind: ExprKind<'db> }

enum ExprKind<'db> {
    Int(i128), Float(Real), Bool(bool), None,
    Var(VarId), Field(Box<Expr<'db>>, usize),
    Inside(Box<Expr<'db>>),              // what is in an optional or a union
    Copy(Box<Expr<'db>>), Move(Box<Expr<'db>>),
    Wrap(Box<Expr<'db>>),                // to an optional or a union
    Make(Vec<(usize, Expr<'db>)>),       // a class
    Call(Def<'db>, Vec<(usize, Expr<'db>)>), // in the order they are evaluated
    IsSome(..), IsClass(..), Member(..), Convert(..),
    Neg(..), Not(..), Binary(..), Compare(..), And(..), Or(..), If(..),
}
```

A `match` is written out as `if`s, so nothing after the checker knows of patterns.

**Types are inferred by unification, inside one body.** Signatures and fields are always written out, so each function is still checked alone. The rules are:

1. A literal has no type of its own. It gets a `Ty::Unknown`, and so does a variable that is made of one. `0` can also be a float where one is wanted, as in `x: f32 = 0`. But after `x = 0`, `x` is an integer, and only its width is open, as in Rust. An unknown is a place in a table of what each turned out to be.
2. Whatever needs two types to be the same calls `unify`, which fills in the table. So `i = 0` is an `i32` if `i < n` is written further down, for an `i32` `n`.
3. An unknown that nothing settles is an `i64`, or an `f64` if it came from a float.
4. At the end, `settle` goes through the tree once. It puts in the types, folds constants, and checks what depends on them: whether a literal fits, and whether an operator works on that number.

An error about a variable that something else settled points at that too: "this makes `x` a `u16`".

An unknown is the type of a literal, or what a call has for a type parameter. So once classes are generic, `s = Stack()` can learn its type from `s.push(1.5)`. A field or a method still needs a type that is known by then.

Nothing has to be tried and undone. This replaces `probe`, `attempt`, `aside`, `defaulted`, and the cache of probes.

**Constants and defaults are checked once**, in a query of their own, where their errors are reported. A use puts the checked tree in place. This replaces `expanding`, `circular`, `hiding`, `hid`, and `literals`. A limit on the total size stays, since constants can still double each other.

## MIR

MIR keeps its shape: `If` and `Loop`, scalar expressions, and calls as statements. Two things change.

**1. It says enough to check borrows.** Locals have a type and a name, and a place says which fields it goes through as well as its offset.

```rust
struct Local { home: Home, name: Option<String>, owned: bool }
enum Home { Register(Scalar), Pointer, Memory(Size) }

struct Place<'db> {
    local: LocalId,
    /// For the borrow checker.
    fields: Vec<(Def<'db>, usize)>,
    /// For the backends.
    offset: u32,
}
```

Having both is redundant, but backends then stay simple. Only `Place::field` adds a field, so the two cannot be changed apart.

These statements say what events say today:

| Today's event | In MIR |
|---|---|
| `Read`, `Mutate`, `Overwrite` | A load, a `Set` of part of a local, a `New` |
| `Move` | `Copy` that `takes`, or a `Borrow` to `Take` for an argument |
| `Lend` | `Borrow` |
| `PropagateLoans` | A `Call` whose result is a pointer |
| `Escape`, `EscapeInto` | `Return` |

The borrow checker builds its graph from MIR and keeps today's analysis: live views backward, loans and moves forward. It also takes over checking that variables and fields are set before use, which is the same analysis as moves. There is no second tree to keep in step, so **lowering cannot forget to say that it reads something**.

The interpreter reads the same statements, so `Note` goes away.

**2. Evaluation order is decided before operands are lowered.** The typed tree says whether an expression can change a variable: it calls something with an argument it may change, or it moves something. If an operand to the right can, `lower` puts the ones to its left in temporaries first. Today it finds out afterwards, and patches what it wrote. An earlier try at asking first (`has_call`, in `REVIEW.md`) only saw syntax and copied too much. This one knows what each callee can change.

A scalar is an exception. It goes in a temporary before any call, whatever that can change. This is a register and not a copy in memory, and it means that `a.n + f(v)` is refused or not whatever `f` is declared to change.

## Lowering

There are three functions for expressions, and each kind of expression is handled in one of them:

- `scalar(expr) -> mir::Expr`
- `place(expr) -> Place`, for what already has an address
- `into(expr, to: Place)`, which builds a value where it is wanted

They replace `Value`, `Kind`, `Loc`, `store`, `keep`, `lower_into`, and `keep_expr`.

## Builtins

A builtin stays in Rust only if the dialect cannot express it. The checker finds the rest in the prelude, like any function.

| Stays in Rust | Goes to the prelude or a kernel |
|---|---|
| `len`, `copy`, `range`, `enumerate`, `zip` | `Duration` and `Timestamp` helpers |
| Conversions of numbers | `FixedList`, arithmetic on arrays, matrices, `Quat`, and comparing, searching, and splitting text and bytes |
| Finding what adds each part of an f-string, and the names of an enum's members | Writing each part of an f-string |
| Laying out a log record | |

How much can move is not known yet. Step 4 finds out.

## The Rust API

Most of it is good and stays: `set_file`, `remove_file`, `set_library`, `check`, `Diagnostic`, `Module`, `manifest`, `native`. I would change one thing.

**One way to compile.** Today there are five functions, for one module or the whole project. `metor-fsw-3` only compiles whole projects. The panel compiles one module, beside libraries. A project already says what to export with `@export`, so these are enough:

```rust
impl Compiler {
    pub fn compile(&self) -> Result<Module<'_>, Vec<Diagnostic>>;
    pub fn compile_native(&self, machine: &Machine) -> Result<Object, NativeError>;
    pub fn jit(&self, optimize: bool, externs: &dyn Fn(&str) -> Option<usize>) -> Result<Jit, NativeError>;
}
```

Neither the panel's library nor `metor.nodes` exports anything, so the panel gets the same module as now.

**`returned` has to be in it.** `sphw/panel-metor-lang` adds `Compiler::returned`, the type of an expression whatever the function says. In the rewrite it reads the typed tree.

## Size

Lines are without blanks and comments. The goals were set before generic classes, protocols, `@overload`, `@impl`, `__apply__`, and signals were in the plan.

| Part | Old | Goal | Now, 2027-01-01 |
|---|---|---|---|
| `syntax`, `db`, `types` | 3,580 | 2,800 | 3,590 |
| Checking and lowering, with the tree and MIR | 8,890 | 5,000 | 7,290 |
| Borrow and MIR checkers | 1,200 | 900 | 940 |
| WASM, linker, libraries | 1,890 | 1,700 | 2,330, of which `inline` and `unroll` are 530 |
| LLVM and its ABI | 1,330 | 1,200 | 1,040, and 570 for the generated Rust |
| Interpreter, without tests | 1,530 | 1,300 | 730 |

No file should be over about 600 lines.

## How to build it

In a new crate, `libs/metor-lang-next`, beside the old one. The old one is the reference: the same tests and the same random programs run on both, and the results are compared. When the new one passes them all, it takes the name, and the old one is deleted.

Each step is a change that can be reviewed by itself.

1. **Scalars.** Functions, arithmetic, `if`, `while`, and exports, from source to WASM and the interpreter. *Done when* the two agree on random scalar programs, and all three data structures have been reviewed.
   *Built and reviewed 2026-12-30.* Of MIR there are only scalar locals so far: places, borrows, and moves come with step 2. The part of the borrow checker that finds what is not set is `flow`. See [What step 1 found](#what-step-1-found).
2. **Classes and borrows.** Fields, moves, `mut`, `own`, optionals, unions, `match`. *Done when* the ownership and borrow tests pass, messages included. **This is the step that could prove the design wrong.**
   *Built 2026-12-30, and not reviewed yet.* See [What step 2 found](#what-step-2-found).
   Without slices, only `x = borrow(..)`, `-> mut[T]`, and arguments hold a loan, so the tests that need a `Slice` or a `FixedList` wait for step 3, as do tuples. A host cannot pass or get a class yet: that comes with step 4.
3. **Sequences and generics.** Tuples, protocols, arrays, lists, slices, `for`, monomorphisation, and generic bodies checked by themselves.
   *Unification and tuples built 2026-12-30, and not reviewed yet.* A tuple is laid out as a class whose fields have numbers for names, so both share one path from the checker to the backends.
   *Arrays, `len`, and `for` built 2026-12-30, and not reviewed yet.* See [Arrays](#arrays).
   *Slices built 2026-12-30, and not reviewed yet.* See [Slices](#slices). Assigning to a slice, as in `xs[:-1] = xs[1:]`, is not there yet.
   *Functions that are generic over types built 2026-12-30, and not reviewed yet.* See [Generic functions](#generic-functions). Constants, as in `N: u32`, were added after that. See [Constants in types](#constants-in-types). Then came `==` on slices, `min`, `max`, and `find`. See [The prelude](#the-prelude). Then came [generic classes](#generic-classes). [`MaybeUninit` and `FixedList`](#maybeuninit-and-fixedlist) are in the prelude. Then came [indexing a class](#indexing-a-class), and [assigning to a slice](#assigning-to-a-slice). Then came [protocols](#protocols), instead of base classes.
4. **The host boundary.** Classes, slices, and state that a host passes or gets, and what the manifest says of them. The design is in [`host.md`](host.md).
   *Built 2026-12-31, and not reviewed yet.*
5. **Operator methods and math.** Methods for `+` and the like, an inliner, and then `Quat` and array math on top.
   *The inliner is built 2026-12-31, and not reviewed yet.* See [Inlining](#inlining).
   *Operator methods and `@overload` are built 2026-12-31, and not reviewed yet.* See [Versions and operators](#versions-and-operators).
   *Array math and `Quat` are built 2026-12-31, and not reviewed yet.* See [Arithmetic on arrays](#arithmetic-on-arrays).
6. **Text and logs.** With as much as possible in the prelude.

   *`str` and `FixedStr` are built 2026-12-31.* See [Text and logs](text.md).
7. **`with`, nodes, externs.** *Done when* every integration test passes.

   *Externs are built 2026-12-31, ahead of step 6.* See [Externs](externs.md).
8. **LLVM**, then the REPL. The design is in [Machine code](llvm.md), and the JIT, object files and shared libraries are built, and not reviewed yet.
9. **Switch over.** `metor-fsw-3` and the panel move to it.

Nothing in the new crate comes from the old one by reference, and each step adds only the syntax and the parts of the manifest that it needs. Some files can be copied with few changes, after a review: `library.rs`, `link.rs`, `verify/memory.rs`, and the kernels.

## What step 1 found

`tests/generated.rs` compares the new WASM, the new interpreter, and the old compiler, on random programs with and without mistakes. They differ in these ways, all on purpose:

- **A negated constant folds.** With `K: i8 = -128`, `-K` is an error, and with `K: i8 = 5`, so is dividing by `-K + 5`. The old compiler leaves both for when it runs, although `design.md` says that a constant that overflows is refused.
- **A literal finds its type wherever it is used.** See [What unification changed](#what-unification-changed).
- **Fewer errors follow from others.** A function with type errors is not checked for variables that are not set until those are fixed. An argument that is for no parameter no longer also makes one "missing".

It also found two faults in the old compiler:

- It refuses valid programs with "the compiler has a bug", if a variable is read after a `while True` that never breaks.
- For each exported function it counts lines from the top of the file, so 1,000 of them in 10,000 lines take 78 ms.

## What step 2 found

The design held. Moves, loans, and what is not set are one analysis on MIR, in `flow`, which knows nothing of syntax. The interpreter gives each byte a stack of the pointers that may use it, as Miri does, so it panics where the borrow checker missed something.

`tests/classes.rs` has the old ownership, borrow, and `match` tests that need no sequences. `tests/generated_classes.rs` compares both compilers and the interpreter on random programs with classes, methods, borrows, optionals, unions, and `match`. They differ in two ways:

- **Both sides of an `if` can have different types** where a union or an optional is wanted: `s: Shape = Point(1) if c else Empty()`. The old compiler makes the second side fit the first.
- **`a.n += v.n` is refused while `v` borrows `a`.** The old compiler accepts it, but refuses `a.n = a.n + v.n`, which is the same.

One fault is in both: a loop does not know what a `case` further down in it copies. So `p.x = 5` is accepted before a `case P() as p` in the same loop, though in Python it would change what was matched the time before.

## What unification changed

The old compiler gives `x = 0` the type `i64` at once. So `tests/generated.rs` now checks three things: what the old compiler accepts, the new one accepts and runs the same; what only the new one accepts does the same in WASM and in the interpreter; and if every variable has a type from the start, both find mistakes on the same lines.

## Arrays

`Array` and `Slice` are the only sequences that the compiler knows. `FixedList` is a class in the prelude, which tests what the language can do.

- **An array of two dimensions is an array of its rows.** `Array[f64, Literal[2], Literal[6]]` and `Array[Array[f64, Literal[6]], Literal[2]]` are one type, and `m[0, 1]` is `m[0][1]`.
- **An index that is known is checked while compiling**, and lowering makes it a field, like a part of a tuple. So the borrow checker knows that `xs[0]` and `xs[1]` are not the same, and which field of an element something borrows.
- **Any other index is a `u32` that is compared with the length first**, and traps if it is not less. To the borrow checker it can be any element.
- **`for` becomes a `while` in the checker**, so nothing after it knows of loops over arrays. The count goes up before the body runs, so `continue` needs nothing, and it never goes past the end, so it cannot wrap.
- **`range(start, end, step)`** has a step that is a literal other than 0, such as `-1`. A count never wraps: `range(u8(0), 250, 100)` ends after 200.
- **`zip(xs, ys)`** takes two or more and ends with the shortest. As `range` and `enumerate`, it only works in a `for`. `enumerate(zip(xs, ys))` works, with `for i, (x, y) in`.
- **The `else` of a `for` or a `while`** runs unless a `break` ended the loop. The MIR has it where the test fails, inside the loop, so `Break` and `Continue` say how many loops further out they go.
- **A `for` borrows what it goes through**, so changing `xs` in `for x in xs:` is an error. `for i in range(len(xs)):` can change it.
- **Python works out an index after the value** in `xs[i] = value`, and so does this. For `xs[h.at] += h.next()` it works out the index first, and once, so `h.next()` does not change which element that is. Rust picks the element after the call if both sides are primitive.

What differs from the old compiler: an element that a `for` copied cannot be changed, because in Python that would change the array. The rule for `case` is the same.

A constant is still copied to wherever it is used. For `TABLE[i]` that means that the whole table is built on the stack each time. It should be in the data of the module instead, which strings need as well, in step 4.

## Slices

A `Slice[T]` is where its first element is and how many there are. It is always read-only, and is `Copy`.

- **It is an ordinary value in memory**, laid out as a class with two fields. So copying, passing, returning, and storing one need no code of their own. MIR has one more statement, `Open`, which points a local to where a slice says, and a pointer can now be to any place. The price is that a slice that is only a local is written to the stack and read back, until LLVM keeps it in registers.
- **An array becomes a slice wherever one is wanted**, which borrows all of it. `v = a[1:]` borrows all of `a` too, whatever the range is.
- **A range that is out of order or past the end traps**, or is an error if that is known. A negative literal counts from the end, for a slice as well.
- **The borrow checker keeps two sets for each variable that has a slice in it**, and for each pointer: what it borrows, and what the slices behind that do. They are for the whole variable, and not for each field.
- **What a call returns can borrow** what the slices in its arguments do, and any borrowed argument that has an array of the same element in it. That goes by the types in the signature, so it can refuse too much: with `v = b.all()`, `v` borrows `b` if `b` also has an array of its own.
- **Through a `mut` parameter or a `borrow_mut(x)`, a slice can only be replaced by one of what it borrowed already**, because whoever has the original could not know of anything else.
- **An `__init__` cannot make `self` borrow a part of itself**, because the object moves when it is done.

The random programs found that the old compiler accepts `Cursor(xs, put(xs, 1))`, where the second argument changes what the first is a slice of. This one refuses it.

Two slices cannot be compared yet.

## Generic functions

```python
def id[T](x: T) -> T: ...                               # any type: move it, lend it, `copy(x)`
def last[T: Copy](xs: Slice[T], otherwise: T) -> T: ...
def sum[T: (i32, f64)](xs: Slice[T]) -> T: ...          # numbers, with what all of them can do
```

- **A body is checked once**, with `T` as a type of its own, `Ty::Param`. An operator on a `T` that lists numbers has to work for each of them, and a literal has to fit each.
- **A call gives each `T` an unknown**, which its arguments and what its result is used for settle. The tree has the call as an `Instance`: a function and its types.
- **`lower` takes an `Instance`.** It replaces each `T` in the tree and then lowers that as any other body. So neither backend knows of generics, and only the instances that are called are compiled.
- **The borrow checker looks at one instance**, in which a `T` stays a `T`.

It treats a `T` as something that could borrow, and goes by the types in a signature as they are written, as Rust does. A body cannot look into a `T` or make one, so:

- What returns a `T` returns what was in one that it was given. The result borrows what those do, and not the arguments themselves.
- What returns a `Slice[T]` can borrow any argument that has an `Array[T]` or a `Slice[T]` in it.
- A `T` can be stored wherever there is one. So after `put(xs, 0, x)`, `xs` borrows what `x` does.

It refuses too much in one case. For `first(vs)`, where `vs` is an array of slices, the result also borrows `vs` itself, because the two sets do not tell how many slices something is behind.

Some things are wrong only for some types:

- **A `T` cannot be an optional**, because `T | None` would have two ways to be `None`. Nor can it be a class that only a host makes, which has no `copy`.
- **An instance can need too much stack.** That is reported at the call.
- **`f((x, x))` inside of `f` would never end.** For each `T` the compiler follows which other type parameters it is passed to. It is an error if one comes back to itself as a part of something.

The old compiler takes nothing that borrows as a `T`. Its design also lets a `T` list types that are not numbers.

### Constants in types

```python
def total[T: (i32, f64), N: u32](xs: Array[T, N]) -> T: ...
def crc[POLY: u16](xs: Slice[u8]) -> u16: ...

total([1, 2, 3])                      # the argument says what `N` is
crc[Literal[0x1021]](data)            # nothing else could say it
filled[_, Literal[4]](0.0)            # `_` is for what the call says
```

- **The bound is the type of the constant**: any integer, `bool`, or an enum. A tuple of numbers, as in `T: (i32, f64)`, still lists types.
- **In a body, `N` is a value of that type.** It is not known there, so `[0] * N` and `range(N)` work, and `xs[3]` is checked when it runs.
- **An array's length is a `Ty`**: a `Ty::Const`, a parameter, or an unknown. So unification, `replace`, and instances treat it as they do any other part of a type. Only `Array::count` asks for the number.
- **There is no arithmetic in types**, as in `Array[T, N + 1]`. `N` in a type is a name, or a `Literal`.
- **`f[..]` has one entry for each type parameter**, as in Rust. What it says still has to fit the arguments.
- **The borrow checker takes an example for each constant.** That of a `bool` is `False`, because code after a `while True` is not looked at.
- **`N` can be 0** if a call says so. An array that is written out still has at least one element.

The old compiler writes these `N: int`, has only lengths, and cannot use `N` as a value.

### Generic classes

```python
class Stack[T, N: u32]:
    items: Array[T | None, N]
    len: u32

    def push(self: mut[Self], x: T) -> bool: ...

s: Stack[Item, Literal[8]] = Stack()      # what it is used for says what it is
s = Stack[Item, Literal[8]]()             # or so
```

- **`Ty::Class` has an `Instance`**, as a call has: a definition and its types. So unification, `replace`, layouts, and the borrow checker need no rule of their own for it. A class that is not generic has no types there.
- **A method has the type parameters of its class, and then its own.** A call takes the first from what it is called on.
- **A type is written whole**, as `Stack[Item, Literal[8]]`. Only a call can leave some of it out.
- **What a bound asks for is checked where a type is written or made**, so a method can rely on it.
- **`@derive(Copy)` makes a class `Copy` if its types are**, as in Rust.
- **A union cannot have one class with two sets of types**, because a `case` names only the class.
- **A class that has itself in it with ever larger types is an error**, by the same search as for functions, in `types::generic::grows`.
- **`[None] * N` is allowed** for a `T | None` that is not `Copy`, as nothing is there twice.

In every second program, `tests/generated_classes.rs` makes three of its classes generic for the new compiler only.

## The prelude

`src/prelude.py` is what every module can use without an import. It is a file like any other, except that a module's own names come before its names. Those that begin with `_` are only for the compiler.

- **`min` and `max` take two numbers**, and give NaN if either is.
- **`find(xs, x)`** gives the index of the first element that equals `x`, or `None`.
- **`==` on slices, and on arrays that are long, is a call** of a loop in the prelude. Lowering adds it, because a `T == T` can turn out to compare slices. An array with at most 16 elements is compared without one.
- **`T: Eq`** says that `==` compares two of them. A body with a plain `T` cannot use `==`, as in Rust. `Eq` does not imply `Copy`, and there is no way to ask for both yet.
- **A class says itself what `==` does with an `__eq__`**, as in Python: `def __eq__(self, other: ref[Self]) -> bool`. Then it is `Eq`, also as a field, an element, or a `T`. A dataclass without one is compared field by field. `FixedStr` and `FixedList` need their own, since a part of each may not be set. That of `FixedList` is only for an `S: Eq`, which its `self: ref[FixedList[S, N]]` says. There is no `@derive(Eq)`, as `@dataclass` does that.
- **`Self` is the class** in all its methods.
- **An array beside a slice is viewed as one**, as in `xs[:2] == [1, 2]`.

`tests/generated_classes.rs` runs loops in the old compiler where the new one uses these.

### `MaybeUninit` and `FixedList`

`FixedList[T, N]` is written in the language, on top of `MaybeUninit[T]`, which has the size of a `T` that may not be there yet. Both are ordinary generic classes, which any module can use.

- **`unsafe_` in a name says that the caller vouches for something**, which for these is that the value is set. There is no `unsafe:` block. The borrow checker still applies.
- **Five functions are marked `@intrinsic`**, which only the prelude can do: `MaybeUninit()` and `uninit_array` leave memory as it is, `unsafe_take` and `_transmute` return the bytes of their argument, and `_move_items` is a memory move. So are the methods of [`Array` and `Slice`](#indexing-a-class). The checker and the borrow checker go by their signatures. `Lower::intrinsic` lists them all and makes their bodies.
- **`_transmute(x)` is only for the prelude.** Nothing knows what its result borrows, so the function around it has to have a signature that says so. It does not work on scalars, which are in registers.
- **A `Slice[T]` can borrow an `Array[MaybeUninit[T], N]`**, which is the only rule that knows `MaybeUninit`.
- **Neither has `==`**, as that would read what is not set. Compare `xs[:]`.
- **The interpreter panics when a program reads what is not set.** WASM reads whatever is there.

## Parameters

| Written | Means | The caller |
|---|---|---|
| `x: T` | A value of the function's own: a copy if `T` is `Copy`, or else moved there | Has its own still, or none |
| `x: ref[T]` | A borrow that only reads | Still has it |
| `x: mut[T]` | A borrow that can change it | Sees the changes |

So `x: T` means a value here as it does for a local, a field, or a result. The old compiler reads by default, and has `own[T]` for the first of these.

- **A `self` without a type is a `ref`.** `self: Self` takes it.
- **A `Slice` needs no `ref`**, because it is a borrow.
- **A function can assign to a parameter of its own.** That does nothing to the caller, in Python either.
- **It cannot change a part of one that is `Copy`**, as in `p.x = 3`, because Python would change the caller's. The error suggests a `mut[Point]` or a `copy(p)`. This is the rule for what a `case` or a `for` copies, and it ends once all of `p` is assigned.
- **All that is not a scalar is passed as a pointer**, whichever it is. `Lower::copy_params` makes the copy in the function that was called, and only if that changes it. The caller makes one if something else in the call could change the original.
- **The original of a `ref` cannot change during the call**, so `g(p, move(p))` is an error. In return, a `Slice` of a `ref[Array[..]]` can be returned.

### Results that are lent

| Written | Means |
|---|---|
| `-> T` | A value of the caller's own |
| `-> ref[T]` | A part of an argument, or of what a slice in one views, which the caller can only read |
| `-> mut[T]` | A part of a `mut` argument, which the caller can change |

- **What a result borrows goes by the signature.** A `ref[Item]` borrows each `ref` or `mut` argument whose type has an `Item` in it, and what the slices in an argument view, if there is an `Item` in that. So `find_key(keys, values, key) -> ref[V]` does not borrow `key`.
- **`x = borrow(f(a))` gives it a name**. `x = f(a)` copies what is `Copy`, and is an error for the rest.
- **A `ref` to a scalar is that scalar**, for a result as for a parameter. So there is nothing to borrow.
- **What a host calls cannot lend its result.**

A borrow that may not be there is a `ref[T] | None`, for a parameter as for a result. It is a pointer to a `T`, or null, which is Rust's `Option<&T>`. So a `T`, a `None`, and a stored `T | None` can all be passed or returned as one, and `x = borrow(h.maybe)` makes one.

`ref[T | None]` would be Rust's `&Option<T>`. Whatever it could do, a `ref[T] | None` can too, so it is an error that says to write that. `mut[T] | None` and `mut[T | None]` do differ, as only the second can become `None`, and there is neither yet.

### Naming a borrow

| Written | Rust | |
|---|---|---|
| `x = borrow(b.item)` | `&b.item` | Works on anything that has a name. Many can be there at once |
| `x = borrow_mut(b.item)` | `&mut b.item` | An error if `b` can only be read |

They are not `ref(x)` and `mut(x)` because ty cannot see one name as a type and a function.

### Indexing a class

A class names what it has, from protocols that the prelude declares:

| A class with | Has | By way of |
|---|---|---|
| `Seq[T]` | `len(xs)`, `xs[i]`, `for x in xs` | `__len__(self) -> u32`, `__getitem__(self, i: u32) -> ref[T]` |
| `SeqMut[T]` | also `xs[i] = x` | `__getitem_mut__(self: mut[Self], i: u32) -> mut[T]` |
| `Sliced[T]` | what `Seq` has, and `xs[a:b]` | `__slice__(self, start: u32, end: u32) -> Slice[T]` |
| `SlicedMut[T]` | all of these, and `xs[a:b] = ys` | `__set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T]) -> None` |
| `Index[K, T]` | `xs[key]`, for any type of key | `__getitem__(self, key: ref[K]) -> ref[T]` |
| `IndexMut[K, T]` | also `xs[key] = x` | `__getitem_mut__(self: mut[Self], key: ref[K]) -> mut[T]` |

- **Only the prelude can declare a method whose name begins with `__`**, and only a class that names its protocol can have one. So the compiler knows how each looks, with no check of its own.
- **`xs[key]` always lends**, as Rust's `Index` does. What makes a value for each key, or may find none, is a method with a name of its own, as in `m.get(key)`.
- **Which of the two `xs[key]` calls depends on its use**, as in Rust: `__getitem_mut__` for an assignment, a `mut` argument, `borrow_mut`, and what a function returns as a `mut[T]`. The checker first takes each for a read, and `Checker::changeable` replaces the calls.
- **`Array` and `Slice` have these as any class does**: the prelude declares `class Array[T, N: u32](SlicedMut[T])` and `class Slice[T](Sliced[T])`, with `@intrinsic` methods. So the checker has one path for all of them, and a `[S: Seq[i32]]` takes an array. How they are stored is still built in, as `Ty::Array` and `Ty::Slice`.
- **Nothing calls those methods.** Lowering writes an index or a slice in place, wherever `Expr::built_in` finds one. The borrow checker runs after that, so it sees a place in the array and not what a call lent. For a class, `xs[0]` borrows all of `xs`.
- **Only an array or a slice** can have a negative literal for an index, or a `m[row, column]` for `m[row][column]`.
- **`g[1, 2]` has a tuple for a key**, in an `Index[tuple[u32, u32], T]`.
- **An assignment works out the value first**, then the key, and then calls the method.

### Assigning to a slice

`xs[a:b] = ys` copies the elements of `ys` over those of a part of an array, as one memory move.

- **A `Slice` stays read-only.** Only a part of something that has a name can be assigned, as in `m[2][1:] = [9]`. There is no `&mut [T]`, so `a[1:][:2] = ys` is an error; write `a[1:3] = ys`.
- **Nothing grows or shrinks**, so another number of elements traps.
- **The value is worked out first**, and cannot be a part of what is assigned to, so `xs[:-1] = xs[1:]` is an error.
- **`shift_left(xs, x)` moves each element down by one**, puts `x` last, and returns what was first. `shift_right` goes the other way. A `FixedList` has both as methods. Each is one memory move.
- **The elements have to be `Copy`.**
- **For a class, it calls `__set_slice__(self: mut[Self], start: u32, end: u32, values: Slice[T]) -> None`**, which nothing else can call.
- `FixedList.__set_slice__` copies elements of any type `T`, as whoever assigns has checked that they are `Copy`. That is the one check that the prelude is let off.

### Protocols

```python
class Filter(Protocol):
    def step(self: mut[Self], x: f64) -> f64: ...

@dataclass
class LowPass(Filter):
    last: f64
    def step(self: mut[Self], x: f64) -> f64: ...

def run[T: Filter](f: mut[T], x: f64) -> f64:
    return f.step(x)
```

A protocol is a Rust trait: it says what methods a class has. There are no base classes, as all that `Frame` and `State` need of one is a name and a field.

- **A class has the protocols that it names, and no others.** ty also takes any class with the same methods, but the compiler does not.
- **A class that names one has each of its methods, exactly as declared.** If not, that is an error in the class, whether or not anything uses it. A default can differ, as can the name of a parameter that is only positional, and a `ref` to a scalar can be the scalar.
- **A protocol can extend others**, as in `class SeqMut[T](Seq[T], Protocol)`. A class that names it has them all.
- **A body can use only what the protocol declares**, which can be `xs[i]`, `len(xs)`, and `for`, by way of `__getitem__` and `__len__`.
- **A protocol can have type parameters**, as `Seq[T]` does, and then a class names a `Seq[f64]`, or a `Seq[T]` with a `T` of its own. A bound cannot, as in `S: Seq[T]`, because ty refuses that.
- **A `T` can need many things**, as in `T: Filter & Named & Copy`, which is Rust's `T: Filter + Named + Copy`. If two of its protocols have a method of the same name, calling that is an error, as nothing says which one is meant. Python's typing has no `&` yet. ty knows it, with a warning that `experimental-syntax = "ignore"` turns off, and Python itself never works a bound out unless asked.
- **It is no type.** A `mut[Filter]` would need to find each method while running, as a `dyn Filter` does.

Its first type parameter is `Self`. So `f.step(x)` calls `Filter.step[T]` in the body, which is checked once, and `Instance::concrete` finds `LowPass.step` for each instance. For the borrow checker:

- **What a `Self` lends could be any of it**, since nobody knows what it has in it. The same goes for an `S: Seq[Item]`: its type does not say that there is an `Item` in it.
- **A `Self` that a method returns by value borrows nothing new**, as in Rust. A class with a slice in it cannot have such a method yet, as its own could.

By way of a protocol, a function can call itself with ever larger types where no source says so. So the types of one instance can have at most 200 names in them.

Not there yet: fields, methods with a body or a type parameter, static methods, and enums that have one.

### Calling values: `__call__` and `Fn`

Built 2026-12-31. `f(x)` works on anything whose class has a `__call__`, which can have any parameters. A function can be a value too:

```python
def rk4(f: Fn[[f64, f64], f64], t: f64, y: f64, dt: f64) -> f64:
    a = f(t, y)
    ...

rk4(decay, 0.0, y, 0.01)
```

- **`Fn[[A, B], R]` is for what only reads itself**, and `FnMut[..]` for what can change itself. A `Fn` can be used as a `FnMut`. A class names one to have it, as with any protocol: `class Scale(Fn[[f64], f64])`.
- **It costs nothing to pass a function.** Each has a type of its own that takes no memory, and `rk4` is compiled for each one that it is called with. So `f: Fn[..]` is a type parameter that has no name. One with a name works too, as in `def f[F: Fn[[f64], f64]](f: F)`, and a class needs that for a field.
- **The types of one argument give those of others.** In `def map[T, R](x: T, f: Fn[[T], R]) -> R`, the `R` is what the function returns, and a generic function gets its types from the `Fn`.
- **What is called only reads its arguments.** So a function that takes a value for itself fits only if that is `Copy`.
- **It cannot return a `Slice`**, or something with one in it. A caller only sees an `R`, and nothing would say what that borrows.

A function that is a value is a class without fields for the compiler, whose definition is the function. So types, moves, and generic code need nothing new for it. `Fn` is one protocol, `Fn[Args, R]`, as in Rust. What its `__call__` takes depends on its `Args`, so a signature is found from a definition and its types. The compiler finds what a call by `Fn` is for in the same place as for any protocol.

Not there yet: `lambda`, functions inside functions, methods and functions with versions as values, and picking a function when the program runs, as in `f if c else g`.

### Signals

Built 2026-12-31, without loops. [Signals](signals.md) has the design. For the compiler, one is a class that source does not write: `db` splits the function into an `__init__` and a `__call__`, and `check` finds the fields when it checks the body. So lowering, the borrow check, layout, and hosts have nothing about signals.

### Wrappers: `__apply__`

Built 2026-12-31. What works on a `T` also works on a class with an `__apply__`, which says how to run a function on what is inside. [Wrappers](wrappers.md) has the design. `x + 1.0` becomes a call of `__apply__` with a function that the checker makes. That function is a value with fields, here the `1.0`.

### `with`

Built 2026-12-31. Any class with these two methods can be in a `with`, and so can a `T` whose protocol has them:

```python
def __enter__(self: mut[Self]) -> mut[Row]: ...
def __exit__(self: mut[Self], *_: object) -> None: ...

with table as row:
    row.n = 1
```

- **`__exit__` runs however the block is left**: at its end, or by `return`, `break`, or `continue`. What a `return` returns is worked out first. A trap never runs it.
- **The `with` borrows `table` until then**, read-only if neither method takes `mut[Self]`. Neither can own a `self` that is not `Copy`.
- **`row` is whatever `__enter__` returns.** If that is lent, `row` cannot be used after the block.
- **`*_: object` is only for ty**, which wants an `__exit__` to take what Python passes. It is allowed nowhere else, and can be left out.
- **`with a as x, b as y:`** is one inside the other.

`check` writes the calls out, so nothing after it knows of `with`. The original's `new[T]`, a place that the block has to fill in, is not here yet. Only the frames of an `Output` need it, so it comes with `metor.fsw`.

### Versions and operators

`@overload` marks each version of a function or a method. Unlike in Python, each has its own body, and nothing follows them:

```python
class Quat:
    @overload
    def __mul__(self, other: ref[Quat]) -> Quat: ...

    @overload
    def __mul__(self, v: ref[Vec3]) -> Vec3: ...
```

Each version is a definition of its own, with a number beside its name. So only the checker knows of them, in `check/overload.rs`: the tree says which one a call is for.

- **The types of the arguments decide**, with how many there are and what they are called. The order of the versions never does. If one call could be for two, the more specific one is called, and the call is an error if neither is. The versions themselves are not compared, so two that are ambiguous are only an error once a call could be for both.
- **A version is more specific than another if all that it takes could be converted for the other**, but not the other way around: `Array[f64, Literal[3]]` than `Slice[f64]`, `FixedStr` than `str`, `i32` than `i32 | None`. This asks the function that says what an argument can be converted to, so there is no list of these. A call that fits both a `T` and an `i32` is an error, because that would be specialization. Adding a version can change what a call runs, so versions should differ in how fast they are, and not in what they mean.
- **A literal is an integer if a version takes that, and else a float.** If that leaves more than one, it is an `i64` or an `f64`. If that is none of them, it is an error. Adding a version can so change what `v * 2.0` calls, as in Rust.
- **The arguments are checked by themselves first**, if more than one version has the right number of them. So the type of a parameter does not help with an argument there.
- **To try a version, the checker runs unification, and undoes it.** `set` lists what got a type, so that nothing is copied.
- **A protocol's method is met by one of the versions**, and generic code calls that one.

A class has a method for `+ - * @ / // % ** << >> & | ^`, for the same with the class on the right, such as `__rmul__`, and for `-x`, `+x`, `~x`. The left side is tried first. `a += b` is `a = a + b`. None of them needs a protocol, unlike `xs[i]` or `len(xs)`, because their name says enough. None can change what it works on.

A protocol's method can have versions too, and a class needs one for each. In `Real` these are `x * y` and `x * 2.0`. An `f64` has one method for both.

Not there yet: versions of what a host calls, and of `__getitem__` and the like, and types in brackets for a call of a version, as in `f[i32](x)`. A host gets no constructor for a class whose `__init__` has versions.

### Implementing a protocol for a type of someone else

Built 2027-01-01. `types/impls.rs` has it.

```python
@impl
class ArrayShow[T: Show, N: u32](Impl[Show, Array[T, N]]):
    def show(self: ref[Array[T, N]]) -> str: ...
```

- **The class only holds the methods.** It has no fields, and nothing can make one. The `@impl` is required, so that this is clear before the name.
- **It is in the file of the protocol or of the type**, so the compiler only looks in those two, and no two libraries can write the same one.
- **There is one for each protocol and type.** Two that overlap are an error where the later one is.
- **It also has the methods of each protocol that `Show` extends**, unless another `@impl` or the class itself gives the type that one. So `Impl[Real, f64]` has no `sin`, as `Impl[_Functions, T]` has it for both floats.
- **Only a `T: Show` can call its methods.** An `f64` gets no `x.show()` itself, and a class no `len(x)`, so what a method means never depends on what is imported.
- **A `T` alone has to list numbers**, as in `Impl[Show, T]` for a `T: (f32, f64)`. None is for every `T` at first. Whether two of those overlap is the hard part of this in Rust.
- **A method can be an `@extern`.** Each type has a C function of its own, as for any extern.

ty accepts the class if each `self` has a type, as above. It cannot know that the type gained a protocol, so it reports `show(x)` for it. It does know what `math` gives the floats, as our stubs say so.

A method of a class or of an `@impl` can take a copy where the protocol only lends, as in `def __mul__(self, o: Dual)` for an `other: ref[Self]`. The caller makes that copy.

### Arithmetic on arrays

Work on each element is in the prelude, and nox does the rest, as an [extern](externs.md). The compiler knows of no operator on arrays.

- **`+ - * /` and `-x` are for each element**, with an array of the same size on the other side, or a number on either. `@` is the product of two matrices, of a matrix and a vector, or of two vectors. All numbers have them, but only floats `/`, and only signed ones `-x`.
- **They work up to two dimensions.** Each has a version for a vector and one for a matrix.
- **`dot`, `norm`, `cross`, `outer`, `eye`, `diag`, `skew`, `transpose`, `inverse`, and `cholesky`** are functions, for `f32` and `f64`. nox does the last two, and the products of matrices.
- **`Quat[T]` is for `f32` and `f64`**, and made as `Quat(x=.., y=.., z=.., w=..)`. It has `q * r`, `q * v`, `identity`, `conjugate`, `inverse`, and `normalize`, and converts from and to a matrix, an axis and an angle, and roll, pitch, and yaw.
- **`math`** is a module that comes with the compiler. It has `pi`, `sqrt`, `sin`, and the like. Each function has a protocol, so that a class can have it too, and `Real` is all of them with `+ - * /`. A project's own `math` comes before it, but not for the prelude.

Only some arrays can be added, which a method of `Array` says with the type of its `self`:

```python
def __add__[S: (i32, f64), C: u32](self: ref[Array[S, N, C]], other: S, /) -> Array[S, N, C]: ...
```

Python has this too, and it is Rust's `impl<const N: usize> Array<f64, N>`. Only the prelude can write it so far, and only for operators.

These differ from the old compiler:

- **Nothing stretches but a number.** There, `m + v` adds `v` to each row. For a square matrix that could as well have been meant for each column, which is why `v @ m` is an error too.
- **There are no `zeros()`, `vec3(..)`, or `**` on arrays**, and `sqrt` takes no array. `[[0.0] * 6] * 6` and `[x, y, z]` do the first two.

In wasmi, in nanoseconds:

| | Old | New |
|---|---|---|
| `p + v`, of a `Vec3` | 16 | 23 |
| `p + v * 0.5` | 24 | 37 |
| `m + m`, of 3x3 | 45 | 107 |
| `v @ v` | 12 | 14 |
| `m @ v`, of 3x3 | 388 | 65 |
| `m @ m`, of 3x3 | 621 | 72 |
| `m @ m`, of 6x6 | 2,157 | 102 |
| `inverse(m)`, of 3x3 | 251 | 58 |
| `inverse(m)`, of 6x6 | 27,900 | 850 |
| `q * r` | 99 | 62 |
| `q * v` | 269 | 166 |

### What an editor sees

`metor-lang-next/typeshed` has the stubs with which ty checks a module, and `ty.toml` the settings. ty must accept what the compiler accepts, and it can accept more, as only the compiler knows about borrows. `check.sh` has ty check every program that our tests accept, random ones too, and `rejected.py`, where it has to report each marked line. A Rust test compares the stubs with the prelude.

ty still refuses a few things that are right:

- `xs[a:b]` for a class with a `__slice__`, as Python has no such method. Our own `FixedList` has other stubs for that.
- `self = Point(..)`, which replaces what a `mut[Self]` stands for.
- A function that ends in a `match` on a constant `M: Mode`, which it takes to be able to return nothing.
- A name that is used further up than where it is made, which Python refuses as well.
- `Pair(1, 2).set(n, 3)`. It settles the type of the `1` before it gets to the `i32`.
- `f([1, 2])` for a generic `f`, if something then depends on what the `T` is.
- `Ring[i32, Literal[3]].of(n)`, a static method of a class with types.

Our tests mark each of these but the first, which none of them has, with a `# ty: ignore`, and ty reports one that nothing needs any more.

## Inlining

`inline.rs` puts the bodies of small functions where they are called. It turns MIR into MIR, so that every backend gets the same:

```
lower → MIR → flow → inline ─┬─► WASM
                             └─► LLVM (later)
```

- **It is after the borrow checker**, so it changes neither which programs are right nor what the errors say.
- **A function is put in place** if it has at most 80 statements and expressions, returns only at its end, and calls nothing that stays a call. So none that can lead back to itself is. There is no `@inline` until something needs it.
- **Pointers are not copied.** A call has a fresh pointer for each argument in memory, and for a result that is lent. The body uses those.
- **Nor are numbers, where they can stay.** If the body never sets a parameter, it reads the variable that was passed. Its result goes straight to the variable of the caller, unless that is an argument too. All other scalar arguments are set first, in order.
- **Bodies share their locals.** Only one of them runs at a time, so two calls of the same function need room for one. If the frame would still be too large for the stack, the WASM backend compiles the function as it was, with its calls.
- **A caller depends on a small body.** Editing one compiles its callers again, but does not check them again. Editing a large one changes no caller.
- **The interpreter runs each call twice**, with and without this, and the results have to be the same.

LLVM inlines too, but it cannot for a call that checks the stack or whether it trapped. This is before there is such a call.

In wasmi, for one round of a loop:

| | Calls | In place |
|---|---|---|
| `p = add(p, scale(v, 0.5))`, of 3 `f64` | 53 ns | 28 ns |
| `xs[i]` of a `FixedList` | 120 ns | 33 ns |
| `max(a, b)` | 20 ns | 8 ns |
| The product of two quaternions | 70 ns | 60 ns |

A value of a few scalars still goes through memory. With only scalar variables, the first takes 12 ns. Keeping such values in registers would be another step, if the math needs it.

### Short loops

Those numbers need one more step, in `unroll.rs`. After small functions are in place, it goes through a function as if it ran it, with the integers that it knows. A loop whose test it can answer each time is written out, up to 160 statements and expressions. Then every index is known, so no check of it is left. Without this, `p + v` takes 81 ns.

This is for any loop, not only for those of the prelude, and it changes the size of a module little. A loop with a `break` or `continue` stays, as does one that depends on what only a run knows.

A function that builds a variable and then returns it builds that where the result goes. This is in `inline.rs`.

The interpreter runs every call in the tests with and without all of this, and compares.

## Changing what is lent

A `mut` can be of anything but an optional or a `Slice`, so `mut[i32]` and `mut[T]` work as `mut[Box]` does. It is a pointer, whatever it points to.

```python
def bump(n: mut[i32]) -> None:
    n += 1              # the caller's number changes

def swap[T](a: mut[T], b: mut[T]) -> None:
    old = copy(a)
    a = copy(b)
    b = old
```

- **Assigning to a `mut` parameter, or to a name that `borrow_mut` made, replaces what it stands for.** `f = borrow_mut(y)` still makes `f` stand for something else. In Python, `n = 3` would only change what `n` names. Mojo does as we do.
- **A `for` or a `case` cannot use such a name**, since it gives names to things rather than change them.
- **A number that is lent is in memory**, and all others stay in registers. The checker notes which are lent in `Var::is_lent`.
- `xs[0]` and `xs[1]` can be lent at once, but not `xs[i]` and `xs[j]`.

The old compiler refuses all of this. `tests/generated_changes.rs` compares each program with one in which every variable is an array of one.

## Narrowing

`if x is not None:` lets its body use `x` as what is in it. That is sound because of these rules, which are the same in both compilers:

1. **Only a whole variable is narrowed**, never a field. `if self.a is not None` says nothing about the next `self.a`, so that has to go in a variable first.
2. **Only assigning to the name can make it `None` again**, and the checker sees each of those. Nothing else can:
   - `mut[T | None]` is an error, so no callee can write a `None`.
   - `borrow_mut(x)` on an optional is an error, and `borrow(x)` makes a `ref[T] | None`. On one that is narrowed, both borrow what is inside, and a callee or a borrow can change that but not whether it is there.
   - `x = None` while such a borrow is still used is an error in the borrow checker, as any other assignment is.
3. **A `ref` parameter cannot be assigned**, so once narrowed it stays so, in loops too. What is known of any other variable is forgotten where a loop starts, because its body may run again after an assignment further down.
4. **After an `if`, a variable is narrowed only if it is on every path that gets there.** So the checker has to know which paths leave: `if x is None: return` narrows what follows.
5. **What `and`, `or`, `not`, and `a if c else b` test** narrows the parts that run only if it held.

So this needs nothing from the borrow checker. The checker keeps the set of variables that are not `None`, and in the tree a use of one is written out as `Payload(Var)`. Neither lowering nor the borrow checker knows of narrowing.

## Risks

- **Speed while typing.** There is one more tree to build. Today two lines take 0.063 ms cold and 10,000 lines take 9.2 ms. Measure at step 1 and at each step after. After step 2 the same source takes 0.05 ms and 8.5 ms, of which the borrow checker is 1.4 ms. It still does less, and has no prelude to load. An edit in 10,000 lines takes 3.8 ms if nothing moves, and 8.2 ms if nearly all of it does. The old compiler takes about 75 ms for either.
- **Messages.** Tests compare their text. Borrow messages need names and spans that MIR has to carry.
- **Narrowing.** `if x is not None` changes the type of `x` in the checker, but a change through a borrow could make that wrong. [Narrowing](#narrowing) says why it cannot.

## Decided

Settled 2026-12-30.

1. **Optional parameters stay a pointer that is null for `None`.** The draft first proposed passing the address of the stored form, a value and a tag. That still follows a pointer, and it copies the whole value when a plain `T` is passed. The copy is also a temporary of the caller's, so a view that the callee returns into it could not outlive the caller, as it can now. In exchange it would only remove one case. So that case is kept in one place instead: `lower` has one function that says whether an optional is there, and one that gives the place of its value, and only those two know of both forms.
2. **Generic bodies are still checked by themselves**, before anything calls them.
3. **The rewrite is a new crate**, `libs/metor-lang-next`, until it replaces this one.
4. **There is no `usize`.** A length or an index is a `u32`. Here `usize` was already 32 bits on every machine, so the name promised something that was not so. Making it as wide as the machine's would make layouts, results, and which constants fit depend on the target. A native backend still widens an index when it works out an address, and passes a machine's `usize` where an extern takes a view or a size.
5. **Errors are shown by a library.** The public `Diagnostic` implements `miette::Diagnostic`, so a host can print it with the source beside it, or pass it on. An error can point at more than one place: where something was lent as well as where it is changed. Inside the compiler an error stays a plain value, because Salsa has to compare it. `Display` is the message alone, as miette expects, and the position is in fields.
6. **There is no syntax tree of our own.** `check` reads ruff's, which is parsed once and keeps ruff's positions. Those count from the start of the file, so an edit that changes a length makes everything below it be checked again. Relative positions would avoid that, but need another tree or another parse.
7. **Types are inferred by unification**, but only inside a body. It costs a table and one more pass over the tree. In exchange, a counter or a sum needs no annotation, and there is one rule for literals instead of a type that is passed down.
8. **Generics are monomorphized as in Rust.** A generic body is checked once, with `T` unknown, and can use only what the bound of `T` promises. Lowering replaces `T` for each instance, so the checker never sees one. The borrow checker runs once, on the generic body, with `T` as a value of unknown size that has to be moved. A literal has to fit every type that the bound allows.
9. **`Array` and `Slice` are the only sequences in the compiler.** `FixedList` is written in the language. `list` is kept for one that grows on a heap, which there is none of yet. Its slots are each a `MaybeUninit`.
