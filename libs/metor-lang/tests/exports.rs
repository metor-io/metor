//! What a host that knows nothing of the source learns from a manifest, and
//! how it calls what is there.

mod common;

use common::{Host, compile, errors};
use metor_lang::manifest::{Class, ClassArg, Function, Manifest, Mode, Type};
use wasmi::Val;

const SOURCE: &str = r#"from metor.fsw import State
from dataclasses import dataclass
from typing import Literal

task = export("task")

@derive(Copy)
@dataclass
class Point:
    x: f64
    n: i32 = 7

class Meter(State):
    total: f64
    step: i32

    def __init__(self, start: f64, *, step: i32 = 2) -> None:
        """Starts at `start`."""
        self.total = start
        self.step = step

class Plain(State):
    n: i32 = 4

@task
def add(m: Mut[Meter], xs: Slice[f64], p: Point, more: f64 | None, *, k: i8 = -3, flag: bool = True) -> Point:
    """Adds all up."""
    for x in xs:
        m.total += x
    if more is not None:
        m.total += more
    if flag:
        m.total += f64(k)
    return Point(m.total + p.x, m.step + p.n)

@export
def twice(p: Plain, x: f64) -> f64:
    return x * 2.0 + f64(p.n)

def hidden() -> i32:
    return helper()

def helper() -> i32:
    return 1
"#;

fn compiled() -> (Vec<u8>, Manifest) {
    let mut compiler = common::compiler();
    compiler.set_file("test", SOURCE);
    let module = compiler.compile("test").expect("no errors");
    (module.wasm.to_vec(), module.manifest.clone())
}

fn find<'a>(all: &'a [Function], name: &str) -> &'a Function {
    let mut all = all.iter();
    all.find(|function| function.name == name).expect(name)
}

fn class(ty: &Type) -> &Class {
    match ty {
        Type::Class(class) => class,
        ty => panic!("{ty:?}"),
    }
}

#[test]
fn the_manifest_describes_functions() {
    let (_, manifest) = compiled();
    let names: Vec<_> = manifest.functions.iter().map(|f| &*f.name).collect();
    assert_eq!(names, ["add", "twice"]);
    let add = find(&manifest.functions, "add");
    assert_eq!(
        (add.tag.as_deref(), &*add.doc),
        (Some("task"), "Adds all up.")
    );
    assert_eq!(find(&manifest.functions, "twice").tag, None);
    let line = 1 + SOURCE
        .lines()
        .position(|line| line.starts_with("def add"))
        .expect("it is");
    assert_eq!(add.at.to_string(), format!("test.py:{line}:5"));
    assert_eq!(add.params[1].at.to_string(), format!("test.py:{line}:24"));

    let modes: Vec<_> = add
        .params
        .iter()
        .map(|p| (&*p.name, p.mode, p.keyword_only))
        .collect();
    assert_eq!(
        modes,
        [
            ("m", Mode::Mut, false),
            ("xs", Mode::Read, false),
            ("p", Mode::Read, false),
            ("more", Mode::Read, false),
            ("k", Mode::Read, true),
            ("flag", Mode::Read, true),
        ]
    );
    let defaults: Vec<_> = add.params.iter().map(|p| p.default).collect();
    assert_eq!(defaults, [None, None, None, None, Some(0), Some(1)]);
    assert_eq!(add.defaults_size, 2);
    let f64 = Type::Scalar("f64".into());
    assert_eq!(add.params[1].ty, Type::Slice(Box::new(f64.clone())));
    assert_eq!(add.params[3].ty, Type::Option(Box::new(f64)));
    let point = class(&add.returns);
    assert_eq!(
        (&*point.name, point.short_name(), point.size),
        ("test.Point", "Point", 16)
    );
    assert_eq!(
        (point.fields[1].offset, point.fields[1].required),
        (8, false)
    );
    assert_eq!(class(&add.params[0].ty).bases, ["metor.fsw.State"]);
}

#[test]
fn the_manifest_describes_constructors() {
    let (_, manifest) = compiled();
    let meter = find(&manifest.constructors, "test.Meter.__init__");
    let params: Vec<_> = meter.params.iter().map(|p| (&*p.name, p.default)).collect();
    assert_eq!(params, [("start", None), ("step", Some(0))]);
    assert_eq!(
        (&*meter.doc, meter.defaults_size),
        ("Starts at `start`.", 4)
    );
    // Every field has a default.
    let plain = find(&manifest.constructors, "test.Plain.__init__");
    assert!(plain.params.is_empty());
    // One of these fields does not, so only code can make it.
    assert!(
        manifest
            .constructors
            .iter()
            .all(|f| f.name != "test.Point.__init__")
    );
}

#[test]
fn classes_say_what_they_are_of() {
    let source = "from typing import Literal\nfrom metor.fsw import Frame, Input, Output\n\
        class A(Frame):\n    n: i32\n\
        @export\n\
        def f(a: Mut[Output[A, Literal[3]]], b: Mut[Input[A]]) -> None:\n    pass\n";
    let mut compiler = common::compiler();
    compiler.set_file("test", source);
    let module = compiler.compile("test").expect("no errors");
    let params = &module.manifest.functions[0].params;
    let (output, input) = (class(&params[0].ty), class(&params[1].ty));
    let [ClassArg::Type(frame), ClassArg::Size(3)] = &output.args[..] else {
        panic!("{output:?}");
    };
    assert_eq!(class(frame).name, "test.A");
    assert_eq!(output.full_name, "metor.fsw.Output[test.A, Literal[3]]");
    assert_eq!(
        (&*output.name, &*input.name),
        ("metor.fsw.Output", "metor.fsw.Input")
    );
}

#[test]
fn a_module_exports_what_it_lists() {
    let (wasm, manifest) = compiled();
    let mut host = Host::new(&wasm, manifest);
    let (meter, defaults) = (host.alloc(16), host.alloc(8));
    let at = |at: u32| Val::I32(at as i32);
    host.call("test.Meter.__init__.defaults", &[at(defaults)])
        .expect("no trap");
    assert_eq!(host.read(defaults, 4), 2_i32.to_le_bytes());
    let args = [at(meter), Val::F64(1.5.into()), Val::I32(9)];
    host.call("test.Meter.__init__", &args).expect("no trap");
    assert_eq!(host.read(meter, 8), 1.5_f64.to_le_bytes());
    assert_eq!(host.read(meter + 8, 4), 9_i32.to_le_bytes());
    let plain = host.alloc(4);
    host.call("test.Plain.__init__", &[at(plain)])
        .expect("no trap");
    assert_eq!(
        host.call("twice", &[at(plain), Val::F64(3.0.into())])
            .map(|x| x.and_then(|x| x.f64())),
        Ok(Some(10.0.into()))
    );
}

/// Without knowing a function's type when it was built.
#[cfg(feature = "native")]
#[test]
fn machine_code_is_called_through_addresses() {
    use metor_lang::native::{Context, Invoke, RAN};

    let mut compiler = common::compiler();
    compiler.set_file("test", SOURCE);
    let jit = compiler.jit("test", true, &|_| None).expect("it compiles");
    let mut context = Context::new(&jit.manifest, std::ptr::null_mut()).expect("no kernels");
    let mut invoke = |name: &str, result: *mut u8, args: &[*const u8]| {
        let address = jit.address(&format!("{name}.invoke")).expect("an export");
        // SAFETY: each is an `Invoke`, and gets what its parameters say.
        unsafe {
            let function: Invoke = std::mem::transmute(address);
            assert_eq!(function(context.enter(), result, args.as_ptr()), RAN);
        }
    };
    fn to<T>(x: &T) -> *const u8 {
        std::ptr::from_ref(x).cast()
    }
    #[repr(C)]
    #[derive(Debug, Default, PartialEq)]
    struct Point(f64, i32);

    let mut meter = Point::default();
    let this = std::ptr::from_mut(&mut meter).cast::<u8>();
    invoke(
        "test.Meter.__init__",
        std::ptr::null_mut(),
        &[this, to(&1.0_f64), to(&5_i32)],
    );

    let xs = [10.0_f64, 20.0];
    let view = (xs.as_ptr(), xs.len());
    let point = Point(0.5, 1);
    let mut out = Point::default();
    let result = std::ptr::from_mut(&mut out).cast::<u8>();
    let mut add = |more: *const u8, k: i8, flag: bool| {
        let args = [this, to(&view), to(&point), more, to(&k), to(&flag)];
        invoke("add", result, &args);
    };
    add(std::ptr::null(), -4, true);
    add(to(&100.0_f64), -4, false);
    assert_eq!(out, Point(157.5, 6));

    let mut twice = 0.0_f64;
    let result = std::ptr::from_mut(&mut twice).cast();
    invoke("twice", result, &[to(&3_i32), to(&2.0_f64)]);
    assert_eq!(twice, 7.0);
    // Nothing else is there to call.
    assert!(jit.address("hidden.call").is_none() && jit.address("helper.call").is_none());
}

#[test]
fn exports_are_checked() {
    for (source, want) in [
        (
            "task = export(3)\n",
            "1: `export` names a decorator at the top of a module, as in `task = export(\"task\")`",
        ),
        (
            "@export()\ndef f() -> None:\n    pass\n",
            "1: say what this is, as in `@export(\"task\")`",
        ),
        (
            "from dataclasses import dataclass\n@export\n@dataclass\nclass A:\n    n: i32\n",
            "2: only a function can be exported",
        ),
        (
            "@task\ndef f() -> None:\n    pass\n",
            "1: unknown decorator",
        ),
    ] {
        assert_eq!(errors(source), [want], "{source}");
    }
}

/// A tag can come from another module, which is how a host names its own.
#[test]
fn a_tag_can_be_imported() {
    let host = compile(
        &[
            ("host", "task = export(\"task\")\n"),
            (
                "test",
                "from host import task\n\n@task\ndef f() -> i32:\n    return 3\n",
            ),
        ],
        "test",
    );
    assert_eq!(host.manifest.functions[0].tag.as_deref(), Some("task"));
}
