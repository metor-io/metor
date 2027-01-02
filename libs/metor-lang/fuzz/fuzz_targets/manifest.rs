//! A pack whose manifest is wrong is refused, without taking much memory.
//!
//! The input is a list of edits to a real manifest, because random bytes are
//! hardly ever JSON.

#![no_main]

use std::sync::LazyLock;

use libfuzzer_sys::fuzz_target;
use metor_fsw_3::dl::{PackKind, PackRef};
use metor_fsw_3::wasm::Limits;
use metor_lang::Compiler;
use metor_lang::manifest::SECTION;
use serde_json::{Value, json};

const SOURCE: &str = "
from dataclasses import dataclass
from enum import Enum
from typing import Literal

from metor.fsw import Frame, Input, Output, State, system

class Mode(Enum):
    OFF = 0
    ON = 1

@derive(Copy)
@dataclass
class Point:
    x: f32
    on: bool

class Imu(Frame):
    rate: Vec3
    mode: Mode
    points: Array[Point, Literal[4]]

class Count(State):
    n: i32 = 0

@system
def run(
    state: mut[Count], now: Timestamp,
    out: mut[Output[Imu, Literal[4]]],
    more: mut[Output[Imu]],
    *,
    imu: Imu,
    last: Imu | None,
    all: mut[Input[Imu]],
    gain: f64 = 2.0,
) -> None:
    state.n += 1
    log.info(\"ran\", n=state.n, gain=gain)
    out.write(imu)

class Scale(State):
    by: f64

    def __init__(self, by: f64, *, mode: Mode = Mode.ON) -> None:
        self.by = by

@system
def scale(state: mut[Scale], *, imu: Imu) -> None:
    pass

@system
def one(now: Timestamp, *, imu: Imu) -> Imu | None:
    return copy(imu)
";

/// A module without its manifest, and the manifest.
static PACK: LazyLock<(Vec<u8>, Value)> = LazyLock::new(|| {
    let mut compiler = Compiler::default();
    let module = include_str!("../../../metor-fsw-3/src/wasm/lang/fsw.py");
    compiler.set_file("metor.fsw", module);
    compiler.set_file("test", SOURCE);
    let module = compiler.compile_project().unwrap_or_else(|errors| panic!("{errors:?}"));
    let mut bytes = module.wasm[..8].to_vec();
    for payload in wasmparser::Parser::new(0).parse_all(module.wasm) {
        let payload = payload.expect("a module");
        if matches!(&payload, wasmparser::Payload::CustomSection(s) if s.name() == SECTION) {
            continue;
        }
        if let Some((id, range)) = payload.as_section() {
            section(&mut bytes, id, &module.wasm[range]);
        }
    }
    let manifest = serde_json::to_value(module.manifest).expect("it encodes");
    (bytes, manifest)
});

/// Where this process keeps the module that it opens.
static DIR: LazyLock<std::path::PathBuf> = LazyLock::new(|| {
    std::env::temp_dir().join(format!("metor-fuzz-{}", std::process::id()))
});

fn leb(out: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn section(out: &mut Vec<u8>, id: u8, data: &[u8]) {
    out.push(id);
    leb(out, data.len());
    out.extend(data);
}

/// Every value in `value`, by its JSON pointer.
fn pointers(value: &Value, at: String, all: &mut Vec<String>) {
    match value {
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                pointers(item, format!("{at}/{i}"), all);
            }
        }
        Value::Object(items) => {
            for (name, item) in items {
                pointers(item, format!("{at}/{name}"), all);
            }
        }
        _ => {}
    }
    all.push(at);
}

fuzz_target!(|edits: &[u8]| {
    let (module, manifest) = &*PACK;
    let mut manifest = manifest.clone();
    for edit in edits.chunks_exact(4).take(16) {
        let mut all = Vec::new();
        pointers(&manifest, String::new(), &mut all);
        if all.len() > 2_000 {
            break;
        }
        let pick = |a: u8, b: u8| &all[usize::from(u16::from_le_bytes([a, b])) % all.len()];
        let to = match edit[2] % 12 {
            0 => json!(0),
            1 => json!(1),
            2 => json!(edit[3]),
            3 => json!(u32::MAX),
            4 => json!(1_u32 << (edit[3] % 32)),
            5 => json!(-1),
            6 => Value::Null,
            7 => json!([]),
            8 => json!(""),
            9 => json!(0.5),
            // Something else from the manifest, which can nest it in itself.
            _ => manifest.pointer(pick(edit[3], edit[2])).expect("it is there").clone(),
        };
        let at = pick(edit[0], edit[1]).clone();
        *manifest.pointer_mut(&at).expect("it is there") = to;
    }
    let mut data = Vec::new();
    leb(&mut data, SECTION.len());
    data.extend(SECTION.as_bytes());
    data.extend(serde_json::to_vec(&manifest).expect("it encodes"));
    let mut bytes = module.clone();
    section(&mut bytes, 0, &data);
    let reference = PackRef {
        kind: PackKind::Wasm(Limits::default()),
        ..PackRef::dylib("fuzz".into(), "fuzz".into(), DIR.clone())
    };
    let path = reference.artifact();
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("creates");
    std::fs::write(path, bytes).expect("writes");
    let _ = reference.open();
});
