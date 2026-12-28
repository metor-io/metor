//! Splits Python cells into what they define, replay and run, and writes the module that
//! metor-lang compiles from them.
//!
//! metor-lang allows only definitions at the top level. A cell's other statements go into a
//! function of its own, after those of the cells it uses. Everything written keeps track of the
//! cell it came from, so that an error can be shown there.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{self as ast, Expr, ExprContext, Number, Stmt, UnaryOp};
use ruff_text_size::{Ranged, TextRange};
use serde_json::Value;

/// Joins a result and its column in the module, where they are one name. Python allows it in a
/// name, and nobody types it.
const JOINT: char = '·';

/// Something wrong at a place in a cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    /// In bytes from the start of the cell.
    pub at: usize,
    pub message: String,
}

fn fault(at: usize, message: impl Into<String>) -> Fault {
    Fault {
        at,
        message: message.into(),
    }
}

/// `name = replay(system, input=result, parameter=1.0)`.
#[derive(Clone, Debug)]
pub struct ReplayCall {
    pub name: String,
    pub system: String,
    pub given: Vec<Given>,
}

/// What a replay hands one of its system's inputs or parameters.
#[derive(Clone, Debug)]
pub struct Given {
    pub to: String,
    pub at: usize,
    pub value: GivenValue,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GivenValue {
    Name(String),
    Literal(Value),
    /// Anything that would have to run first.
    Other,
}

#[derive(Clone, Debug)]
pub enum Kind {
    /// A function, class, type or import.
    Definition(Option<String>),
    /// `name = value`, which is a definition too unless the value has to be computed.
    Constant(String),
    Replay(ReplayCall),
    Statement,
}

/// One top-level statement.
#[derive(Clone, Debug)]
pub struct Item {
    pub range: Range<usize>,
    pub kind: Kind,
    /// Names it reads, which may be its own.
    pub uses: BTreeSet<String>,
    /// Names it sets for the statements after it.
    pub sets: BTreeSet<String>,
    /// Functions it calls by name.
    calls: BTreeSet<String>,
    /// What its loops count with, which is for its cell alone.
    counts: BTreeSet<String>,
    /// Every place that has a name, but for a definition's own parameters and variables.
    names: Vec<(Range<usize>, String)>,
    /// Every `name.attribute`.
    pub attributes: Vec<(Range<usize>, String, String)>,
}

/// Where a cell reads a column of a result.
#[derive(Clone, Debug)]
pub struct Read {
    pub cell: usize,
    pub at: usize,
    pub result: String,
    pub column: String,
}

/// A cell's code.
#[derive(Clone, Debug, Default)]
pub struct Cell {
    pub items: Vec<Item>,
    /// Strings that span lines, which can't be indented.
    strings: Vec<Range<usize>>,
}

fn bytes(range: TextRange) -> Range<usize> {
    range.start().to_usize()..range.end().to_usize()
}

impl Cell {
    pub fn parse(text: &str) -> Result<Self, Fault> {
        let parsed = ruff_python_parser::parse_module(text)
            .map_err(|err| fault(bytes(err.location).start, err.error.to_string()))?;
        let strings = parsed.tokens().iter().map(|token| bytes(token.range()));
        let strings = strings.filter(|range| {
            let token = &text[range.clone()];
            token.contains('\n') && token.contains(['"', '\''])
        });
        let strings = strings.collect();
        let mut items = Vec::new();
        for stmt in parsed.suite() {
            // Text on its own does nothing.
            if matches!(stmt, Stmt::Expr(e) if e.value.is_string_literal_expr()) {
                continue;
            }
            items.push(item(stmt)?);
        }
        Ok(Self { items, strings })
    }
}

fn item(stmt: &Stmt) -> Result<Item, Fault> {
    let mut names = Names::default();
    names.visit_stmt(stmt);
    let target = |target: &Expr| target.as_name_expr().map(|name| name.id.to_string());
    let kind = match stmt {
        Stmt::FunctionDef(f) => Kind::Definition(Some(f.name.to_string())),
        Stmt::ClassDef(c) => Kind::Definition(Some(c.name.to_string())),
        Stmt::TypeAlias(alias) => Kind::Definition(target(&alias.name)),
        Stmt::Import(_) | Stmt::ImportFrom(_) => Kind::Definition(None),
        Stmt::Assign(a) => match (&a.targets[..], replay(&a.value)) {
            ([Expr::Name(name)], Some(call)) => {
                let (system, given) = call?;
                let name = name.id.to_string();
                Kind::Replay(ReplayCall {
                    name,
                    system,
                    given,
                })
            }
            ([Expr::Name(name)], None) => Kind::Constant(name.id.to_string()),
            _ => Kind::Statement,
        },
        Stmt::AnnAssign(a) if a.value.is_some() => match target(&a.target) {
            Some(name) => Kind::Constant(name),
            None => Kind::Statement,
        },
        _ => Kind::Statement,
    };
    let code = matches!(kind, Kind::Constant(_) | Kind::Statement);
    if let (true, Some(at)) = (code, names.returns) {
        return Err(fault(at, "`return` is only for functions"));
    }
    if let (true, Some(at)) = (code, names.replays) {
        let message = "a replay goes on a line of its own, as in `speed = replay(spin_rate, \
                       sensors=rates)`";
        return Err(fault(at, message));
    }
    if matches!(stmt, Stmt::FunctionDef(_) | Stmt::ClassDef(_)) {
        let own = |name: &str| {
            let params = names.params.contains(name);
            params || names.sets.contains(name) || names.counts.contains(name)
        };
        names.places.retain(|(_, name)| !own(name));
        names.attributes.retain(|(_, name, _)| !own(name));
        names.uses.retain(|name| !own(name));
    }
    let (sets, counts) = match code {
        true => (names.sets, names.counts),
        false => Default::default(),
    };
    Ok(Item {
        range: bytes(stmt.range()),
        kind,
        uses: names.uses,
        sets,
        counts,
        calls: names.calls,
        names: names.places,
        attributes: names.attributes,
    })
}

/// Reads `replay(system, to=value, ..)`; `None` for any other expression.
fn replay(value: &Expr) -> Option<Result<(String, Vec<Given>), Fault>> {
    let call = value.as_call_expr()?;
    if call.func.as_name_expr()?.id != "replay" {
        return None;
    }
    let at = bytes(call.range).start;
    let [Expr::Name(system)] = &call.arguments.args[..] else {
        let message = "a replay starts with its system, and names the rest, as in \
                       `replay(spin_rate, sensors=rates)`";
        return Some(Err(fault(at, message)));
    };
    let given = call.arguments.keywords.iter().map(|keyword| {
        let at = bytes(keyword.range).start;
        let to = keyword.arg.as_ref();
        let to = to.ok_or_else(|| fault(at, "`**` is not supported"))?;
        Ok(Given {
            to: to.to_string(),
            at,
            value: match &keyword.value {
                Expr::Name(name) => GivenValue::Name(name.id.to_string()),
                value => literal(value).map_or(GivenValue::Other, GivenValue::Literal),
            },
        })
    });
    let given = given.collect::<Result<_, _>>();
    Some(given.map(|given| (system.id.to_string(), given)))
}

/// A value written out in full, as a system's parameters take it.
fn literal(value: &Expr) -> Option<Value> {
    Some(match value {
        Expr::BooleanLiteral(b) => b.value.into(),
        Expr::NumberLiteral(n) => match &n.value {
            Number::Int(int) => int
                .as_i64()
                .map(Value::from)
                .or_else(|| int.as_u64().map(Value::from))?,
            Number::Float(float) => serde_json::Number::from_f64(*float)?.into(),
            Number::Complex { .. } => return None,
        },
        Expr::UnaryOp(op) if op.op == UnaryOp::USub => match literal(&op.operand)? {
            Value::Number(n) => match n.as_i64() {
                Some(int) => int.checked_neg()?.into(),
                None => serde_json::Number::from_f64(-n.as_f64()?)?.into(),
            },
            _ => return None,
        },
        Expr::List(list) => list.elts.iter().map(literal).collect::<Option<_>>()?,
        Expr::Tuple(tuple) => tuple.elts.iter().map(literal).collect::<Option<_>>()?,
        // `vec3(1.0, 2.0, 3.0)`, which has the same elements as a list.
        Expr::Call(call)
            if call.arguments.keywords.is_empty()
                && matches!(&*call.func, Expr::Name(f) if f.id == "vec3" || f.id == "quat") =>
        {
            let args = call.arguments.args.iter();
            args.map(literal).collect::<Option<_>>()?
        }
        // An enum's member, which a parameter takes by name.
        Expr::Attribute(member) if member.value.is_name_expr() => member.attr.as_str().into(),
        _ => return None,
    })
}

/// Collects the names in a statement.
#[derive(Default)]
struct Names {
    uses: BTreeSet<String>,
    sets: BTreeSet<String>,
    calls: BTreeSet<String>,
    counts: BTreeSet<String>,
    params: BTreeSet<String>,
    places: Vec<(Range<usize>, String)>,
    attributes: Vec<(Range<usize>, String, String)>,
    returns: Option<usize>,
    replays: Option<usize>,
}

impl<'a> Visitor<'a> for Names {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Return(r) => {
                self.returns.get_or_insert(bytes(r.range).start);
            }
            Stmt::AugAssign(a) => {
                if let Expr::Name(name) = &*a.target {
                    self.uses.insert(name.id.to_string());
                }
            }
            Stmt::FunctionDef(f) => self.places.push((bytes(f.name.range), f.name.to_string())),
            Stmt::ClassDef(c) => self.places.push((bytes(c.name.range), c.name.to_string())),
            Stmt::For(f) => {
                // What a loop counts with is for the loop, not for other cells.
                let before = std::mem::take(&mut self.sets);
                self.visit_expr(&f.target);
                let counts = std::mem::replace(&mut self.sets, before);
                self.counts.extend(counts);
                self.visit_expr(&f.iter);
                self.visit_body(&f.body);
                self.visit_body(&f.orelse);
                return;
            }
            _ => {}
        }
        visitor::walk_stmt(self, stmt);
    }

    fn visit_parameter(&mut self, parameter: &'a ast::Parameter) {
        self.params.insert(parameter.name.to_string());
        visitor::walk_parameter(self, parameter);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(name) => {
                let id = name.id.to_string();
                self.places.push((bytes(name.range), id.clone()));
                match name.ctx {
                    ExprContext::Store => self.sets.insert(id),
                    _ => self.uses.insert(id),
                };
            }
            Expr::Attribute(ast::ExprAttribute { value, attr, .. }) => {
                if let Expr::Name(name) = &**value {
                    let (name, attr) = (name.id.to_string(), attr.to_string());
                    self.attributes.push((bytes(expr.range()), name, attr));
                }
            }
            Expr::Call(call) => {
                let callee = match &*call.func {
                    Expr::Attribute(a) => &a.value,
                    _ => &call.func,
                };
                if let Expr::Name(name) = &**callee {
                    self.calls.insert(name.id.to_string());
                    if name.id == "replay" {
                        self.replays.get_or_insert(bytes(call.range).start);
                    }
                }
            }
            _ => {}
        }
        visitor::walk_expr(self, expr);
    }
}

/// Whether other cells can't see `name`.
fn is_private(name: &str) -> bool {
    name.starts_with('_')
}

/// Every cell's code, with what each name belongs to.
#[derive(Debug, Default)]
pub struct Cells {
    pub cells: Vec<Cell>,
    /// The cell that sets each variable others can use.
    variables: BTreeMap<String, usize>,
    /// The cells whose definitions have each name.
    definitions: BTreeMap<String, usize>,
}

impl Cells {
    /// Works out which assignments have to run, given the names of results that aren't from
    /// Python. Also returns what is wrong, by cell.
    pub fn new(mut cells: Vec<Cell>, results: &BTreeSet<String>) -> (Self, Vec<(usize, Fault)>) {
        let functions: BTreeSet<String> = cells
            .iter()
            .flat_map(|cell| &cell.items)
            .filter_map(|item| match &item.kind {
                // A class only makes a value, which a constant can.
                Kind::Definition(Some(name)) if !name.starts_with(char::is_uppercase) => {
                    Some(name.clone())
                }
                _ => None,
            })
            .chain(["plot", "log"].map(String::from))
            .collect();
        let mut live: BTreeSet<String> = results.clone();
        for item in cells.iter().flat_map(|cell| &cell.items) {
            match &item.kind {
                Kind::Replay(call) => drop(live.insert(call.name.clone())),
                Kind::Statement => live.extend(item.sets.iter().cloned()),
                _ => {}
            }
        }
        for cell in &cells {
            // One that is set twice is a variable.
            let mut once = BTreeSet::new();
            for item in &cell.items {
                if let Kind::Constant(name) = &item.kind
                    && !once.insert(name)
                {
                    live.insert(name.clone());
                }
            }
        }
        // Whatever reads something that has to run has to run too.
        loop {
            let mut changed = false;
            for item in cells.iter_mut().flat_map(|cell| &mut cell.items) {
                if let Kind::Constant(name) = &item.kind
                    && (live.contains(name)
                        || !item.uses.is_disjoint(&live)
                        || !item.calls.is_disjoint(&functions))
                {
                    live.insert(name.clone());
                    item.kind = Kind::Statement;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let mut this = Self {
            cells,
            ..Self::default()
        };
        let mut faults = Vec::new();
        // Who has each name: a cell, or a query.
        let mut owners: BTreeMap<&str, Option<usize>> =
            results.iter().map(|name| (name.as_str(), None)).collect();
        for (ix, cell) in this.cells.iter().enumerate() {
            for item in &cell.items {
                let names: Vec<&String> = match &item.kind {
                    Kind::Definition(name) => name.iter().collect(),
                    Kind::Constant(name) => vec![name],
                    Kind::Replay(call) => vec![&call.name],
                    Kind::Statement => item.sets.iter().collect(),
                };
                for name in names.into_iter().filter(|name| !is_private(name)) {
                    let owner = *owners.entry(name).or_insert(Some(ix));
                    // metor-lang reports what a cell defines twice.
                    if owner != Some(ix) {
                        let whose = match owner {
                            Some(_) => "Another cell sets",
                            None => "A query is called",
                        };
                        let message = format!(
                            "{whose} `{name}`. Start a name with `_` to keep it to its cell."
                        );
                        faults.push((ix, fault(item.range.start, message)));
                        continue;
                    }
                    match item.kind {
                        Kind::Statement => this.variables.insert(name.clone(), ix),
                        Kind::Replay(_) => None,
                        _ => this.definitions.insert(name.clone(), ix),
                    };
                }
            }
        }
        (this, faults)
    }

    /// The cell that defines the function or class `name`.
    pub fn home(&self, name: &str) -> Option<usize> {
        self.definitions.get(name).copied()
    }

    pub fn defines(&self, name: &str) -> bool {
        self.definitions.contains_key(name)
    }

    fn statements(&self, cell: usize) -> impl Iterator<Item = &Item> {
        let items = self.cells[cell].items.iter();
        items.filter(|item| matches!(item.kind, Kind::Statement))
    }

    pub fn runs(&self, cell: usize) -> bool {
        self.statements(cell).next().is_some()
    }

    /// The cells to run for `cell`, itself last.
    pub fn order(&self, cell: usize) -> Result<Vec<usize>, Fault> {
        fn visit(
            cells: &Cells,
            cell: usize,
            path: &mut Vec<usize>,
            order: &mut Vec<usize>,
        ) -> Result<(), Fault> {
            if order.contains(&cell) {
                return Ok(());
            }
            path.push(cell);
            for item in cells.statements(cell) {
                for name in &item.uses {
                    match cells.variables.get(name) {
                        Some(other) if *other == cell => {}
                        Some(other) if path.contains(other) => {
                            let message = format!("`{name}` is set by a cell that uses this one.");
                            return Err(fault(item.range.start, message));
                        }
                        Some(other) => visit(cells, *other, path, order)?,
                        None => {}
                    }
                }
            }
            path.pop();
            order.push(cell);
            Ok(())
        }
        let mut order = Vec::new();
        visit(self, cell, &mut Vec::new(), &mut order)?;
        Ok(order)
    }

    /// The columns that the statements of `cells` read, among `results`: each with its cell and
    /// place. Fails where a result is used whole.
    pub fn columns(
        &self,
        cells: &[usize],
        results: &BTreeSet<String>,
    ) -> Result<Vec<Read>, (usize, Fault)> {
        self.reads(cells, results).collect()
    }

    /// Each place where the statements of `cells` use one of `results`.
    pub fn reads(
        &self,
        cells: &[usize],
        results: &BTreeSet<String>,
    ) -> impl Iterator<Item = Result<Read, (usize, Fault)>> {
        let items = cells
            .iter()
            .flat_map(|cell| self.statements(*cell).map(move |item| (*cell, item)));
        items.flat_map(move |(cell, item)| {
            let names = item.names.iter().filter(|(_, name)| results.contains(name));
            names.map(move |(at, name)| {
                let mut attributes = item.attributes.iter();
                match attributes.find(|(range, ..)| range.start == at.start) {
                    Some((_, _, column)) => Ok(Read {
                        cell,
                        at: at.start,
                        result: name.clone(),
                        column: column.clone(),
                    }),
                    None => {
                        let message = format!("use one of its columns, as in `{name}.time`");
                        Err((cell, fault(at.start, message)))
                    }
                }
            })
        })
    }

    /// The text of the definitions that `names` use, directly or through others.
    pub fn closure<'t>(&self, texts: &[&'t str], names: &BTreeSet<String>) -> BTreeSet<&'t str> {
        let mut seen = BTreeSet::new();
        let mut left: Vec<&String> = names.iter().collect();
        let mut closure = BTreeSet::new();
        while let Some(name) = left.pop() {
            if !seen.insert(name) {
                continue;
            }
            for (cell, text) in self.cells.iter().zip(texts) {
                for item in &cell.items {
                    if let Kind::Definition(Some(defined)) | Kind::Constant(defined) = &item.kind
                        && defined == name
                    {
                        closure.insert(&text[item.range.clone()]);
                        left.extend(&item.uses);
                    }
                }
            }
        }
        closure
    }

    /// The names that the statements of `cells` read.
    pub fn uses(&self, cells: &[usize]) -> BTreeSet<String> {
        let items = cells.iter().flat_map(|cell| self.statements(*cell));
        items.flat_map(|item| item.uses.iter().cloned()).collect()
    }

    /// Writes every definition to `module`.
    pub fn write_definitions(&self, texts: &[&str], module: &mut Module) {
        for (ix, cell) in self.cells.iter().enumerate() {
            for item in &cell.items {
                if matches!(item.kind, Kind::Definition(_) | Kind::Constant(_)) {
                    self.write(ix, texts[ix], item, &BTreeSet::new(), "", module);
                }
            }
        }
    }

    /// Writes the statements of `cell` to `module`, inside a function.
    pub fn write_statements(
        &self,
        cell: usize,
        text: &str,
        results: &BTreeSet<String>,
        module: &mut Module,
    ) {
        for item in self.statements(cell) {
            self.write(cell, text, item, results, " ", module);
        }
    }

    fn write(
        &self,
        ix: usize,
        text: &str,
        item: &Item,
        results: &BTreeSet<String>,
        indent: &str,
        module: &mut Module,
    ) {
        let cell = &self.cells[ix];
        // Another cell can have a private name too, or count with the same variable.
        let set = |name: &str| cell.items.iter().any(|item| item.sets.contains(name));
        let counts = cell.items.iter().flat_map(|item| &item.counts);
        let counts: BTreeSet<&str> = counts
            .map(String::as_str)
            .filter(|name| !set(name))
            .collect();
        let mine: BTreeSet<&str> = cell
            .items
            .iter()
            .flat_map(|item| {
                let defined = match &item.kind {
                    Kind::Definition(Some(name)) | Kind::Constant(name) => Some(name),
                    _ => None,
                };
                defined.into_iter().chain(&item.sets)
            })
            .map(String::as_str)
            .filter(|name| is_private(name))
            .chain(counts.iter().copied())
            .collect();
        let mut changes: Vec<(usize, String)> = Vec::new();
        for (range, name) in &item.names {
            if mine.contains(name.as_str()) {
                changes.push((range.end, format!("{JOINT}{ix}")));
            }
        }
        for (range, name, column) in &item.attributes {
            if results.contains(name) {
                // The dot, which may have spaces around it.
                changes.push((
                    range.end,
                    format!("\0{}", range.end - range.start - name.len()),
                ));
                changes.push((range.end, format!("{JOINT}{column}")));
            }
        }
        // Lines and changes, in the order they come.
        let mut at = item.range.start;
        let mut cuts: Vec<(usize, usize, String)> = Vec::new();
        for pair in changes {
            match pair.1.strip_prefix('\0') {
                Some(len) => {
                    let len: usize = len.parse().unwrap_or(0);
                    cuts.push((pair.0 - len, pair.0, String::new()));
                }
                None => match cuts.last_mut() {
                    Some(last) if last.1 == pair.0 && last.2.is_empty() => last.2 = pair.1,
                    _ => cuts.push((pair.0, pair.0, pair.1)),
                },
            }
        }
        let body = &text[item.range.clone()];
        for (offset, _) in body.match_indices('\n') {
            let start = item.range.start + offset + 1;
            let inside = |range: &Range<usize>| range.start < start && start < range.end;
            if !indent.is_empty() && !cell.strings.iter().any(inside) {
                cuts.push((start, start, indent.to_string()));
            }
        }
        cuts.sort_by_key(|cut| cut.0);
        module.push(ix, at, indent);
        for (from, to, new) in cuts {
            module.copy(ix, at, &text[at..from]);
            module.push(ix, from, &new);
            at = to;
        }
        module.copy(ix, at, &text[at..item.range.end]);
        module.push(ix, item.range.end, "\n");
    }
}

/// The text of a module, and where each part of it came from.
#[derive(Clone, Debug, Default)]
pub struct Module {
    pub text: String,
    spans: Vec<Span>,
}

#[derive(Clone, Copy, Debug)]
struct Span {
    /// Where it starts in the module.
    start: usize,
    cell: usize,
    /// Where it starts in the cell.
    at: usize,
    /// Whether it is the cell's own text.
    copied: bool,
}

impl Module {
    /// Adds text that stands for what is at `at` in `cell`.
    pub fn push(&mut self, cell: usize, at: usize, text: &str) {
        self.span(cell, at, text, false);
    }

    fn copy(&mut self, cell: usize, at: usize, text: &str) {
        self.span(cell, at, text, true);
    }

    fn span(&mut self, cell: usize, at: usize, text: &str, copied: bool) {
        if !text.is_empty() {
            let start = self.text.len();
            self.spans.push(Span {
                start,
                cell,
                at,
                copied,
            });
            self.text.push_str(text);
        }
    }

    /// The cell, and the place in it, of what is at `offset`.
    pub fn place(&self, offset: usize) -> Option<(usize, usize)> {
        let after = self.spans.partition_point(|span| span.start <= offset);
        let span = self.spans[..after].last()?;
        let within = if span.copied { offset - span.start } else { 0 };
        Some((span.cell, span.at + within))
    }

    /// The same for the start of line `line`, from 1.
    pub fn place_line(&self, line: usize) -> Option<(usize, usize)> {
        let start = match line.checked_sub(2) {
            None => 0,
            Some(before) => self.text.match_indices('\n').nth(before)?.0 + 1,
        };
        self.place(start)
    }
}

/// What a result's column is called in the module.
pub fn joined(result: &str, column: &str) -> String {
    format!("{result}{JOINT}{column}")
}

/// The function that runs a cell.
pub fn entry(cell: usize) -> String {
    format!("_run{JOINT}{cell}")
}

/// The places in a cell's `text` that name `name`. `None` if it can't be read.
pub fn places(text: &str, name: &str) -> Option<Vec<Range<usize>>> {
    let cell = Cell::parse(text).ok()?;
    let names = cell.items.into_iter().flat_map(|item| item.names);
    let places = names.filter(|(_, other)| other == name);
    let mut places: Vec<_> = places.map(|(range, _)| range).collect();
    places.sort_by_key(|place| place.start);
    places.dedup();
    Some(places)
}

/// The name as written, and what it belongs to, if `name` was changed for the module.
pub fn owner(name: &str) -> Option<(&str, &str)> {
    name.split_once(JOINT)
}

/// Puts the names in a compiler's message back as they were written.
pub fn plain(message: &str) -> String {
    let mut parts = message.split(JOINT);
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        match part.trim_start_matches(|c: char| c.is_ascii_digit()) {
            rest if rest.len() < part.len() => out.push_str(rest),
            rest => {
                out.push('.');
                out.push_str(rest);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_of_a_name() {
        let text = "s = replay(f, rates=rates)\nplot(rates.time, s.rates)\n\ndef f(rates: f64) -> f64:\n    return rates\n";
        let places = places(text, "rates").unwrap();
        let starts: Vec<usize> = places.iter().map(|place| place.start).collect();
        assert_eq!(starts, [20, 32]);
        assert_eq!(super::places("x = (", "x"), None);
    }

    fn cells(texts: &[&str], results: &[&str]) -> (Cells, Vec<(usize, Fault)>) {
        let parsed = texts
            .iter()
            .map(|text| Cell::parse(text).expect("it parses"));
        let results = results.iter().map(|name| name.to_string()).collect();
        Cells::new(parsed.collect(), &results)
    }

    fn kinds(cells: &Cells, cell: usize) -> Vec<&'static str> {
        let items = cells.cells[cell].items.iter();
        items
            .map(|item| match item.kind {
                Kind::Definition(_) => "definition",
                Kind::Constant(_) => "constant",
                Kind::Replay(_) => "replay",
                Kind::Statement => "statement",
            })
            .collect()
    }

    #[test]
    fn only_what_has_to_run_is_a_statement() {
        let text = "LIMIT = 2.0\nTWICE = LIMIT * 2.0\ndef f(x: f64) -> f64:\n    return x\n\
                    y = f(1.0)\nz = y\nn = 0\nn += 1\nfirst = rates.temp[0]\n\
                    speed = replay(spin, rate=rates, gain=-2)\n\"text\"\n";
        let (cells, faults) = cells(&[text], &["rates"]);
        assert_eq!(faults, []);
        assert_eq!(
            kinds(&cells, 0),
            [
                "constant",
                "constant",
                "definition",
                "statement",
                "statement",
                "statement",
                "statement",
                "statement",
                "replay",
            ]
        );
        let Kind::Replay(call) = &cells.cells[0].items[8].kind else {
            unreachable!()
        };
        assert_eq!((&*call.name, &*call.system), ("speed", "spin"));
        assert_eq!(call.given[0].value, GivenValue::Name("rates".into()));
        assert_eq!(call.given[1].value, GivenValue::Literal((-2).into()));
    }

    #[test]
    fn a_cell_runs_after_those_it_uses() {
        let texts = [
            "b = a + 1.0",
            "a = rates.temp[0]",
            "for i in range(3):\n    log.info(\"i\", i=i)",
        ];
        let (all, faults) = cells(&texts, &["rates"]);
        assert_eq!(faults, []);
        assert_eq!(all.order(0), Ok(vec![1, 0]));
        assert_eq!(all.order(2), Ok(vec![2]));
        let (all, _) = cells(&["a = b + rates.x[0]", "b = a"], &["rates"]);
        assert!(all.order(0).unwrap_err().message.contains("uses this one"));
    }

    #[test]
    fn a_name_belongs_to_one_cell() {
        let texts = ["x = 1.0\n_y = 1.0", "x = 2.0\n_y = 2.0\nrates = 1"];
        let (_, faults) = cells(&texts, &["rates"]);
        let said: Vec<_> = faults.iter().map(|(cell, f)| (*cell, f.at)).collect();
        assert_eq!(said, [(1, 0), (1, 17)]);
    }

    #[test]
    fn what_is_written_leads_back_to_its_cell() {
        let text = "_n = rates . temp[0]\nif _n > 1.0:\n    log.info(\"hot\", at=rates.temp[1])";
        let (cells, _) = cells(&[text], &["rates"]);
        let results = BTreeSet::from(["rates".to_string()]);
        let mut module = Module::default();
        module.push(0, 0, "def run() -> None:\n");
        cells.write_statements(0, text, &results, &mut module);
        assert_eq!(
            module.text,
            "def run() -> None:\n _n·0 = rates·temp[0]\n if _n·0 > 1.0:\n     log.info(\"hot\", at=rates·temp[1])\n"
        );
        for word in ["temp[1]", "1.0:", "log", "[0]"] {
            let (_, at) = module.place(module.text.find(word).unwrap()).unwrap();
            let there = &text[at..];
            assert!(
                there.starts_with(word) || word == "temp[1]",
                "{word}: {there}"
            );
        }
        assert_eq!(
            module
                .place_line(4)
                .map(|(_, at)| text[at..].trim_start().starts_with("log")),
            Some(true)
        );
        assert_eq!(
            plain("no `rates·temp` in `_n·0`"),
            "no `rates.temp` in `_n`"
        );
    }

    #[test]
    fn a_string_over_lines_is_not_indented() {
        let text = "log.info(\"\"\"two\nlines\"\"\")";
        let (cells, _) = cells(&[text], &[]);
        let mut module = Module::default();
        cells.write_statements(0, text, &BTreeSet::new(), &mut module);
        assert_eq!(module.text, format!(" {text}\n"));
    }

    #[test]
    fn what_cannot_be_at_the_top_level_says_so() {
        for (text, said) in [
            ("return 1", "only for functions"),
            ("x = replay(spin, rates)", "names the rest"),
            ("log.info(\"a\", x=replay(spin))", "line of its own"),
            ("x = (", "expected"),
        ] {
            let message = Cell::parse(text).unwrap_err().message;
            assert!(
                message.contains(said) || said == "expected",
                "{text}: {message}"
            );
        }
    }
}
