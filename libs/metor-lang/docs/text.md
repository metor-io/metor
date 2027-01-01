# Text and logs

How `metor-lang-next` makes text without a heap, and how a program logs. These are two things: text knows nothing of logs, and logs only need a `str`. Agreed 2026-12-31. The [order](#order) is built, but for `split`.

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

The compiler knows these things of text: what is in quotes, f-strings, that `FixedStr` becomes `str`, and `+=`. The rest is in the language.

The bytes of a program's texts are in the module, each once, after its stack. `heap_base` is after that. So a module can need more than one page of memory to start with, and its import says how many.

### f-strings

An f-string adds each of its parts to a `FixedStr`, in order. `f"{name}: {rate:.2f}"` adds `name`, then `": "`, then `rate`. Versions of `FixedStr._format` in the prelude say how to add each type.

- **All values are worked out first**, from left to right, and then added. So `line += f"{len(line)}"` adds how long `line` was, as in Python. `line += f"{line}"` is an error, since it would read what it changes.
- **Nothing is added after a part that does not fit.** All values are still worked out.

- **It needs a place to go**: a `FixedStr` that is wanted there, or the one before a `+=`. `x = f".."` alone is an error that asks for a type. The original gave it room for the longest text that it could be, which is 339 bytes for one `{x:.2f}`.
- **`{x}` takes** numbers, `bool`, text, enums, which show the name of their member, and arrays and slices of numbers with one or two dimensions. A class can have a `__str__`, which returns a `FixedStr` of the size it needs, or a `str`.
- **What is after the `:` is as in Python**: `.3f`, `.2e`, `04d`, `x`, `#06x`, `b`, and a width with a fill, an alignment, and a sign. If it does not suit the type, that is an error when compiling. An integer does not take `.2f`, so write `f64(n)`. What it is for an array is for each number in it.
- **`{x=}` shows `x=1.5`**, as in Python. Text has no quotes there.
- **An extern formats numbers**, in `metor-lang-std`. There is one for each type, such as `metor_format_f64`, and `metor_format_text` for text with a width. None of them allocates. The style is a `u64` that the compiler packs.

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
type _Line = FixedStr[Literal[256]]

@extern("metor_log")
def _write(level: Level, text: Slice[u8], file: Slice[u8], line: u32, /) -> None: ...

@extern("metor_log_enabled")
def enabled(level: Level, /) -> bool: ...

@overload
def warn(text: str, /, *, at: Location = caller()) -> None: ...

@overload
def warn(text: ref[_Line], /, *, at: Location = caller()) -> None: ...
```

- **The host decides where a line goes.** In `metor-fsw-3` that is the system's log port, in the panel its console, in a test a list, and in firmware a UART. A program that does not log imports nothing.
- **A line gets there at once.** So those before a trap are not lost, and there is no buffer to fill up.
- **`debug`, `info`, `warn`, and `error`** are the levels, which are 10, 20, 30, and 40, as in Python.
- **`caller()`** is where the call is that uses it as a default, as `#file` and `#line` are in Swift. It is a `Location`, with the name of the module and the line. It is not only for logs. A function that logs for others passes theirs on, as in `def check(x: f64, *, at: Location = caller())` and `log.warn("..", at=at)`.
- **An f-string has room for 256 bytes**, which the second version says. Text in quotes takes the first, and is not copied.
- **A host in Rust that runs WASM** calls `add_log_to_linker` in `metor-lang-std` with two closures: one says which levels it wants, and one gets each line. A program that is machine code links to a `metor_log` of its own.

**The text is made before the host can drop the line.** A `log.debug(f"..")` costs the same if nobody wants it. `log.enabled(level)` asks the host first.

### What this adds to the language

- **`import log`** makes a module a name, as in Python, so that `log.warn`, `log.Level`, and `math.pi` work. `import log as l` does too. A name that starts with `_` stays private to its module.
- **An f-string can go to a function with versions**, and only to one that has a `FixedStr` there.
- **The more specific version is called**, so one for a `FixedStr` comes before one for a `str`. [Versions and operators](rewrite.md#versions-and-operators) has the rule.
- **An edit that moves a log line compiles its function again**, because its number is in there.

**There are no named fields**, as in the original's `log.info("mode changed", to=mode)`. They would need a call that takes any names, which only the compiler can do. `f"mode changed, {mode=}"` says the same to a person, and values that a program should read belong in telemetry.

## Order

1. **`str`, `FixedStr`, and text in quotes.** Built 2026-12-31.
2. **f-strings**, with the extern for numbers. Built 2026-12-31.
3. **`log`**, with `import log` and `caller()`. Built 2026-12-31.
4. **`in`, `match`, and `parse[f64](text)`.** Built 2026-12-31.
5. **`split`**, which waits for iterators, as it gives any number of parts and there is no heap.

- **`part in text`** calls the `__contains__` of a protocol, `Contains[T]`, which any class can name. An array has none, so `find(xs, x)` searches that.
- **`case "idle":`** takes a `str` or a `FixedStr`, also in an optional or a field. Text can be anything, so such a `match` needs a `case _`.
- **`parse[f64](text)`**, a function of the prelude, is `None` unless all of the text is a number, as Rust's `parse` reads it. So `" 1"` and `1_000` are none, and `nan` is one. It works for each type of number, and can leave out the type where something else says it. It calls the extern `metor_parse`. ty does not know the type of a call with one in brackets, so in an editor only `parse(text)` shows a wrong type.

`FrameStr` comes with `metor.fsw`, when that moves to this compiler.

## Limits for now

- An f-string cannot be a part of a constant or of a default.
- `{x!r}`, `{x:{width}}`, and `{x:,}` are errors.
- A body with a `T` can only show it if `T` is one of some numbers.
- `make()[1:]` is an error if `make()` returns text, as it is for any class. Its length is needed first, so give it a name.
