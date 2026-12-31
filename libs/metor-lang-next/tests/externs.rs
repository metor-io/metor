//! Calling what a host provides through `@extern`.

mod common;

use common::{Program, compile_with, is_marked_right};
use metor_lang_next::Compiler;
use wasmi::{AsContext, AsContextMut, Caller, Func, Linker, Memory, Store};

const HEAD: &str = "
from typing import Literal

class Mode(Enum):
    Off = 1
    On = 300

@derive(Copy)
@dataclass
class Point:
    x: i32
    y: i64

@dataclass
class View:
    xs: Slice[i32]

";

const SOURCE: &str = "
@extern(\"test_scalars\")
def scalars(a: i8, b: u16, c: i64, d: bool, e: Mode, f: f32) -> i32: ...

@extern(\"test_is_odd\")
def is_odd(n: i32) -> bool: ...

@extern(\"test_other\")
def other(m: Mode) -> Mode:
    \"\"\"The one that `m` is not.\"\"\"

@extern(\"test_swap\")
def swap(p: Point) -> Point: ...

@extern(\"test_half\")
def half(p: ref[Point]) -> Point | None: ...

@extern(\"test_bump\")
def bump(n: mut[i32], p: mut[Point], by: i32 = 5) -> None: ...

@extern(\"test_or_zero\")
def or_zero(p: ref[Point] | None) -> i32: ...

@extern(\"test_sum\")
def sum(xs: Slice[i32]) -> i32: ...

@extern(\"test_reverse\")
def reverse[T: (i32, i64), N: u32, Up: bool](xs: ref[Array[T, N]]) -> Array[T, N]: ...

def of_scalars(n: i32) -> i32:
    return scalars(i8(n), u16(n), i64(n) * 100000, n < 0, Mode.On, f32(n) / 4.0)

def odd(n: i32) -> bool:
    return is_odd(n)

def enums() -> bool:
    return other(Mode.On) == Mode.Off and other(other(Mode.On)) == Mode.On

def swapped(n: i32) -> i64:
    p = Point(n, 7)
    p = swap(p)
    return i64(p.x) * 100 + p.y

def halved(n: i32) -> i64:
    p = half(Point(n, 8))
    return -1 if p is None else i64(p.x) * 100 + p.y

def bumped(n: i32) -> i64:
    p = Point(1, 2)
    m = n
    bump(m, p)
    bump(p.x, Point(0, 0), by=n)
    return i64(m) * 100 + i64(p.x) * 10 + p.y

def both(n: i32) -> i32:
    p = Point(n, 0)
    return or_zero(p) * 10 + or_zero(None)

def summed(n: i32) -> i32:
    xs = [1, 2, 3, n]
    return sum(xs) * 100 + sum(xs[1:3])

def generic[N: u32](xs: ref[Array[i32, N]]) -> i32:
    ys = reverse[i32, N, Literal[True]](xs)
    return ys[0]

def reversed(n: i32) -> i64:
    long = reverse[i64, Literal[3], Literal[False]]([1, 2, i64(n)])
    return long[0] * 100 + long[1] * 10 + i64(generic([5, n]))
";

fn number<const N: usize>(memory: Memory, caller: &impl AsContext, at: u32) -> [u8; N] {
    let mut bytes = [0; N];
    let read = memory.read(caller, at as usize, &mut bytes);
    read.expect("it is in memory");
    bytes
}

fn int(memory: Memory, caller: &impl AsContext, at: u32) -> i32 {
    i32::from_le_bytes(number(memory, caller, at))
}

fn write(memory: Memory, caller: &mut impl AsContextMut, at: u32, bytes: &[u8]) {
    let written = memory.write(caller, at as usize, bytes);
    written.expect("it is in memory");
}

/// What the externs in [`SOURCE`] do.
fn externs(linker: &mut Linker<()>, mut store: &mut Store<()>, memory: Memory) {
    let point = move |caller: &Caller<'_, ()>, at: u32| {
        let y = i64::from_le_bytes(number(memory, caller, at + 8));
        (int(memory, caller, at), y)
    };
    let set_point = move |caller: &mut Caller<'_, ()>, at: u32, x: i32, y: i64| {
        write(memory, caller, at, &x.to_le_bytes());
        write(memory, caller, at + 8, &y.to_le_bytes());
    };
    let scalars = |a: i32, b: i32, c: i64, d: i32, e: i32, f: f32| {
        a + b * 2 + (c / 100_000) as i32 * 4 + d * 1000 + e + (f * 4.0) as i32
    };
    let swap = move |mut caller: Caller<'_, ()>, out: u32, p: u32| {
        let (x, y) = point(&caller, p);
        set_point(&mut caller, out, y as i32, x.into());
    };
    let half = move |mut caller: Caller<'_, ()>, out: u32, p: u32| {
        let (x, y) = point(&caller, p);
        if x % 2 == 0 {
            set_point(&mut caller, out, x / 2, y / 2);
        }
        write(memory, &mut caller, out + 16, &[u8::from(x % 2 == 0)]);
    };
    let bump = move |mut caller: Caller<'_, ()>, n: u32, p: u32, by: i32| {
        let changed = int(memory, &caller, n) + by;
        write(memory, &mut caller, n, &changed.to_le_bytes());
        let (x, y) = point(&caller, p);
        set_point(&mut caller, p, x + 1, y + 1);
    };
    let or_zero = move |caller: Caller<'_, ()>, p: u32| match p {
        0 => 0,
        _ => point(&caller, p).0,
    };
    let sum = move |caller: Caller<'_, ()>, view: u32| {
        let at = u64::from_le_bytes(number(memory, &caller, view)) as u32;
        let len = int(memory, &caller, view + 8) as u32;
        (0..len)
            .map(|i| int(memory, &caller, at + i * 4))
            .sum::<i32>()
    };
    let reverse = move |caller: &mut Caller<'_, ()>, size: u32, args: [u32; 4]| {
        let [out, xs, len, up] = args;
        assert_eq!(up, u32::from(size == 4));
        for i in 0..len {
            let bytes: [u8; 8] = number(memory, caller, xs + i * size);
            let at = out + (len - 1 - i) * size;
            write(memory, caller, at, &bytes[..size as usize]);
        }
    };
    let reverse_i32 = move |mut caller: Caller<'_, ()>, a: u32, b: u32, c: u32, d: u32| {
        reverse(&mut caller, 4, [a, b, c, d]);
    };
    let reverse_i64 = move |mut caller: Caller<'_, ()>, a: u32, b: u32, c: u32, d: u32| {
        reverse(&mut caller, 8, [a, b, c, d]);
    };
    let all = [
        ("test_scalars", Func::wrap(&mut store, scalars)),
        ("test_is_odd", Func::wrap(&mut store, |n: i32| n & 1)),
        ("test_other", Func::wrap(&mut store, |m: i32| 301 - m)),
        ("test_swap", Func::wrap(&mut store, swap)),
        ("test_half", Func::wrap(&mut store, half)),
        ("test_bump", Func::wrap(&mut store, bump)),
        ("test_or_zero", Func::wrap(&mut store, or_zero)),
        ("test_sum", Func::wrap(&mut store, sum)),
        ("test_reverse_i32", Func::wrap(&mut store, reverse_i32)),
        ("test_reverse_i64", Func::wrap(&mut store, reverse_i64)),
    ];
    for (name, func) in all {
        let added = linker.define("env", name, func);
        added.expect("each has another name");
    }
}

#[test]
fn a_host_provides_externs() {
    let mut program = Program::with(&format!("{HEAD}{SOURCE}"), externs);
    let cases: [(&str, &[i32], i64); 13] = [
        ("of_scalars", &[3], 3 + 6 + 12 + 300 + 3),
        ("of_scalars", &[-1], -1 + 65535 * 2 - 4 + 1000 + 300 - 1),
        ("odd", &[3], 1),
        ("odd", &[4], 0),
        ("enums", &[], 1),
        ("swapped", &[3], 703),
        ("halved", &[6], 304),
        ("halved", &[7], -1),
        ("bumped", &[2], 7 * 100 + 4 * 10 + 3),
        ("both", &[4], 40),
        ("summed", &[4], 1005),
        ("reversed", &[4], 424),
        ("reversed", &[6], 626),
    ];
    for (name, args, expected) in cases {
        assert_eq!(program.int(name, args), expected, "{name}{args:?}");
    }
}

/// Only what is called is imported, and each of them once.
#[test]
fn only_what_is_called_is_imported() {
    let source = format!(
        "{HEAD}{SOURCE}\n@export\ndef f(n: i32) -> i32:\n    return n if odd(n) or is_odd(n) else 0\n"
    );
    compile_with(&source, externs);
    let mut compiler = Compiler::default();
    compiler.set_file("test", source);
    let module = compiler.compile().expect("no errors");
    let module = wasmi::Module::new(&wasmi::Engine::default(), &module.wasm[..]);
    let module = module.expect("it is valid");
    let names: Vec<_> = module.imports().map(|import| import.name()).collect();
    assert_eq!(names, ["test_is_odd", "memory"]);
}

#[test]
fn bad_externs_are_refused() {
    let name = "name a C function and whose it is, as in `@extern(\"nox_inverse\")`";
    let named = |written: &str| format!("@extern{written}  # ERR {name}\ndef f() -> None: ...");
    let mut cases: Vec<_> = [
        "",
        "()",
        "(3)",
        "(\"sin\")",
        "(\"_sin\")",
        "(\"nox_\")",
        "(\"nox.sin\")",
        "(\"1_sin\")",
        "(\"nox_sin\", 1)",
    ]
    .map(named)
    .into();
    cases.extend(
        [
            "@extern(\"a_f\")\ndef f() -> i32:\n    return 1  # ERR an extern has no body",
            "@export\n@extern(\"a_f\")\ndef f() -> i32: ...  # ERR a host provides this",
            "@extern(\"a_f\")\ndef f[T](x: ref[T]) -> None: ...  # ERR an extern has to list its types",
            "@extern(\"a_f\")\ndef f[T: Copy](x: T) -> None: ...  # ERR an extern has to list its types",
            "@extern(\"a_f\")\ndef f(v: ref[View]) -> None: ...  # ERR nothing that has one in it",
            "@extern(\"a_f\")\ndef f(v: Slice[View]) -> None: ...  # ERR nothing that has one in it",
            "@extern(\"a_f\")\ndef f(v: Slice[i32]) -> Slice[i32]: ...  # ERR an extern cannot lend",
            "@extern(\"a_f\")\ndef f(v: ref[Point]) -> ref[Point]: ...  # ERR an extern cannot lend",
            "class A:\n    n: i32\n    @extern(\"a_f\")  # ERR a method cannot be an extern\n    def f(self) -> None: ...",
            // The borrow checker believes what it says.
            "@extern(\"a_f\")\ndef f(a: mut[Point], b: ref[Point]) -> None: ...\n\ndef g(p: mut[Point]) -> None:\n    f(p, p)  # ERR `p`",
            "@extern(\"a_f\")\ndef f(v: View, x: Array[i32, Literal[2]]) -> None: ...  # ERR nothing that has one in it",
        ]
        .map(String::from),
    );
    let right = cases.iter().filter(|source| is_marked_right(HEAD, source));
    assert_eq!(right.count(), cases.len());
}
