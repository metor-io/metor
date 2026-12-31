# Signals: functions that remember

Status: approved and built 2026-12-31 in `metor-lang-next`, except for loops, `@export` on a signal, and what needs `metor.fsw`. It replaces [nodes](nodes.md).

A `@node` hid its memory: neither its type nor a call of it said that there was any. Here the type says so, and the memory is a value that someone owns.

```python
def smooth(x: Signal[f64], gain: f64) -> Signal[f64]:
    y = keep(0.0)
    y += gain * (x - y)
    return y

def rate(angle: Signal[f64], gain: f64) -> Signal[f64]:
    d = delta(angle)
    return smooth(d, gain) + smooth(d, 2.0 * gain)
```

## The parts

**A function that returns a `Signal[T]` is a signal.** It has two kinds of parameters:

- `x: Signal[f64]` is another value at each step.
- `gain: f64` is **fixed** when the signal starts.

**In its body, a `Signal[T]` is the `T` of this step.** [Signals as functors](#signals-as-functors) says why. So all that works on a `T` works on it: operators, methods, fields, and f-strings. Nothing has to be defined for signals, and `d` above is worked out once however often it is used.

**`keep(value)` is the only thing that remembers.** It makes the value when the signal starts, and its name then stands for it at every step, as with `borrow_mut`. The value can be of any class.

**One signal calls another as a function.** Each place that does has a memory of its own.

**Anything else starts one first**, which gives it the memory:

```python
r = start(rate, gain=0.1)     # what is fixed
y = r(angle)                  # one step
r = start(rate, gain=0.2)     # starts again
```

`Started[rate]` is the type of `r`, for a field that holds one. It moves as any value does, and `copy(r)` copies what it remembers.

## Signals as functors

This is why a body can treat a `Signal[T]` as a `T`, and what that means.

**A signal is a machine**: a state, and a step that takes the inputs and gives a `T`. `Signal[T]` says what comes out. What the state is depends on the function, and `Started[f]` names it.

| | State | Step for the input `i` |
|---|---|---|
| `smooth(x, 0.1)` | `S`, which its `keep` made | updates `S`, gives an `f64` |
| `f(a)` for an ordinary `f` | that of `a` | `f(a.step(i))` |
| `a + b` | that of `a`, and that of `b` | `a.step(i) + b.step(i)` |
| `1.0`, or a fixed parameter | none | the same each time |

The second row is what makes it a **functor**: any `A -> B` also works as `Signal[A] -> Signal[B]`, and the state does not change. The third and fourth make it an **applicative** one: functions of two or more values work too, and so do plain values.

### What `smooth(x, g) + smooth(y, g)` is

It is no `Smooth[f64]`, since it remembers two things. Both sides are a `Signal[f64]`, so the sum is too. Its state is a pair:

```python
class SumState:
    first: SmoothState
    second: SmoothState

    def __call__(self: mut[Self], x: f64, y: f64) -> f64:
        return self.first(x) + self.second(y)
```

So states add up, and the operator only sees two `f64`. Lifted by hand, `a + b` would be `map2(add, a, b)`, and `map2` would be the only thing that knows of states.

### One rule, for every operation

`map` and `map2` never have to be written, or defined for each operator. Within a step, a machine has already given its value, so:

> In the body of a signal, an expression of type `Signal[T]` is a `T`. The state of the body is that of every `keep` and every signal that it calls.

Everything that works on a `T` is lifted by this, including what nobody thought of for signals:

```python
def example(imu: Signal[Imu], gain: f64) -> Signal[f64]:
    a = smooth(imu.rate[0], gain) + smooth(sin(imu.rate[1]), gain)   # fields, indices, functions
    b = twice(a) if imu.is_fast() else 0.0                           # generic functions, methods
    return max(a, b)
```

This is the same as writing out every `map2`, because:

- **A plain function has no state.** So `f` and then `g`, each lifted, is the same as both lifted at once. These are the laws of a functor, and they are why the order of `map`s need not be written.
- **States run from left to right**, as the parts of any expression do. Each has its own, so none sees another.

ty follows it as well, because `Signal[T]` is an alias of `T` there. It accepts the example, and refuses `smooth(..) + "a"`.

### Where it is more than an applicative functor

- **A name is one value.** `d = delta(x)` and then `d + d` steps `delta` once. With wrapped expressions, `d` would be a machine, and using it twice would step it twice or copy its state. This is what Haskell has its arrow notation for.
- **A branch can be skipped.** `map2` always steps both sides. `a if c else b` steps one, and the other keeps its state. Each branch still has its state from the start, so the size of the whole is known.
- **`keep` feeds a step into the next one**, which no `map` can do.

### Where it stops

- **It is no monad.** That would allow a `Signal[Signal[T]]`: a step that makes a new machine, whose state has any size. So this type is an error, and which signal to run is chosen with `if`, or with an enum and `match`.
- **A fixed parameter takes no signal.** `sin(x)` lifts, because an ordinary function runs at each step. `smooth(x, gain=d)` does not, because `gain` is needed when `smooth` starts. The error says to declare it a `Signal[f64]`.
- **Only a body lifts.** In ordinary code a signal is a value that was started, `r(x)` is a `T`, and `r + r` is an error.
- **Only a `Signal` works like this.** Its state goes with a place in the code, which no class can express. [Wrappers](wrappers.md) are the general case for values, such as derivatives and units.

## What it becomes

The compiler makes a class for each signal, and two functions from its body. For a bank of filters:

```python
def bank(x: Signal[f64], gains: Array[f64, Literal[3]]) -> Signal[f64]:
    total = 0.0
    for i in range(3):
        total += smooth(x, gains[i])
    return total
```

```python
class BankState:                                    # Started[bank]
    gains: Array[f64, Literal[3]]
    smooth: Array[SmoothState, Literal[3]]

    def __init__(self, gains): ...                  # start(bank, gains=gains)

    def __call__(self: mut[Self], x: f64) -> f64:   # r(x)
        total = 0.0
        for i in range(3):
            smooth = borrow_mut(self.smooth[i])
            total += smooth(x)
        return total
```

Written by hand, with a `step` for `__call__`, this compiles today and takes 36 ns a step in wasmi. So layout, moves, borrows, and both backends need nothing new. `Started[bank]` is only a way to name the class, and needs no type for functions.

A call of a signal in another is the same as `keep(start(smooth, gain=gain))(x)`.

## Rules

| Case | Rule |
|---|---|
| In an `if`, `and`, `or`, or after a `return` | It steps only when it is reached, as any call. To step always, call it in a line before |
| In a `for` over an `Array`, or a `range` of constants | Refused until this is built. Then one memory for each round. Round `i` always has the memory `i` |
| In a `while`, or a `for` over a `Slice` or a `FixedList` | Refused. How many there are is not known, or which is which can change. Keep an array of started ones |
| What is fixed, and what `keep` is given | Made of fixed parameters, constants, and the number of a loop around it. Anything else is an error, as it is not known yet |
| A signal that reaches itself | Refused, because its memory would have no size |
| `keep`, or a call of a signal, in an ordinary function | Refused. The error says to use `start` |
| `start(f)` in `f` itself | Allowed. It is a recursion like any other, on the stack |
| A signal that keeps nothing | Allowed. It is a function of its inputs |
| A `Slice` or a `str` that is kept, or fixed | Refused, because it would outlive what it borrows. A `Signal[Slice[f64]]` is fine |
| `keep` in a branch | It has its value from the start, as anywhere else |
| Changing a fixed parameter | Refused |
| A fixed `limit: f64 \| None` in what a signal starts with | It has to be checked there, as in `keep(0.0 if limit is None else limit)`. A check in a line before runs at a step, which is too late |
| A method that is a signal | Refused at first |

## Examples

### `delta` and `held_for`

```python
def delta(x: Signal[f64]) -> Signal[f64]:
    """How much `x` changed since the last step, and 0 at first."""
    last: f64 | None = keep(None)
    change = 0.0 if last is None else x - last
    last = x
    return change

def held_for(x: Signal[bool], time: Duration, now: Signal[Timestamp]) -> Signal[bool]:
    """Whether `x` has been true at every step for at least `time`."""
    since: Timestamp | None = keep(None)
    if not x:
        since = None
        return False
    if since is None:
        since = now
    return now - since >= time
```

### `health.py`

```python
@system
def health(
    now: Signal[Timestamp],
    *,
    sensors: Signal[Sensors],
    limit: f64 = 0.5,
    patience: Duration = seconds(1.0),
) -> Signal[Health | None]:
    faults: u32 = keep(0)
    jump = delta(sensors.gyro_b[0])
    spinning = held_for(abs(sensors.gyro_b[0]) > limit, patience, now)
    began = edge(spinning)
    if began:
        faults += 1
    # Before the `or`, so that it always runs.
    due = every(seconds(1.0), now)
    if began or due:
        return Health(spinning=spinning, faults=faults, jump=jump)
    return None
```

It needs no `HealthState`. A system can still take a `mut[State]` as before, and hold a `Started[..]` in that.

### An expression in the panel

`smooth(delta(imu.rate), 0.1)` becomes the body of a signal that is exported:

```python
@export
def expression(imu: Signal[Imu]) -> Signal[f64]:
    return smooth(delta(imu.rate), 0.1)
```

So the panel has to rewrite nothing for memory, as with nodes.

## Hosts

`@export` on a signal is refused for now. A function that takes one started can be exported, and the module then has a `{name}_init` for it, as for any class with an `__init__`:

```python
@export
def expression(r: mut[Started[rate]], angle: f64) -> f64:
    return r(angle)
```

Later, an exported signal is two functions, and the manifest has the size of its memory:

- `expression.start(memory, ..)` takes what is fixed.
- `expression(memory, ..)` takes the signals, and is one step.

The host has the memory. It starts one again by calling the first.

## The compiler

| Where | What |
|---|---|
| `db` | Splits a signal into a class and its two methods: an `__init__` that takes what is fixed, and a `__call__` with the body |
| `types` | `Signal[T]` in a signature, and `Started[f]` |
| `check/signal.rs` | `keep`, `start`, and the rules above. It checks the body once, which gives the fields, the step, and the `__init__` |
| `lower` and all after it | Nothing. They only see a class |
| ty | `type Signal[T] = Annotated[T, "signal"]`, as `ref` is. `start` returns a `Callable`, so ty knows the type of `r(x)`. A `Started[f]` is an `Any` to it, since it has no type for a function |

`__call__` for ordinary classes is separate, and small. It would make `r(x)` nothing special.

## To decide

**Parameters of a system.** `limit: f64 = 0.5` is read once, when the system starts. If metor should change it while the system runs, it has to be a `limit: Signal[f64]`, which is read at every step. This is for `metor.fsw`.

Decided 2026-12-31: `keep` as it is here, and loops later. Until then, keep an array of started ones.
