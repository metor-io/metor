//! Makes a library's file small enough to check in:
//! `cargo run --example trim_library -- IN.wasm OUT.wasm`
//!
//! It leaves out names, and the zeros that `--emit-relocs` writes for
//! variables. What the linker reads stays as it is.

use wasm_encoder::{DataSection, Module, RawSection};
use wasmparser::{DataKind, Parser, Payload};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [from, to] = &args[..] else {
        panic!("usage: trim_library IN.wasm OUT.wasm");
    };
    let wasm = std::fs::read(from).expect("a readable file");
    let mut module = Module::new();
    for payload in Parser::new(0).parse_all(&wasm) {
        let payload = payload.expect("a module");
        if let Payload::DataSection(section) = &payload {
            let mut data = DataSection::new();
            let mut segments = section.clone().into_iter().peekable();
            while let Some(segment) = segments.next() {
                let segment = segment.expect("data");
                let DataKind::Active { offset_expr, .. } = &segment.kind else {
                    panic!("its data has no address");
                };
                let mut bytes = segment.data;
                // Cutting an earlier segment would move the ones after it.
                if segments.peek().is_none() {
                    let end = bytes.iter().rposition(|byte| *byte != 0);
                    bytes = &bytes[..end.map_or(0, |end| end + 1)];
                }
                let at = offset_expr.clone().try_into().expect("an address");
                data.active(0, &at, bytes.iter().copied());
            }
            module.section(&data);
            continue;
        }
        if let Payload::CustomSection(section) = &payload
            && !matches!(section.name(), "linking" | "reloc.CODE" | "reloc.DATA")
        {
            continue;
        }
        if let Some((id, range)) = payload.as_section() {
            let data = &wasm[range];
            module.section(&RawSection { id, data });
        }
    }
    std::fs::write(to, module.finish()).expect("writes");
}
