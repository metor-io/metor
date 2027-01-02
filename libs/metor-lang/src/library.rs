//! Compiled WASM that `@extern` functions name.
//!
//! A library is a module that `wasm-ld` linked with `--emit-relocs`, which
//! lists every place that holds an index or an address. So the linker can copy
//! out just the functions and data that a program reaches, and put them
//! anywhere.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::LazyLock;

use salsa::SalsaValue;
use wasmparser::{
    BlockType, FunctionBody, KnownCustom, Linking, Operator, Parser, Payload, RelocationEntry,
    RelocationType, SymbolFlags, SymbolInfo, Validator, WasmFeatures,
};

use crate::wasm::Type;

/// Bundled `nox` matrix kernels, built from `kernels/`.
pub(crate) static NOX: LazyLock<Library> = LazyLock::new(|| {
    Library::read("nox", include_bytes!("kernels.wasm"))
        .expect("bundled kernels.wasm is a valid relocatable library")
});

/// The most memory a library's data can take.
const MAX_DATA: u64 = 16 * 1024 * 1024;

/// Where Rust starts to handle a panic. All it could do here is trap, so it
/// does only that, and the formatting and allocation behind it are left out.
const PANICS: [&str; 2] = ["9panicking9panic_fmt", "rust_begin_unwind"];

/// One function, before it is placed in a module.
#[derive(Clone, Debug, Default, PartialEq, Eq, SalsaValue)]
pub(crate) struct Function {
    pub params: Vec<Type>,
    pub result: Option<Type>,
    pub locals: Vec<(u32, Type)>,
    /// Its instructions, whose relocations are still to fill.
    pub code: Code,
    /// Reason this function (or a callee/data item it references) cannot be
    /// relocated into another module.
    pub unlinkable_reason: Option<String>,
}

/// A constant or a variable, or several that overlap.
#[derive(Clone, Debug, Default, PartialEq, Eq, SalsaValue)]
pub(crate) struct Data {
    /// Initial bytes and relocations. Any trailing bytes up to `size` are zeros.
    pub init: Code,
    pub size: u32,
    pub align: u32,
    unlinkable_reason: Option<String>,
}

/// Bytes, and the places in them that depend on where things are.
#[derive(Clone, Debug, Default, PartialEq, Eq, SalsaValue)]
pub(crate) struct Code {
    pub bytes: Vec<u8>,
    pub relocations: Vec<Relocation>,
}

#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Relocation {
    pub at: usize,
    pub encoding: RelocEncoding,
    pub target: Target,
}

/// How a relocation encodes its patched value in the bytecode/data stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum RelocEncoding {
    /// 5-byte unsigned LEB128.
    Unsigned,
    /// 5-byte signed LEB128.
    Signed,
    /// 4-byte little-endian `u32`.
    Word,
}

/// What a relocation refers to, by its index in the library.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) enum Target {
    Function(u32),
    /// A function's place in the table, which is what a pointer to it holds.
    Pointer(u32),
    /// A place in some data.
    Address(u32, u32),
    Type(Vec<Type>, Option<Type>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, SalsaValue)]
pub(crate) struct Library {
    pub name: String,
    pub functions: Vec<Function>,
    pub data: Vec<Data>,
    /// Its functions, by name.
    pub exports: BTreeMap<String, u32>,
}

/// What reading a library knows until it is done. Positions are in its file.
#[derive(Default)]
struct Reader<'a> {
    library: Library,
    types: Vec<(Vec<Type>, Vec<Type>)>,
    /// Where each function's instructions are.
    bodies: Vec<Range<usize>>,
    segments: Vec<Segment>,
    segment_alignments: Vec<u32>,
    has_stack_pointer: bool,
    has_reloc_code: bool,
    has_calls: bool,
    /// Byte offsets where the code and data sections start in the input WASM.
    code_section_start: usize,
    data_section_start: usize,
    symbols: Option<Vec<SymbolInfo<'a>>>,
    code_relocations: Vec<RelocationEntry>,
    data_relocations: Vec<RelocationEntry>,
}

struct Segment {
    address: u32,
    align: u32,
    bytes: Range<usize>,
}

/// What a symbol names.
#[derive(Clone)]
enum Symbol {
    Function(u32),
    /// The data it is in, and where.
    Data(u32, u32),
    /// Something of the module's that has no counterpart here.
    Other(String),
}

struct SplitData {
    symbols: Vec<Symbol>,
    data: Vec<(u32, Data)>,
    replaced_panics: Vec<bool>,
}

impl Library {
    /// Returns the export name for function `index`, if exported.
    #[cfg(any(feature = "native", feature = "verify"))]
    pub(crate) fn export_name(&self, index: u32) -> Option<&str> {
        self.exports
            .iter()
            .find(|(_, idx)| **idx == index)
            .map(|(name, _)| name.as_str())
    }

    /// Reads and validates a relocatable WASM library, marking functions that
    /// cannot be moved into another module.
    pub(crate) fn read(name: &str, wasm: &[u8]) -> Result<Self, String> {
        let mut features = WasmFeatures::WASM1;
        features.insert(WasmFeatures::MUTABLE_GLOBAL);
        features.insert(WasmFeatures::SATURATING_FLOAT_TO_INT);
        features.insert(WasmFeatures::SIGN_EXTENSION);
        features.insert(WasmFeatures::BULK_MEMORY);
        features.insert(WasmFeatures::SIMD);
        features.insert(WasmFeatures::REFERENCE_TYPES);
        Validator::new_with_features(features)
            .validate_all(wasm)
            .map_err(parse_error)?;
        let mut reader = Reader::default();
        for payload in Parser::new(0).parse_all(wasm) {
            reader.payload(payload.map_err(parse_error)?)?;
        }
        let mut library = reader.finish(wasm)?;
        library.propagate_unlinkable();
        library.name = name.into();
        Ok(library)
    }

    /// Propagates unlinkable reasons backward through relocation edges so any
    /// function reaching an unlinkable item is also marked unlinkable.
    fn propagate_unlinkable(&mut self) {
        // What refers to each function, and to each piece of data.
        let functions = self.functions.len();
        let node = |target: &Target| match target {
            Target::Function(i) | Target::Pointer(i) => Some(*i as usize),
            Target::Address(i, _) => Some(functions + *i as usize),
            Target::Type(..) => None,
        };
        let mut users = vec![Vec::new(); functions + self.data.len()];
        let code = self.functions.iter().map(|function| &function.code);
        let code = code.chain(self.data.iter().map(|data| &data.init));
        for (user, code) in code.enumerate() {
            for target in code.relocations.iter().filter_map(|r| node(&r.target)) {
                users[target].push(user);
            }
        }
        let reasons = self.functions.iter_mut().map(|f| &mut f.unlinkable_reason);
        let mut reasons: Vec<_> = reasons
            .chain(self.data.iter_mut().map(|d| &mut d.unlinkable_reason))
            .collect();
        let mut waiting: Vec<_> = (0..reasons.len())
            .filter(|i| reasons[*i].is_some())
            .collect();
        while let Some(i) = waiting.pop() {
            for &user in &users[i] {
                if reasons[user].is_none() {
                    *reasons[user] = reasons[i].clone();
                    waiting.push(user);
                }
            }
        }
    }
}

impl<'a> Reader<'a> {
    fn payload(&mut self, payload: Payload<'a>) -> Result<(), String> {
        let library = &mut self.library;
        match payload {
            Payload::TypeSection(section) => {
                for ty in section.into_iter_err_on_gc_types() {
                    let ty = ty.map_err(parse_error)?;
                    self.types.push((types(ty.params())?, types(ty.results())?));
                }
            }
            Payload::FunctionSection(section) => {
                for ty in section {
                    let (params, result) = signature(&self.types, ty.map_err(parse_error)?)?;
                    library.functions.push(Function {
                        params,
                        result,
                        ..Function::default()
                    });
                }
            }
            Payload::ExportSection(section) => {
                for export in section {
                    let export = export.map_err(parse_error)?;
                    if export.kind == wasmparser::ExternalKind::Func {
                        library.exports.insert(export.name.into(), export.index);
                    }
                }
            }
            Payload::GlobalSection(section) => {
                for (i, global) in section.into_iter().enumerate() {
                    let global = global.map_err(parse_error)?;
                    if i == 0
                        && global.ty.mutable
                        && global.ty.content_type == wasmparser::ValType::I32
                    {
                        self.has_stack_pointer = true;
                    }
                }
            }
            Payload::CodeSectionStart { range, .. } => self.code_section_start = range.start,
            Payload::CodeSectionEntry(body) => {
                let function = library.functions.get_mut(self.bodies.len());
                let function = function.ok_or("a body has no function")?;
                let (range, has_call) = function.scan(&body)?;
                self.has_calls |= has_call;
                self.bodies.push(range);
            }
            Payload::DataSection(section) => {
                self.data_section_start = section.range().start;
                for data in section {
                    let data = data.map_err(parse_error)?;
                    let wasmparser::DataKind::Active {
                        memory_index: 0,
                        offset_expr,
                    } = &data.kind
                    else {
                        return Err("its data has no address in memory 0".into());
                    };
                    self.segments.push(Segment {
                        address: constant(offset_expr).ok_or("its data has no address")?,
                        align: 1,
                        bytes: data.range.end - data.data.len()..data.range.end,
                    });
                }
            }
            Payload::ImportSection(section) if section.count() > 0 => {
                return Err("it imports something, and has to stand alone".into());
            }
            Payload::StartSection { .. } => {
                return Err("it runs code when it loads".into());
            }
            Payload::CustomSection(section) => match section.as_known() {
                KnownCustom::Linking(linking) => {
                    for part in linking.subsections() {
                        self.linking(part.map_err(parse_error)?)?;
                    }
                }
                KnownCustom::Reloc(relocations) => {
                    let to = match section.name() {
                        "reloc.CODE" => {
                            self.has_reloc_code = true;
                            &mut self.code_relocations
                        }
                        "reloc.DATA" => &mut self.data_relocations,
                        _ => return Ok(()),
                    };
                    for relocation in relocations.entries() {
                        to.push(relocation.map_err(parse_error)?);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }

    fn linking(&mut self, part: Linking<'a>) -> Result<(), String> {
        match part {
            Linking::SymbolTable(symbols) => {
                let symbols: Result<_, _> = symbols.into_iter().collect();
                self.symbols = Some(symbols.map_err(parse_error)?);
            }
            Linking::SegmentInfo(segments) => {
                for info in segments {
                    let align = 1_u32.checked_shl(info.map_err(parse_error)?.alignment);
                    self.segment_alignments
                        .push(align.ok_or("its data has no alignment")?);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Cuts the module into functions and data that refer to each other.
    fn finish(mut self, wasm: &[u8]) -> Result<Library, String> {
        for (align, segment) in self.segment_alignments.iter().zip(&mut self.segments) {
            segment.align = *align;
        }
        let symbols = self.symbols.take().ok_or(
            "it does not say where its addresses are; link it with `--emit-relocs`, and do not \
             strip it",
        )?;
        if self.bodies.len() != self.library.functions.len() {
            return Err("a function has no body".into());
        }
        if self.has_calls && !self.has_reloc_code {
            return Err(
                "missing `reloc.CODE` section; link with `--emit-relocs` and do not strip it"
                    .into(),
            );
        }
        for (export_name, &index) in &self.library.exports {
            if index as usize >= self.library.functions.len() {
                return Err(format!(
                    "export `{export_name}` references out-of-range function index {index}"
                ));
            }
        }
        let SplitData {
            symbols,
            data,
            replaced_panics,
        } = self.split_data(&symbols, wasm)?;
        let mut library = self.library;
        library.data = data.iter().map(|(_, data)| data.clone()).collect();
        for ((function, body), replaced) in library
            .functions
            .iter_mut()
            .zip(&self.bodies)
            .zip(&replaced_panics)
        {
            if !replaced {
                function.code.bytes = wasm[body.clone()].to_vec();
            }
        }

        let resolve = |entry: &RelocationEntry| {
            let function = |target: fn(u32) -> Target| match symbols.get(entry.index as usize) {
                Some(Symbol::Function(index)) => Ok(target(*index)),
                _ => Err(String::from("a function reference names none")),
            };
            Ok(match entry.ty {
                RelocationType::FunctionIndexLeb => {
                    (RelocEncoding::Unsigned, Ok(function(Target::Function)?))
                }
                RelocationType::TableIndexSleb => {
                    (RelocEncoding::Signed, Ok(function(Target::Pointer)?))
                }
                RelocationType::TableIndexI32 => {
                    (RelocEncoding::Word, Ok(function(Target::Pointer)?))
                }
                RelocationType::TypeIndexLeb => {
                    let (params, result) = signature(&self.types, entry.index)?;
                    (RelocEncoding::Unsigned, Ok(Target::Type(params, result)))
                }
                RelocationType::MemoryAddrLeb
                | RelocationType::MemoryAddrSleb
                | RelocationType::MemoryAddrI32 => {
                    let encoding = match entry.ty {
                        RelocationType::MemoryAddrLeb => RelocEncoding::Unsigned,
                        RelocationType::MemoryAddrSleb => RelocEncoding::Signed,
                        _ => RelocEncoding::Word,
                    };
                    let addend = i32::try_from(entry.addend)
                        .map_err(|_| String::from("relocation addend out of 32-bit range"))?
                        .cast_unsigned();
                    let target = match symbols.get(entry.index as usize) {
                        Some(Symbol::Data(data, at)) => {
                            Ok(Target::Address(*data, at.wrapping_add(addend)))
                        }
                        Some(Symbol::Other(name)) => Err(name.clone()),
                        _ => return Err("an address names no data".into()),
                    };
                    (encoding, target)
                }
                ty => return Err(format!("it has a relocation of an unknown kind, {ty:?}")),
            })
        };

        for entry in &self.code_relocations {
            // There is one table here too.
            if entry.ty == RelocationType::TableNumberLeb {
                continue;
            }
            let at = self.code_section_start + entry.offset as usize;
            let found = self.bodies.partition_point(|body| body.end <= at);
            let body = self.bodies.get(found).filter(|body| body.contains(&at));
            let body = body.ok_or("a relocation is in no function")?;
            let function = &mut library.functions[found];
            if replaced_panics[found] {
                continue;
            }
            if entry.ty == RelocationType::GlobalIndexLeb {
                // Global 0 is reserved for `__stack_pointer`.
                match symbols.get(entry.index as usize) {
                    Some(Symbol::Other(name))
                        if name == "__stack_pointer" && self.has_stack_pointer => {}
                    _ => {
                        function.unlinkable_reason =
                            Some("a global variable of the module's".into());
                    }
                }
                continue;
            }
            let (encoding, target) = resolve(entry)?;
            match target {
                Ok(target) => {
                    let old = encoding.read(&wasm[at..body.end]);
                    let wanted = expected(&target, &data).or(old);
                    if old.is_none() || wanted != old {
                        return Err(RELOC_MISMATCH_ERR.into());
                    }
                    let at = at - body.start;
                    let relocation = Relocation {
                        at,
                        encoding,
                        target,
                    };
                    function.code.relocations.push(relocation);
                }
                Err(name) => function.unlinkable_reason = Some(describe_symbol(&name)),
            }
        }
        for entry in &self.data_relocations {
            let at = self.data_section_start + entry.offset as usize;
            let segment = self.segments.iter().find(|s| s.bytes.contains(&at));
            let segment = segment.ok_or("a relocation is in no data")?;
            let rel_offset = u32::try_from(at - segment.bytes.start)
                .map_err(|_| String::from("data relocation offset out of range"))?;
            let address = segment
                .address
                .checked_add(rel_offset)
                .ok_or("data relocation address overflow")?;
            // No symbol covers it if nothing refers to it.
            let found = data.partition_point(|(start, _)| *start <= address);
            let Some(found) = found.checked_sub(1) else {
                continue;
            };
            let (encoding, target) = resolve(entry)?;
            let width = encoding.len();
            let piece = &mut library.data[found];
            let within = (address - data[found].0) as usize;
            if within + width > piece.size as usize {
                continue;
            }
            // Trailing zeros were stripped; restore bytes covered by this relocation.
            if within + width > piece.init.bytes.len() {
                piece.init.bytes.resize(within + width, 0);
            }
            match target {
                Ok(target) => piece.init.relocations.push(Relocation {
                    at: within,
                    encoding,
                    target,
                }),
                Err(name) => piece.unlinkable_reason = Some(describe_symbol(&name)),
            }
        }
        Ok(library)
    }

    /// Finds what each symbol names. Symbols that overlap, as strings with a
    /// common ending do, become one piece of data. Each has its old address.
    fn split_data(&mut self, symbols: &[SymbolInfo<'_>], wasm: &[u8]) -> Result<SplitData, String> {
        let mut found = Vec::new();
        let mut ranges = Vec::new();
        let mut replaced_panics = vec![false; self.library.functions.len()];
        for (i, symbol) in symbols.iter().enumerate() {
            found.push(match symbol {
                SymbolInfo::Func { index, name, .. } => {
                    let function = self.library.functions.get_mut(*index as usize);
                    let function = function.ok_or("a symbol names no function")?;
                    let name = name.unwrap_or_default();
                    if PANICS.iter().any(|panic| name.contains(panic)) {
                        // `unreachable` and `end`.
                        function.code.bytes = vec![0x00, 0x0b];
                        function.locals.clear();
                        function.unlinkable_reason = None;
                        replaced_panics[*index as usize] = true;
                    }
                    Symbol::Function(*index)
                }
                SymbolInfo::Data {
                    flags,
                    symbol: Some(data),
                    ..
                } if !flags.contains(SymbolFlags::ABSOLUTE) => {
                    let segment = self.segments.get(data.index as usize);
                    let segment = segment.ok_or("a symbol names no data")?;
                    let start = segment.address.checked_add(data.offset);
                    let start = start.ok_or("a symbol is outside memory")?;
                    ranges.push((start, data.size, data.index, i));
                    // Replaced below.
                    Symbol::Data(0, 0)
                }
                // `wasm-ld` makes these up, and only allocators have a use for them.
                SymbolInfo::Data { name, .. } => Symbol::Other((*name).into()),
                SymbolInfo::Global { index: 0, name, .. } => {
                    Symbol::Other(name.unwrap_or_default().into())
                }
                _ => Symbol::Other(String::new()),
            });
        }
        ranges.sort_unstable();
        let mut pieces: Vec<(u32, Data)> = Vec::new();
        let mut homes = Vec::new();
        for (start, size, segment, symbol) in ranges {
            let joins = pieces
                .last()
                .is_some_and(|(at, last)| start < at.saturating_add(last.size) || start == *at);
            if !joins {
                pieces.push((start, Data::default()));
                homes.push(&self.segments[segment as usize]);
            }
            let index = pieces.len() as u32 - 1;
            let (at, piece) = pieces.last_mut().expect("one was added");
            found[symbol] = Symbol::Data(index, start - *at);
            let end = u64::from(start - *at) + u64::from(size);
            piece.size = piece.size.max(u32::try_from(end).unwrap_or(u32::MAX));
            // Its own alignment is not recorded, but its address has it.
            let aligned = 1 << at.trailing_zeros().min(31);
            piece.align = homes[index as usize].align.min(aligned);
        }
        let mut total = 0;
        for ((start, piece), segment) in pieces.iter_mut().zip(homes) {
            total += u64::from(piece.size) + u64::from(piece.align);
            let from = segment.bytes.start + (*start - segment.address) as usize;
            // Its last zeros need not be in the file.
            let bytes = wasm.get(from..segment.bytes.end).unwrap_or_default();
            let bytes = &bytes[..bytes.len().min(piece.size as usize)];
            let zeros = bytes.iter().rev().take_while(|byte| **byte == 0).count();
            piece.init.bytes = bytes[..bytes.len() - zeros].to_vec();
        }
        if total > MAX_DATA {
            return Err(format!(
                "its data takes {total} bytes, and can take {MAX_DATA}"
            ));
        }
        Ok(SplitData {
            symbols: found,
            data: pieces,
            replaced_panics,
        })
    }
}

const RELOC_MISMATCH_ERR: &str =
    "its relocations do not match its code; something changed it after it was linked";

/// Describes what refers to a linker-synthesized `wasm-ld` symbol.
fn describe_symbol(symbol: &str) -> String {
    match symbol {
        "__heap_base" | "__heap_end" => "the heap".into(),
        _ => format!("`{symbol}`"),
    }
}

/// What the module holds where it refers to `target`, if that is easy to say.
fn expected(target: &Target, data: &[(u32, Data)]) -> Option<u32> {
    match target {
        Target::Function(index) => Some(*index),
        Target::Address(index, at) => Some(data[*index as usize].0.wrapping_add(*at)),
        Target::Pointer(_) | Target::Type(..) => None,
    }
}

impl RelocEncoding {
    fn len(self) -> usize {
        match self {
            RelocEncoding::Word => 4,
            RelocEncoding::Unsigned | RelocEncoding::Signed => 5,
        }
    }

    /// Reads a value from the start of `bytes`.
    fn read(self, bytes: &[u8]) -> Option<u32> {
        if let RelocEncoding::Word = self {
            return Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?));
        }
        let bytes = bytes.get(..5)?;
        // It has all five bytes, however small it is.
        if bytes[..4].iter().any(|byte| byte & 0x80 == 0) || bytes[4] & 0x80 != 0 {
            return None;
        }
        let parts = (0..5).map(|i| u64::from(bytes[i] & 0x7f) << (7 * i));
        Some(parts.sum::<u64>() as u32)
    }

    /// Writes a value to the start of `bytes`.
    pub(crate) fn write(self, bytes: &mut [u8], value: u32) {
        let mut rest = match self {
            RelocEncoding::Word => {
                bytes[..4].copy_from_slice(&value.to_le_bytes());
                return;
            }
            RelocEncoding::Unsigned => i64::from(value),
            RelocEncoding::Signed => i64::from(value.cast_signed()),
        };
        for (i, byte) in bytes[..5].iter_mut().enumerate() {
            let more = if i < 4 { 0x80 } else { 0 };
            *byte = (rest & 0x7f) as u8 | more;
            rest >>= 7;
        }
    }
}

impl Function {
    /// Reads locals and scans instructions for unlinkable operations. Returns
    /// the instruction byte range and whether the function makes any calls.
    fn scan(&mut self, body: &FunctionBody<'_>) -> Result<(Range<usize>, bool), String> {
        for local in body.get_locals_reader().map_err(parse_error)? {
            let (count, ty) = local.map_err(parse_error)?;
            self.locals.push((count, val_type(ty)?));
        }
        let mut reader = body.get_operators_reader().map_err(parse_error)?;
        let start = reader.original_position();
        let mut has_call = false;
        while !reader.eof() {
            let operator = reader.read().map_err(parse_error)?;
            match operator {
                Operator::Call { .. } => has_call = true,
                Operator::CallIndirect { table_index: 0, .. } => has_call = true,
                Operator::MemoryGrow { .. } => self.unlinkable_reason = Some("the heap".into()),
                // Global 0 is reserved for `__stack_pointer` (verified in `finish`).
                Operator::GlobalGet { global_index: 0 }
                | Operator::GlobalSet { global_index: 0 } => {}
                Operator::GlobalGet { .. }
                | Operator::GlobalSet { .. }
                | Operator::CallIndirect { .. }
                | Operator::ReturnCall { .. }
                | Operator::ReturnCallIndirect { .. }
                | Operator::RefFunc { .. }
                | Operator::TableGet { .. }
                | Operator::TableSet { .. }
                | Operator::TableGrow { .. }
                | Operator::TableSize { .. }
                | Operator::TableFill { .. }
                | Operator::TableCopy { .. }
                | Operator::TableInit { .. }
                | Operator::ElemDrop { .. }
                | Operator::MemoryInit { .. }
                | Operator::DataDrop { .. }
                | Operator::Block {
                    blockty: BlockType::FuncType(_),
                }
                | Operator::Loop {
                    blockty: BlockType::FuncType(_),
                }
                | Operator::If {
                    blockty: BlockType::FuncType(_),
                } => self.unlinkable_reason = Some(format!("{operator:?}")),
                _ => {}
            }
        }
        Ok((start..body.range().end, has_call))
    }
}

#[expect(clippy::needless_pass_by_value, reason = "it is for `map_err`")]
fn parse_error(error: wasmparser::BinaryReaderError) -> String {
    error.to_string()
}

fn signature(
    all: &[(Vec<Type>, Vec<Type>)],
    index: u32,
) -> Result<(Vec<Type>, Option<Type>), String> {
    let (params, results) = all.get(index as usize).ok_or("a function has no type")?;
    if results.len() > 1 {
        return Err("a function returns several values".into());
    }
    Ok((params.clone(), results.first().copied()))
}

fn types(types: &[wasmparser::ValType]) -> Result<Vec<Type>, String> {
    types.iter().map(|ty| val_type(*ty)).collect()
}

fn val_type(ty: wasmparser::ValType) -> Result<Type, String> {
    match ty {
        wasmparser::ValType::I32 => Ok(Type::I32),
        wasmparser::ValType::I64 => Ok(Type::I64),
        wasmparser::ValType::F32 => Ok(Type::F32),
        wasmparser::ValType::F64 => Ok(Type::F64),
        wasmparser::ValType::V128 => Ok(Type::V128),
        ty => Err(format!("it uses {ty}")),
    }
}

fn constant(expr: &wasmparser::ConstExpr<'_>) -> Option<u32> {
    match expr.get_operators_reader().read() {
        Ok(Operator::I32Const { value }) => Some(value.cast_unsigned()),
        _ => None,
    }
}
