//! Runs what is typed, one entry at a time.
//!
//! A [`Session`] is a source file: definitions, and one function whose body is
//! every statement so far. Each entry is added to it, and the whole of it is
//! compiled and run again in a new memory. The language has no I/O, so nobody
//! can tell, and borrows, moves, and types work between entries as they do
//! between lines. An entry that is refused or traps is not kept.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::PathBuf;

use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::{Visitor, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, PySourceType, Stmt};
use ruff_python_parser::parse_unchecked_source;
use ruff_text_size::Ranged;
use wasmi::{
    Config, Engine, Instance as WasmInstance, Linker, Memory, MemoryType, Module, Store, TrapCode,
    Val,
};

use crate::compiler::deep;
use crate::db::{Instance, defs};
use crate::entry::LOG_HEADER;
use crate::lower::VIEW_LEN;
use crate::manifest::{LogField, LogSite, LogValue, Manifest, Type};
use crate::types::{Ty, class, enumeration, layout, list_items, size, struct_layout, union_tag};
use crate::{Compiler, Diagnostic, lower};

/// The session's module, which no file can be called.
const MODULE: &str = "<repl>";
const ENTRY: &str = "_repl_entry";
const MARK: &str = "_repl_mark";
/// About how many instructions an entry can take, with all before it.
const FUEL: u64 = 200_000_000;
const PAGES: u32 = 64;
/// The most items of one array, list, or slice that are shown.
const MAX_ITEMS: usize = 100;

/// Everything entered so far.
#[derive(Debug)]
pub struct Session {
    compiler: Compiler,
    engine: Engine,
    files: Vec<PathBuf>,
    kept: Vec<Kept>,
}

impl Default for Session {
    fn default() -> Self {
        let mut config = Config::default();
        config.consume_fuel(true);
        Self {
            compiler: Compiler::new(),
            engine: Engine::new(&config),
            files: Vec::new(),
            kept: Vec::new(),
        }
    }
}

/// A top-level definition or import kept across REPL entries.
#[derive(Clone, Debug)]
struct TopLevelItem {
    name: String,
    source: String,
}

/// The session's source after an entry.
#[derive(Clone, Debug, Default)]
struct Kept {
    /// What goes at the top level, keyed by the name it defines.
    items: Vec<TopLevelItem>,
    /// The statements that run.
    body: Vec<String>,
}

/// What an entry did.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    /// What it logged, a line for each call.
    pub logs: Vec<String>,
    /// The value and type of the expression it ended with, or what is wrong.
    pub result: Result<Option<String>, String>,
}

impl Session {
    /// Lets entries import from the module at `path`. It is read again for
    /// each entry.
    pub fn add_file(&mut self, path: PathBuf) {
        self.files.push(path);
    }

    /// Forgets every entry, but no file.
    pub fn reset(&mut self) {
        self.kept.clear();
    }

    /// Forgets the last entry that was kept. Returns whether there was one.
    pub fn undo(&mut self) -> bool {
        self.kept.pop().is_some()
    }

    /// The entries that are kept, as a program.
    pub fn source(&self) -> String {
        let Some(kept) = self.kept.last() else {
            return String::new();
        };
        let items = kept.items.iter().map(|item| item.source.as_str());
        let body = kept.body.iter().map(|text| shown(text).unwrap_or(text));
        items.chain(body).collect::<Vec<_>>().join("\n")
    }

    /// Checks the files alone.
    ///
    /// # Errors
    ///
    /// Says what is wrong with them.
    pub fn check(&mut self) -> Result<(), String> {
        self.compiler.remove_file(MODULE);
        self.read_files()?;
        match &self.compiler.check()[..] {
            [] => Ok(()),
            errors => Err(self.explain(errors, "")),
        }
    }

    /// Runs `text`, and keeps it if nothing is wrong.
    pub fn enter(&mut self, text: &str) -> Reply {
        let mut logs = Vec::new();
        let result = self.try_enter(text, &mut logs);
        Reply { logs, result }
    }

    fn read_files(&mut self) -> Result<(), String> {
        for path in &self.files {
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            let text = std::fs::read_to_string(path);
            let text = text.map_err(|error| format!("{}: {error}", path.display()))?;
            self.compiler.set_file(&name, text);
        }
        Ok(())
    }

    fn try_enter(&mut self, text: &str, logs: &mut Vec<String>) -> Result<Option<String>, String> {
        let parsed = parse_unchecked_source(text, PySourceType::Python);
        if let Some(error) = parsed.errors().first() {
            let at = error.location.start().to_usize();
            return Err(point_at(text, at, &error.error.to_string()));
        }
        let mut kept = self.kept.last().cloned().unwrap_or_default();
        let mut run = kept.body.clone();
        run.push(format!("{MARK}(\"{MARK}\")"));
        let mut shows = false;
        for stmt in &parsed.syntax().body {
            let source = &text[stmt.range()];
            let mut scanner = StmtScanner::default();
            scanner.visit_stmt(stmt);
            if let Some(items) = top_level_items(stmt, source) {
                for item in items {
                    match kept.items.iter_mut().find(|other| other.name == item.name) {
                        Some(old) => old.source = item.source,
                        None => kept.items.push(item),
                    }
                }
                shows = false;
                continue;
            }
            if let Some(at) = scanner.returns {
                return Err(point_at(text, at, "there is no function to return from"));
            }
            shows = matches!(stmt, Stmt::Expr(_));
            let line = if shows {
                format!("{SHOW}{source}{SHOWN}")
            } else {
                source.to_string()
            };
            // Only a call can change anything, and logging again would not.
            if !shows || scanner.calls && !is_log(stmt) {
                kept.body.push(line.clone());
            }
            run.push(line);
        }
        let returns = if shows { " -> Slice[u8]" } else { "" };
        if let Some(last) = run.last_mut().filter(|_| shows) {
            last.insert_str(0, "return ");
        }
        let mut source = String::new();
        for item in &kept.items {
            let _ = writeln!(source, "{}", item.source);
        }
        let _ = writeln!(source, "@export\ndef {ENTRY}(){returns}:");
        for stmt in &run {
            let _ = writeln!(source, "{}", indented(stmt));
        }
        self.read_files()?;
        self.compiler.set_file(MODULE, &*source);
        let module = match self.compiler.compile(MODULE) {
            Ok(module) => module,
            Err(errors) => return Err(self.explain(&errors, &source)),
        };
        let (memory, at) = execute(&self.engine, module.wasm, module.manifest, shows, logs)?;
        let value = shows.then(|| self.show(&memory, at)).flatten();
        self.kept.push(kept);
        Ok(value)
    }

    /// Formats what the entry ended with, whose address is `at`.
    fn show(&self, memory: &[u8], at: u32) -> Option<String> {
        let db = &self.compiler.db;
        let file = self.compiler.file(MODULE)?;
        let entry = defs(db, file).iter().find(|def| def.name(db) == ENTRY)?;
        let lowered = deep(|| lower::lower(db, Instance::plain(db, *entry)));
        let ty = lowered.shown.as_ref().filter(|ty| **ty != Ty::None)?;
        let text = MemoryFormatter { db, memory }.format(ty, at, 0);
        Some(format!("{text} : {}", ty.display(db)))
    }

    fn explain(&self, errors: &[Diagnostic], source: &str) -> String {
        let explain = |error: &Diagnostic| {
            let message = &error.message;
            if error.file != MODULE {
                return error.to_string();
            }
            point_at(source, error.start as usize, message)
        };
        errors.iter().map(explain).collect::<Vec<_>>().join("\n")
    }
}

const SHOW: &str = "_repl_show((";
const SHOWN: &str = "))";

/// The expression in a statement that shows it.
fn shown(line: &str) -> Option<&str> {
    line.strip_prefix(SHOW)?.strip_suffix(SHOWN)
}

/// A statement as it is in a function. Lines that begin inside a string stay
/// as they are, since spaces would be part of it.
fn indented(stmt: &str) -> String {
    const INDENT: &str = "    ";
    let parsed = parse_unchecked_source(stmt, PySourceType::Python);
    let strings = parsed.tokens().iter().filter(|token| {
        use TokenKind::{FStringMiddle, String, TStringMiddle};
        matches!(token.kind(), String | FStringMiddle | TStringMiddle)
    });
    let strings: Vec<_> = strings.map(|token| token.range().to_std_range()).collect();
    let mut all = INDENT.to_string();
    for (at, char) in stmt.char_indices() {
        all.push(char);
        if char == '\n' && !strings.iter().any(|string| string.contains(&at)) {
            all.push_str(INDENT);
        }
    }
    all
}

/// Whether to wait for more lines: `text` ends too early, or in a block that
/// no empty line has ended.
pub fn is_incomplete(text: &str) -> bool {
    let ended = text
        .lines()
        .next_back()
        .is_none_or(|line| line.trim().is_empty());
    if ended || text.ends_with('\n') {
        return false;
    }
    let parsed = parse_unchecked_source(text, PySourceType::Python);
    if !parsed.errors().is_empty() {
        let end = text.trim_end().len();
        return parsed
            .errors()
            .iter()
            .any(|error| error.location.end().to_usize() >= end);
    }
    let last = parsed.syntax().body.last();
    last.is_some_and(|stmt| {
        use Stmt::{ClassDef, For, FunctionDef, If, Match, While};
        matches!(
            stmt,
            ClassDef(_) | For(_) | FunctionDef(_) | If(_) | Match(_) | While(_)
        )
    })
}

/// Scans a statement for calls and stray `return` statements.
#[derive(Default)]
struct StmtScanner {
    calls: bool,
    /// Byte offset of the first `return`, if any.
    returns: Option<usize>,
}

impl<'a> Visitor<'a> for StmtScanner {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if stmt.is_return_stmt() {
            self.returns.get_or_insert(stmt.start().to_usize());
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        self.calls |= expr.is_call_expr();
        walk_expr(self, expr);
    }
}

fn is_log(stmt: &Stmt) -> bool {
    let call = stmt
        .as_expr_stmt()
        .and_then(|stmt| stmt.value.as_call_expr());
    let method = call.and_then(|call| call.func.as_attribute_expr());
    let base = method.and_then(|method| method.value.as_name_expr());
    base.is_some_and(|base| base.id == "log")
}

/// Extracts top-level definitions/imports from `stmt`, or returns `None` if it
/// should execute in the entry body. Assignments whose names are `UPPER_CASE`
/// (e.g. `HEADER_LEN`) are kept as top-level constants.
fn top_level_items(stmt: &Stmt, source: &str) -> Option<Vec<TopLevelItem>> {
    let constant = |target: &Expr| {
        let name = target.as_name_expr()?.id.to_string();
        let is_upper = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
        let loud = name.len() > 1 && name.starts_with(|c: char| c.is_ascii_uppercase());
        (loud && name.chars().all(is_upper)).then_some(name)
    };
    let name = match stmt {
        Stmt::FunctionDef(def) => def.name.to_string(),
        Stmt::ClassDef(class) => class.name.to_string(),
        Stmt::TypeAlias(alias) => alias.name.as_name_expr()?.id.to_string(),
        Stmt::Assign(assign) => match &assign.targets[..] {
            [target] => constant(target)?,
            _ => return None,
        },
        Stmt::AnnAssign(assign) => constant(&assign.target)?,
        Stmt::ImportFrom(import) if import.level == 0 => {
            let module = import.module.as_ref()?;
            // One each, so that importing a name again replaces it.
            let one = |alias: &ruff_python_ast::Alias| {
                let (name, local) = (&alias.name, alias.asname.as_ref());
                let rename = local.map_or(String::new(), |local| format!(" as {local}"));
                let source = format!("from {module} import {name}{rename}");
                TopLevelItem {
                    name: local.unwrap_or(name).to_string(),
                    source,
                }
            };
            return Some(import.names.iter().map(one).collect());
        }
        // Refused, but where the compiler says why.
        Stmt::ImportFrom(_) | Stmt::Import(_) => source.to_string(),
        _ => return None,
    };
    Some(vec![TopLevelItem {
        name,
        source: source.to_string(),
    }])
}

/// Shows the line that byte `at` is in, and `message` under it.
fn point_at(text: &str, at: usize, message: &str) -> String {
    let at = text.floor_char_boundary(at);
    let start = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let line = text[start..].lines().next().unwrap_or_default();
    let line_code = line.trim_start();
    let returned = line_code.strip_prefix("return ").and_then(shown);
    let code = returned.or_else(|| shown(line_code)).unwrap_or(line_code);
    let skipped = line.find(code).unwrap_or(0);
    if code.starts_with(&format!("def {ENTRY}")) || code == "@export" {
        return format!("error: {message}");
    }
    let column = text[start..at]
        .get(skipped..)
        .map_or(0, |s| s.chars().count());
    let space = " ".repeat(column.min(code.chars().count()));
    format!("  {code}\n  {space}^ {message}")
}

/// Runs the entry. Returns the memory after it, and where what it shows is.
fn execute(
    engine: &Engine,
    wasm: &[u8],
    manifest: &Manifest,
    shows: bool,
    logs: &mut Vec<String>,
) -> Result<(Vec<u8>, u32), String> {
    let mut store = Store::new(engine, ());
    let (instance, memory) = instantiate(engine, &mut store, wasm)
        .map_err(|error| format!("the compiler has a bug, and made a bad module: {error}"))?;
    let heap = instance.get_global(&store, "heap_base");
    let heap = heap.and_then(|heap| heap.get(&store).i32()).unwrap_or(0);
    let entry = instance.get_func(&store, ENTRY).ok_or("nothing to run")?;
    let out = [Val::I32(heap)];
    let ran = entry.call(&mut store, if shows { &out } else { &[] }, &mut []);
    let bytes = memory.data(&store).to_vec();
    read_logs(manifest, &bytes, logs);
    ran.map_err(|error| match error.as_trap_code() {
        Some(TrapCode::OutOfFuel) => "stopped: this takes too long".into(),
        Some(TrapCode::UnreachableCodeReached) => {
            "trapped: a bad index or range, a division by zero, or a stack overflow".into()
        }
        _ => format!("trapped: {error}"),
    })?;
    let at = if shows {
        read_u32(&bytes, heap.cast_unsigned())
    } else {
        0
    };
    Ok((bytes, at))
}

fn instantiate(
    engine: &Engine,
    store: &mut Store<()>,
    wasm: &[u8],
) -> Result<(WasmInstance, Memory), wasmi::Error> {
    store.set_fuel(FUEL)?;
    let module = Module::new(engine, wasm)?;
    let memory = Memory::new(&mut *store, MemoryType::new(PAGES, None))?;
    let mut linker = Linker::new(engine);
    linker.define("env", "memory", memory)?;
    Ok((linker.instantiate_and_start(store, &module)?, memory))
}

/// Reads `N` bytes starting at `at`, returning zeroes if out of bounds.
fn read_bytes<const N: usize>(memory: &[u8], at: u32) -> [u8; N] {
    memory
        .get(at as usize..)
        .and_then(|rest| rest.first_chunk())
        .copied()
        .unwrap_or([0; N])
}

/// Reads a bounded subslice of `memory`, returning an empty slice if out of range.
fn read_slice(memory: &[u8], start: u32, len: u32) -> &[u8] {
    let Some(end) = (start as usize).checked_add(len as usize) else {
        return &[];
    };
    memory.get(start as usize..end).unwrap_or(&[])
}

fn read_u32(memory: &[u8], at: u32) -> u32 {
    u32::from_le_bytes(read_bytes(memory, at))
}

fn read_enum_bits(memory: &[u8], at: u32, size: u32) -> u64 {
    let raw = u64::from_le_bytes(read_bytes(memory, at));
    let mask = match size {
        0 => 0,
        1..=7 => (1_u64 << (8 * size)) - 1,
        _ => u64::MAX,
    };
    raw & mask
}

/// Formats what was logged after the last mark.
fn read_logs(manifest: &Manifest, memory: &[u8], logs: &mut Vec<String>) {
    let Some(log) = &manifest.log else {
        return;
    };
    let (used, lost) = (read_u32(memory, log.at), read_u32(memory, log.at + 4));
    let (mut at, end) = (
        log.at.saturating_add(LOG_HEADER),
        log.at.saturating_add(LOG_HEADER).saturating_add(used),
    );
    let mut marked = false;
    while at < end {
        let Some(site) = log.sites.get(read_u32(memory, at) as usize) else {
            break;
        };
        if site.message == LogValue::Text(MARK.into()) {
            marked = true;
        } else if marked {
            logs.push(log_line(site, memory, at));
        }
        at = at.saturating_add(site.size.max(LOG_HEADER));
    }
    if lost > 0 {
        logs.push(format!("the log is full, so {lost} lines are missing"));
    }
}

fn log_line(site: &LogSite, memory: &[u8], at: u32) -> String {
    let message = match &site.message {
        LogValue::Text(text) => text.clone(),
        LogValue::At(offset, ty) => match ty {
            Type::Text { len } => c_str_lossy(read_slice(memory, at + offset, *len)).into(),
            ty => logged(ty, memory, at + offset),
        },
    };
    let mut line = format!("{}: {message}", site.level);
    for LogField { name, value } in &site.fields {
        let value = match value {
            LogValue::Text(text) => text.clone(),
            LogValue::At(offset, ty) => logged(ty, memory, at + offset),
        };
        let _ = write!(line, " {name}={value}");
    }
    line
}

/// Formats a value of one of the types that can be logged.
fn logged(ty: &Type, memory: &[u8], at: u32) -> String {
    match ty {
        Type::Scalar(name) => scalar(name, memory, at).0,
        Type::Bool => scalar("bool", memory, at).0,
        Type::Enum { size, members } => {
            let value = read_enum_bits(memory, at, *size);
            let member = members.iter().find(|(_, other)| *other == value);
            member.map_or(value.to_string(), |(name, _)| name.clone())
        }
        Type::Tensor { element, shape } => {
            let shape: Vec<_> = shape.iter().map(|len| *len as usize).collect();
            let item = |at| scalar(element, memory, at);
            format_array(&shape, at, None, &item).0
        }
        Type::Text { len } => quoted(read_slice(memory, at, *len)),
        _ => "?".into(),
    }
}

/// Formats the number, `bool`, or `Timestamp` at `at`, and gives its size.
fn scalar(name: &str, memory: &[u8], at: u32) -> (String, u32) {
    macro_rules! number {
        ($ty:ty) => {{
            let value = <$ty>::from_le_bytes(read_bytes(memory, at));
            (format!("{value:?}"), size_of::<$ty>() as u32)
        }};
    }
    match name {
        "i8" => number!(i8),
        "i16" => number!(i16),
        "i32" => number!(i32),
        "i64" => number!(i64),
        "u8" => number!(u8),
        "u16" => number!(u16),
        "u32" | "usize" => number!(u32),
        "u64" => number!(u64),
        "f32" => number!(f32),
        "f64" => number!(f64),
        "bool" => {
            let [value] = read_bytes(memory, at);
            (if value == 0 { "False" } else { "True" }.into(), 1)
        }
        "Duration" => {
            let micros = i64::from_le_bytes(read_bytes(memory, at));
            (format!("seconds({:?})", micros as f64 / 1e6), 8)
        }
        "Timestamp" => {
            let (value, size) = number!(i64);
            (format!("Timestamp({value})"), size)
        }
        _ => ("?".into(), 1),
    }
}

/// Formats an array of `item`s, with where it ends. Rows go on lines of their
/// own, `indent` deep, if there is one.
fn format_array(
    shape: &[usize],
    mut at: u32,
    indent: Option<usize>,
    item: &dyn Fn(u32) -> (String, u32),
) -> (String, u32) {
    let [len, rest @ ..] = shape else {
        let (text, size) = item(at);
        return (text, at + size);
    };
    let mut parts = Vec::new();
    for _ in 0..(*len).min(MAX_ITEMS) {
        let part;
        (part, at) = format_array(rest, at, indent.map(|n| n + 1), item);
        parts.push(part);
    }
    if *len > MAX_ITEMS {
        parts.push(format!("... {} more", len - MAX_ITEMS));
    }
    let between = match indent {
        Some(indent) if !rest.is_empty() => format!(",\n{}", " ".repeat(indent + 1)),
        _ => ", ".into(),
    };
    (format!("[{}]", parts.join(&between)), at)
}

/// Text up to its first NUL, as a literal.
fn quoted(bytes: &[u8]) -> String {
    format!("{:?}", c_str_lossy(bytes))
}

fn c_str_lossy(bytes: &[u8]) -> Cow<'_, str> {
    let end = bytes.iter().position(|byte| *byte == 0);
    String::from_utf8_lossy(&bytes[..end.unwrap_or(bytes.len())])
}

/// Formats values out of a finished program's linear memory.
#[derive(Clone, Copy)]
struct MemoryFormatter<'a, 'db> {
    db: &'db dyn salsa::Database,
    memory: &'a [u8],
}

impl<'db> MemoryFormatter<'_, 'db> {
    /// Formats the `ty` at `at`, much as the source would write it, starting
    /// `indent` columns in.
    fn format(self, ty: &Ty<'db>, at: u32, indent: usize) -> String {
        let db = self.db;
        let ty_size = |ty: &Ty<'db>| size(db, ty).map_or(0, |size| size.size);
        let flag = |at: u32| read_bytes::<1>(self.memory, at)[0];
        let items = |element: &Ty<'db>, len: u32, at: u32| {
            let stride = ty_size(element);
            let item = |at| (self.format(element, at, 0), stride);
            format_array(&[len as usize], at, None, &item).0
        };
        let fields = |types: &[&Ty<'db>], offsets: &[u32]| -> Vec<String> {
            let all = types.iter().zip(offsets);
            all.map(|(ty, offset)| self.format(ty, at + offset, 0))
                .collect()
        };
        match ty {
            Ty::None => "None".into(),
            Ty::Int(_) | Ty::Float(_) | Ty::Bool | Ty::Timestamp | Ty::Duration => {
                scalar(&ty.display(db), self.memory, at).0
            }
            Ty::Enum(def) => {
                let value = read_enum_bits(self.memory, at, ty_size(ty));
                let members = &enumeration(db, *def).members;
                let member = members
                    .iter()
                    .find(|(_, other)| *other == i128::from(value));
                let member = member.map_or(value.to_string(), |(name, _)| name.clone());
                format!("{}.{member}", def.name(db))
            }
            Ty::Array(element, dims) => {
                let shape = dims.iter().map(|dim| dim.known().unwrap_or(0) as usize);
                let shape: Vec<_> = shape.collect();
                let stride = ty_size(element);
                let item = |at| (self.format(element, at, 0), stride);
                format_array(&shape, at, Some(indent), &item).0
            }
            Ty::Option(inner) if flag(at + ty_size(inner)) == 0 => "None".into(),
            Ty::Option(inner) => self.format(inner, at, indent),
            Ty::FixedList(element, _) => {
                let start = size(db, element).map_or(4, list_items);
                items(element, read_u32(self.memory, at), at + start)
            }
            Ty::Slice(element) => {
                let (start, len) = (
                    read_u32(self.memory, at),
                    read_u32(self.memory, at + VIEW_LEN),
                );
                items(element, len, start)
            }
            Ty::Tuple(all) => {
                let offsets = struct_layout(db, all.iter()).offsets;
                let types: Vec<_> = all.iter().collect();
                format!("({})", fields(&types, &offsets).join(", "))
            }
            Ty::Union(all) => match all.get(flag(at + union_tag(db, all)) as usize) {
                Some(ty) => self.format(ty, at, indent),
                None => "?".into(),
            },
            Ty::Struct(def) => {
                let all = &class(db, *def).fields;
                let types: Vec<_> = all.iter().map(|field| &field.ty).collect();
                let values = fields(&types, &layout(db, *def).offsets);
                let named = all.iter().zip(values);
                let named = named.map(|(field, value)| format!("{}={value}", field.name));
                format!(
                    "{}({})",
                    def.def(db).name(db),
                    named.collect::<Vec<_>>().join(", ")
                )
            }
            Ty::Str => {
                let (start, len) = (
                    read_u32(self.memory, at),
                    read_u32(self.memory, at + VIEW_LEN),
                );
                quoted(read_slice(self.memory, start, len))
            }
            Ty::FrameStr(len) => quoted(read_slice(self.memory, at, len.known().unwrap_or(0))),
            Ty::Param(_) | Ty::Error => "?".into(),
        }
    }
}
