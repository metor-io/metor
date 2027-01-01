# The host boundary

Status, 2027-01-01: agreed, and built in `metor-lang-next`, apart from `detumble_call` for packs.

A host is any program that runs a compiled module. There are two: metor (`metor-fsw-3`), and the panel, on its branch. A third kind is planned: a Rust crate that links compiled functions into itself, some day as firmware for a Cortex-M. This is about how a host calls a function, and what it is told about it.

## Where the original ended up

### One function has up to four exports

For `def f(state: mut[S], x: f64 = 1.0) -> R` in a module `m`:

| WASM | Machine code | Does |
|---|---|---|
| `f` | `f.call`, `f.invoke` | Runs it |
| `f.defaults` | `f.defaults.call` | Writes the defaults of its parameters to a block |
| `f.memory` | `f.memory.call` | Fills in what a `@node` remembers |
| `m.S.__init__` | `m.S.__init__.call`, `.invoke` | Makes an `S`. It can have a `.defaults` of its own |

### Each argument is passed in its own way

- A scalar is passed by value, as an `i32`, `i64`, `f32`, or `f64`.
- A `Slice` or a `str` is two arguments, an address and a length.
- Anything else is an address, which is null for the `None` of an optional.
- A result that is no scalar goes to an address that comes first. What a node remembers is an address that comes last.

Machine code has a second way, `f.invoke(context, out, args)`, where `args` lists the address of each argument. It is there because a host in Rust cannot call a function whose type it learns at run time. wasmi can, so WASM modules do not have it.

So metor has a trait, `Machine`, that hides the two ways. Each system's arguments stay in memory, and before a WASM call the host reads each scalar back out of there, by a table of how each type is passed (`By`).

### The host lays memory out

The module exports `heap_base`, and the host gives out memory from there on. For each system it makes separate blocks for the state, what the state's constructor takes, the nodes' memory, the parameters, each input, each output, the time, and the list of arguments. For machine code it has to add all of those up first.

`f.defaults` fills only the start of the parameters' block. The host puts the parameters without a default after that, and so has layout rules of its own (`system.rs`, `block`).

### The manifest describes types as a tree

| | |
|---|---|
| Good | It is complete: names, docs, positions, every field and its offset. So metor finds systems, states, inputs, and outputs by itself, and the compiler knows of none |
| Repeated | Each use of a class describes all of it again |
| A special case | A class that leads back to itself through a `Slice` needs `Type::Named` |
| Uneven | Classes, unions, lists, and tuples say how large they are. Arrays, optionals, and scalars do not, so the host works that out again (`value.rs`, `checked_len`) |
| Many kinds | 15 kinds of type, with tensors apart from arrays, and `FixedList` and text built in |

### What is only a convention

- **Every `bool` and enum has to be valid**, because compiled code relies on it. metor checks its samples. Nothing in `metor-lang` helps with that, and the manifest mentions it for enums only.
- **Two arguments must not overlap** if one is `mut`. The borrow checker assumes it. Nothing says so to a host.
- **metor knows the layout of its own `Input` and `Output`** as constants, though the manifest has their fields.

## The proposal

### An export is a C function

```python
@system
def detumble(
    state: mut[DetumbleState],
    *,
    estimate: ref[AttitudeEstimate],
    mode: ref[ModeCmd] | None,
    k: f64 = 0.00005,
) -> MtqCmd | None: ...
```

is, as machine code,

```c
typedef struct { MtqCmd value; bool is_there; } MtqCmd_option;
typedef struct { double k; } detumble_defaults_t;

int32_t detumble(Context *, MtqCmd_option *out, DetumbleState *state,
                 const AttitudeEstimate *estimate, const ModeCmd *mode, double k);
int32_t detumble_defaults(Context *, detumble_defaults_t *out);
int32_t DetumbleState_init(Context *, DetumbleState *out);
```

These are promises, for every version of the manifest that says so:

- **Values have C's layout**: fields in order, each at its alignment. No struct is passed or returned by value, since the rules for that differ for each machine.
- **Calls use the machine's C convention.**
- **A layout is the same on every machine.** An address inside a value takes 8 bytes, also where addresses have 4.

WASM has the same functions, with two differences. There is no `Context` and no status, because a trap ends the call by itself. And a scalar result is returned, instead of written to `out`.

This is how functions of the new compiler call each other already. So on WASM an export needs no wrapper.

### Defaults

A host cannot leave an argument out. So `detumble_defaults` fills in a struct with each parameter that has a default, by name. The host changes what it wants to, and passes the fields on. A function without defaults has no such export.

A default cannot have a `Slice` in it, or be for a `mut` parameter, which comes with nodes.

The language has no global state, so a default is the same whenever it is worked out. A host can ask once, and keep the struct.

### Names

`detumble_defaults` and `DetumbleState_init` are C identifiers, which the `.` of the original's names is not. If a module exports a function that has such a name already, that is an error, as two exports of one name are now.

In a linked program these names are global, so an export named `log` would clash with libm's. Whoever makes machine code can give a prefix for all of them.

### From a Rust crate

The compiler is a build dependency, so whoever builds the crate needs LLVM's libraries. `build.rs` has it write a static library, and a Rust module:

```rust
metor_lang_next::Build::new()
    .file("src/frames.py")
    .file("src/control.py")
    .existing_type("frames.Imu", "crate::Imu")
    .compile("programs");
```

The crate includes that module, which has one for each file. In those are the types, and a safe function for each export:

```rust
include!(concat!(env!("OUT_DIR"), "/programs.rs"));

pub mod control {
    #[repr(C)]
    pub struct DetumbleDefaults { pub limit: f64 }

    pub fn detumble(
        cx: &Context,
        state: &mut Detumble,
        imu: &crate::Imu,
        mode: Option<&super::frames::Mode>,
        limit: f64,
    ) -> Result<Option<super::frames::Torque>, Trap>;
}
```

`libs/metor-lang-example` is such a crate. `Context` and `Trap` are in `metor-lang-std`, which the crate depends on.

- **A generic class is a generic struct**, as in `FixedStr<const N: usize>`. Rust has only `usize` for a length, so that is what a `u32` becomes.
- **An optional or a union is an `enum`** with `#[repr(C, u8)]`, which has the layout that the program uses. A parameter or a result is a plain `Option`, where that is possible. A `Circle | Square` is called `CircleOrSquare`.
- **The prelude's classes are generated too.** `existing_type` lets one crate use those of another, so that both have one `FixedStr`.
- **`existing_type` uses a type that Rust has already.** The same assertions check it, so a field in another place does not compile. They check no types of fields, so an `i64` for an `f64` goes unnoticed.
- **A field that starts with `_`** is only for the module that includes this. So that one can add methods, such as a `Display` for `FixedStr`.
- **Not supported, with an error that says so:** a class with a `Slice` in it, an enum as a type parameter, and a union in a generic class that has one of its type parameters.

- **Rust checks what is a convention elsewhere.** `&mut` cannot overlap with another argument, and a Rust `enum` or `bool` is always valid.
- **`Option<&T>` is null for `None`** in Rust's own ABI, so it needs no conversion.
- **The layout is checked when the crate is built**, by an assertion for each size and offset.

The generator, `rust.rs`, reads the compiler's own types and not the manifest, which has each version of a generic class but not the class itself.

### Cortex-M

Nothing above stands in the way. The functions do not allocate, have no global state, and ask nothing of an operating system. What it takes, some day:

- **LLVM's ARM target**, and the hard-float convention where the chip has an FPU. The original refuses all but x86-64 and aarch64.
- **A small `Context`**: the lowest address that the stack may reach, and where the log is. Its table of kernels is for packs that are loaded. Firmware can link those.
- **A manifest crate without `std`**, or no manifest at all on the chip. The generated module does not need one.
- **`f32`.** The FPU of a Cortex-M4F or M33 has no `f64`, so that is done in software, and slowly. `Quat` and the matrix functions in step 5 should work for both types.

### A host that finds functions at run time

wasmi can call a function whose type it learns from the module. So for WASM, metor and the panel need nothing more, and metor keeps its table of how each type is passed.

**Machine code is the exception.** When metor loads a native pack, Rust has no way to call a C function that it did not know when it was built. The original has `f.invoke(context, out, args)` for that, which takes a list of addresses. I would bring it back in step 8 as `detumble_call`, only in packs, so firmware does not carry it.

### What a host can pass and get

| Parameter | In C | |
|---|---|---|
| A scalar | The same scalar. An enum is its integer | |
| `x: T`, if `T` is `Copy` | `const T *` | |
| `x: T`, if it is not | | **Refused**: write `ref[T]`. The call would use the value up, so the host would have to make it again each time |
| `x: ref[T]` | `const T *` | |
| `x: ref[T] \| None` | `const T *`, or null | |
| `x: mut[T]` | `T *` | |
| `x: Slice[T]` | A pointer to an address in 8 bytes and a `u32` length | The generated Rust takes a `&[T]` |

A result is a value: a scalar, a class, a tuple, an array, an optional, or a union. One that has a `Slice` in it is refused, as are `-> ref[T]` and `-> mut[T]`, since the host could not know how long it is good for.

A state can have a `Slice` in it, as `Input` does. The borrow checker already refuses a function that leaves a view of one argument in another, so only the host can put one there.

**This changes how systems are written.** `estimate: AttitudeEstimate` was a borrow in the old dialect, and is a move in the new one. So an input becomes a `ref[..]`.

### Making a state

A class's `__init__` is exported as `DetumbleState_init`. It takes the address to fill, and then what `__init__` takes. If any of that has a default, there is a `DetumbleState_init_defaults` as well.

This is there for each class that an exported function takes, if it has an `__init__` or a default for every field. A class that is generic, or has a `Slice` in it, or whose `__init__` takes what a host cannot pass or has more than one version, has none. That is no error, as a host may not need one. Two classes of the same name in different modules, which both have one, are an error.

### The manifest

```rust
pub struct Manifest {
    pub version: u32,
    pub functions: Vec<Function>,
    /// How to make the classes that those take.
    pub constructors: Vec<Function>,
    /// Every type that is used here, once.
    pub types: Vec<Type>,
}

pub struct Function {
    pub name: String,
    pub tag: Option<String>,
    pub doc: String,
    pub at: Location,
    pub params: Vec<Param>,
    pub returns: Option<TypeId>,
    /// What `NAME_defaults` fills in: a class with a field for each parameter
    /// that has a default.
    pub defaults: Option<TypeId>,
}

pub struct Param {
    pub name: String,
    pub at: Location,
    pub ty: TypeId,
    pub by: By,
    pub positional_only: bool,
    pub keyword_only: bool,
}

/// How an argument is passed.
pub enum By {
    Value,
    /// An address that is only read.
    Ref,
    /// The same, or null for `None`.
    RefOrNull,
    /// An address of what the function can change. No other argument may overlap
    /// with it.
    Mut,
}

/// A place in `Manifest::types`.
pub struct TypeId(pub u32);

pub struct Type {
    /// As source writes it, with its module: `frames.Imu`, `Array[f64, Literal[3]]`.
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub kind: Kind,
}

pub enum Kind {
    Bool,
    /// `name` says which.
    Number,
    Enum { members: Vec<(String, u64)> },
    /// Also a tuple, whose fields are named `0`, `1`, and so on.
    Class { class: Option<Class>, fields: Vec<Field> },
    Array { element: TypeId, len: u32 },
    Slice { element: TypeId },
    /// A byte that is 1 if the value is there. The value is at the type's `align`.
    Option { inside: TypeId },
    /// A byte that says which member it is, and the value in the same place.
    Union { members: Vec<TypeId> },
}

/// What a host needs to recognise a class.
pub struct Class {
    pub name: String,
    pub args: Vec<Arg>,
    /// The protocols it names, and those that they extend.
    pub protocols: Vec<String>,
}

pub enum Arg { Type(TypeId), Constant(i128) }

pub struct Field { pub name: String, pub offset: u32, pub ty: TypeId, pub has_default: bool }
```

- **Each type is there once**, with its size and alignment. So a host adds nothing up.
- **A class can still lead back to itself**, through a `Slice`, without a special case. So the list has no order to rely on.
- **Eight kinds instead of 15.** `FixedList` is an ordinary class now, and a matrix is an array of arrays. A host that wants a shape goes down through the arrays, which the panel does already. Text comes with step 6.
- **`protocols` replaces `bases`**, so `class Imu(Frame)` is still how metor finds a frame.
- **`MaybeUninit` is a class without fields**, so that no host reads bytes that nothing wrote.

### What the crate does for a host

Without the compiler, `metor-lang` is the manifest and two functions:

- **`Manifest::parse(json)`** checks the version, and nothing else. A manifest is trusted as much as the code beside it. Whoever ships a pack can protect both from damage with a checksum.
- **`Manifest::is_valid(ty, bytes)`** says whether each `bool`, enum, and tag in a value is one that compiled code can have. **A host has to ask this about any bytes that it did not make itself.** The manifest's documentation will say so.

I would not add a runner. The two hosts share little there: each has its own fuel, limits, and allocation, and the crate that links a function has the generated module.

### How it is built

The exported functions are there already. `detumble_defaults`, and the `_init` of a class that has only defaults, are functions that the compiler writes: each takes nothing, and returns the defaults as one value of the typed tree. So lowering, the borrow checker, the interpreter, and every backend work on them as on any other.

`host.rs` has the rules for what can be exported, and `describe.rs` makes the manifest.

## What stays with the host

- What a system, a state, an input, and an output are. `system.rs` keeps its rules, and reads the new manifest.
- JSON to and from values, record schemas, and rings.
- Fuel, memory limits, and what to do after a trap. A state may be half changed then, so nothing should use it again.

## Not part of this step

- **Logs** come with step 6, and **nodes** with step 7. What a node remembers is one more address, after the others.
- **`metor.fsw`** moves over later. `Frame` is a protocol there and no base class, so each frame writes its own `timestamp` field, and metor checks that it is there.
- **`detumble_call`** comes with packs, in step 8.
- **`Compiler::returned`**, which gives the type of an expression, comes when the panel moves over. The panel needs only the type's name, to write it in the source, since the manifest has the rest.

## Decided

- **An export is a plain C function**, not one that takes a single block with all its arguments. The block had one signature for every function, which helps a host that finds functions at run time. But a crate that links a function should see its real signature.
- **An exported function refuses `x: T` if `T` is not `Copy`.** No host wants its value used up.
- **The manifest lists each type once**, and refers to it by its place in the list.
- **The manifest is trusted.** The values that a host passes are for the host to check, as with `unsafe` in Rust. The generated Rust module does that by its types, and `Manifest::is_valid` is there for bytes from elsewhere. Compiled functions do not check their arguments.
