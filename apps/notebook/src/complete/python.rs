//! Completes Python cells.
//!
//! A word is completed in the module that running its cell would compile: with what the other
//! cells define and set, and with results as the types of their columns. The module is written
//! with a marker in place of the word, and metor-lang says what is known there.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use metor_gpui::completion::{CallHint, CompletionItem, CompletionKind};
use metor_lang::Compiler;
use metor_lang::complete::{self as lang, Call, Item, Kind, MARKER, Signature};

use super::{Hint, Offer};
use crate::cells::{self, Cell, Cells, Module};
use crate::convert;
use crate::document::CellId;
use crate::python::{BEGIN, MODULE, PLOT, Schemas};

/// A place in a notebook's Python.
#[derive(Clone, Debug, Default)]
pub struct Place {
    /// Every Python cell, in order.
    pub cells: Vec<(CellId, String)>,
    /// The index of the cell being typed in.
    pub active: usize,
    pub cursor: usize,
    /// The results there are, by their columns.
    pub schemas: Schemas,
}

/// Its own compiler, so that half-typed code doesn't disturb what the checker has compiled.
#[derive(Default)]
pub struct Completer {
    compiler: Compiler,
    /// Each cell's text when it last parsed, to use while it doesn't.
    parsed: HashMap<CellId, String>,
}

/// The cells with a marker in one of them.
struct Marked {
    texts: Vec<String>,
    active: usize,
}

impl Completer {
    pub fn offer(&mut self, place: &Place) -> Offer {
        let text = &place.cells[place.active].1;
        let start = lang::word(text, place.cursor).start;
        let marked = lang::mark(text, place.cursor);
        let items = marked.map(|marked| self.items(place, marked));
        Offer {
            start,
            items: items.unwrap_or_default(),
        }
    }

    fn items(&mut self, place: &Place, marked: String) -> Vec<CompletionItem> {
        let marked = self.with(place, marked);
        let text = &marked.texts[marked.active];
        let at = text.find(MARKER).unwrap_or_default();
        // A replay isn't compiled, so it is completed here.
        if let Some(call) = lang::call_at(text, at)
            && text[call.callee.clone()] == *"replay"
            && !text[..at].ends_with('.')
        {
            return in_replay(&marked, &call, at, &place.schemas);
        }
        let Ok(cell) = Cell::parse(text) else {
            return Vec::new();
        };
        let around = cell.items.iter().find(|item| item.range.contains(&at));
        let attributes = around.iter().flat_map(|item| &item.attributes);
        let mut results = attributes
            .filter(|(.., name)| name == MARKER)
            .filter_map(|(_, of, _)| place.schemas.get(of));
        if let Some(schema) = results.next() {
            let columns = schema.fields().iter().map(|field| {
                let ty = convert::annotation(field.data_type());
                let ty = ty.map_or_else(
                    |_| super::sql::plain_type(&field.data_type().to_string()),
                    |ty| format!("Slice[{ty}]"),
                );
                CompletionItem::new(field.name(), CompletionKind::Field, ty)
            });
            return columns.collect();
        }
        let runs = self.write(&marked, &place.schemas);
        let found = self.compiler.complete(MODULE);
        // Only where any value can go.
        let anything = found.iter().any(|item| item.name == "True");
        let mut items: Vec<CompletionItem> = found
            .into_iter()
            // Only a replay calls a system.
            .filter(|item| item.kind != Kind::System)
            .filter_map(|item| shown(item, marked.active, &place.schemas))
            .collect();
        if runs && anything {
            let results = place.schemas.iter();
            items.extend(results.map(|(name, schema)| result(name, schema)));
            let replay = CompletionItem::new("replay", CompletionKind::Function, "(system, ..)");
            items.push(replay);
        }
        items
    }

    pub fn hint(&mut self, place: &Place) -> Option<Hint> {
        let text = &place.cells[place.active].1;
        let call = lang::call_at(text, place.cursor)?;
        let callee = text[call.callee.clone()].to_string();
        let marked = lang::mark(text, call.start)?;
        let marked = self.with(place, marked);
        let signature = match &*callee {
            "replay" => {
                let text = &marked.texts[marked.active];
                let system = system_in(&marked, &text[call.callee.end..]);
                let params = system.and_then(|system| system.signature);
                let mut params = params.map(|signature| signature.params).unwrap_or_default();
                params.insert(
                    0,
                    lang::Parameter {
                        name: String::new(),
                        text: "system".into(),
                        positional_only: true,
                        keyword_only: false,
                    },
                );
                Signature {
                    params,
                    returns: String::new(),
                }
            }
            _ => {
                self.write(&marked, &place.schemas);
                self.compiler.signature_at(MODULE)?
            }
        };
        let name = callee.rsplit('.').next().unwrap_or_default();
        let (text, params) = spell(name, &signature);
        let active = call.parameter(&signature);
        Some(Hint {
            shown: CallHint {
                text,
                active: active.and_then(|ix| params.get(ix).cloned()),
                at: call.callee.start,
            },
            callee,
        })
    }

    /// The cells' texts, with `marked` for the active one. All of them parse.
    fn with(&mut self, place: &Place, marked: String) -> Marked {
        let mut marked = Some(marked);
        let texts = place.cells.iter().enumerate().map(|(ix, (id, text))| {
            if ix == place.active {
                return marked.take().unwrap_or_default();
            }
            if self.parsed.get(id) != Some(text) && Cell::parse(text).is_ok() {
                self.parsed.insert(*id, text.clone());
            }
            self.parsed.get(id).cloned().unwrap_or_default()
        });
        Marked {
            texts: texts.collect(),
            active: place.active,
        }
    }

    /// Hands the compiler the definitions, and the statements that the marked cell runs with.
    /// Returns whether the marker is in a statement.
    fn write(&mut self, marked: &Marked, schemas: &Schemas) -> bool {
        let Marked { texts, active } = marked;
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let parsed = texts
            .iter()
            .map(|text| Cell::parse(text).unwrap_or_default());
        let results: BTreeSet<String> = schemas.keys().cloned().collect();
        // As a result, the marker makes the statement it is in one that runs.
        let mut live = results.clone();
        live.insert(MARKER.into());
        let (cells, _) = Cells::new(parsed.collect(), &live);
        let mut module = Module::default();
        cells.write_definitions(&texts, &mut module);
        if !cells.defines("plot") {
            module.push(*active, 0, PLOT);
        }
        let runs = cells.runs(*active);
        if runs {
            let order = cells.order(*active).unwrap_or_else(|_| vec![*active]);
            let mut columns = BTreeMap::new();
            for read in cells.reads(&order, &results).filter_map(Result::ok) {
                let field = schemas[&read.result].field_with_name(&read.column);
                let ty = field.map(|field| convert::annotation(field.data_type()));
                if let Ok(Ok(ty)) = ty {
                    columns.insert(cells::joined(&read.result, &read.column), ty);
                }
            }
            let columns = columns
                .iter()
                .map(|(name, ty)| format!("{name}: Slice[{ty}], "));
            let columns: String = columns.collect();
            let entry = cells::entry(*active);
            module.push(*active, 0, &format!("def {entry}({columns}) -> None:\n"));
            for cell in order {
                cells.write_statements(cell, texts[cell], &results, &mut module);
            }
        }
        self.compiler.set_file(MODULE, module.text);
        runs
    }
}

/// `item` as its cell writes it. `None` if the cell can't.
fn shown(item: Item, active: usize, schemas: &Schemas) -> Option<CompletionItem> {
    let name = match cells::owner(&item.name) {
        None => item.name,
        // A column, or the function that runs the cell.
        Some((name, _)) if schemas.contains_key(name) || *cells::entry(active) == item.name => {
            return None;
        }
        Some((name, cell)) if cell == active.to_string() => name.to_string(),
        Some(_) => return None,
    };
    if name == BEGIN {
        return None;
    }
    let kind = match item.kind {
        Kind::Argument => CompletionKind::Argument,
        Kind::Variable => CompletionKind::Variable,
        Kind::Field => CompletionKind::Field,
        Kind::Method => CompletionKind::Method,
        Kind::Function | Kind::System => CompletionKind::Function,
        Kind::Class => CompletionKind::Type,
        Kind::Constant => CompletionKind::Constant,
        Kind::Keyword => CompletionKind::Keyword,
    };
    let detail = match (&item.signature, item.kind) {
        (Some(signature), Kind::Method | Kind::Function | Kind::System) => signature.to_string(),
        _ => item.detail,
    };
    let mut shown = CompletionItem::new(name, kind, cells::plain(&detail));
    if item.kind == Kind::Argument {
        shown.insert.push('=');
    }
    Some(shown)
}

fn result(name: &str, schema: &arrow::datatypes::Schema) -> CompletionItem {
    let columns: Vec<&str> = schema
        .fields()
        .iter()
        .map(|field| field.name().as_str())
        .collect();
    CompletionItem::new(name, CompletionKind::Table, columns.join(", "))
}

/// The system that `args`, which start with a bracket, name first.
fn system_in(marked: &Marked, args: &str) -> Option<Item> {
    let args = args.trim_start_matches([' ', '(', '\n']);
    let end = args.find([',', ')', ' ', '\n']).unwrap_or(args.len());
    let items = marked.texts.iter().flat_map(|text| lang::definitions(text));
    let mut systems = items.filter(|item| item.kind == Kind::System);
    systems.find(|system| system.name == args[..end])
}

/// What can go in `replay(..)`: a system, then its inputs and parameters by name, with a result
/// for an input.
fn in_replay(marked: &Marked, call: &Call, at: usize, schemas: &Schemas) -> Vec<CompletionItem> {
    let text = &marked.texts[marked.active];
    let show = |item| shown(item, marked.active, schemas);
    if call.index == 0 && call.keyword.is_none() {
        let items = marked.texts.iter().flat_map(|text| lang::definitions(text));
        let systems = items.filter(|item| item.kind == Kind::System);
        return systems.filter_map(show).collect();
    }
    let Some(signature) = system_in(marked, &text[call.callee.end..]).and_then(|it| it.signature)
    else {
        return Vec::new();
    };
    let Some(name) = &call.keyword else {
        // The system was given by place, but isn't one of its own parameters.
        let first = Call {
            index: 0,
            ..call.clone()
        };
        let items = lang::arguments(&signature, &first, &text[..at]);
        return items.into_iter().filter_map(show).collect();
    };
    let param = signature.params.iter().find(|param| param.name == *name);
    let ty = param.map(|param| param.text[name.len()..].trim_start_matches([':', ' ']));
    let ty = ty
        .and_then(|ty| ty.split([' ', '|', '=']).next())
        .unwrap_or_default();
    let mut frames = marked.texts.iter().flat_map(|text| lang::definitions(text));
    if frames.any(|item| item.name == ty && item.detail == "Frame") {
        return schemas
            .iter()
            .map(|(name, schema)| result(name, schema))
            .collect();
    }
    let words = if ty == "bool" {
        &["True", "False"][..]
    } else {
        &[]
    };
    let words = words
        .iter()
        .map(|word| CompletionItem::new(*word, CompletionKind::Keyword, ""));
    words.collect()
}

/// A signature as one line, and where each parameter is in it.
fn spell(name: &str, signature: &Signature) -> (String, Vec<Range<usize>>) {
    let mut text = format!("{name}(");
    let mut places = Vec::new();
    for (ix, param) in signature.params.iter().enumerate() {
        if ix > 0 {
            text.push_str(", ");
        }
        let start = text.len();
        text.push_str(&cells::plain(&param.text));
        places.push(start..text.len());
    }
    text.push(')');
    if !signature.returns.is_empty() {
        text.push_str(" -> ");
        text.push_str(&cells::plain(&signature.returns));
    }
    (text, places)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::datatypes::{DataType, Field, Schema, TimeUnit};

    use super::*;

    const SYSTEM: &str = "
class Rate(Frame):
    omega: Vec3

class Speed(Frame):
    value: f64

@system
def speed(ctx: Ctx, *, rate: Rate, gain: f64 = 1.0, loud: bool = False) -> Speed:
    return Speed(value=gain * norm(rate.omega))

def twice(x: f64) -> f64:
    return x * 2.0
";

    /// The place of `¦`, which is in the last of `cells`.
    fn place(cells: &[&str]) -> Place {
        let last = cells.last().unwrap();
        let time = DataType::Timestamp(TimeUnit::Microsecond, None);
        let fields = vec![
            Field::new("time", time, false),
            Field::new("x", DataType::Float64, true),
            Field::new("note", DataType::Utf8, true),
        ];
        let texts = cells.iter().map(|text| text.replace('¦', ""));
        Place {
            cells: texts.map(|text| (CellId::random(), text)).collect(),
            active: cells.len() - 1,
            cursor: last.find('¦').unwrap(),
            schemas: Schemas::from([("rates".into(), Arc::new(Schema::new(fields)))]),
        }
    }

    fn items(cells: &[&str]) -> Vec<CompletionItem> {
        Completer::default().offer(&place(cells)).items
    }

    fn labels(cells: &[&str]) -> Vec<String> {
        items(cells).into_iter().map(|item| item.label).collect()
    }

    fn detail(cells: &[&str], name: &str) -> Option<String> {
        let mut items = items(cells).into_iter();
        items
            .find(|item| item.label == name)
            .map(|item| item.detail)
    }

    #[test]
    fn a_result_offers_its_columns() {
        for code in [
            "y = rates.¦",
            "plot(rates.ti¦",
            "for v in rates.¦:\n    pass",
        ] {
            assert_eq!(labels(&[code]), ["time", "x", "note"], "{code}");
        }
        assert_eq!(detail(&["y = rates.¦"], "x").unwrap(), "Slice[f64]");
        assert_eq!(detail(&["y = rates.¦"], "note").unwrap(), "Utf8");
    }

    #[test]
    fn a_name_can_be_from_another_cell() {
        let first = "total: f64 = 0.0\nfor v in rates.x:\n    total += v\n_mine = total\n";
        let cells = [SYSTEM, first, "_own = total\nfor w in rates.x:\n    z = ¦"];
        let of = |name| detail(&cells, name);
        assert_eq!(of("total").as_deref(), Some("f64"));
        assert_eq!(of("_own").as_deref(), Some("f64"));
        assert_eq!(of("w").as_deref(), Some("f64"));
        assert_eq!(of("twice").as_deref(), Some("(x: f64) -> f64"));
        assert_eq!(of("rates").as_deref(), Some("time, x, note"));
        assert!(of("plot").is_some() && of("replay").is_some());
        let labels = labels(&cells);
        // Another cell's own, what a cell runs in, and what only a replay takes.
        for hidden in ["_mine", "v", "speed", "_run", "z"] {
            assert!(!labels.iter().any(|label| label == hidden), "{hidden}");
        }
        assert!(!labels.iter().any(|label| label.contains('·')));
    }

    #[test]
    fn definitions_are_completed_too() {
        let cells = [
            SYSTEM,
            "@system\ndef next(ctx: Ctx, *, speed: Speed) -> None:\n    x = speed.¦",
        ];
        assert_eq!(labels(&cells), ["timestamp", "value"]);
        let types = labels(&[SYSTEM, "def f(x: ¦"]);
        assert!(types.iter().any(|ty| ty == "Rate"));
        assert!(!types.iter().any(|ty| ty == "rates" || ty == "replay"));
    }

    #[test]
    fn a_replay_offers_what_it_takes() {
        assert_eq!(labels(&[SYSTEM, "s = replay(¦"]), ["speed"]);
        assert_eq!(
            labels(&[SYSTEM, "s = replay(speed, ¦)"]),
            ["rate", "gain", "loud"]
        );
        assert_eq!(
            labels(&[SYSTEM, "s = replay(speed, rate=rates, ¦"]),
            ["gain", "loud"]
        );
        assert_eq!(labels(&[SYSTEM, "s = replay(speed, rate=¦)"]), ["rates"]);
        assert_eq!(
            labels(&[SYSTEM, "s = replay(speed, loud=¦)"]),
            ["True", "False"]
        );
        assert_eq!(
            labels(&[SYSTEM, "s = replay(speed, gain=¦)"]),
            [] as [&str; 0]
        );
        let rate = &items(&[SYSTEM, "s = replay(speed, r¦"])[0];
        assert_eq!((&*rate.insert, &*rate.detail), ("rate=", "Rate"));
    }

    #[test]
    fn a_cell_that_does_not_parse_is_used_as_it_was() {
        let mut completer = Completer::default();
        let mut at = place(&["def twice(x: f64) -> f64:\n    return x", "y = twi¦"]);
        completer.offer(&at);
        at.cells[0].1.push_str(" * (");
        let items = completer.offer(&at).items;
        assert!(items.iter().any(|item| item.label == "twice"));
    }

    #[test]
    fn a_call_shows_its_parameters() {
        let hint = |cells: &[&str]| {
            let shown = Completer::default().hint(&place(cells))?.shown;
            let active = shown.active.map(|range| shown.text[range].to_string());
            Some((shown.text, active.unwrap_or_default()))
        };
        let shows = |text: &str, active: &str| Some((text.to_string(), active.to_string()));
        assert_eq!(
            hint(&[SYSTEM, "y = twice(2¦"]),
            shows("twice(x: f64) -> f64", "x: f64")
        );
        assert_eq!(
            hint(&["plot(rates.time, rates.x, label=\"a¦"]),
            shows(
                "plot(x: Slice[Timestamp], y: Slice[T], label: str = \"\", chart: str = \"\")",
                "label: str = \"\""
            )
        );
        assert_eq!(
            hint(&[SYSTEM, "s = replay(speed, gain=¦"]),
            shows(
                "replay(system, rate: Rate, gain: f64 = 1.0, loud: bool = False)",
                "gain: f64 = 1.0"
            )
        );
        assert_eq!(hint(&["y = 1.0¦"]), None);
    }
}
