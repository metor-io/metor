# Text and logs

How `metor-lang-next` makes text without a heap, and how a program logs. These are two things: text knows nothing of logs, and logs only need a `str`. Agreed 2026-12-31. Step 1 of the [order](#order) is built.

## Where the original ended up

A module could not call its host. So a log line had to stay in memory until the host came for it, and that made `log` a part of the compiler:

- a buffer of 4 KiB in each program, which can fill up
- a list of every call that logs in the manifest, with the layout of its record
- a special call in MIR, in both backends, the interpreter, and the REPL

Text was built in as well, with 1,117 lines in `lower/text.rs` and `lower/format.rs`. Its one type that stores text, `FrameStr`, has the layout that telemetry wants.

With [`@extern`](externs.md) a program can call its host, so none of that is needed for logs.

## Text

```python
line: FixedStr[Literal[64]] = f"{name}: {rate:.2f} rad/s"
line += f", mode {mode}"
if line.startswith("nav"): ...
```

Both types are classes in the prelude:

| | |
|---|---|
| `str` | A view of UTF-8 that is somewhere else, around a `Slice[u8]`. Text in quotes is one |
| `FixedStr[N]` | Up to `N` bytes of text, which are in it, and how many there are. It is built as `FixedList` is |

- **Lengths and positions count bytes.** `text[a:b]` traps if that is out of range, or inside a character. There is no `text[i]`; `text.as_bytes()[i]` is a byte.
- **A `FixedStr` goes wherever a `str` does**, as an array does for a `Slice`. The other way takes a copy, so it has to be written: `f"{text}"`.
- **Text in quotes can be stored in a `FixedStr`.** It is an error if it does not fit.
- **`line += text` adds to a `FixedStr` where it is.** What does not fit is cut at a character, without a trap. `line.append(text)` does the same, and returns whether all of it fit.
- **`==` compares any two of them.**
- **`b"abc"`** is an `Array[u8, Literal[3]]`.

The compiler knows these things of text: what is in quotes, that `FixedStr` becomes `str`, and `+=`. The rest is in the language.

The bytes of a program's texts are in the module, each once, after its stack. `heap_base` is after that. So a module can need more than one page of memory to start with, and its import says how many.

### f-strings

An f-string adds each of its parts to a `FixedStr`, in order. `f"{name}: {rate:.2f}"` adds `name`, then `": "`, then `rate`. Versions of one function in the prelude say how to add each type.

- **It needs a place to go**: a `FixedStr` that is wanted there, or the one before a `+=`. `x = f".."` alone is an error that asks for a type. The original gave it room for the longest text that it could be, which is 339 bytes for one `{x:.2f}`.
- **`{x}` takes** numbers, `bool`, text, enums, which show the name of their member, and arrays of numbers. A class can have a `__str__` that returns a `FixedStr` of the size it needs.
- **What is after the `:` is as in Python**: `.3f`, `.2e`, `04d`, `x`, `#06x`, `b`, and a width with a fill, an alignment, and a sign. If it does not suit the type, that is an error when compiling.
- **`{x=}` shows `x=1.5`**, as in Python.
- **An extern formats numbers**, in `metor-lang-std`.

### `FrameStr`

Telemetry wants text that ends with a NUL and has no length. That is for `metor.fsw`, as an ordinary class. `FrameStr(line)` copies text into one. In the original this was the only type for text, but then each `+=` has to look for the end first.

### Why not defmt

defmt sends a number for the text and the raw values, and a computer on the ground makes the text. That is fast and small. But it makes text a part of logging, it only works with the exact build that sent it, and it cannot fill a field of a frame.

If that is ever needed, Python's `t"{x}"` would suit it. It is a value with the parts of the text, which nothing has formatted yet.

## Logs

```python
import log

log.warn(f"singular innovation, {r=}")
```

`log` is a module that comes with the compiler, as `math` does. This is about all of it:

```python
type Line = FixedStr[Literal[256]]

@extern("metor_log")
def _write(level: Level, text: Slice[u8], file: Slice[u8], line: u32, /) -> None: ...

@overload
def warn(text: str, /, *, at: Location = caller()) -> None: ...

@overload
def warn(text: ref[Line], /, *, at: Location = caller()) -> None: ...
```

- **The host decides where a line goes.** In `metor-fsw-3` that is the system's log port, in the panel its console, in a test a list, and in firmware a UART. A program that does not log imports nothing.
- **A line gets there at once.** So those before a trap are not lost, and there is no buffer to fill up.
- **`debug`, `info`, `warn`, and `error`** are the levels.
- **`caller()`** is where the call is that uses it as a default, as `#file` and `#line` are in Swift. It is not only for logs. An assertion could use it too.
- **An f-string has room for 256 bytes**, which the second version says. Text in quotes takes the first, and is not copied.

**The text is made before the host can drop the line.** A `log.debug(f"..")` costs the same if nobody wants it. `log.enabled(level)` asks the host first.

**There are no named fields**, as in the original's `log.info("mode changed", to=mode)`. They would need a call that takes any names, which only the compiler can do. `f"mode changed, {mode=}"` says the same to a person, and values that a program should read belong in telemetry.

## Order

1. **`str`, `FixedStr`, and text in quotes.** Built 2026-12-31.
2. **f-strings**, with the extern for numbers.
3. **`log`**, with `import log` and `caller()`.
4. **The rest of the original's text**: `in`, `match`, `split`, and `f64.parse(text)`.

`FrameStr` comes with `metor.fsw`, when that moves to this compiler.

## Limits for now

- `make()[1:]` is an error if `make()` returns text, as it is for any class. Its length is needed first, so give it a name.
- A dataclass with a `FixedStr` in it has no `==`.
