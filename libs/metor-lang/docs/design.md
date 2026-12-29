# A compiled Python dialect for metor

Status: milestones 1 to 3, matrices, logging, generic functions, and `@extern` are built, 2026-12-25. Packs run as WASM or as machine code. The rest is a proposal. `metor-lang` is a placeholder name.

A small, statically typed language that parses as Python and compiles to WASM and machine code. It has no garbage collector, no GIL, and no CPython semantics to preserve. It starts as a way to write metor systems, and later becomes the language that wires them together.

Everything in [`samples/`](samples) uses the syntax below. The samples pass stock ty with our stubs, and their logic passes ported Rust tests (see [Checks](#checks)).

## Decided

| Area | Decision |
|---|---|
| Syntax | Valid Python 3.14, parsed by `ruff_python_parser`. Files need not run under CPython |
| Types | Our own checker. ty runs in editors and CI through our stubs, never in the compiler |
| Incrementality | Salsa from the start |
| WASM | Emitted directly with `wasm-encoder`. This is the path that must be fast |
| Machine code | LLVM, linked in behind an optional Cargo feature |
| Ownership | Types move by default. Scalars and `@derive(Copy)` types copy |
| Borrows | Read-only by default, `mut[T]` exclusive, `own[T]` owning. Methods say the same of `self`: `self: mut[Self]`. Whatever holds one borrows too |
| Stored references | `Pool[T]` and `Handle[T]` |
| Integers | Explicit widths. `int` exists only at compile time. Overflow wraps |
| Failures | Returned as unions. No exceptions and no shorthand |
| Systems | Calling one builds a node. `run` steps one in a test |
| Config | `target.py` is an ordinary program, run as WASM. No comptime |
| Build output | A bundle per target. Static linking is a later decision |
| Files | `.py`, with a project file marking the dialect |
| Native loops | Trusted, as Rust packs are. No iteration limit |
| Units | Telemetry metadata, not checked |
| Library | Small and our own. Everything else is Rust over FFI |
| First milestone | One metor system, compiled to WASM and called from Rust |

## Goals and non-goals

- Interactive WASM compiles. metor-expr, which this replaced in the panel, was the bar: about 0.2 ms for a two-line function and 13 ms for 10,000 synthetic lines.
- C-layout structs shared with Rust.
- Memory safety without a collector or lifetime annotations.
- A compiler small enough for a few people to hold in their heads.

Not goals: running existing Python, the standard library, or CPython's threads. Refinement types come later, but nothing here should block them.

## The language

### Values

```python
@derive(Copy)
@dataclass
class MessageId:
    cls: u8
    id: u8
```

- A class is a struct with C layout, fields in declaration order. There is no dynamic attribute.
- `@derive(Copy)` is an error if any field is not `Copy`. `Array` is `Copy` when its elements are.
- `for x in xs` copies each element if it is `Copy`, and otherwise borrows it, read-only. `copy(x)` makes one to change or keep.
- Scalars: `i8`–`i64`, `u8`–`u64`, `usize`, `f32`, `f64`, `bool`. Nothing converts implicitly except a literal that fits: `u8 + u16` is an error, and `u16(x)` converts as Rust's `as` does. An integer keeps its low bits; a float clamps to the limits, with NaN becoming 0. A constant literal that does not fit is a compile error.
- `+ - *`, negation and `//` wrap on overflow, as Rust's release builds do. A constant that overflows is a compile error. `/` is for floats only.
- `//` and `%` round down, as in Python. On integers they trap if the divisor is zero. On floats nothing traps: `x // 0.0` is what `x / 0.0` is, and `x % 0.0` is NaN.
- `x << n` and `x >> n` take the type of `x`, and `n` can be any integer type. They use `n` modulo the width, as Rust's `wrapping_shl` does, so `x << 9` on a `u8` would be `x << 1`. A constant `n` outside the width is therefore a compile error. `>>` keeps the sign of a signed integer. `~`, `&`, `|`, and `^` are for integers, and `^` also for `bool`.
- `x ** y` on floats is `pow(x, y)`. If `y` is a constant integer it multiplies instead, which also works on integers and wraps. An integer has no negative power, and a power that varies has to be a float.
- `0.0 < x < 1.0` works out `x` once, and what follows only if the first comparison holds. It is for scalars.
- `Enum` is stored as the smallest unsigned integer that fits. `auto()` is one more than the highest member so far. `u8(mode)` gives the number, and `Mode(x)` gives `Mode | None`, which is `None` if no member has that number. ty believes that calling an enum always gives a member, so it calls a check for `None` redundant.
- `u8(flag)` is 0 or 1. `f32(v)` converts each element of an array.
- `x.to_le_bytes()` and `x.to_be_bytes()` give an array of bytes, and `u16.from_be_bytes(b)` reads one back, trapping if `b` has the wrong length. `f32.from_bits(n)` and `x.to_bits()` keep the bits of a float.
- A union of structs is a tagged union, taken apart with `match`. `T | None` is the optional type.
- A `match` must cover every class, member, or `None` its value could be. `case _` covers the rest.
- What a `case` names is a copy. So that it never does less than in Python, changing part of one is an error; change a `copy(..)` of it, or assign to the original.
- `Slice[T]` views any number of elements, `FixedList[T, Literal[N]]` holds up to `N` inline, and `xs[a:b]` is a slice. A range that is out of order or past the end traps, where Python would clamp it.
- `xs[a:b] = ys` assigns to a slice of an `Array`, or of what is in a `FixedList`. It keeps its length, so `ys` must have as many elements: another number is an error if both are known when compiling, and otherwise traps, where a Python list would grow or shrink. `ys` is anything that a `Slice` can view, or a list, and can be part of `xs`: `xs[:-1] = xs[1:]` moves each element down by one. The elements must be `Copy`. One value does not fill a slice, so write `[0.0] * 3`, and `+=` does not work on one. A `Slice` itself stays read-only.
- `xs[-1]` is the last element, and `xs[-4:]` the last four. Only a constant can count from the end. Any other index is a `usize`, so a sum that went wrong cannot quietly read the wrong end.
- `range(start, stop, step)` counts in the type of its bounds. Literals alone count in `usize`, so that they can index, or in `i64` if a bound is negative. The step is a constant other than 0. The bounds are worked out once, and a count never wraps.
- `for i, x in enumerate(xs)` and `for x, y in zip(xs, ys)` work in a `for` only. `zip` ends with the shortest.
- `type Name = ...` names a type or a size.
- `==` compares dataclasses, tuples, and arrays part by part, up to 16 elements.
- A plain class has an `__init__`, which must set every field before it reads one or uses `self`. Without one, only a host can make the class, and nothing can copy it. Each field is made where it stays, so an object can be larger than the stack.
- A field or method whose name starts with `_` is private to the module that has the class.
- `@staticmethod` makes a function of a class, called as `Quat.identity()`. Calling one on a value is an error.
- Locals may be reassigned but not change type. `x: f64` alone declares one that gets its value later, on every path that reads it.

### Time

`Timestamp` and `Duration` both hold microseconds, in an `i64`.

```python
elapsed = now - state.last
if elapsed > seconds(0.5):
    rate = change / elapsed.seconds()
```

- `seconds(x)` takes an `f64` and rounds to the microsecond. `millis(n)` and `micros(n)` take an `i64`. `d.seconds()` is an `f64`, and `d.millis()`, which rounds down, and `d.micros()` are `i64`s.
- Two timestamps subtract to a `Duration`, which can be added to either type or subtracted from it. Durations also negate and compare. For anything else, use `d.seconds()`.
- A `Duration` can be a frame's field, a system's parameter, or in a log. Rust and telemetry see an `i64` of microseconds there.

### Arrays

`Array[f64, Literal[2], Literal[6]]` has two rows and six columns, stored row by row as nox does. There is one array type, with any number of dimensions. The prelude names `Vec3`, `Mat3`, `Mat6`, and `Matrix[T, R, C]`, which are aliases. Shapes are checked when compiling.

```python
gains: Vec3 = [0.1, 0.1, 0.05]
m: Mat3 = [gains, [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
buffer: Array[u8, Literal[64]] = [0] * 64
recent: FixedList[i32, Literal[8]] = [1, 2]
```

- An element can be any type that can be stored. An array of number arrays is an error that names the flat type, such as `Mat3` for three `Vec3`s.
- `b"$GPGGA"` is an `Array[u8, Literal[6]]`, a `FixedList[u8, ..]`, or a `Slice[u8]`, whichever is wanted. As a `Slice` it borrows nothing, so a function can return it.
- `str` is a borrowed view of UTF-8, as Rust's `&str` is, and `FrameStr[Literal[N]]` stores text of up to `N - 1` bytes. The next section says more.
- Anything that a `Slice[u8]` can view has `startswith`, `endswith`, `find`, and `strip`, and `==` compares two of them. `find` gives `usize | None`, where Python gives -1. `strip()` removes ASCII spaces, and `strip(b"*\r")` any of those bytes.
- A list takes its type from where it is used, or else from the values in it. It must fill an `Array`. It may leave room in a `FixedList`.
- With neither, literals are `i64`, or `f64` if one of them is a float: `x = [1, 2, 3]` is an `Array[i64, Literal[3]]`, and `y = 1` an `i64`. That is only a default, so in `[1, k]` an `f32` `k` makes both `f32`. Nothing converts later: passing `y` as an `i32` is an error. An empty list, `eye()`, and `zeros()` always need a type.
- `[x] * n` repeats one `Copy` value a constant number of times.
- `m[0, 1]` is an element and `m[0]` a row. Both can be assigned, and trap outside the array. `for row in m` goes through the rows, and `m[1:]` is a `Slice` of them.
- `+ - * / **` work on each element, and shapes stretch as in nox and NumPy: from the last dimension, a size of 1 or a missing one repeats. Integers wrap, and `/` is for floats only. **So `*` between two matrices is not their product.** That is `@`.
- `@` and `dot` are for floats and integers, and integers wrap at the width of their elements: `[100, 100] @ [1, 1]` is -56 for `i8`. `inverse` and `cholesky` are for floats only. All take at most two dimensions.
- `v @ w` is `dot(v, w)`, for two vectors of one length. `v @ m` is an error, though NumPy allows it: for a square `m`, a mistyped `m @ v` would use the transpose without a word. Write `transpose(m) @ v`.
- There are no blocks yet, such as `p[0:3, 3:6]`.

```python
def update(p: Mat6, h: Observation, r: Mat2) -> Mat6 | None:
    s_inv = inverse(h @ p @ transpose(h) + r)
    if s_inv is None:
        return None
    ...
```

- `transpose`, `inverse`, `cholesky`, `diag`, `outer`, `skew`, and `norm`. `inverse` and `cholesky` give `None` when there is no answer.
- `m.rows`, `m.cols`, and `len(v)` are constants.
- `eye()` and `zeros()` take their size from where they are used, as in `eye() - k @ h`.

See [`samples/kalman.py`](samples/kalman.py).

### Quaternions

`Quat` is a type of its own, not an array of four, so adding two is an error. It is stored as `x, y, z, w`, as nox does, and is one telemetry component of four floats. It is built by name only, because libraries disagree on the order: `Quat(x=0.0, y=0.0, z=0.0, w=1.0)`.

- `q * r` composes, turning by `r` first. `q * v` turns a `Vec3`.
- `Quat.identity()`, `from_axis_angle`, `from_euler`, and `from_rot_mat` make one. `conjugate`, `inverse`, `normalize`, `to_axis_angle`, `to_euler`, and `to_rot_mat` are methods. The formulas are nox's.

### Math

```python
from math import atan2, pi, sin
```

- `math` has `sin cos tan asin acos atan atan2 radians degrees exp log log2 log10 pow hypot floor ceil trunc isnan isinf isfinite copysign sqrt`, and `pi tau e inf nan`. A name must be imported by itself; there is no `math.sin`.
- `abs`, `min`, `max`, `round`, and `clamp` need no import. `abs`, `min`, `max`, and `clamp` also take integers.
- All of them work on each element of an array, with shapes that stretch.
- Nothing raises: `sqrt(-1.0)` is NaN. `min` and `max` give NaN if any argument is NaN. `floor`, `ceil`, `trunc`, and `round` give floats, and `round` takes halves to the even side.
- WASM and native code run the same version of Rust's libm, so they agree to the bit. The sign of a NaN is not specified.
- The constants act like literals, so `x: f32 = pi` works.
- `from math import log` hides the logger in that file. `from math import log as ln` keeps both.
- A project's own `math.py` comes before this one.

### Generic functions

```python
def update[M: int](p: Mat6, h: Matrix[f64, M, Literal[6]], r: Matrix[f64, M, M]) -> Mat6 | None: ...
def norm[T: (f32, f64), N: int](v: Array[T, N], /) -> T: ...
def last[T](xs: Slice[T], otherwise: T) -> T: ...
```

- `N: int` is a size, such as `Literal[3]`. `T: (f32, f64)` is one of the types listed. A bare `T` is any type, so a body can only borrow, move, and `copy` it.
- Each set of types and sizes compiles to its own version, and only the versions used are compiled.
- A call never names them. They come from the arguments, then from the type the result is used as, then from literals and their defaults.
- A body is checked where it is written, even if nothing calls it: once for each listed type, with stand-ins for sizes and for a bare `T`. What only one version gets wrong, such as `v[2]` when `N` is 2, is reported with that version's name.
- `N` is a type, not a value, because ty treats it so. Read a size with `len(v)`, `m.rows`, or `m.cols`.
- Functions, methods, and classes can be generic. `type` aliases and exported functions cannot yet.

A class works the same way, and its type can also be written:

```python
class Ring[T, N: int = Literal[8]]:
    _items: FixedList[T, N]
    ...

a: Ring[Imu] = Ring()
b = Ring[i64, Literal[4]]()
```

- Only a class's type parameters can have defaults.
- With `@derive(Copy)`, a version is `Copy` if all its fields are.
- A method can add type parameters of its own. A static method has only those, because ty does not let it use its class's.
- A generic class cannot contain itself, not even with other types. A union cannot hold two versions of one class, because a `match` could not tell them apart.
- A `State` can be generic, but a frame that a system publishes or reads cannot, because telemetry has one name for each.

### Base classes

```python
@dataclass_transform(kw_only_default=True)
class Record:
    id: i64 = 0

    def label(self) -> i64:
        return self.id * 10

class Point(Record):
    x: f64

def newest[T: Record](a: T, b: T) -> T:
    return copy(b) if a.id < b.id else copy(a)
```

- A class extends at most one other. It has the fields of its base, which come first, and its methods. It cannot replace either, so what a call runs is known where it is written.
- A `Point` is not a `Record`: no parameter of type `Record` takes one. `T: Record` does, and compiles a version for each class. Its body can use only what a `Record` has.
- `@dataclass_transform` makes dataclasses of all that extend a class, without `@dataclass` on each. That is how `Frame` and `State` are written, in `metor.fsw`. Without it, a class that extends a dataclass says `@dataclass` too.
- A class can extend one version of a generic class, as in `class Temp(Reading[f64])` or `class Tagged[T](Reading[T])`.
- A class that has its own `__init__` cannot be extended yet.
- The base is laid out as it is alone, with the padding at its end, and the other fields follow. So a method of the base that writes all of `self` leaves them alone.
- ty follows Python in giving no parameters for the fields of the class that has `@dataclass_transform`. The compiler does. The stubs for `Frame` work around this, by putting `timestamp` in a class between.

### Text

```python
class Status(Frame):
    name: FrameStr[Literal[16]]

def label(mode: Mode) -> str:
    return "safe" if mode == Mode.SAFE else "moving"

def total(line: str) -> f64:
    sum = 0.0
    for field in line.split(","):
        x = f64.parse(field.strip())
        if x is not None:
            sum += x
    return sum

def summary(status: Status, rate: Vec3) -> FrameStr[Literal[64]]:
    line: FrameStr[Literal[64]] = f"{status.name:>8} {rate:.2f}"
    if norm(rate) > 0.1:
        line += " spinning"
    return line
```

- A `str` owns nothing: it borrows, as a `Slice` does. One in quotes borrows nothing either, so a function can return it.
- A `FrameStr` is laid out as Rust's: the text, and then NULs to the end. Telemetry shows it as text. It goes wherever a `str` does, and any text can be stored in one. Text that does not fit is cut at a character, and so is text with a NUL. It is an error for text in quotes not to fit.
- A frame from Rust can hold bytes that are not UTF-8. The text ends before the first of them.
- `len(s)` and `s[2:5]` count bytes, as in Rust and unlike in Python. A range that ends inside a character traps. `s[0]` is an error, because it could be part of a character; `s.as_bytes()[0]` is a byte.
- Text has `==`, `in`, `startswith`, `endswith`, `find`, `strip`, and `match`. `strip()` removes ASCII spaces, not all of Unicode's.
- `s.split(",")` works only in a `for`, and copies nothing.
- `i32.parse(s)` and `f64.parse(s)` take what Rust's `parse` does, and give `None` for anything else. So `nan` and `inf` are floats, and `" 1"` and `1_000` are not numbers.
- An f-string makes a `FrameStr`: the one that is wanted, or else one with room for the longest text it could make. `f"{x:.2f}"` alone takes 339 bytes, because an `f64` can have 309 digits, so give it a type where the stack is small. A `str` of any length in an f-string that has no type is an error.
- `line += text` adds to a `FrameStr`, and cuts what does not fit. `a + b` is an error that suggests an f-string.
- `{x}` takes numbers, `bool`, text, enums, and arrays of up to 16 numbers. An enum is the name of its member, without its class. In an array, the format applies to each number.
- Formats give what CPython's do, and the tests compare them: fill, alignment, sign, `#`, `0`, width, precision, and `d`, `x`, `X`, `o`, `b`, `f`, and `e`. Without one, a float has the fewest digits that read back as the same float. `g`, `%`, `,`, `_`, `!r`, `{x=}`, and a width from a variable are errors.

### The prelude

[`src/prelude.py`](../src/prelude.py) holds what every module sees without importing it: `Mat3`, `Quat`, `norm`, `cross`, `inverse`, and others, in the dialect itself. A module's own names come first. A few things stay in the compiler because no signature describes them, or because they emit one instruction: `dot`, `vec3`, `eye`, `zeros`, `len`, `copy`, `range`, `abs`, `min`, `max`, `round`, `clamp`, conversions, and `log`.

### Logging

```python
log.info("mode changed", to=mode.mode)
```

`log.debug`, `log.info`, `log.warn`, and `log.error` work in any function. The message is text, and the rest are named fields: a scalar, an enum, an array of up to 16 numbers, or text. The module stores an index and the raw values, and the host turns them into a line with the file and line number. Text in quotes stays in the manifest. An f-string is formatted on board, and that and other text is copied, up to 127 bytes. So prefer fields to an f-string where a line is logged often.

### Ownership

| Written | Means |
|---|---|
| `x: T` | Read-only borrow. A copy if `T` is `Copy` |
| `x: mut[T]` | Exclusive borrow |
| `x: own[T]` | The callee takes `x` |
| `-> T` | The caller owns the result |
| `-> Slice[T]` | A view into some borrowed argument. `-> ref[T]` will be the same for one value |
| `-> mut[T]` | A part of a `mut` argument, which the caller can change |
| `-> new[T]` | A place for a `T` that the caller has to fill in. Only `__enter__` returns one |

A method says the same of `self`, which is a read-only borrow without a type:

```python
def payload(self) -> Slice[u8]: ...             # read-only borrow

def push(self: mut[Self], data: Slice[u8]) -> bool: ...  # exclusive borrow

def finish(self: own[Self]) -> Report: ...      # takes `self`
```

`mut`, `own`, `new`, and `ref` are lowercase because they say how a value is passed, and are no types of their own. `Self` is a builtin. The `self` of `__init__` has no type either: it always writes to it.

`b = a` moves unless the type is `Copy`; using `a` afterwards is an error. Only whole values move: `b = a.part` is an error that suggests `copy(..)`. `copy(a)` copies explicitly. Values are dropped at the end of their scope.

A returned view counts as borrowing *every* borrowed argument that its type could look into, so no annotation is needed to say which.

A loan lasts until the last use of the view that holds it, so there are no lifetimes to write. Two rules keep call order out of the way:

- `mut` arguments are lent after the others are read, so `d.skip(d.consumed)` works.
- Operands and arguments are read left to right. In `p.x + bump(p)`, `p.x` is the value from before the call.

`borrow` gives a part of something a short name, which can change it:

```python
f = borrow(self.filters[i])
f.gain = 2.0
f.taps.append(x)
```

- `f` is a mutable borrow until it is last used. Until then nothing else can use `self.filters`, not even another element, because lending one element lends them all.
- `f` cannot be assigned as a whole, returned, or stored, and `x = f` copies or is refused. `f = borrow(..)` can lend it something else of the same type.
- What `f` holds can borrow only what it did already, as with a `mut` parameter.
- Scalars, optionals, and slices cannot be borrowed so. It is not spelled `mut(x)` because ty cannot see one name as a type and a function, and gave `f` no type.

A function can lend a part of what it was lent, by returning a `mut[T]`:

```python
def pick(self: mut[Self], i: usize) -> mut[Filter]:
    return self.filters[i]

bank.pick(2).taps.append(x)
f = borrow(bank.pick(i))
f.gain = 2.0
```

- The result borrows every `mut` argument until it is last used, whatever their types.
- `bank.pick(i).gain = 2.0` is refused, because Python would call `pick` after working out the value. Use `borrow` first.
- `return` takes something with a name, or a part of it, that outlives the call. `f = bank.pick(i)` copies or is refused.
- What a host calls cannot return one, because the host would not know how long it lasts.

### `with`

Any class with `__enter__` and `__exit__` can be in a `with`:

```python
class Table:
    def __enter__(self: mut[Self]) -> new[Row]:
        return self.rows[self.count]

    def __exit__(self: mut[Self], *_: object) -> None:
        self.count += 1

with table as row:
    row.x = 1.0
    row.y = row.x * 2.0
```

- The `with` borrows `table` until the end of the block, and a value that has no name lives as long. If neither method takes `mut[Self]`, that borrow is read-only. Neither can take `own[Self]`.
- What `as` names is whatever `__enter__` returns. If that is a `mut[T]` or a `new[T]`, the name ends with the block, and another `with` can then use it for something else.
- A `new[T]` starts with only the fields that have a default. Reading another before it is set is an error, as in `__init__`, and so is any way out of the block that leaves one unset. `T` is a class without an `__init__` of its own.
- `__exit__` runs at the end of the block, and at a `return`, `break`, or `continue` that leaves it. What is returned is worked out first, and cannot borrow something that `__exit__` changes. A trap ends the whole system, so nothing runs.
- `__exit__` takes `*_: object`, because Python passes it three arguments and ty checks that. There are no exceptions here, so nothing can use them. It returns nothing.
- `with a as x, b as y:` is one inside the other.

A `Slice` or a `str` can be stored: in a class, a list, an array, a tuple, or an optional, and in any of those inside another. Whatever holds one borrows what it does, for as long as it is used:

```python
@dataclass
class Reader:
    rest: Slice[u8]

    def take(self: mut[Self], n: usize) -> Slice[u8]:
        first = self.rest[:n]
        self.rest = self.rest[n:]
        return first
```

- What `take` returns borrows the bytes, and not the `Reader`, so `a = r.take(2)` and then `b = r.take(2)` works. If a class also has a list of bytes or a `FrameStr`, a result could look into that, and so it borrows both.
- A local can be given a new borrow, as in `r.rest = other` or `names.append(s)`. It then borrows both the old and the new, until all of it is replaced.
- Through a `mut` parameter, a borrow can only be replaced by one that the same argument already holds, or part of one: `self.token = self.text[:n]`. For anything else, the caller could not know what its value now borrows. Text in quotes borrows nothing, so it can go anywhere. `__init__` can store any argument, or part of one.
- An element of a list of text borrows the text, and not the list, so it can stay after the list is cleared. A slice of the list borrows both.
- A type parameter that you write cannot be a type that borrows yet, so there is no `Stack[str]`. `FixedList[str, N]` and the other builtins can.

[`samples/rejected.py`](samples/rejected.py) lists thirteen errors the compiler must report, and the tests check each message. [`samples/rejected_config.py`](samples/rejected_config.py) holds one more, which waits for config.

### Failure

- Expected failures are values: `def decode_pvt(p: Slice[u8]) -> Pvt | BadLength`.
- Bugs trap: a bad index, an integer division by zero, a stack overflow. Arithmetic and conversions never do, except that division, so check untrusted numbers before computing with them, not after. A trap ends that system, not the process.
- There is no `raise`, `try`, or shorthand for passing an error up. Either could be added later as sugar for the union form.
- An infinite loop runs out of fuel in WASM. In native code nothing stops it.

### Exports

`@export` marks a function that a host can call. Any program can be the host: the compiler does not know what the function is for. A host that has kinds of functions names them:

```python
task = export("task")

@task
def poll(count: mut[Counter], *, limit: i32 = 10) -> bool: ...
```

The manifest then lists `poll` with the tag `task`, its documentation, and its parameters: how each is passed, its type, its size, its default, and the line it is on. Types are described in full, down to the fields of each class and the classes it extends. So a host can check its own rules, and say where one is broken. Only marked functions are exported, and they cannot be generic.

For each class that such a function takes, the module also exports `module.Class.__init__`, so that the host can make one: the `__init__` it has, or if every field has a default, one without parameters.

### Nodes

A `@node` is a function that remembers. What it remembers is each `mut` parameter that has a default, which is made once for each call in the source, before the first step:

```python
@node
def delta(x: f64, *, state: mut[DeltaState] = DeltaState()) -> f64:
    last = state.last
    state.last = x
    return 0.0 if last is None else x - last

@node
def difference(x: f64, y: f64) -> f64:
    return delta(x) - delta(y)  # two memories
```

- **Only a node can leave the memory out**, because it has room for it. Its own caller keeps that, and so on up to an exported function, whose memory the host keeps. Any function can pass one of its own instead: `delta(x, state=s.dx)`.
- **A call that is not reached does not advance**, as in the branch of an `if` that is not taken.
- **A call in a loop has to pass its memory**, since all its rounds would share one.
- Without `@node`, such a default is made anew each time, as for any other parameter.

The compiler lays the memory out, so it has a fixed size, and nothing is allocated. The manifest says how large it is, what is in it, and which function fills it in. A host's decorator can make its functions nodes, as in `system = export("system", node=True)`.

`metor.nodes` has a few that are often needed: `edge`, `every`, `held_for`, and `delta`. It is an ordinary module that a host can offer, and metor does. [`samples/health.py`](samples/health.py) uses them. [`nodes.md`](nodes.md) has the reasons and all the rules.

### Systems

A host that only has an expression can put it in a function. `Compiler::returned` gives the type of what a function returns, whatever it says it returns, which is what the host needs to write that function's head. metor-panel does this for the `=` expressions of its pickers: components become parameters, and calls that remember something, such as `delta(x)`, become methods of a state class that it writes. The compiler knows of neither.

metor is a host with functions of its own. `metor.fsw` is a short module in the dialect, which `metor pack dev` gives to every pack, and all the rules below are checked when the pack loads.

```python
from metor.fsw import system

@system
def detumble(
    state: mut[DetumbleState],
    *,
    estimate: AttitudeEstimate,
    mode: ModeCmd | None,
    sensors: Sensors | None,
    k_detumble: f64 = 0.00005,
) -> MtqCmd | None: ...
```

- **Inputs** are the arguments whose type is a `Frame`, and hold its newest sample. `T | None` receives `None` until a sample arrives. A plain `T` keeps the system from running until then.

  `mut[Input[T]]` gives every sample instead, as Rust's `Input` does, and never keeps the system from running:

  ```python
  @system
  def filter(state: mut[FilterState], *, imu: mut[Input[Imu]]) -> Rate:
      for sample in imu.drain():
          state.add(sample)
      ...
  ```

  `drain()` reads all the unread samples, as a `Slice[T]` that stays until the step ends. `latest()` returns a copy of the newest unread one, or `None`, and skips those before it. As in Rust, it leaves that one unread, so it returns it again until a newer one arrives. What a step does not read stays for the next. If the system falls so far behind that the rings fill, its producers drop new frames, and log that. Unlike Rust's `drain()`, samples of several producers come ordered by their timestamps, and on a tie by which producer was connected first.
- **Parameters** are the other arguments. Their defaults are written once, here.
- **State** is the argument before the `*` whose class extends `State`. If the class has an `__init__`, that takes parameters too, and `target.py` builds the state with them, as in `amplify(Gain(gain=3.0), imu=imu)`. It can leave the state out if all of them have defaults.
  Every system can call nodes too, whose memories metor keeps beside the state.
- **The time** of the cycle is an argument before the `*` that is a `Timestamp`. A system that needs no state, or no time, does not list it.
- **Outputs** are parameters before the `*`, or else the returned frame. `-> T | None` publishes nothing when it returns `None`.

  ```python
  @system
  def nav(
      state: mut[NavState],
      estimate: mut[Output[AttitudeEstimate]],
      health: mut[Output[NavHealth]],
      *,
      sensors: Sensors,
  ) -> None:
      with estimate.frame() as o:
          o.q = state.q
          o.rate = sensors.gyro - state.bias
      if state.n % 100 == 0:
          health.write(NavHealth(...))
  ```

  `frame` gives a place for a frame, which is published if the block ends or returns. Every field without a default has to be set by then, and one field can use another. `write` publishes a whole frame, which it copies. Both are ordinary code in `metor.fsw`.

  Each output publishes at its own rate. `Output[T, Literal[8]]` holds 8 frames per step, and `Output[T]` one. If there is no room, the frame is dropped, which the host counts and logs. `write` then returns `False`, and a `with` still runs its block, which fills in a spare frame. So each output takes memory for one more than it holds. Frames go out when the step ends, so a step that traps publishes none. Unlike Rust, what it wrote before the trap is lost too. A function can take a `mut[Output[..]]` as well.
- A `Frame` starts with a `timestamp`, which is `Timestamp.MIN` unless the system gives another. metor replaces that with the time of the cycle when it publishes the frame. The compiler adds named, zeroed padding. metor refuses a frame that holds what others could not read, such as a `usize` or an optional value.

### Wiring

Config is the same language. **Calling a system makes a node, and its result stands for the frames the node will publish:**

```python
estimate = s.add("nav", nav(sensors=sensors, gps=gps))
out = s.add("ctrl", ctrl(estimate=estimate, gps=gps, mode=cmd, ...))
```

`@system` takes the outputs and the time out of the signature, so a call passes the state, inputs, and parameters only. A system with several outputs gives a tuple of them, in order: `estimate, health = s.add("nav", nav(sensors=sensors))`. ty knows their types but not their names, so it cannot tell when two of one type are swapped. The stubs need an overload for each number of outputs, so a system has at most 16.

An `Input[T]` connects to the same ports as a `T`. ty sees a port as its frame, so in the stubs a `Frame` has `Input`'s methods too, which only our compiler refuses. For the same reason ty rejects a frame with a field named `drain` or `latest`.

This is close to today's `target.py`, and it makes wiring ordinary typed calls. In ty's language server, passing `gps` as `sensors` is an error, and `estimate.` completes to the frame's fields. Neither needs generated stubs for systems written in the dialect. Rust packs appear as a stub derived from their manifest ([`samples/adcs_pack.pyi`](samples/adcs_pack.pyi)).

`target.py` is an ordinary program. It compiles to WASM like any other module, and `metor` runs it under wasmi on the build machine. `Target`, `add`, and `publish` are library calls into Rust that fill in the coordinator's own config structs. There is no compile-time interpreter and no second set of evaluation rules.

- **Ports are typed handles.** `nav(...)` returns a `Port[AttitudeEstimate]`, whose fields are ports too. Branching on one or doing arithmetic with it is therefore an ordinary type error. Our stubs show ty the plain frame type, so only our compiler reports it. Ports are `Copy` ids, so holding one does not borrow the `Target`.
- **Config reads what the library offers.** The language has no I/O of its own. `env()` is an ordinary function in `metor.config`.
- **Errors keep their line.** Wiring mistakes that types cannot catch appear when the program runs, so each config call passes its source location to Rust.
- **Constants fold, and nothing more.** `HEADER_LEN + 2` is computed by the compiler. Lookup tables are not. If they are wanted later, a pure function can run through the same WASM path.

Inside a system, another is an ordinary function, and calling it runs it.

### Bundles

`metor build` runs `target.py`, resolves the deployment, and writes one bundle per target:

- the target's resolved config;
- every pack it uses, native or WASM, dialect systems included;
- a manifest with the triple, the pack ABI version, and a hash of each file.

`metor run` accepts a bundle and needs no source, Python, or compiler. The vehicle flies the config that was checked, because `target.py` does not run again there. Resolution happens before bundling because it needs every target's packs, and a bundle carries only its own.

This replaces the JSON that `metor build` writes today, which refers to packs by directory instead of carrying them. JSON remains as the config's saved form in a bundle, the handoff to child processes in `metor run`, and the parameters of Rust packs.

**Deferred: linking a bundle into one static binary.** Pack crates already build as Rust libraries with a plain `pack()` function, and the coordinator builds from the same structs either way, so nothing here rules it out. It would make a target one file, and cost slower builds and live loading of code unknown at build time.

### Testing systems

`run` makes one instance of a system. Each call is one step, and state persists between steps:

```python
from metor.testing import run

step = run(detumble)
assert step(estimate=estimate, mode=None, sensors=None) is None
assert step(estimate=estimate, mode=ModeCmd(mode=Mode.DETUMBLE), sensors=None) is not None
assert step.state.mode == Mode.DETUMBLE
```

ty checks the arguments against the system's own signature. `step.now` sets the cycle's time. See [`samples/test_systems.py`](samples/test_systems.py).

## What the samples showed

1. **The UBX parser needs no stored borrows.** The Rust `next_message` returns a struct that borrows the buffer. The port was written when nothing could hold a borrow, so it is a cursor instead: `advance()` steps, and `payload()` lends the bytes. While the caller holds that view, `push` is a compile error, so it is as safe as the Rust. The compiled port gives the same messages as the Rust on fuzzed streams.
2. **Doing without them is not free.** Rust's `NavSat<'a>` iterator holds a payload, and would have had to become an indexed function. So a class can now hold a borrow. It still needs no lifetimes, because a call cannot make an argument borrow something new.
3. **Files should end in `.py`.** I had proposed our own extension, but ty then cannot resolve imports between files. A project file marks the dialect instead.
4. **`self: mut[Self]` was the noisiest part.** Three of the deframer's five methods need it. They used a `@mut` decorator for a while, but ty stops checking calls to such methods if `mut` is a decorator and a type as well.
5. **Sizes are clumsy.** ty wants `Literal[2568]`, so named capacities need a `type` alias, and arithmetic in types gives false errors.
6. **Outputs went through three designs.** A dataclass of returned frames could not publish twice in a step, and ty saw its optional fields as optional ports. Writing through a context argument needed another name. Parameters match Rust, and `@system` can remove them from the call.
7. **ty misses some things our checker must catch**: everything in `rejected.py`, and connecting a feedback loop to the wrong frame type.

## The compiler

```
source → items → lower and check ─┬→ borrow check
                                  └→ MIR ─┬─ wasm-encoder ─→ systems, target.py
                                          └─ LLVM (feature) ─→ systems
```

One crate, one module per stage. Split it when something outside needs a part.

### Salsa queries

| Query | Key | Reruns when |
|---|---|---|
| `items` | file | the text changes |
| `signature`, `class`, `layout` | definition | its own head, or a type it names, changes |
| `lower` | function | its body, or a head it uses, changes. Includes the borrow check |
| `code` | function | its MIR changes |
| `link` | file | any `code` it holds changes |

`items` parses with ruff and rebuilds the tree in our own types, with positions relative to each definition. `lower` checks a body and emits MIR in one pass; split it when an editor needs typed expressions without MIR. A constant is lowered again wherever it is used, so its readers rerun when it changes. A method is a definition of its own, named `Class.method`, so editing one recompiles only it. A generic function is keyed by its types and sizes too, so each version is a query of its own.

Two rules keep this effective:

- **Bodies depend on signatures, never on other bodies.** Signatures are therefore always written in full. Inlining is the exception: it reads callee MIR, and `code` then depends on it.
- **No absolute positions outside `items`.** Later stages name syntax by an id relative to its definition, so adding a line at the top of a file does not invalidate everything below. Diagnostics turn ids into spans at the end.

Salsa's fixed cost turned out to be small. Median times from `examples/compile_time.rs`, on x86-64:

| Source | Cold | After an edit |
|---|---|---|
| Two lines | 0.063 ms | 0.004 ms |
| `detumble.py` and its contracts | 0.19 ms | 0.049 ms |
| `ubx.py`, 193 lines | 0.34 ms | 0.14 ms |
| 1,000 functions, 10,000 lines | 9.2 ms | 5.2 ms |

A new compiler parses the prelude first, which is about 0.05 ms of each cold time. About half of the last edit is ruff reparsing the whole file.

### MIR

- Machine scalars, addresses, and copies, all explicit. Types are gone by then.
- Structured: `if`, `loop`, `break`, `continue`, `return`, and no `goto`. Python cannot write anything else, and WASM emission becomes a walk.
- Not SSA. LLVM builds its own, and WASM has locals.
- We own layout, bounds checks, inlining, and constant folding, because the WASM path has no optimizer behind it.

### The borrow checker

Lowering records what a function does to each variable and field, in order: reads, changes, moves, and loans. `borrow.rs` turns that record into a control-flow graph and runs liveness backward and loans and moves forward. It is about 500 lines, against an estimate of 1,500–3,000, because there are no regions to infer: a variable has one set of loans, whatever its type.

What a parameter borrowed before the call is a loan too, which names only the parameter. Storing something through a `mut` parameter is allowed if every loan of it is that parameter's own. A view of a list of text has two sets, one with the list and one with only what the text borrows, so that an element does not keep the list lent.

A `with` needs no rules of its own. What it entered is a variable without a name that borrows the value, so a use of the value in the block conflicts with `__exit__`, which comes later. A `mut[T]` result is passed as a slice of one, so neither backend knows of it.

It tracks fields but not elements, so lending `xs[0]` lends all of `xs`. A function with no loans or moves skips it.

### Backends

**WASM.** No linker and no toolchain. Output stays within what wasmi is configured to accept: 32-bit memory, and one table. Only libraries use SIMD; the compiler emits none itself.

**nox does the matrix work.** Products, transposes, inverses, and Cholesky factors are nox functions, which the prelude names with `@extern`. They are compiled once into `src/kernels.wasm` by `scripts/regen-kernels.sh`. The linker copies in only what a program reaches. The kernels make the same calls to faer as nox does, at sizes known when they run. faer has no integers, so nox multiplies those with a plain loop, which the kernels call too. faer always uses SIMD on WASM, so wasmi is built with its `simd` feature. A program that multiplies matrices grows by about 45 KB, and reserves 1 MiB of memory that faer needs for products larger than 16×16. Work on each element is emitted directly.

**LLVM.** Behind a `native` feature, so the panel never builds it. It needs LLVM 21, which `nix develop .#native` has. `Compiler::compile_native` gives an object file for x86-64 or aarch64, and `Compiler::jit` loads the code into the process. It builds a whole module each time, with no Salsa queries of its own. An optimized build of `detumble.py` takes 9 ms and an unoptimized one 1.3 ms, against 0.2 ms for WASM.

**Both take the same MIR.** `usize` is 32 bits on every machine, and an address in memory takes 8 bytes, so layouts and results do not depend on the target. `step` and the log's record function are MIR too, in `entry.rs`.

**They agree.** With the `native` feature, every call in the tests runs in wasmi, unoptimized, optimized, and from the object that a pack ships, linked and loaded. The results, memory, logs, and traps must match to the bit. Four things may differ: which NaN it is, padding, how deep a recursion can go, and the last bits of what faer computes, because it picks its instructions for each machine. Code the compiler emits has no fast-math and no fused multiply-add.

**A trap is a status.** In WASM a trap is `unreachable`. A machine's trap would stop the whole flight process, so each native function returns a status that its callers pass on: an index or length out of range, a division by zero, or a full stack. Neither backend says where yet, because MIR does not record it.

**The WASM stack is 64 KiB.** A function whose own values need more is refused, because no call could succeed. One that fits can still trap in what it calls: an `f64` `inverse` works to about 72 by 72, and is refused from about 90. The stack is at the bottom of memory, so a full one traps and overwrites nothing.

**Nothing is global.** Each native call takes a `Context`, from `native.rs`, which holds the stack limit and the log's address. Two instances of a system can so run on two threads. A call may use 256 KiB of its thread's stack.

### Checking the compiler

The compiler emits memory accesses that nothing checks at run time, so several things check the compiler. Most are in `src/verify/`, behind the `verify` feature, which neither backend needs.

**MIR has one definition.** `semantics.rs` says what each statement and operation does. Its arithmetic is tested against exact arithmetic: every pair of 8-bit values, and near the limits of the wider types.

**Every function's MIR is checked before any code is made from it.** `check.rs` runs in every build: each local is set before it is read, types match, places known when compiling are inside their value, and every path returns. A failure is reported as a compiler bug.

**An interpreter finds unsound programs.** It runs MIR as Miri runs Rust's. Each address knows the value it points into and the borrow it came through. Lowering notes in the MIR what the borrow checker promised, which compiles to nothing, and the interpreter stops if that is not so: an access outside a value, a read of bytes that nothing wrote, a use after a move or after a call ended, or a borrow that conflicts with another. The rules are a small part of Tree Borrows. Every call in the tests runs in it beside WASM.

**Random programs look for holes.** `tests/generated.rs` writes source without knowing about borrows, and drops what the borrow checker refuses, which leaves programs at the edge of what it accepts. They must break no rule and do the same everywhere. Everything here shares one lowering, so CPython also runs each of them and must agree: `tests/common/oracle.py` adds fixed widths, value copies, and traps, and leaves the order of evaluation to CPython. `src/verify/tests.rs` writes MIR directly, for what lowering never makes. It also runs each operation alone on every backend, near the limits of its types.

**Nothing is proven.** Tests cover what they run. A prover once compared MIR with LLVM's IR for every input. It was 2.5 times the size of the backend, saw neither WASM nor what LLVM's optimizer does, and the history records no bug in the LLVM backend that it found, so it was removed. Tests run machine code only for the machine they are on, so test aarch64 on aarch64.

### Rust FFI

- Pass pointers, never structs by value. By-value conventions differ per target, and the compiler would have to reimplement each one.
- Return a status and never unwind. Whoever allocates frees. A native `f` is exported as `f.call(context, out, args...) -> status`.
- A `Slice` argument is two values, an address and a length. In memory it is an address in 8 bytes, then a `u32`. A result that is not a scalar, a slice included, goes to an address passed first.
- A union is its largest class, then a byte with the index of the one that is there. An optional is its value, then a byte that is 1 if it is there. A `FixedList` is a `u32` length, then its elements. A `FrameStr` is its bytes, aligned to 1.
- Both sides assert size and field offsets from one manifest. Start by reading types from Rust derives, and later generate Rust from the dialect.
- `@extern` calls Rust that way today. See below.
- A host that is built before the pack does not know its functions' types. So each exported one also has a caller that takes addresses, `f.invoke(context, out, args)`, where `args` lists the address of each argument. In WASM a host can already call a function whose type it learns from the module.
- `f.defaults` writes the defaults of a function's parameters, at the offsets that the manifest gives.
- The rings stay in Rust, where Kani, Loom, and Miri cover them.

An `Input` is a `Slice` of the samples that the system has not read, so it takes 16 bytes: the address of the first, and how many there are at byte 8. Reading moves its start, so the host sees how many were read from how many are left. It keeps those for the next step.

Each output's block is a count of frames written, a count of those that did not fit, both `uint32_t`, and then the frames, from byte 8 or their alignment, whichever is more. The host sets both counts to 0 before each step.

The adapter also checks enum and `bool` bytes, on inputs and parameters, so a body never sees an invalid `Mode`.

### Calling Rust

```python
@extern("filters.median")
def median(xs: Slice[f64]) -> f64 | None: ...
```

```rust
#[unsafe(no_mangle)]
pub unsafe extern "C" fn median(out: *mut f64, xs: *const f64, len: usize) -> bool { ... }
```

The name is a library and one of its functions. The linker copies that function, and what it calls, into the module. Checking the declaration compares its WASM types with the library's. It cannot see that a pointer points to the right type; that is the declaration's promise.

| Written | Rust |
|---|---|
| A scalar | The same scalar. An enum is its integer |
| Anything else, `mut[T]` included | A pointer |
| `usize` | `usize`, though a field in a struct is a `u32` |
| `Slice[T]` | A pointer and a `usize` length |
| `-> T`, not a scalar | An `out` pointer, passed first |
| `-> T \| None` | An `out` pointer, passed first, and a `bool` that says whether it was written |
| `N: int` | A `usize` after the other arguments, in order |
| `T: (f32, f64)` | A function for each, named `inverse_f32` and `inverse_f64` |

A library is a crate, listed in the pack's `pyproject.toml`. `metor pack dev` builds it, for WASM and, if the pack is native, as machine code:

```toml
[tool.metor.pack.libraries]
filters = { crate = "../filters" }
```

A string there names a WASM module that is already built, which needs no Rust toolchain. Build that as a `cdylib` for `wasm32-unknown-unknown` with `RUSTFLAGS="-C link-arg=--emit-relocs"`. That makes `wasm-ld` list every place that holds an index or an address, so our linker can put functions, constants, and function pointers anywhere. Do not strip it with `strip = true`, or run `wasm-opt` on it. An ordinary `std` crate works, with these limits:

- **No heap.** A function that can reach the allocator is refused where `@extern` names it. The rest of the library still works.
- **A panic only traps, in WASM.** Its message is not formatted, which is what would need the heap. In a native pack a panic stops the whole process, because Rust aborts where a panic would leave an `extern "C"` function. A library for flight must not panic, or must catch it.
- **It holds no state that matters.** Statics work, but live slots and replay do not know about them.

### Packs

A project of dialect files becomes a metor pack without a crate:

```toml
[tool.metor.pack]
id = "fsw"
source = "src"      # a directory of .py files; its subdirectories are not read
```

`metor pack dev` compiles every `@system` there into one WASM module and writes the same typed stubs as for a Rust pack. `metor run` and `metor watch` rebuild it when its source changes. In `target.py` it needs no `fsw.wasm(PACK)`, unless it is also native.

The module imports only `env.memory`, and carries its manifest, as JSON, in a custom section named `lang.manifest`. The host recognises a dialect pack by that section, so the resolved config, fuel and memory limits, live slots, and stored artifacts work as they do for Rust WASM packs.

- **Ports.** An input is named after its parameter, and so is an output, unless the system returns it. Then it has the name of its frame's class in snake case. Every system also has a `log` output.
- **Frames match Rust's.** The host builds the record schema `#[derive(Frame)]` would: an array of numbers is one component with a shape, any other array is one per element, and a `bool` is a `u8`. So the Rust side of an array is a nox array or a `FrameArray`, not `[f64; N]`. Connecting a frame whose layout differs from the Rust one is an error before the target runs.
- **The host owns the rings.** Each cycle it copies the newest valid sample of each input into the guest, or every one for an `Input`, calls the system, and publishes the frames it wrote. A sample with an invalid enum or `bool` logs a fault and leaves the one before it, or is skipped in an `Input`.
- **Logs go through the guest's memory.** Records collect in a 4 KiB buffer, whose address and call sites are in the manifest. The host empties it after every step, even one that trapped. Records that do not fit are counted and reported.
- **A trap or running out of fuel** logs a fault and ends that system only.
- **metor checks its own rules.** What makes a function a system is in `metor-fsw-3`, in `src/wasm/lang/system.rs`. `Frame`, `State`, `Input`, and `Output` are ordinary classes in [`metor.fsw`](../../metor-fsw-3/src/wasm/lang/fsw.py), and the compiler knows none of them.
- **The compiler stays off the vehicle.** `metor-lang` without its `compiler` feature is only the manifest types. `metor-fsw-3` has a default feature `lang` that adds the compiler for `metor pack dev`.

**WASM is the default, for flight too.** It contains what the compiler cannot rule out: fuel ends an endless loop, and a wrong `@extern` reaches only its own pack's memory. Native code is opt-in, for a pack that needs the speed and whose `@extern` functions are trusted.

**Native packs.** `native = true` in that table also compiles the pack to machine code. `target.py` then runs it natively, and `fsw.wasm(PACK)` picks the module instead, as for a Rust pack.

- **What it takes.** Building needs a `metor` with the `lang-native` feature, which links LLVM, and a C linker. It builds for the machine that `metor` runs on. Running needs none of these.
- **nox stays in the host.** The pack calls it through a table in `Context`, so matrices need no Rust toolchain. The manifest lists the functions a pack uses, and a host that lacks one refuses the pack.
- **The host does the same work.** The library exports its manifest as `lang.manifest`. One `LangStep` runs both forms, so inputs, parameters, logs, live slots, and stored artifacts do not differ. `metor pack dev` checks that both describe the same systems.
- **There is no sandbox.** Machine code has no fuel or memory limit: an endless loop hangs the target, and a wrong `@extern` can corrupt the process. An index out of range, a division by zero, and a full stack still end only their system.

### ty

Our checker may reject more than ty. ty must never reject what we accept. CI should run every accepted sample and test through a pinned ty with [`typeshed/`](typeshed), so a ty release cannot break a user's build.

## Milestones

1. **`mode.py`, then `detumble.py`, on WASM. Done.** `mode.py` gives the same bytes as the Rust. `detumble.py` matches plain arithmetic to the bit and the Rust to within rounding, because nox's `dot` adds its products in another order. Not included: trap locations.
2. **`ubx.py`. Done.** Slices, tagged unions, methods, and the borrow checker. Fuzzed streams give the same messages, refusals, and decoded fixes as `metor-ublox`. Not included, and refused with an error: `ref[T]`, list literals, `mut` of a scalar or an optional, moving a value out of a `match` on a variable, methods on enums, and names inside a `|` pattern.
3. **On the vehicle. Done.** Dialect packs run beside Rust ones under the coordinator, in live slots, and from a built deployment. The dialect `mode` drives the example's Rust controller. Not included: sequences and device access.
   **Matrices and logging. Done.** Results match nox to within rounding. The dialect `detumble` runs in the ADCS example on the real `nav` estimate, with its 6×6 covariance, and its dipole stays within 1e-16 A·m² of the Rust controller's.
   **Generic functions, `@extern`, and the prelude. Done.** Matrix functions are ordinary declarations now, with the same bits as before. Not included: inlining small functions such as `cross`.
4. **LLVM. Started.** The backend and native packs are done, on x86-64 and aarch64. The aarch64 code has run only under qemu, where `detumble.py` and random arithmetic give the same bytes as on x86-64. Native packs have run only on x86-64 Linux. Not done: building for another machine, Cortex-M, and trap locations.
5. **Shared definitions.** Contracts written once, with Rust generated from them.
6. **Config.** Strings, lists, a heap, and `metor.config` in Rust. Done when `target.py` gives the same resolved config as today's.
7. **Bundles.** `metor build` writes them and `metor run` accepts them. This does not depend on the dialect, so it can come at any time.

`Pool`, `Handle`, `list`, and a heap wait until something needs them; milestones 1 to 4 do not.

## Trying it out

`just lang-repl [FILE.py..]` is a prompt. It needs no LLVM.

```text
>>> v: Vec3 = [1.0, 2.0, 3.0]
>>> v * 2.0
[2.0, 4.0, 6.0] : Vec3
```

The entries are one function, which is compiled to WASM and run from its start each time. Nothing in the language can tell, so types, moves, and borrows work between entries as they do between lines. An entry that is refused or traps is not kept. `:help` lists the commands. It cannot run systems.

## Checks

Run from this directory. `uv` provides ty, ruff, and Python.

| Command | Checks |
|---|---|
| `cargo test -p metor-fsw-3 --test lang` | Dialect packs in the real host: frames against Rust ones, parameters, faults, limits, slots, and `metor pack dev` |
| `cargo test -p metor-lang` | The compiler: samples against Rust, integers against exact arithmetic, evaluation order, refused programs, and what an edit reruns |
| `cargo test -p metor-lang --features verify` | The same, with every call also run by the interpreter, and random programs |
| `cargo test -p metor-lang --features native,verify`, in `nix develop .#native` | The same, with every call also compared with machine code |
| `just lang-check`, from the repository's root | Everything above, lints, each feature set, and whether `src/kernels.wasm` is stale |
| `cargo test -p metor-lang --features repl --test repl` | What the prompt answers |
| `scripts/fuzz.sh [SECONDS]` | Any source, library, or manifest is refused or works, and an edit gives what a new compiler would |
| `scripts/miri.sh` | The unsafe code beside a native pack, and the kernels' allocator, have no undefined behavior |
| `uvx ty@1.5.0 check` | The samples type-check against our stubs |
| `uv run --no-project -p 3.14 python -B check/test_samples.py` | The ported UBX, NAV-PVT, and dipole tests pass, with wrapping integers |
| `uv run --no-project -p 3.14 python check/lsp.py` | What an editor shows |
| `uvx ruff check samples check && uvx ruff format --check samples check` | Lint and format |

`METOR_PROGRAMS` sets how many random programs the tests make, and `METOR_SEED` where they start. The random programs need Python 3.12 or later, as `python3` or what `METOR_PYTHON` names.

`test_samples.py` runs under CPython with a shim, so it tests logic only. It cannot check ownership; the compiler's own tests do. Nothing yet checks `target.py`'s output.

## Research

[Backends](research/backend.md), [memory models](research/memory.md), [ruff and ty](research/ty.md), [metor's needs](research/metor.md), [prior art](research/prior-art.md), [Imre](research/imre.md). They record the evidence as gathered on 2026-12-24. Where they disagree with this document, this document wins: `backend.md` recommends Cranelift, and `ty.md` advises against starting with Salsa.
