# Nodes: functions that remember

Status: built, 2026-12-29, except that the random programs do not call nodes yet.

A `@node` is a function with memory. Each place that calls one has a memory of its own, which the compiler lays out and the host keeps. The idea is Zélus's `node`. The panel already does this for `delta(x)` by rewriting source, and flight code does it by hand.

## The language

```python
class DeltaState:
    last: f64 | None

    def __init__(self) -> None:
        self.last = None


@node
def delta(x: f64, *, state: mut[DeltaState] = DeltaState()) -> f64:
    last = state.last
    state.last = x
    return 0.0 if last is None else x - last


@node
def smooth_rate(x: f64) -> f64:
    return smooth(delta(x))
```

- **A node's memory is each `mut` parameter that has a default.** The default makes the memory, once, before the first step.
- **`delta(x)`** uses a memory that belongs to this place in the source. `delta(x) - delta(y)` has two.
- **`delta(x, state=s.dx)`** uses one that the caller has, to reset or inspect it. Any function can call a node this way.
- **Only a node can leave the memory out.** In any other function it is an error: "`delta` remembers, so mark this function `@node` or pass `state`".
- **`@node` and `@export` are independent.** With both, the host is the caller, so it keeps the memory. A host's own decorator can include the first: `system = export("system", node=True)`. The compiler still knows nothing of systems.

Outside a node, a `mut` parameter with a default keeps its meaning of today: a new value for each call. So `delta` without `@node` compiles, and always returns 0.

### Rules

| Case | Rule |
|---|---|
| Call inside an `if`, `and`, `or`, or `x if c else y` | It advances only when reached, as Zélus's `pre` does |
| Call without its memory in a `for` or `while` | Refused. One memory for each element could come later |
| A node that reaches itself | Refused, because its memory would have no size |
| A node that has a memory parameter and also calls nodes without theirs | Refused. Otherwise passing `state` would cover only half of what it remembers |
| `@node` on a function that remembers nothing | Refused |
| Memory that holds a `Slice` or `str` | Refused, because it would outlive what it borrows |
| A result that borrows, from a call without its memory | Refused at first |
| `@node` on a method | Refused at first. A class with a `step` does this |

A host's decorator makes a node of every function it marks. One that reaches no memory is still an ordinary function: it can call itself, and be called in a loop or from a function that is not a node.

An exported node can have memory parameters of its own. The manifest marks each as `remembered`, and the host uses its default for the first call only.

A node can hold at most 4,096 memories, however deep, since each of a chain that calls the one before twice would double them.

An exported function can have an explicit state as well. A system's `State` has no default, so it is not node memory, and the host makes and resets both together.

## What it compiles to

`smooth_rate` gets one more parameter, after the others: the address of its memory.

```python
class SmoothRateMemory:         # not a class that source can name
    delta_0: DeltaState
    smooth_0: SmoothState

def smooth_rate(x: f64, memory: mut[SmoothRateMemory]) -> f64:
    return smooth(delta(x, state=memory.delta_0), state=memory.smooth_0)
```

Memories nest until an exported function, so the host sees one block of a fixed size. Nothing is allocated while running.

## The compiler

| Where | What |
|---|---|
| `syntax.rs`, `db.rs` | Accept `@node` beside an export decorator, and `node=True` in `export(..)`. Today a second decorator is "exported already", and `decorator_tag` takes one argument |
| `node.rs` | `is_node(def)`, and `node_calls(def)`: the nodes that a body names in calls. It reads syntax only, so it can find cycles and say whether there is a memory parameter before anything is lowered |
| `lower/calls.rs` | In `invoke`, fill a memory parameter that was left out with the next place in the caller's memory. Report the rules above |
| `lower/mod.rs` | Add the memory parameter in `lower`, as an exclusive borrow. Record each place in `Lowered`: the callee, its offset, and its span |
| `lower/generics.rs` | `attempt` must also forget the places that it took, or probing a type would use some up |
| New query `node::extent(instance)` | The layout, from `Lowered`. A caller reads only this, so editing a node's body relowers its callers only if the layout changes |
| `entry.rs` | Export `NAME.memory`, which fills a block in, as `NAME.defaults` does. Pass the block in `invoke`, for machine code |
| `manifest.rs`, `describe.rs` | Add `Function.memory`, and raise `VERSION` to 10, so that an older host refuses the module |

The generic version of a callee is only known while lowering, and its layout is needed there too. That works because the offsets are given out in order, and a callee's layout never depends on its caller once cycles are refused.

The backends need no new MIR. The manifest gets this:

```rust
/// What a function remembers between calls. Its address follows the parameters.
pub struct Memory {
    pub size: u32,
    pub align: u32,
    /// The export that fills it in, before the first call.
    pub constructor: String,
    /// Each call that has a part of it, for tools to show.
    pub parts: Vec<MemoryPart>,   // name, at: Location, offset, ty or nested parts
}
```

## The hosts

- **metor.** `system.rs` reads `memory`. `LangStep::new` allocates it beside the state, calls the constructor, and passes the address last. `system` in `fsw.py` gets `node=True`. A system that calls no node changes in nothing but the manifest's version.
- **The panel.** An expression becomes the body of an exported node, and `delta` and `deltat` become library nodes. The rewriter keeps what is not about memory: component names, the clock, and the versions of `sum` and `mean`. `delta` is that of `metor.nodes`, and `deltat` is in the panel's own `library.py`. Three things need care:
  - `window(x, 4)` and `mean(x, 4)` have a size that no argument gives, and a call cannot name one. They stay as they are.
  - `random()` needs the host's seed, so it stays an explicit state.
  - `State::remembers` is false for `fft`, whose memory is only room to work in. The panel has to keep knowing that.
- **ty.** `node` goes in `builtins.pyi` as `def node[F: Callable[..., Any]](f: F, /) -> F`, and `export` gets the `node` keyword. ty accepts `state: mut[DeltaState] = DeltaState()` and calls that leave it out. It rejects `= ...`, which is why the default is a real value. It will not report a call from a function that is not a node; our compiler does.

## Steps

1. **Nodes that call nodes.** `@node`, the rules, the layout, and the memory parameter. *Done when* `delta(x) - delta(y)` in an exported node gives the same bits as the version with explicit state, on WASM, native, and the MIR interpreter, and each rule has a test for its message.
2. **Hosts.** The manifest, `NAME.memory`, `node=True`, and `LangStep`. *Done when* a dialect system that calls a node runs in the coordinator as WASM and native, and a restarted system starts with new memory.
3. **A small library.** `edge`, `every`, `held_for`, and `delta`, in the dialect. *Done when* a dialect health system uses them and its tests pass. It is `metor.nodes`, a module of its own in `metor-lang` ([`nodes.py`](../src/nodes.py)) that each host chooses to offer.
4. **The panel.** Move `delta` and `deltat` over. *Done when* its expression tests pass unchanged.
5. **Upkeep.** The stubs, samples, a fuzz seed, and `design.md`. The random programs also call nodes, but without CPython: there, a default is one object that every call shares.

Steps 1 and 2 carry the risk. Step 4 depends on the branch that replaces metor-expr.

## Open

1. **Comparing a bare `T`.** `changed(x)` for any type needs a bound that allows `==`. Until then it is one function per type.
2. **Live reload.** Memory starts again, as `State` does. Keeping it would need names that survive an edit.
3. **`mut` captures in `match`.** `case Idle() as a: a.n += 1` is an error, because `a` is a copy. State machines that hold nodes' memory need a capture that borrows.

This replaces the decision of 2026-12-29 that the compiler does not know of calls that remember.
