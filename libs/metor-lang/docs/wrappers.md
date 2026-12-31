# Wrappers: classes that ordinary code works on

Status: a proposal, 2026-12-31. Nothing here is built.

A wrapper is a class around a `T` on which code for a `T` should still work: a number with its derivative, a number with a unit, a value that may be invalid. [Signals](signals.md) are the first case we had. This is about all of them.

## Two kinds

What `f` does to a wrapper can come from two places.

| | It knows | So it can do | It cannot do |
|---|---|---|---|
| **Rules**: the wrapper says what `+`, `*`, `sin` are | Every step inside `f` | Derivatives, units, intervals, uncertainty | What it has no rule for |
| **Lifting**: the wrapper says how to run *any* `f` on what it holds | Only what `f` returns | Validity, timestamps, batches | Derivatives, units |

A functor is the second kind. It is not enough for the two cases that we want most:

- **Derivatives.** `map(sin)` gives `sin(x)`. The slope needs `cos(x)`, which cannot be found from the result of a function.
- **Units.** `map(sin)` accepts metres, and `both` with `+` accepts metres and seconds. The whole point is to refuse those.

So the feature is one lookup with both. For an operation on a wrapper:

1. If it takes the wrapper as it is, it is called.
2. Otherwise the wrapper's own rule is used.
3. Otherwise the wrapper lifts it, if it says that it does.
4. Otherwise it is an error.

This is the order of overloads: the more specific one wins.

## Part 1: rules

### A protocol for numbers

```python
class Real(Protocol):
    def __add__(self, o: Self, /) -> Self: ...
    def __mul__(self, o: Self, /) -> Self: ...
    def sin(self) -> Self: ...
    ...                                   # the rest of the operators, and of `math`
```

`f32` and `f64` have it. A function for any of them is written once, and checked once:

```python
def drag[T: Real](v: T, k: T) -> T:
    return -0.5 * k * v * abs(v)
```

### Derivatives, as a library

```python
@derive(Copy)
@dataclass
class Dual[T: Real](Real):
    value: T
    slope: T

    def __mul__(self, o: Dual[T]) -> Dual[T]:
        return Dual(self.value * o.value, self.value * o.slope + self.slope * o.value)

    def sin(self) -> Dual[T]:
        return Dual(sin(self.value), cos(self.value) * self.slope)

d = drag(Dual(v, 1.0), Dual(k, 0.0)).slope
```

- `Dual[Dual[f64]]` is the second derivative, without more code.
- An `if` works, because a comparison is of the values and gives a `bool`.
- With functions as values, `slope_of(drag, v)` can be library code.

### Units, as a library

```python
class Quantity[T: Real, Metre: i32, Second: i32]:
    n: T

    def __add__(self, o: Quantity[T, Metre, Second]) -> Quantity[T, Metre, Second]: ...
    def __mul__[M: i32, S: i32](
        self, o: Quantity[T, M, S]
    ) -> Quantity[T, Metre + M, Second + S]: ...
```

It has no `Real`, since metres times metres are not metres. So `drag` refuses it, which is right. Because its `T` is any `Real`, a `Quantity[Dual[f64], ..]` has a unit and a derivative.

### What it needs

| | |
|---|---|
| Operators of a `T` with a bound | Today a `T` has to list number types |
| Literals: `0.5` as a `T` | Through a `Real.of(0.5)`, which a `Dual` gives no slope |
| `f64` having a protocol | `@impl` in the prelude, as [agreed](rewrite.md) |
| `sin(x)` for any `Real` | The prelude calls `x.sin()`, as `str(x)` calls `x.__str__()` |
| Array math for any `Real` | It lists `f32` and `f64` today. What is in C, as `inverse`, needs its own rule |
| `Metre + M` in a type | Only for units |

### A function that is only for `f64`

`def drag(v: f64) -> f64` does not take a `Dual`. The error says to declare a `T: Real`.

The compiler could instead check the body again with `Dual` in place of `f64`. That is how C++ templates work, and we decided against it for generic functions: a mistake would show up in the body of a function that someone else wrote.

## Part 2: lifting

```python
@lift
@derive(Copy)
@dataclass
class Checked[T]:
    value: T
    is_valid: bool

    @staticmethod
    def pure(value: T) -> Checked[T]:
        return Checked(value, True)

    def map[R, F: Fn[T, R]](self, f: F) -> Checked[R]:
        return Checked(f(self.value), self.is_valid)

    def both[U](self, o: Checked[U]) -> Checked[tuple[T, U]]:
        return Checked((self.value, o.value), self.is_valid and o.is_valid)

rate = sqrt(sensors.x) + 1.0         # a `Checked[f64]`, if `sensors` is a `Checked`
```

`f(a, 1.0, b)` becomes `a.both(pure(1.0)).both(b).map(..)`. So these three methods are enough for any function, operator, field, or index. No type parameters over generic types are needed, because each class only names itself.

- **What the class has itself comes first.** `rate.is_valid` is its own field.
- **Nothing that changes an argument is lifted.** A `mut[T]` needs the value itself.
- **`if`, `and`, and `while` are not lifted.** They need a `bool`, and `Checked[bool]` is none.
- **Two different wrappers in one operation are an error**, since either could be the outer one. Wrap one by hand.

### ty does not follow this

ty reports `checked + 1.0` and `sqrt(checked)`, and stubs cannot change that for classes that a user writes. `Signal` avoids it only as an alias of `T`. The choices are:

1. Write the lift: `lift(sqrt)(checked)`. ty can have a type for this.
2. Lift by itself, and accept what ty reports.

## Signals

A signal in its body is already the `T` of this step. So its `map` would be `f(x)`, its `both` a tuple, and its `pure` nothing. The lifting is trivial, and what makes it a signal is the memory: `keep`, one for each place in the code, and `start`. No wrapper class can have that, since `a.both(b)` does not know where it was written.

So neither waits for the other. They also work together: `Signal[Dual[f64]]` is a filter with a derivative.

## What was tried

In today's compiler, with named methods in place of operators:

| | In wasmi | By hand |
|---|---|---|
| `x³ + x²` with its slope, by `Dual` | 151 ns | 10 ns |
| Adding numbers that have a unit | 11 ns | 4 ns |
| `sqrt(x) + 1` by `map` and a `map2` | 50 ns | 8 ns |

The slopes are right, and so is the second derivative by a `Dual` of a `Dual`. The time is because a class is always in memory. LLVM should remove most of that, but this is not measured. For WASM, small `Copy` classes would have to be kept in local variables, which would help all code.

ty accepts `Dual`, `Real`, and `poly(d)`, and it reports metres plus seconds. After a `*` it no longer knows the unit, so only the compiler checks from there on.

## Order

1. Part 1 without units: `Real`, literals, `@impl` for the prelude, and `Dual` as its test.
2. Small classes in local variables.
3. Units, with arithmetic in types.
4. `Fn` and functions as values, which `slope_of` and part 2 need.
5. Part 2, once a real case needs it.

## To decide

1. Should a function have to say `T: Real` to be differentiated?
2. Is lifting written, or does it happen by itself?
3. Does this come before signals?
