//! Object files, which a program in C links and calls, on each machine that can run here.

mod common;

use common::machines::runners;
use metor_lang_next::{Compiler, Machine, NativeError};

const SOURCE: &str = r#"
from typing import Literal

@derive(Copy)
@dataclass
class Point:
    x: i8
    y: f64

@extern("test_narrow")
def narrow(a: i8, b: u16, c: bool, d: f32) -> i8: ...

@extern("test_half")
def half(p: ref[Point], xs: Slice[i32]) -> Point | None: ...

@export
def passes(a: i8, b: u16, c: bool, d: f32, e: i64, f: f64) -> i8:
    """More than fits in the registers of a small machine."""
    return narrow(a - 1, b + 1, not c, d * 2.0) + i8(e) + i8(f)

@export
def halves(p: ref[Point], xs: Slice[i32]) -> Point | None:
    return half(p, xs[1:])

@export
def grow(p: mut[Point], by: ref[f64] | None, times: u32 = 3) -> None:
    for i in range(times):
        p.x += 1
        if by is not None:
            p.y += by

@export
def element(i: u32) -> i32:
    xs = [1, 2, 3]
    return xs[i]

@export
def remainder(a: i64, b: i64) -> i64:
    return a % b

@export
def clamped(x: f64) -> i16:
    return i16(x)

@export
def first(text: str) -> u8:
    return text.as_bytes()[0] if text == "words" else b"?"[0]

@export
def depth(n: u32) -> u32:
    room: Array[u32, Literal[64]] = [n] * 64
    return 0 if n == 0 else depth(n - 1) + room[n % 64] - n + 1
"#;

const MAIN: &str = r#"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

typedef struct { uintptr_t stack_limit; } Context;
typedef struct { int8_t x; double y; } Point;
typedef struct { bool is_there; Point value; } Point_option;
typedef struct { uint64_t address; uint32_t len; } Slice;
typedef struct { uint32_t times; } grow_defaults_t;

int32_t passes(Context *, int8_t *out, int8_t, uint16_t, bool, float, int64_t, double);
int32_t halves(Context *, Point_option *out, const Point *, const Slice *);
int32_t grow(Context *, Point *, const double *, uint32_t);
int32_t grow_defaults(Context *, grow_defaults_t *out);
int32_t element(Context *, int32_t *out, uint32_t);
int32_t remainder_(Context *, int64_t *out, int64_t, int64_t) __asm__("remainder");
int32_t clamped(Context *, int16_t *out, double);
int32_t first(Context *, uint8_t *out, const Slice *);
int32_t depth(Context *, uint32_t *out, uint32_t);

int8_t test_narrow(int8_t a, uint16_t b, bool c, float d) {
    printf("narrow %d %u %d %g\n", a, b, c, d);
    return a + 1;
}

void test_half(Point_option *out, const Point *p, const Slice *xs) {
    const int32_t *from = (const int32_t *)(uintptr_t)xs->address;
    int32_t sum = 0;
    for (uint32_t i = 0; i < xs->len; i++) sum += from[i];
    out->value = (Point){ sum, p->y / 2.0 };
    out->is_there = p->x > 0;
}

int main(void) {
    char here;
    Context cx = { (uintptr_t)&here - 65536 };
    int8_t narrow;
    int32_t status = passes(&cx, &narrow, -127, 65535, false, 1.5f, 300, -2.0);
    printf("%d %d\n", status, narrow);

    Point p = { 3, 5.0 };
    int32_t ints[] = { 10, 20, 30 };
    Slice xs = { (uintptr_t)ints, 3 };
    Point_option half;
    status = halves(&cx, &half, &p, &xs);
    printf("%d %d %g %d\n", status, half.value.x, half.value.y, half.is_there);
    double by = 1.5;
    grow_defaults_t defaults;
    status = grow_defaults(&cx, &defaults);
    printf("%d %u\n", status, (unsigned)defaults.times);
    status = grow(&cx, &p, &by, defaults.times);
    printf("%d %d %g\n", status, p.x, p.y);
    status = grow(&cx, &p, 0, 1);
    printf("%d %d %g\n", status, p.x, p.y);

    int32_t value = 0;
    status = element(&cx, &value, 2);
    printf("%d %d %d\n", status, (int)value, (int)element(&cx, &value, 3));
    int64_t rest = 0;
    status = remainder_(&cx, &rest, -10000000001, 7);
    printf("%d %lld %d\n", status, (long long)rest, (int)remainder_(&cx, &rest, 1, 0));
    int16_t whole;
    status = clamped(&cx, &whole, -1e9);
    printf("%d %d\n", status, whole);
    Slice text = { (uintptr_t)"words", 5 };
    uint8_t byte;
    status = first(&cx, &byte, &text);
    printf("%d %c\n", status, byte);
    uint32_t count;
    status = depth(&cx, &count, 20);
    printf("%d %u %d\n", status, (unsigned)count, (int)depth(&cx, &count, 1000000));
}
"#;

const PRINTS: &str = "\
narrow -128 0 1 3
0 -85
0 50 2.5 1
0 3
0 6 9.5
0 7 9.5
0 3 1
0 2 2
0 -32768
0 w
0 20 3
";

#[test]
fn a_c_program_links_one() {
    let mut compiler = Compiler::default();
    compiler.set_file("test", SOURCE);
    for runner in runners() {
        let object = compiler.compile_native(&runner.machine);
        let object = object.expect("LLVM compiles it");
        let module = compiler.compile().expect("nothing is wrong");
        assert_eq!(object.manifest, module.manifest);
        let triple = &runner.machine.triple;
        assert_eq!(runner.run(&[object.bytes], MAIN), PRINTS, "{triple}");
    }
}

#[test]
fn each_machine_has_its_format() {
    let mut compiler = Compiler::default();
    compiler.set_file("test", SOURCE);
    // What an ELF file says about the machine, or where a Mach-O file says it.
    let cases: [(&str, &[u8]); 8] = [
        ("x86_64-unknown-linux-gnu", &[62, 0]),
        ("aarch64-unknown-linux-gnu", &[183, 0]),
        ("thumbv6m-none-eabi", &[40, 0]),
        ("thumbv7m-none-eabi", &[40, 0]),
        ("thumbv7em-none-eabihf", &[40, 0]),
        ("thumbv8m.main-none-eabihf", &[40, 0]),
        ("x86_64-apple-darwin", &[]),
        ("aarch64-apple-darwin", &[]),
    ];
    for (triple, machine) in cases {
        let object = compiler.compile_native(&Machine::new(triple).expect("there is one"));
        let bytes = object.expect("LLVM compiles it").bytes;
        match machine {
            [] => assert_eq!(bytes[..4], [0xcf, 0xfa, 0xed, 0xfe], "{triple}"),
            _ => assert_eq!(
                (&bytes[..4], &bytes[18..20]),
                (&b"\x7fELF"[..], machine),
                "{triple}"
            ),
        }
    }
    for triple in [
        "riscv32imac-unknown-none-elf",
        "x86_64-pc-windows-msvc",
        "x86_64",
    ] {
        let error = Machine::new(triple).expect_err("nothing is for this");
        assert_eq!(error, NativeError::Machine(triple.into()));
    }
}
