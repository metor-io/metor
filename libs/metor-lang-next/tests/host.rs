//! What a host passes and gets, and what the manifest says about it.

mod common;

use common::{Host, check_all, from_bits, is_marked_right, save, to_bits};
use metor_lang_next::manifest::{
    Arg, By, Function, Kind, Manifest, ParseError, SECTION, Type, TypeId,
};
use metor_lang_next::{Compiler, Module};

/// What to pass for a parameter.
#[derive(Clone, Debug)]
enum Pass {
    Bits(u64),
    Null,
    Bytes(Vec<u8>),
    View(Vec<u8>, u32),
}

/// What a call left: the bits or the bytes of its result, and the bytes of each
/// argument that was passed as [`Pass::Bytes`].
#[derive(Debug, PartialEq)]
struct Left {
    result: Result<u64, Vec<u8>>,
    args: Vec<Vec<u8>>,
}

struct Both {
    module: Module,
    host: Host,
    #[cfg(feature = "native")]
    native: Vec<common::native::Native>,
    #[cfg_attr(not(feature = "verify"), expect(dead_code, reason = "nothing runs it"))]
    compiler: Compiler,
}

impl Both {
    fn new(source: &str) -> Both {
        save(source);
        let mut compiler = Compiler::default();
        compiler.set_file("test", source);
        let module = compiler.compile().expect("nothing is wrong");
        Both {
            host: Host::new(&module.wasm, None),
            module,
            #[cfg(feature = "native")]
            native: common::native::Native::both(&compiler),
            compiler,
        }
    }

    fn function(&self, name: &str) -> &Function {
        let Manifest {
            functions,
            constructors,
            ..
        } = &self.module.manifest;
        let mut all = functions.iter().chain(constructors);
        all.find(|f| f.name == name).expect("it is exported")
    }

    /// The type of what an export returns, if that is anything.
    fn returns(&self, name: &str) -> Option<&Type> {
        let id = match name.strip_suffix("_defaults") {
            Some(of) => self.function(of).defaults,
            None => self.function(name).returns,
        };
        id.map(|id| self.module.manifest.ty(id))
    }

    /// Calls an export in WASM, by what the manifest says, and in the interpreter.
    /// `None` means that it trapped.
    fn call(&mut self, name: &str, args: &[Pass]) -> Option<Left> {
        let manifest = &self.module.manifest;
        let function = manifest.functions.iter().chain(&manifest.constructors);
        let function = function.clone().find(|f| f.name == name);
        let returns = self.returns(name).cloned();
        let is_scalar = |kind: &Kind| matches!(kind, Kind::Number | Kind::Bool | Kind::Enum { .. });
        let out = returns.as_ref().filter(|ty| !is_scalar(&ty.kind));
        let out = out.map(|ty| ty.size as usize);
        let out = out.map(|size| (self.host.put(&vec![0; size]), size));
        let params = function.map_or(Vec::new(), |f| f.params.clone());
        assert_eq!(params.len(), args.len());
        let address = |at: usize| from_bits("i32", at as u64);
        let mut values: Vec<_> = out.iter().map(|(at, _)| address(*at)).collect();
        let mut kept = Vec::new();
        for (param, arg) in params.iter().zip(args) {
            let ty = self.module.manifest.ty(param.ty);
            values.push(match arg {
                Pass::Bits(bits) => {
                    assert_eq!(param.by, By::Value);
                    from_bits(&ty.name, *bits)
                }
                Pass::Null => {
                    assert_eq!(param.by, By::RefOrNull);
                    address(0)
                }
                Pass::Bytes(bytes) => {
                    let of = match (param.by, &ty.kind) {
                        (By::Value, _) => panic!("this is passed by value"),
                        (By::RefOrNull, Kind::Option { inside, .. }) => *inside,
                        _ => param.ty,
                    };
                    assert!(self.module.manifest.is_valid(of, bytes));
                    let at = self.host.put(bytes);
                    kept.push((at, bytes.len()));
                    address(at)
                }
                Pass::View(bytes, len) => {
                    assert!(matches!(ty.kind, Kind::Slice { .. }));
                    let mut view = (self.host.put(bytes) as u64).to_le_bytes().to_vec();
                    view.extend(u64::from(*len).to_le_bytes());
                    address(self.host.put(&view))
                }
            });
        }
        let called = self.host.call(name, &values);
        let left = called.ok().map(|scalar| Left {
            result: match (scalar, &returns) {
                (Some(scalar), Some(ty)) => Ok(to_bits(&ty.name, &scalar)),
                _ => Err(out.map_or(Vec::new(), |(at, size)| self.host.read(at, size))),
            },
            args: kept
                .into_iter()
                .map(|(at, size)| self.host.read(at, size))
                .collect(),
        });
        #[cfg(feature = "verify")]
        self.compare(name, args, left.as_ref());
        left
    }

    #[cfg(all(feature = "native", feature = "verify"))]
    fn compare_native(
        &self,
        name: &str,
        args: &[Pass],
        left: Option<&metor_lang_next::verify::Returned>,
    ) {
        use common::native::{aligned, bytes};
        for native in &self.native {
            let mut kept = Vec::new();
            let mut views = Vec::new();
            let mut list = Vec::new();
            for arg in args {
                let value = match arg {
                    Pass::Null => {
                        list.push(std::ptr::null());
                        continue;
                    }
                    Pass::Bits(bits) => aligned(&bits.to_ne_bytes()),
                    Pass::Bytes(value) => {
                        let value = aligned(value);
                        list.push(value.as_ptr().cast());
                        kept.push(value);
                        continue;
                    }
                    Pass::View(value, len) => {
                        let value = aligned(value);
                        let address = value.as_ptr().expose_provenance() as u64;
                        views.push(value);
                        aligned(&[address.to_ne_bytes(), u64::from(*len).to_ne_bytes()].concat())
                    }
                };
                list.push(value.as_ptr().cast());
                views.push(value);
            }
            let size = self.returns(name).map_or(0, |ty| ty.size as usize);
            let out = native.call(name, size, &list);
            let Some(left) = left else {
                assert!(out.is_err(), "{name}");
                continue;
            };
            let out = out.expect("no trap");
            match left.scalar {
                Some(bits) => assert_eq!(out, bits.to_ne_bytes()[..size], "{name}"),
                None => assert!(is_same(&out, &left.value), "{name}: {left:?}"),
            }
            for (value, want) in kept.iter().zip(&left.args) {
                assert!(is_same(&bytes(value, want.len()), want), "{name}: {left:?}");
            }
        }
    }

    #[cfg(feature = "verify")]
    fn compare(&self, name: &str, args: &[Pass], left: Option<&Left>) {
        use metor_lang_next::verify::{self, Stop, call_provided, nothing};
        let passed: Vec<_> = args
            .iter()
            .map(|arg| match arg.clone() {
                Pass::Bits(bits) => verify::Arg::Scalar(bits),
                Pass::Null => verify::Arg::None,
                Pass::Bytes(bytes) => verify::Arg::Value(bytes),
                Pass::View(bytes, len) => verify::Arg::Slice(bytes, len),
            })
            .collect();
        let again = call_provided(&self.compiler, name, &passed, 100_000, &nothing);
        let Some(left) = left else {
            assert_eq!(again, Err(Stop::Trap), "{name}");
            #[cfg(feature = "native")]
            self.compare_native(name, args, None);
            return;
        };
        let again = again.expect("no trap");
        match &left.result {
            Ok(bits) => assert_eq!(again.scalar, Some(*bits), "{name}"),
            Err(bytes) => assert!(is_same(bytes, &again.value), "{name}: {again:?}"),
        }
        assert_eq!(left.args.len(), again.args.len());
        let mut both = left.args.iter().zip(&again.args);
        assert!(both.all(|(a, b)| is_same(a, b)), "{name}: {again:?}");
        #[cfg(feature = "native")]
        self.compare_native(name, args, Some(&again));
    }
}

/// Whether two values are the same. A backend has a 0 or anything else where nothing is
/// set.
#[cfg(feature = "verify")]
fn is_same(bytes: &[u8], again: &[Option<u8>]) -> bool {
    let mut both = bytes.iter().zip(again);
    bytes.len() == again.len() && both.all(|(a, b)| b.is_none_or(|b| *a == b))
}

/// The bytes of these, one after another.
macro_rules! bytes {
    ($($x:expr),* $(,)?) => {{
        let mut all = Vec::new();
        $(all.extend_from_slice(&$x.to_le_bytes());)*
        all
    }};
}

const DETUMBLE: &str = "
from enum import Enum
from typing import Literal

system = export(\"system\")

class Mode(Enum):
    IDLE = 0
    RUN = 4

class Estimate:
    rate: Array[f64, Literal[2]]
    good: bool

class ModeCmd:
    mode: Mode

@dataclass
class Command:
    dipole: f64
    steps: u8 = 7

class State:
    steps: u32
    gain: f64

    def __init__(self, gain: f64, /, *, start: u32 = 3) -> None:
        \"\"\"Starts at `start`.\"\"\"
        self.steps = start
        self.gain = gain

@system
def detumble(
    state: mut[State],
    *,
    estimate: ref[Estimate],
    mode: ref[ModeCmd] | None,
    k: f64 = 0.5,
    limit: i16 = -2,
) -> Command | None:
    \"\"\"Slows it down.\"\"\"
    state.steps += 1
    if mode is None or mode.mode == Mode.IDLE or not estimate.good:
        return None
    return Command(estimate.rate[1] * k * state.gain + f64(limit))
";

#[test]
fn a_system_runs() {
    let mut both = Both::new(DETUMBLE);
    let defaults = both.call("detumble_defaults", &[]).expect("no trap");
    let defaults = defaults.result.expect_err("it is no scalar");
    assert_eq!(defaults[..8], bytes![0.5f64]);
    assert_eq!(defaults[8..10], bytes![-2i16]);
    let defaults = both.call("State_init_defaults", &[]).expect("no trap");
    assert_eq!(defaults.result, Err(bytes![3u32]));

    let made = both.call("State_init", &[Pass::Bits(2f64.to_bits()), Pass::Bits(10)]);
    let state = made.expect("no trap").result.expect_err("it is no scalar");
    assert_eq!(state[..4], bytes![10u32]);
    assert_eq!(state[8..], bytes![2f64]);

    let estimate = bytes![1f64, 6f64, 1u64];
    let mut step = |mode: Pass| {
        let args = [
            Pass::Bytes(state.clone()),
            Pass::Bytes(estimate.clone()),
            mode,
            Pass::Bits(0.5f64.to_bits()),
            Pass::Bits(-2i64 as u64),
        ];
        let left = both.call("detumble", &args).expect("no trap");
        assert_eq!(left.args[0][..4], bytes![11u32]);
        assert_eq!(left.args[1], estimate);
        left.result.expect_err("it is no scalar")
    };
    // Where the byte is that says whether there is a command.
    assert_eq!(step(Pass::Null)[16], 0);
    assert_eq!(step(Pass::Bytes(vec![0]))[16], 0);
    let command = step(Pass::Bytes(vec![4]));
    assert_eq!(command[..8], bytes![4f64]);
    assert_eq!((command[8], command[16]), (7, 1));
}

#[test]
fn the_manifest_describes_a_system() {
    let both = Both::new(DETUMBLE);
    let manifest = &both.module.manifest;
    let detumble = both.function("detumble");
    assert_eq!(
        (detumble.tag.as_deref(), &*detumble.doc),
        (Some("system"), "Slows it down.")
    );
    let ty = |id: TypeId| manifest.ty(id);
    let params: Vec<_> = detumble
        .params
        .iter()
        .map(|p| (&*p.name, &*ty(p.ty).name, p.by, p.keyword_only))
        .collect();
    assert_eq!(
        params,
        [
            ("state", "State", By::Mut, false),
            ("estimate", "Estimate", By::Ref, true),
            ("mode", "ModeCmd | None", By::RefOrNull, true),
            ("k", "f64", By::Value, true),
            ("limit", "i16", By::Value, true),
        ]
    );
    let fields = |id: TypeId| {
        let Kind::Class { fields, .. } = &ty(id).kind else {
            panic!("{:?}", ty(id));
        };
        let fields = fields.iter();
        fields
            .map(|f| (&*f.name, f.offset, &*ty(f.ty).name, f.has_default))
            .collect::<Vec<_>>()
    };
    let defaults = detumble.defaults.expect("it has some");
    assert_eq!(
        fields(defaults),
        [("k", 0, "f64", true), ("limit", 8, "i16", true)]
    );
    let returns = ty(detumble.returns.expect("it returns something"));
    let Kind::Option { inside, tag: 16 } = returns.kind else {
        panic!("{returns:?}");
    };
    assert_eq!(
        fields(inside),
        [("dipole", 0, "f64", false), ("steps", 8, "u8", true)]
    );
    let names: Vec<_> = manifest.constructors.iter().map(|f| &*f.name).collect();
    // The others have a field without a default.
    assert_eq!(names, ["State_init"]);
    let init = both.function("State_init");
    assert_eq!(init.returns, Some(detumble.params[0].ty));
    assert_eq!(&*init.doc, "Starts at `start`.");
    let params = init.params.iter().map(|p| (&*p.name, p.positional_only));
    assert_eq!(
        params.collect::<Vec<_>>(),
        [("gain", true), ("start", false)]
    );
    assert_eq!(ty(init.defaults.expect("it has one")).size, 4);
    // Each type is there once.
    let mut names: Vec<_> = manifest.types.iter().map(|ty| &ty.name).collect();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), manifest.types.len());
}

const MANY: &str = "
from typing import Literal

class Named[T](Protocol):
    def name(self) -> T: ...

@derive(Copy)
@dataclass
class A(Named[u8]):
    n: u16

    def name(self) -> u8:
        return 1

@dataclass
class B:
    x: f64

class Plain:
    n: i32 = 5
    b: B = B(1.5)

class Node:
    n: i32
    rest: Slice[Node]

@export
def pick(xs: Slice[A], i: u32, extra: A) -> A | B:
    if xs[i].n == extra.n:
        return B(f64(len(xs)))
    return copy(xs[i])

@export
def bump(n: mut[i32], flag: mut[bool], half: ref[f32] | None, by: ref[i32]) -> tuple[bool, i32]:
    old = (flag, n)
    n += by
    flag = half is not None and half > 0.25
    return old

@export
def fill(xs: mut[FixedList[A, Literal[2]]], a: A, maybe: A | None = None) -> bool:
    if maybe is not None:
        return xs.append(maybe)
    return xs.append(a)

@export
def keep(p: mut[Plain], node: ref[Node], flags: Array[bool, Literal[2]]) -> None:
    p.n += node.n + i32(len(node.rest))
";

#[test]
fn values_of_every_kind_cross() {
    let mut both = Both::new(MANY);
    let xs = bytes![10u16, 20u16, 30u16];
    let mut pick = |i: u64, extra: u16| {
        let args = [
            Pass::View(xs.clone(), 3),
            Pass::Bits(i),
            Pass::Bytes(bytes![extra]),
        ];
        let left = both.call("pick", &args)?;
        Some(left.result.expect_err("it is no scalar"))
    };
    let picked = pick(2, 1).expect("no trap");
    assert_eq!((&picked[..2], picked[8]), (&bytes![30u16][..], 0));
    let picked = pick(1, 20).expect("no trap");
    assert_eq!((&picked[..8], picked[8]), (&bytes![3f64][..], 1));
    assert_eq!(pick(3, 1), None);

    let args = [
        Pass::Bytes(bytes![40i32]),
        Pass::Bytes(vec![1]),
        Pass::Bytes(bytes![0.5f32]),
        Pass::Bits(2),
    ];
    let left = both.call("bump", &args).expect("no trap");
    let result = left.result.expect_err("it is no scalar");
    assert_eq!((result[0], &result[4..]), (1, &bytes![40i32][..]));
    assert_eq!(left.args[..2], [bytes![42i32], vec![1]]);
    let args = [args[0].clone(), args[1].clone(), Pass::Null, Pass::Bits(2)];
    let left = both.call("bump", &args).expect("no trap");
    assert_eq!(left.args[1], [0]);

    let defaults = both.call("fill_defaults", &[]).expect("no trap");
    let none = defaults.result.expect_err("it is no scalar");
    let mut list = {
        let ty = both.function("fill").params[0].ty;
        vec![0; both.module.manifest.ty(ty).size as usize]
    };
    let some = [bytes![9u16], vec![1, 0]].concat();
    for (maybe, fits) in [(none.clone(), 1), (some, 1), (none, 0)] {
        let args = [
            Pass::Bytes(list),
            Pass::Bytes(bytes![8u16]),
            Pass::Bytes(maybe),
        ];
        let left = both.call("fill", &args).expect("no trap");
        assert_eq!(left.result, Ok(fits));
        list = left.args[0].clone();
    }
    let has = |bytes: &[u8]| list.windows(bytes.len()).any(|part| part == bytes);
    assert!(has(&bytes![8u16, 9u16]), "{list:?}");

    let plain = both.call("Plain_init", &[]).expect("no trap");
    let plain = plain.result.expect_err("it is no scalar");
    assert_eq!(plain[..4], bytes![5i32]);
    assert_eq!(plain[8..], bytes![1.5f64]);
}

#[test]
fn the_manifest_describes_every_kind() {
    let both = Both::new(MANY);
    let manifest = &both.module.manifest;
    let find = |name: &str| {
        let found = manifest.types.iter().find(|ty| ty.name == name);
        &found.unwrap_or_else(|| panic!("no `{name}`")).kind
    };
    let Kind::Class {
        class: Some(a),
        fields,
    } = find("A")
    else {
        panic!("it is a class");
    };
    assert_eq!((&*a.name, a.protocols.len()), ("test.A", 1));
    assert_eq!((&*a.protocols[0], fields.len()), ("test.Named", 1));
    let Kind::Class {
        class: Some(list), ..
    } = find("FixedList[A, Literal[2]]")
    else {
        panic!("it is a class");
    };
    assert!(matches!(list.args[..], [Arg::Type(_), Arg::Constant(2)]));
    assert!(list.protocols.iter().any(|name| name == "prelude.Seq"));
    let Kind::Class { fields, .. } = find("MaybeUninit[A]") else {
        panic!("it is a class");
    };
    assert_eq!(fields.len(), 0);
    // A slice leads back to its class.
    let Kind::Class { fields, .. } = find("Node") else {
        panic!("it is a class");
    };
    let Kind::Slice { element } = manifest.ty(fields[1].ty).kind else {
        panic!("it is a slice");
    };
    assert_eq!(manifest.ty(element).name, "Node");
}

#[test]
fn bytes_are_checked() {
    let both = Both::new(MANY);
    let manifest = &both.module.manifest;
    let valid = |name: &str, bytes: &[u8]| {
        let id = manifest.types.iter().position(|ty| ty.name == name);
        manifest.is_valid(TypeId(id.expect("it is there") as u32), bytes)
    };
    assert!(valid("bool", &[1]) && !valid("bool", &[2]) && !valid("bool", &[]));
    assert!(valid("tuple[bool, i32]", &[1, 9, 9, 9, 9, 9, 9, 9]));
    assert!(!valid("tuple[bool, i32]", &[9, 0, 0, 0, 0, 0, 0, 0]));
    assert!(valid("Array[bool, Literal[2]]", &[1, 0]));
    assert!(!valid("Array[bool, Literal[2]]", &[1, 2]));
    assert!(valid("A | None", &[9, 9, 0, 9]) && !valid("A | None", &[9, 9, 2, 0]));
    let mut either = vec![9; 16];
    for (tag, is_valid) in [(0, true), (1, true), (2, false)] {
        either[8] = tag;
        assert_eq!(valid("A | B", &either), is_valid);
    }
    let both = Both::new(DETUMBLE);
    let mode = both.function("detumble").params[2].ty;
    for (value, is_valid) in [(0, true), (4, true), (1, false)] {
        assert_eq!(both.module.manifest.is_valid(mode, &[value, 1]), is_valid);
        // Nothing reads what is not there.
        assert!(both.module.manifest.is_valid(mode, &[value, 0]));
    }
}

#[test]
fn a_manifest_is_read_from_its_module() {
    let both = Both::new(MANY);
    let module = wasmi::Module::new(&wasmi::Engine::default(), &both.module.wasm[..]);
    let module = module.expect("it is valid");
    let mut sections = module.custom_sections();
    let section = sections.find(|section| section.name() == SECTION);
    let json = section.expect("it has one").data();
    let found = Manifest::parse(json).expect("it is one");
    assert_eq!(found, both.module.manifest);
    let old = Manifest::parse(b"{\"version\": 10, \"functions\": 3}");
    assert!(matches!(old, Err(ParseError::Version(10))));
    assert!(matches!(Manifest::parse(b"{}"), Err(ParseError::Json(_))));
}

const HEAD: &str = "
from typing import Literal

@dataclass
class Box:
    n: i32 = 1

@dataclass
class View:
    xs: Slice[i32]

";

#[test]
fn bad_exports_are_refused() {
    let cases = [
        "@export\ndef f(b: Box) -> None:  # ERR each call would use this up; write `ref[Box]`\n    pass",
        "@export\ndef f(b: Box | None) -> None:  # ERR write `ref[Box] | None`\n    pass",
        "@export\ndef f(b: mut[Box] = Box()) -> None:  # ERR this cannot have a default yet\n    pass",
        "@export\ndef f(b: ref[Box]) -> ref[Box]:  # ERR what a host calls cannot lend its result\n    return b",
        "@export\ndef f(b: mut[Box]) -> mut[i32]:  # ERR what a host calls cannot lend its result\n    return b.n",
        "@export\ndef f(xs: Slice[i32]) -> Slice[i32]:  # ERR a host cannot get a `Slice`\n    return xs",
        "@export\ndef f(xs: Slice[i32]) -> View:  # ERR a host cannot get a `Slice`\n    return View(xs)",
        "@export\ndef f(xs: Slice[i32] = [1, 2]) -> None:  # ERR a default that has a `Slice` in it\n    pass",
        "@export\ndef f(v: mut[View], xs: Slice[i32]) -> None:\n    v.xs = xs  # ERR a caller could not know that `v` now borrows `xs`",
        "@export\ndef heap_base() -> None:  # ERR `heap_base` is a reserved export name\n    pass",
        "@export\ndef f[T](x: ref[T]) -> None:  # ERR a generic function cannot be exported\n    pass",
        "@export\ndef f(n: i32 = 1) -> None:\n    pass\n\n@export\ndef f_defaults() -> None:  # ERR `test` already exports `f_defaults`\n    pass",
        "@export\ndef f(b: ref[Box]) -> None:\n    pass\n\n@export\ndef Box_init() -> None:  # ERR `test` already exports `Box_init`\n    pass",
        // Two functions can take the same class.
        "@export\ndef f(b: ref[Box]) -> None:\n    pass\n\n@export\ndef g(b: mut[Box]) -> Box:\n    return copy(b)",
        // Nothing but a host needs what only it calls to be possible.
        "def f(xs: Slice[i32] = [1, 2]) -> i32:\n    return xs[0]\n\ndef g() -> i32:\n    return f()",
    ];
    check_all(HEAD, &cases);
}

/// There is no constructor for what a host cannot make, and no error either.
#[test]
fn some_classes_have_no_constructor() {
    let source = "
from lib import Far

class Owner:
    b: Far
    def __init__(self, b: Far) -> None:
        self.b = b

class Viewer:
    xs: Slice[i32]
    def __init__(self, xs: Slice[i32]) -> None:
        self.xs = xs

class Ring[T]:
    n: i32
    def __init__(self) -> None:
        self.n = 0

@export
def f(a: ref[Owner], b: ref[Viewer], c: ref[Ring[i32]], d: ref[Far] | None) -> None:
    pass
";
    let mut compiler = Compiler::default();
    compiler.set_file("lib", "\nclass Far:\n    n: i32 = 1\n");
    compiler.set_file("test", source);
    let manifest = compiler.compile().expect("nothing is wrong").manifest;
    let [far] = &manifest.constructors[..] else {
        panic!("{:?}", manifest.constructors);
    };
    assert_eq!(
        (&*far.name, &*far.at.file, far.at.line),
        ("Far_init", "lib.py", 2)
    );
}

/// What gives the defaults can need too much stack as well.
#[test]
fn defaults_have_to_fit_the_stack() {
    let head = "
from typing import Literal

def total(xs: Slice[i32]) -> i32:
    return xs[0]

def big() -> i32:
    return 1

";
    let source = "@export\ndef f(n: i32 = total([1] * 20000)) -> None:  # ERR `f_defaults` needs 79 KiB of stack\n    pass";
    assert!(is_marked_right(head, source));
}
