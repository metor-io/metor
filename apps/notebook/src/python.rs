//! Compiles and runs a notebook's Python cells with metor-lang.
//!
//! The cells are one module, so a cell can use what another defines. A `replay` runs in the same
//! step code as a vehicle's. Other statements run in WASM too, and leave log lines and plots as
//! messages.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arrow::array::AsArray;
use arrow::compute::concat_batches;
use arrow::datatypes::{DataType, Field, Int64Type, Schema, SchemaRef};
use metor_fsw_3::wasm::{Arg, LangPack, Limits, Message, MessageValue, Sent, Trap};
use metor_lang::manifest::{FieldType, Manifest, System};
use metor_lang::{Compiler, Diagnostic};
use metor_proto::types::Timestamp;
use metor_proto_wkt::{LogEvent, LogLevel};
use serde_json::Value;
use web_time::Instant;

use crate::cells::{self, Cell, Cells, Fault, Given, GivenValue, Kind, Module, ReplayCall};
use crate::chart;
use crate::convert;
use crate::document::CellId;
use crate::sql::Rows;

pub(crate) const MODULE: &str = "notebook";
/// What a cell can use. It takes a few seconds, more in a browser.
const FUEL: u64 = 1_000_000_000;
/// The most log lines a cell or a replay keeps.
const MAX_LINES: usize = 100;
/// How long to work before letting others.
const TURN: Duration = Duration::from_millis(30);

/// What cells can use beside metor-lang. `_begin` marks where a cell's own statements start,
/// after those of the cells it uses.
pub(crate) const PLOT: &str = "@message
def plot[T](x: Slice[Timestamp], y: Slice[T], /, *, label: str = \"\", chart: str = \"\") -> None: ...
";
pub(crate) const BEGIN: &str = "_begin";

/// A result that isn't from Python: its rows, or why there are none.
pub type Results = BTreeMap<String, Result<Arc<Rows>, String>>;

/// An error, placed in the cell that has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellError {
    /// From 1, within the cell.
    pub line: usize,
    /// From 1, in bytes.
    pub column: usize,
    pub message: String,
}

impl CellError {
    fn new(text: &str, fault: Fault) -> Self {
        let before = text.get(..fault.at).unwrap_or(text);
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        Self {
            line: before.matches('\n').count() + 1,
            column: before.len() - start + 1,
            message: fault.message,
        }
    }
}

/// What compiling found in one cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    pub errors: Vec<CellError>,
    /// A line for each system the cell defines, such as `detumble(sensors: Sensors) -> MtqCmd`.
    /// Empty while any definition has an error.
    pub systems: Vec<String>,
    /// Why the cell can't be checked or run yet, such as a query that has no result.
    pub waiting: Option<String>,
}

/// What a replay left.
#[derive(Debug)]
pub struct Replayed {
    /// The error says why it couldn't start.
    pub rows: Result<Arc<Rows>, String>,
    pub lines: Vec<Line>,
    /// Why it stopped before the end of its input.
    pub stopped: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub level: LogLevel,
    pub text: String,
}

/// One chart a cell drew.
#[derive(Clone, Debug, Default)]
pub struct Chart {
    /// Empty unless the cell names it.
    pub name: String,
    /// The rows of each call of `plot`: the time, and a column named for its label.
    pub plots: Vec<Rows>,
}

/// What running a cell's statements left.
#[derive(Debug, Default)]
pub struct Ran {
    pub charts: Vec<Chart>,
    pub lines: Vec<Line>,
    /// Plots that could not be drawn, and why the cell stopped if it did not finish.
    pub errors: Vec<String>,
}

/// What a cell shows. Each part is the same `Arc` for as long as nothing it uses changes.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub replays: Vec<(String, Arc<Replayed>)>,
    pub ran: Option<Arc<Ran>>,
}

/// Replays and cells that ran, by all that could change what they do.
type Ranked<K, V> = HashMap<K, V>;

/// The text it ran, and the results it used, which are kept so no other can have their address.
#[derive(Clone, Debug)]
struct Key {
    text: String,
    results: Vec<Arc<Rows>>,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        let same = |(a, b): (&Arc<Rows>, &Arc<Rows>)| Arc::ptr_eq(a, b);
        self.text == other.text
            && self.results.len() == other.results.len()
            && self.results.iter().zip(&other.results).all(same)
    }
}

/// The compiler, kept between edits so that only what changed is compiled again, and what ran
/// last.
#[derive(Default)]
pub struct Python {
    compiler: Compiler,
    replayed: Ranked<String, (Key, Arc<Replayed>)>,
    ran: Ranked<CellId, (Key, Arc<Ran>)>,
    /// The columns of each replay's result, as last known.
    pub replays: Schemas,
}

/// A result by the types of its columns.
pub type Schemas = BTreeMap<String, SchemaRef>;

/// The cells, read and compiled as far as they could be.
struct Compiled<'a> {
    texts: Vec<&'a str>,
    cells: Cells,
    checked: Vec<Checked>,
    /// The definitions alone, as a module.
    defined: Option<Defined>,
    schemas: Schemas,
    /// Replays in the order to run them.
    replays: Vec<(usize, Plan)>,
    /// Names that have no result yet, and why.
    missing: BTreeMap<String, String>,
}

struct Defined {
    wasm: Vec<u8>,
    manifest: Manifest,
}

/// A replay that can run.
#[derive(Clone, Debug)]
struct Plan {
    call: ReplayCall,
    system: System,
    params: Value,
    /// For each input in order: a result, and the column that fills each field.
    inputs: Vec<Option<(String, Vec<usize>)>>,
}

/// A module that runs cells.
#[derive(Default)]
struct Assembled {
    entries: Vec<Entry>,
    /// Absent if it has an error.
    wasm: Option<Vec<u8>>,
    errors: Vec<(usize, Fault)>,
}

/// A function that runs one cell.
struct Entry {
    cell: usize,
    /// The cells it runs, itself last.
    order: Vec<usize>,
    /// The columns it takes.
    columns: Vec<(String, String)>,
}

impl Python {
    /// Compiles `cells`, in notebook order.
    pub fn check(
        &mut self,
        cells: &[(CellId, &str)],
        results: &Results,
    ) -> HashMap<CellId, Checked> {
        let mut compiled = self.define(cells, results);
        if compiled.defined.is_some() {
            let replays = compiled.replays.iter().map(|(_, plan)| &plan.call.name);
            let schemas = replays.map(|name| (name.clone(), compiled.schemas[name].clone()));
            self.replays = schemas.collect();
            let errors = self.assemble(&compiled, &BTreeSet::new()).errors;
            compiled.blame(errors);
        }
        let ids = cells.iter().map(|(id, _)| *id);
        ids.zip(compiled.checked).collect()
    }

    /// Reads `cells`, compiles their definitions, and plans their replays.
    fn define<'a>(&mut self, cells: &[(CellId, &'a str)], results: &Results) -> Compiled<'a> {
        let texts: Vec<&str> = cells.iter().map(|(_, text)| *text).collect();
        let mut this = Compiled {
            checked: vec![Checked::default(); texts.len()],
            texts,
            cells: Cells::default(),
            defined: None,
            schemas: Schemas::new(),
            replays: Vec::new(),
            missing: BTreeMap::new(),
        };
        let mut parsed = Vec::new();
        for ix in 0..this.texts.len() {
            match Cell::parse(this.texts[ix]) {
                Ok(cell) => parsed.push(cell),
                Err(fault) => this.fault(ix, fault),
            }
        }
        if parsed.len() < this.texts.len() {
            return this;
        }
        let names: BTreeSet<String> = results.keys().cloned().collect();
        let (all, faults) = Cells::new(parsed, &names);
        this.cells = all;
        for (ix, fault) in faults {
            this.fault(ix, fault);
        }

        let mut module = Module::default();
        this.cells.write_definitions(&this.texts, &mut module);
        self.compiler.set_file(MODULE, module.text.clone());
        match self.compiler.compile(MODULE) {
            Ok(compiled) => {
                this.defined = Some(Defined {
                    wasm: compiled.wasm.to_vec(),
                    manifest: compiled.manifest.clone(),
                });
            }
            Err(errors) => {
                let errors = place(&module, errors);
                this.blame(errors);
                return this;
            }
        }
        for system in &this
            .defined
            .as_ref()
            .expect("it was just set")
            .manifest
            .systems
        {
            if let Some(cell) = this.cells.home(&system.name) {
                this.checked[cell].systems.push(signature(system));
            }
        }
        for (name, result) in results {
            match result {
                Ok(rows) => match rows.schema() {
                    Some(schema) => drop(this.schemas.insert(name.clone(), schema)),
                    None => drop(
                        this.missing
                            .insert(name.clone(), format!("{name} has no rows.")),
                    ),
                },
                Err(why) => drop(this.missing.insert(name.clone(), why.clone())),
            }
        }
        this.plan();
        this
    }

    /// Writes and compiles a function for each cell that has statements, but those that use a
    /// cell in `without`.
    fn assemble(&mut self, compiled: &Compiled<'_>, without: &BTreeSet<usize>) -> Assembled {
        let Compiled { texts, cells, .. } = compiled;
        let mut errors = Vec::new();
        let mut entries = Vec::new();
        let mut module = Module::default();
        cells.write_definitions(texts, &mut module);
        let home = usize::MAX;
        if !cells.defines("plot") {
            module.push(home, 0, PLOT);
        }
        module.push(home, 0, &format!("@message\ndef {BEGIN}() -> None: ...\n"));
        let results: BTreeSet<String> = compiled.names();
        for cell in 0..texts.len() {
            if !cells.runs(cell) {
                continue;
            }
            let order = match cells.order(cell) {
                Ok(order) => order,
                Err(fault) => {
                    errors.push((cell, fault));
                    continue;
                }
            };
            let skip = |cell: &usize| without.contains(cell);
            if order.iter().any(skip) || compiled.waits(&order).is_some() {
                continue;
            }
            let used = match cells.columns(&order, &results) {
                Ok(used) => used,
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            };
            let mut columns = BTreeMap::new();
            let mut wrong = false;
            for cells::Read {
                cell,
                at,
                result,
                column,
            } in used
            {
                let ty = compiled.schemas[&result]
                    .field_with_name(&column)
                    .map_err(|_| format!("{result} has no column `{column}`"))
                    .and_then(|field| convert::annotation(field.data_type()));
                match ty {
                    Ok(ty) => {
                        columns.entry((result, column)).or_insert((cell, at, ty));
                    }
                    Err(message) => {
                        wrong = true;
                        errors.push((cell, Fault { at, message }));
                    }
                }
            }
            if wrong {
                continue;
            }
            module.push(cell, 0, &format!("def {}(", cells::entry(cell)));
            for ((result, column), (cell, at, ty)) in &columns {
                let name = cells::joined(result, column);
                module.push(*cell, *at, &format!("{name}: Slice[{ty}], "));
            }
            module.push(cell, 0, ") -> None:\n");
            for used in &order {
                if *used == cell {
                    module.push(cell, 0, &format!(" {BEGIN}()\n"));
                }
                cells.write_statements(*used, texts[*used], &results, &mut module);
            }
            entries.push(Entry {
                cell,
                order,
                columns: columns.into_keys().collect(),
            });
        }
        self.compiler.set_file(MODULE, module.text.clone());
        let wasm = match self.compiler.compile(MODULE) {
            Ok(compiled) => Some(compiled.wasm.to_vec()),
            Err(found) => {
                errors.extend(place(&module, found));
                None
            }
        };
        Assembled {
            entries,
            wasm,
            errors,
        }
    }

    /// Runs `cells`, in notebook order: every replay and cell that something changed for. `turn`
    /// is waited for now and then, and `stop` ends the run early.
    ///
    /// Returns `None` if it was stopped, or if the definitions have an error, which
    /// [`check`](Self::check) finds. Then what each cell showed still holds.
    pub async fn run<F: Future<Output = ()>>(
        &mut self,
        cells: &[(CellId, &str)],
        results: &Results,
        stop: &AtomicBool,
        turn: impl Fn() -> F,
    ) -> Option<HashMap<CellId, Outcome>> {
        let mut compiled = self.define(cells, results);
        let defined = compiled.defined.take()?;
        let mut ready: BTreeMap<String, Arc<Rows>> = results
            .iter()
            .filter_map(|(name, rows)| Some((name.clone(), rows.clone().ok()?)))
            .collect();
        let mut outcomes = vec![Outcome::default(); cells.len()];

        let mut replayed = Ranked::new();
        for (cell, plan) in std::mem::take(&mut compiled.replays) {
            let name = plan.call.name.clone();
            let inputs = plan.inputs.iter().flatten();
            let inputs: Option<Vec<_>> = inputs.map(|(name, _)| ready.get(name).cloned()).collect();
            // One that failed says so itself.
            let Some(inputs) = inputs else {
                compiled
                    .missing
                    .insert(name.clone(), format!("Waiting for {name}."));
                continue;
            };
            let key = Key {
                text: plan.text(&compiled),
                results: inputs,
            };
            let done = match self.replayed.remove(&name) {
                Some((old, done)) if old == key => done,
                _ => {
                    let done = replay(&defined, &plan, &key.results, stop, &turn).await;
                    if stop.load(Ordering::Relaxed) {
                        self.replayed.extend(replayed);
                        return None;
                    }
                    Arc::new(done)
                }
            };
            match &done.rows {
                Ok(rows) if rows.count > 0 => drop(ready.insert(name.clone(), rows.clone())),
                Ok(_) => drop(
                    compiled
                        .missing
                        .insert(name.clone(), format!("{name} has no rows.")),
                ),
                Err(_) => drop(
                    compiled
                        .missing
                        .insert(name.clone(), format!("{name} has an error.")),
                ),
            }
            outcomes[cell].replays.push((name.clone(), done.clone()));
            replayed.insert(name, (key, done));
        }
        self.replayed = replayed;

        // An error in one cell stops those that use it, not the rest.
        let mut without = BTreeSet::new();
        let (entries, wasm) = loop {
            let Assembled {
                entries,
                wasm,
                errors,
            } = self.assemble(&compiled, &without);
            let before = without.len();
            without.extend(errors.into_iter().map(|(cell, _)| cell));
            if wasm.is_some() || without.len() == before {
                break (entries, wasm);
            }
        };
        let mut pack = None;
        let mut ran = Ranked::new();
        for entry in entries.iter().filter(|_| wasm.is_some()) {
            let id = cells[entry.cell].0;
            let columns = entry.columns.iter();
            let key = Key {
                text: compiled.text_of(entry),
                results: columns.map(|(name, _)| ready[name].clone()).collect(),
            };
            let done = match self.ran.remove(&id) {
                Some((old, done)) if old == key => done,
                _ => {
                    turn().await;
                    if stop.load(Ordering::Relaxed) {
                        self.ran.extend(ran);
                        return None;
                    }
                    if pack.is_none() {
                        let bytes = wasm.as_deref().unwrap_or_default();
                        pack = Some(LangPack::from_bytes(bytes, &Limits::default()));
                    }
                    Arc::new(match &pack {
                        Some(Ok(pack)) => call(pack, entry, &key.results),
                        Some(Err(err)) => Ran::failed(err.to_string()),
                        None => Ran::default(),
                    })
                }
            };
            outcomes[entry.cell].ran = Some(done.clone());
            ran.insert(id, (key, done));
        }
        self.ran = ran;
        Some(cells.iter().map(|(id, _)| *id).zip(outcomes).collect())
    }
}

/// Puts the compiler's errors in the cells they are about.
fn place(module: &Module, errors: Vec<Diagnostic>) -> Vec<(usize, Fault)> {
    let errors = errors.into_iter().map(|error| {
        let (cell, at) = module.place(error.start as usize).unwrap_or_default();
        let message = cells::plain(&error.message);
        (cell, Fault { at, message })
    });
    errors.collect()
}

impl Compiled<'_> {
    fn fault(&mut self, cell: usize, fault: Fault) {
        // One about what every cell gets has no place of its own.
        let cell = if cell < self.texts.len() { cell } else { 0 };
        let error = CellError::new(self.texts[cell], fault);
        let errors = &mut self.checked[cell].errors;
        // A cell is compiled again for each that uses it.
        if !errors.contains(&error) {
            errors.push(error);
        }
    }

    fn blame(&mut self, faults: Vec<(usize, Fault)>) {
        for (cell, fault) in faults {
            self.fault(cell, fault);
        }
    }

    /// Every result there is or will be.
    fn names(&self) -> BTreeSet<String> {
        self.schemas
            .keys()
            .chain(self.missing.keys())
            .cloned()
            .collect()
    }

    /// Why the statements of `cells` can't run yet.
    fn waits(&self, cells: &[usize]) -> Option<&String> {
        let uses = self.cells.uses(cells);
        uses.iter().find_map(|name| self.missing.get(name))
    }

    /// Everything that decides what a cell does, but its results.
    fn text_of(&self, entry: &Entry) -> String {
        let mut text = String::new();
        for definition in self
            .cells
            .closure(&self.texts, &self.cells.uses(&entry.order))
        {
            let _ = writeln!(text, "{definition}");
        }
        for cell in &entry.order {
            let _ = writeln!(text, "# %%\n{}", self.texts[*cell]);
        }
        // The same text can mean another column when a result's change.
        for (result, column) in &entry.columns {
            let schema = &self.schemas[result];
            let ty = schema.field_with_name(column).map(Field::data_type);
            let _ = writeln!(text, "{result}.{column}: {ty:?}");
        }
        text
    }

    /// Plans each replay after those it uses.
    fn plan(&mut self) {
        let mut left: Vec<(usize, usize, ReplayCall)> = Vec::new();
        for (ix, cell) in self.cells.cells.iter().enumerate() {
            for item in &cell.items {
                if let Kind::Replay(call) = &item.kind {
                    left.push((ix, item.range.start, call.clone()));
                }
            }
        }
        loop {
            let replays: BTreeSet<String> =
                left.iter().map(|(.., call)| call.name.clone()).collect();
            let before = left.len();
            let mut later = Vec::new();
            for (cell, at, call) in left {
                let names = call.given.iter().filter_map(|given| match &given.value {
                    GivenValue::Name(name) => Some(name),
                    _ => None,
                });
                let names: Vec<&String> = names.collect();
                if names.iter().any(|name| replays.contains(*name)) {
                    later.push((cell, at, call));
                    continue;
                }
                let waits = names
                    .iter()
                    .find_map(|name| self.missing.get(*name))
                    .cloned();
                let name = call.name.clone();
                if let Some(why) = waits {
                    self.checked[cell].waiting.get_or_insert(why);
                    self.missing
                        .insert(name.clone(), format!("Waiting for {name}."));
                    continue;
                }
                match self.plan_one(at, call) {
                    Ok(plan) => {
                        let schema = match &plan.system.output {
                            Some(frame) => convert::output_schema(frame),
                            None => Arc::new(Schema::empty()),
                        };
                        self.schemas.insert(name, schema);
                        self.replays.push((cell, plan));
                    }
                    Err(fault) => {
                        self.missing
                            .insert(name.clone(), format!("{name} has an error."));
                        self.fault(cell, fault);
                    }
                }
            }
            left = later;
            if left.len() == before || left.is_empty() {
                break;
            }
        }
        for (cell, at, call) in left {
            let name = call.name;
            self.missing
                .insert(name.clone(), format!("{name} has an error."));
            let message = format!("`{name}` uses its own result.");
            self.fault(cell, Fault { at, message });
        }
        for cell in 0..self.texts.len() {
            if self.cells.runs(cell)
                && let Ok(order) = self.cells.order(cell)
                && let Some(why) = self.waits(&order).cloned()
            {
                self.checked[cell].waiting.get_or_insert(why);
            }
        }
    }

    fn plan_one(&self, at: usize, call: ReplayCall) -> Result<Plan, Fault> {
        let fault = |at: usize, message: String| Err(Fault { at, message });
        let systems = self
            .defined
            .iter()
            .flat_map(|defined| &defined.manifest.systems);
        let system = systems
            .into_iter()
            .find(|system| system.name == call.system);
        let Some(system) = system.cloned() else {
            return fault(at, format!("there is no system called `{}`", call.system));
        };
        let mut params = serde_json::Map::new();
        let mut inputs = vec![None; system.inputs.len()];
        for Given { to, at, value } in &call.given {
            if let Some(ix) = system.inputs.iter().position(|input| input.name == *to) {
                let schema = match value {
                    GivenValue::Name(name) => self.schemas.get(name).map(|schema| (name, schema)),
                    _ => None,
                };
                let Some((name, schema)) = schema else {
                    return fault(*at, format!("`{to}` is an input, so it takes a result"));
                };
                let columns = match_columns(name, schema, &system.inputs[ix].frame)
                    .map_err(|message| Fault { at: *at, message })?;
                inputs[ix] = Some((name.clone(), columns));
            } else if system.params.iter().any(|param| param.name == *to) {
                let GivenValue::Literal(value) = value else {
                    let message =
                        format!("`{to}` is a parameter, so it takes a number written here");
                    return fault(*at, message);
                };
                params.insert(to.clone(), value.clone());
            } else {
                return fault(*at, format!("`{}` takes no `{to}`", system.name));
            }
        }
        for (input, given) in system.inputs.iter().zip(&inputs) {
            if input.required && given.is_none() {
                let message = format!("`{}` needs `{}`, a result", system.name, input.name);
                return fault(at, message);
            }
        }
        if inputs.iter().all(Option::is_none) {
            let message = "a replay needs a result to step through".to_string();
            return fault(at, message);
        }
        for param in &system.params {
            if param.required && !params.contains_key(&param.name) {
                let message = format!("`{}` needs `{}`, a parameter", system.name, param.name);
                return fault(at, message);
            }
        }
        Ok(Plan {
            call,
            system,
            params: Value::Object(params),
            inputs,
        })
    }
}

/// The column of `schema` for each field of `frame`, but its timestamp.
fn match_columns(
    result: &str,
    schema: &Schema,
    frame: &metor_lang::manifest::Frame,
) -> Result<Vec<usize>, String> {
    if convert::time_column(schema).is_none() {
        return Err(format!("{result} has no column of times to step through"));
    }
    let fields = frame.fields.iter().skip(1);
    let columns = fields.map(|field| {
        let name = &field.name;
        let column = schema
            .index_of(name)
            .map_err(|_| format!("{result} has no column `{name}`, which {} has", frame.name))?;
        convert::fits(schema.field(column).data_type(), &field.ty)
            .map_err(|why| format!("{result}.{name} does not fit {}: {why}", frame.name))?;
        Ok(column)
    });
    columns.collect()
}

impl Plan {
    fn text(&self, compiled: &Compiled<'_>) -> String {
        let system = BTreeSet::from([self.call.system.clone()]);
        let mut text = format!("{}({})\n", self.call.system, self.params);
        for (name, columns) in self.inputs.iter().flatten() {
            let _ = writeln!(text, "{name} {columns:?}");
        }
        for definition in compiled.cells.closure(&compiled.texts, &system) {
            let _ = writeln!(text, "{definition}");
        }
        text
    }
}

/// A result as frames, in the order of their times.
struct Samples {
    times: Vec<Timestamp>,
    bytes: Vec<u8>,
    size: usize,
    next: usize,
}

impl Samples {
    fn new(
        rows: &Rows,
        frame: &metor_lang::manifest::Frame,
        columns: &[usize],
    ) -> Result<Self, String> {
        let (times, batch, _) = chart::by_time(rows)?;
        let size = frame.size as usize;
        let mut bytes = vec![0; size * times.len()];
        for (frame, time) in bytes.chunks_exact_mut(size).zip(&times) {
            frame[..8].copy_from_slice(&time.0.to_le_bytes());
        }
        for (field, column) in frame.fields.iter().skip(1).zip(columns) {
            let width = convert::width(&field.ty).ok_or("it is not a number")?;
            let values = convert::to_bytes(batch.column(*column), &field.ty)
                .map_err(|err| format!("{}: {err}", field.name))?;
            let at = field.offset as usize;
            for (frame, value) in bytes.chunks_exact_mut(size).zip(values.chunks_exact(width)) {
                frame[at..at + width].copy_from_slice(value);
            }
        }
        Ok(Self {
            times,
            bytes,
            size,
            next: 0,
        })
    }

    /// The last sample at `now`, if there is one.
    fn at(&mut self, now: Timestamp) -> Option<&[u8]> {
        let before = self.next;
        while self.times.get(self.next) == Some(&now) {
            self.next += 1;
        }
        (self.next > before).then(|| &self.bytes[(self.next - 1) * self.size..][..self.size])
    }
}

/// Steps a system once for each time its inputs have a sample at.
async fn replay<F: Future<Output = ()>>(
    defined: &Defined,
    plan: &Plan,
    results: &[Arc<Rows>],
    stop: &AtomicBool,
    turn: impl Fn() -> F,
) -> Replayed {
    let mut lines = Lines::default();
    let mut stopped = None;
    let rows = async {
        let pack = LangPack::from_bytes(&defined.wasm, &Limits::default());
        let pack = pack.map_err(|err| err.to_string())?;
        let mut system = pack
            .replay(&plan.system.name, &plan.params)
            .map_err(|err| err.to_string())?;
        let mut given = results.iter();
        let mut inputs = Vec::new();
        for (input, from) in plan.system.inputs.iter().zip(&plan.inputs) {
            inputs.push(match from {
                Some((name, columns)) => {
                    let rows = given.next().ok_or("a result is missing")?;
                    let samples = Samples::new(rows, &input.frame, columns);
                    Some(samples.map_err(|err| format!("{name}.{err}"))?)
                }
                None => None,
            });
        }
        let output = plan.system.output.as_ref();
        let mut times: Vec<u8> = Vec::new();
        let fields: Vec<_> = output
            .into_iter()
            .flat_map(convert::output_fields)
            .collect();
        let mut columns = vec![Vec::new(); fields.len()];
        let mut began = Instant::now();
        loop {
            let next = inputs.iter().flatten();
            let next = next.filter_map(|samples| samples.times.get(samples.next));
            let Some(now) = next.min().copied() else {
                break;
            };
            let samples: Vec<Option<&[u8]>> = inputs
                .iter_mut()
                .map(|samples| samples.as_mut().and_then(|samples| samples.at(now)))
                .collect();
            let step = system.step(now, &samples).map_err(|err| err.to_string())?;
            lines.extend(step.lines);
            if let Some(frame) = step.output {
                times.extend(now.0.to_le_bytes());
                for (field, column) in fields.iter().zip(&mut columns) {
                    let width = convert::width(&field.ty).unwrap_or_default();
                    column.extend_from_slice(&frame[field.offset as usize..][..width]);
                }
            }
            if step.ended.is_some() {
                let why = lines.last.take().unwrap_or_default();
                stopped = Some(format!("It stopped after {} steps: {why}", times.len() / 8));
                break;
            }
            if began.elapsed() > TURN {
                turn().await;
                began = Instant::now();
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
        }
        let Some(output) = output else {
            return Ok(Arc::new(Rows::default()));
        };
        let mut arrays = vec![convert::from_bytes(
            &times,
            &FieldType::Scalar("Timestamp".into()),
        )?];
        for (field, bytes) in fields.iter().zip(&columns) {
            arrays.push(convert::from_bytes(bytes, &field.ty)?);
        }
        let truncated = results.iter().any(|rows| rows.truncated);
        convert::rows(convert::output_schema(output), arrays, truncated).map(Arc::new)
    }
    .await;
    Replayed {
        rows,
        lines: lines.done(0),
        stopped,
    }
}

/// Log lines, up to a limit.
#[derive(Default)]
struct Lines {
    kept: Vec<Line>,
    more: usize,
    last: Option<String>,
}

impl Lines {
    fn push(&mut self, line: &LogEvent) {
        let mut text = line.message.to_string();
        for (name, value) in &line.fields {
            let _ = write!(text, " {name}={value}");
        }
        self.last = Some(text.clone());
        match self.kept.len() < MAX_LINES {
            true => self.kept.push(Line {
                level: line.level,
                text,
            }),
            false => self.more += 1,
        }
    }

    fn extend(&mut self, lines: Vec<LogEvent>) {
        lines.iter().for_each(|line| self.push(line));
    }

    fn done(mut self, dropped: u32) -> Vec<Line> {
        let more = self.more + dropped as usize;
        if more > 0 {
            self.kept.push(Line {
                level: LogLevel::Warn,
                text: format!("…and {more} more"),
            });
        }
        self.kept
    }
}

impl Ran {
    fn failed(error: String) -> Self {
        Self {
            errors: vec![error],
            ..Self::default()
        }
    }
}

/// Runs a cell's function on the columns it uses.
fn call(pack: &LangPack, entry: &Entry, results: &[Arc<Rows>]) -> Ran {
    let mut columns = Vec::new();
    for ((name, column), rows) in entry.columns.iter().zip(results) {
        let bytes = rows.schema().ok_or_else(|| "it has no rows".to_string());
        let bytes = bytes.and_then(|schema| {
            let batch = concat_batches(&schema, &rows.batches).map_err(|err| err.to_string())?;
            let column = batch.column_by_name(column).ok_or("it is gone")?;
            convert::to_bytes(column, &convert::field_type(column.data_type())?)
        });
        match bytes {
            Ok(bytes) => columns.push((bytes, rows.count)),
            Err(err) => return Ran::failed(format!("{name}.{column}: {err}")),
        }
    }
    let args: Vec<Arg<'_>> = columns
        .iter()
        .map(|(bytes, count)| Arg {
            bytes,
            count: *count,
        })
        .collect();
    let called = match pack.call(&cells::entry(entry.cell), &args, Timestamp(0), FUEL) {
        Ok(called) => called,
        Err(err) => return Ran::failed(err.to_string()),
    };
    let mut ran = Ran::default();
    let mut lines = Lines::default();
    // Those before are of the cells this one uses, which show them.
    let own = called
        .sent
        .iter()
        .position(|sent| matches!(sent, Sent::Message(message) if message.name == BEGIN));
    for sent in called.sent.iter().skip(own.map_or(usize::MAX, |at| at + 1)) {
        match sent {
            Sent::Line(line) => lines.push(line),
            Sent::Message(message) => {
                if let Err(err) = ran.plot(message) {
                    ran.errors.push(err);
                }
            }
        }
    }
    ran.lines = lines.done(called.dropped);
    if let Some(trap) = called.ended {
        ran.errors.push(match trap {
            Trap::OutOfFuel => "It ran for too long, and was stopped.".into(),
            Trap::Unreachable => {
                "It stopped at a check that failed, such as an index past the end.".into()
            }
            trap => format!("It stopped: {trap}."),
        });
    }
    ran
}

impl Ran {
    /// Adds what a call of `plot` draws.
    fn plot(&mut self, message: &Message) -> Result<(), String> {
        let field = |name: &str| {
            let mut fields = message.fields.iter();
            fields
                .find(|(field, _)| field == name)
                .map(|(_, value)| value)
        };
        let text = |name: &str| match field(name) {
            Some(MessageValue::Text(text)) => text.clone(),
            _ => String::new(),
        };
        let slice = |name: &str| match field(name) {
            Some(MessageValue::Slice(ty, bytes)) => convert::from_bytes(bytes, ty)
                .map_err(|err| format!("plot can't draw `{name}`: {err}")),
            Some(MessageValue::Gone) => Err(format!(
                "plot can only draw a result's columns so far, and `{name}` is a list made here."
            )),
            _ => Err(format!("`{}` is not something to draw.", message.name)),
        };
        if message.name != "plot" {
            return Err(format!("Nothing here takes a `{}` message.", message.name));
        }
        let (x, y) = (slice("x")?, slice("y")?);
        if x.len() != y.len() {
            let (x, y) = (x.len(), y.len());
            return Err(format!(
                "plot needs a time for each value: there are {x} for {y}."
            ));
        }
        let name = text("chart");
        let ix = match self.charts.iter().position(|chart| chart.name == name) {
            Some(ix) => ix,
            None => {
                self.charts.push(Chart {
                    name,
                    ..Chart::default()
                });
                self.charts.len() - 1
            }
        };
        let label = match text("label") {
            label if label.is_empty() => format!("line {}", self.charts[ix].plots.len() + 1),
            label => label,
        };
        let schema = Arc::new(Schema::new(vec![
            Field::new("time", x.data_type().clone(), false),
            Field::new(label, y.data_type().clone(), false),
        ]));
        let rows = convert::rows(schema, vec![x, y], false)?;
        self.charts[ix].plots.push(rows);
        Ok(())
    }
}

/// The first and last time in the plots of a chart.
pub fn span(plots: &[Rows]) -> Option<(Timestamp, Timestamp)> {
    let times = plots
        .iter()
        .flat_map(|rows| &rows.batches)
        .flat_map(|batch| {
            let times = arrow::compute::cast(batch.column(0), &DataType::Int64);
            let times = times.map(|times| times.as_primitive::<Int64Type>().values().to_vec());
            times.unwrap_or_default()
        });
    let (min, max) = times.fold((i64::MAX, i64::MIN), |(min, max), t| {
        (min.min(t), max.max(t))
    });
    (min <= max).then_some((Timestamp(min), Timestamp(max)))
}

fn signature(system: &System) -> String {
    let inputs: Vec<String> = system
        .inputs
        .iter()
        .map(|input| {
            let optional = if input.required { "" } else { " | None" };
            format!("{}: {}{optional}", input.name, input.frame.name)
        })
        .collect();
    let output = system.output.as_ref().map_or("None", |frame| &frame.name);
    format!("{}({}) -> {output}", system.name, inputs.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::Content;
    use crate::sql::Source;
    use crate::sql::tests::database;

    const FRAMES: &str =
        "class Rate(Frame):\n    omega: Vec3\n\n\nclass Speed(Frame):\n    value: f64\n";
    const SYSTEM: &str = "@system\ndef speed(ctx: Ctx, *, rate: Rate) -> Speed:\n    return Speed(value=norm(rate.omega))\n";
    const TOTAL: &str = "class Adcs(Frame):\n    rate: Tensor[f64, Literal[2]]\n\nclass Total(Frame):\n    value: f64\n\nclass Sum(State):\n    value: f64 = 0.0\n\n@system\ndef total(ctx: Mut[Ctx[Sum]], *, adcs: Adcs, gain: f64 = 1.0) -> Total:\n    ctx.state.value += gain * adcs.rate[0]\n    return Total(value=ctx.state.value)\n";

    /// Cells in a notebook with the result `rates`.
    struct Notebook {
        python: Python,
        ids: Vec<CellId>,
        results: Results,
    }

    impl Notebook {
        fn new(count: i64) -> Self {
            let (_dir, db) = database(count);
            let query = "select time, rate, rate[1] as x from adcs order by time desc";
            let rows = Source::Local(db).run(query.into());
            let rows = futures_lite::future::block_on(rows).unwrap();
            Self {
                python: Python::default(),
                ids: (0..8).map(|_| CellId::random()).collect(),
                results: Results::from([("rates".into(), Ok(Arc::new(rows)))]),
            }
        }

        fn cells<'a>(&self, texts: &[&'a str]) -> Vec<(CellId, &'a str)> {
            self.ids
                .iter()
                .copied()
                .zip(texts.iter().copied())
                .collect()
        }

        fn check(&mut self, texts: &[&str]) -> Vec<Checked> {
            let cells = self.cells(texts);
            let mut checked = self.python.check(&cells, &self.results);
            let ids = cells.iter();
            ids.map(|(id, _)| checked.remove(id).unwrap()).collect()
        }

        fn errors(&mut self, texts: &[&str]) -> Vec<(usize, usize, String)> {
            let checked = self.check(texts).into_iter().enumerate();
            checked
                .flat_map(|(ix, checked)| {
                    let errors = checked.errors.into_iter();
                    errors.map(move |error| (ix, error.line, error.message))
                })
                .collect()
        }

        fn run(&mut self, texts: &[&str]) -> Vec<Outcome> {
            assert_eq!(self.errors(texts), []);
            let cells = self.cells(texts);
            let go = AtomicBool::new(false);
            let run = self
                .python
                .run(&cells, &self.results, &go, || std::future::ready(()));
            let mut ran = futures_lite::future::block_on(run).expect("it compiles");
            let ids = cells.iter();
            ids.map(|(id, _)| ran.remove(id).unwrap()).collect()
        }
    }

    fn said(outcome: &Outcome) -> Vec<&str> {
        let ran = outcome.ran.as_ref().expect("it ran");
        assert_eq!(ran.errors, [] as [String; 0]);
        ran.lines.iter().map(|line| line.text.as_str()).collect()
    }

    #[test]
    fn a_cell_uses_what_another_defines() {
        let checked = Notebook::new(1).check(&[FRAMES, SYSTEM]);
        assert_eq!(checked[0], Checked::default());
        assert_eq!(checked[1].errors, []);
        assert_eq!(checked[1].systems, ["speed(rate: Rate) -> Speed"]);
    }

    #[test]
    fn the_demo_notebook_compiles() {
        let document = crate::file::read(include_str!("../examples/example.py")).unwrap();
        let cells = document.cells().iter();
        let python: Vec<&str> = cells
            .filter_map(|cell| match &cell.content {
                Content::Python { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let mut notebook = Notebook::new(1);
        let gyro = FieldType::Tensor {
            element: "f64".into(),
            shape: vec![3],
        };
        let of = |ty: &FieldType, len| convert::from_bytes(&vec![0; len], ty).unwrap();
        let columns = vec![
            of(&FieldType::Scalar("Timestamp".into()), 8),
            of(&gyro, 24),
            of(&FieldType::Scalar("f64".into()), 8),
        ];
        let names = ["time", "gyro_b", "temp"].into_iter().zip(&columns);
        let fields = names.map(|(name, column)| Field::new(name, column.data_type().clone(), true));
        let schema = Arc::new(Schema::new(fields.collect::<Vec<_>>()));
        let rows = convert::rows(schema, columns, false).unwrap();
        notebook.results.insert("rates".into(), Ok(Arc::new(rows)));
        let ran = notebook.run(&python);
        let charts = ran.iter().flat_map(|outcome| &outcome.ran);
        assert!(charts.map(|ran| ran.charts.len()).sum::<usize>() > 0);
    }

    #[test]
    fn an_error_lands_in_its_cell_and_goes_when_fixed() {
        let mut notebook = Notebook::new(1);
        let broken = SYSTEM.replace("rate.omega", "rate.missing");
        let errors = notebook.errors(&[FRAMES, &broken]);
        assert_eq!((errors[0].0, errors[0].1), (1, 3), "{errors:?}");
        assert_eq!(notebook.errors(&[FRAMES, SYSTEM]), []);
    }

    #[test]
    fn a_replay_is_a_result_to_plot() {
        let mut notebook = Notebook::new(5);
        let use_it = "sum = replay(total, adcs=rates, gain=2.0)\nplot(sum.time, sum.value, label=\"sum\")\nplot(rates.time, rates.rate)\nlog.info(\"last\", n=len(sum.value), v=sum.value[4])";
        let ran = notebook.run(&[TOTAL, use_it]);
        let (name, replayed) = &ran[1].replays[0];
        assert_eq!((name.as_str(), &replayed.stopped), ("sum", &None));
        let rows = replayed.rows.as_ref().unwrap();
        assert_eq!(rows.count, 5);
        // By time, though the query has the latest first: 0 + 2 + 4 + 6 + 8.
        assert_eq!(rows.text(4, 1), "20.0");
        assert_eq!(said(&ran[1]), ["last n=5 v=20.0"]);
        let charts = &ran[1].ran.as_ref().unwrap().charts;
        assert_eq!((charts.len(), charts[0].plots.len()), (1, 2));
        assert_eq!(charts[0].plots[0].schema().unwrap().field(1).name(), "sum");
        let range = span(&charts[0].plots).unwrap();
        assert_eq!((range.0.0, range.1.0), (0, 4_000_000));
    }

    #[test]
    fn a_cell_shows_only_what_it_does_itself() {
        let mut notebook = Notebook::new(3);
        let texts = [
            "log.info(\"b\", x=first + LIMIT)",
            "LIMIT = 1.0\nfirst = rates.x[0]\nlog.info(\"a\")\n_n: usize = 1",
            "_n: usize = 2\nfor i in range(_n):\n    log.info(\"i\", i=i)",
        ];
        let ran = notebook.run(&texts);
        assert_eq!(said(&ran[0]), ["b x=3.0"]);
        assert_eq!(said(&ran[1]), ["a"]);
        assert_eq!(said(&ran[2]), ["i i=0", "i i=1"]);
    }

    #[test]
    fn a_name_can_mean_something_else_elsewhere() {
        let mut notebook = Notebook::new(3);
        let texts = [
            "total = 0.0\nfor value in rates.x:\n    total += value\n_x = 1.0",
            "def twice(_x: f64) -> f64:\n    value = _x * 2.0\n    return value\n_x = twice(total)\nfor value in range(1):\n    log.info(\"i\", i=value, x=_x)",
        ];
        let ran = notebook.run(&texts);
        assert_eq!(said(&ran[1]), ["i i=0 x=6.0"]);
    }

    #[test]
    fn only_what_changed_runs_again() {
        let mut notebook = Notebook::new(3);
        let sum = "sum = replay(total, adcs=rates)";
        let first = notebook.run(&[
            TOTAL,
            sum,
            "log.info(\"a\", n=len(sum.time))",
            "log.info(\"b\")",
        ]);
        let second = notebook.run(&[
            TOTAL,
            sum,
            "log.info(\"c\", n=len(sum.time))",
            "log.info(\"b\")",
        ]);
        assert!(Arc::ptr_eq(&first[1].replays[0].1, &second[1].replays[0].1));
        assert!(Arc::ptr_eq(
            first[3].ran.as_ref().unwrap(),
            second[3].ran.as_ref().unwrap()
        ));
        assert_eq!(said(&second[2]), ["c n=3"]);
        let changed = TOTAL.replace("gain *", "2.0 * gain *");
        let third = notebook.run(&[
            &changed,
            sum,
            "log.info(\"c\", n=len(sum.time))",
            "log.info(\"b\")",
        ]);
        assert!(!Arc::ptr_eq(
            &third[1].replays[0].1,
            &second[1].replays[0].1
        ));
        assert!(Arc::ptr_eq(
            first[3].ran.as_ref().unwrap(),
            third[3].ran.as_ref().unwrap()
        ));
    }

    #[test]
    fn a_cell_that_stops_keeps_what_it_did() {
        let mut notebook = Notebook::new(3);
        let ran = notebook.run(&[
            "log.info(\"before\")\nlog.info(\"at\", x=rates.x[7])",
            "while True:\n    pass",
        ]);
        let first = ran[0].ran.as_ref().unwrap();
        assert_eq!(first.lines[0].text, "before");
        assert!(first.errors[0].contains("index"), "{first:?}");
        let second = ran[1].ran.as_ref().unwrap();
        assert!(second.errors[0].contains("too long"), "{second:?}");
    }

    #[test]
    fn a_result_that_is_not_there_is_waited_for() {
        let mut notebook = Notebook::new(3);
        let why = "Waiting for rates.".to_string();
        notebook.results.insert("rates".into(), Err(why.clone()));
        let texts = [
            TOTAL,
            "sum = replay(total, adcs=rates)",
            "log.info(\"n\", n=len(sum.time))",
            "log.info(\"b\")",
        ];
        let checked = notebook.check(&texts);
        assert_eq!(checked[1].waiting.as_ref(), Some(&why));
        assert_eq!(checked[2].waiting.as_deref(), Some("Waiting for sum."));
        let ran = notebook.run(&texts);
        assert!(ran[1].replays.is_empty() && ran[2].ran.is_none());
        assert_eq!(said(&ran[3]), ["b"]);
    }

    #[test]
    fn mistakes_are_explained_where_they_are() {
        let mut notebook = Notebook::new(3);
        for (text, line, reason) in [
            (
                "x = 1.0\nlog.info(\"a\", x=rates.nope[0])",
                2,
                "no column `nope`",
            ),
            ("y = rates", 1, "one of its columns"),
            ("s = replay(nothing, adcs=rates)", 1, "no system called"),
            ("s = replay(total)", 1, "needs `adcs`"),
            (
                "s = replay(total, adcs=rates, gian=1)",
                1,
                "takes no `gian`",
            ),
            (
                "s = replay(total, adcs=rates, gain=rates)",
                1,
                "a parameter",
            ),
            ("s = replay(total, adcs=s)", 1, "its own result"),
            ("\nlog.info(\"a\", x=rates.x[0] + True)", 2, ""),
            ("\nz = undefined + 1", 2, "undefined"),
        ] {
            let errors = notebook.errors(&[TOTAL, text]);
            assert_eq!(errors.len(), 1, "{text}: {errors:?}");
            assert_eq!((errors[0].0, errors[0].1), (1, line), "{text}: {errors:?}");
            assert!(errors[0].2.contains(reason), "{text}: {errors:?}");
            assert!(!errors[0].2.contains('·'), "{errors:?}");
        }
    }
}
