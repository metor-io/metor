# Wrappers: classes that ordinary code works on

Status: agreed 2026-12-31. `__apply__` is built in `metor-lang-next`. Since 2027-01-01, so are `@impl`, the protocols for `math`, and `Real`. Units are not.

A wrapper is a class around a `T` on which code for a `T` still works: a value that may be invalid, a number with a unit, a number with its derivative. [Signals](signals.md) are apart from this, see the end.

## The rule

For a call, an operator, a field, or an index that is used on a wrapper:

1. If it takes the wrapper, it is called. The wrapper has a method for it.
2. Otherwise the wrapper's `__apply__` runs it on what is inside.
3. If the wrapper has no `__apply__`, it is an error.

Only `__apply__` is new. The first step is protocols, as they are now.

## `__apply__`, the default

```python
@derive(Copy)
@dataclass
class Checked[T]:
    value: T
    is_valid: bool

    @overload
    def __apply__[R](self, f: Fn[[T], R]) -> Checked[R]:
        return Checked(f(self.value), self.is_valid)

    @overload
    def __apply__[U, R](self, f: Fn[[T, U], R], other: Checked[U]) -> Checked[R]:
        return Checked(f(self.value, other.value), self.is_valid and other.is_valid)
```

| Written | `f` |
|---|---|
| `sqrt(x)` | `sqrt` |
| `x + 1.0` | adds `1.0`. What is not wrapped is part of `f` |
| `x.rate` | reads the field |
| `x * y`, both wrapped | multiplies its two arguments, with `y` as the `other`. Without a version for two values, an error |
| `f(x, y, z)`, all wrapped | first one that makes a tuple of `x` and `y`, then one that runs `f` on that and `z` |

- **It happens by itself.** ty does not know of it, and reports `x + 1.0` for the classes of a user. We accept that.
- **What the class has comes first.** `x.is_valid` is its own field.
- **Nothing that changes an argument is applied.** A `mut[T]` needs the value itself.
- **`if`, `and`, and `while` are not applied.** They need a `bool`, and a `Checked[bool]` is none.
- **What is not wrapped runs first, and once.** It then has to be `Copy`, since `f` could be called many times.
- **`f` cannot return a `Slice`**, as for any `Fn`.
- **A wrapper in a wrapper works.** The inner one runs what is applied, and the outer one runs that.
- **Two different wrappers in one operation are an error**, since either could be the outer one.

## What the default gets wrong

A wrapper says what an operation does by having the method for it. Operators have one already. A function has one if it was written with a protocol, as `str` is:

```python
class Sin(Protocol):
    def sin(self) -> Self: ...

def sin[T: Sin](x: ref[T], /) -> T:
    return x.sin()
```

Each function of `math` has such a protocol, so that a class can have only some of them. `Real` is all of them, and the operators:

```python
class Real(Sin, Sqrt, ..., Protocol): ...
```

**A wrapper without an `__apply__` refuses all it has no method for.** That is as useful as the default:

| | `__apply__` | Methods |
|---|---|---|
| Validity, timestamps | yes | few or none |
| Units | no, so `sin(metres)` is an error | `+`, `*`, `/`, `sqrt` |
| Derivatives | no, as it would lose the slope | all of `Real` |

**A function without a protocol cannot be given a meaning by a wrapper.** `def lookup(x: f64) -> f64` is applied, or is an error.

**The default runs a function as a whole.** In `length(checked)`, where `def length(x: f64)` calls `sqrt`, that `sqrt` gets an `f64`. So a `sqrt` that `Checked` has is not used there. If it should be, `length` takes a `T: Real`.

## Worked example: `Dual`

Derivatives are not planned. This only shows that the rule can express them.

```python
class Dual(Real):
    value: f64
    slope: f64

    def __mul__(self, o: Dual) -> Dual:
        return Dual(self.value * o.value, self.slope * o.value + self.value * o.slope)

    def __sub__(self, o: f64) -> Dual:
        return Dual(self.value - o, self.slope)

    def sin(self) -> Dual:
        return Dual(sin(self.value), cos(self.value) * self.slope)

def curve[T: Real](x: ref[T]) -> T:
    return x * sin(x) - 1.0

curve(2.0)               # 0.8186
curve(Dual(2.0, 1.0))    # 0.8186, with the slope 0.0770
```

This leaves out most of what a `Real` has. `curve` is checked once, for any `T: Real`. Then there is a version for each type:

| | `T = f64` | `T = Dual` | At `x = 2` |
|---|---|---|---|
| `a = sin(x)` | `sin` | `Dual.sin` | (0.909, -0.416) |
| `b = x * a` | multiplies | `Dual.__mul__` | (1.819, 0.077) |
| `b - 1.0` | subtracts | `Dual.__sub__` | (0.819, 0.077) |

`def plain(x: f64) -> f64` does not take a `Dual`, and the error says to declare a `T: Real`. Checking its body again with a `Dual` would be as C++ templates are.

`tests/impls.rs` has all of it.

## What it needs

Only units need more, which is `Metre + M` in a type.

`Real` takes plain numbers as `f64`. An `f32` is one too, and rounds them. It has no comparisons yet, as no class can have a `<`. `sin(x)` takes 2 ns more in wasmi than a call of the C function, as the inliner leaves a few copies of `x`.

**Cost.** Two operations on a `Checked[f64]` in a loop take 25 ns in wasmi, 17 ns if source writes out what `__apply__` does, and 8 ns with two variables in place of the class. A class is always in memory, so adding numbers that have a unit takes 11 ns in wasmi, and 4 ns without. LLVM should remove that, which is not measured. For WASM, small `Copy` classes would have to be in local variables.

## The compiler

`check/apply.rs` has all of it. What finds that it cannot take a wrapper checks the same thing again with a variable for what is inside. The result becomes the body of a function, whose type is a class with what it takes along as fields. It is passed to `__apply__` as any function is, so nothing after `check` knows of wrappers. A `lambda` could be made in the same way.

## Signals

In its body a signal is already the `T` of this step, so there is nothing to apply. What makes it a signal is its memory, one for each place in the code, and no class can have that. So neither waits for the other.
