//! Writes notebooks and results as text for an agent, no longer than is of use to it.

use std::fmt::Write as _;

use arrow::array::{Array, AsArray};
use arrow::compute::{cast, max, min};
use arrow::datatypes::{DataType, Float64Type};
use metor_notebook_core::document::{CellId, Content};
use metor_notebook_core::guest::{Answer, Desk, Status};
use metor_notebook_core::presence::Doing;
use metor_notebook_core::python;
use metor_notebook_core::sql::Rows;

/// The most characters of one value.
const VALUE: usize = 200;
/// The most characters of a result.
const RESULT: usize = 24_000;
/// The most characters of all cells' texts, unless some are asked for by name.
const TEXTS: usize = 60_000;
/// The fewest digits an id is shown with.
const DIGITS: usize = 6;
/// The most lines that a Python cell printed.
const LINES: usize = 40;

/// All of a cell's id. They have at most 53 bits, and this many digits show the random ones first.
fn whole(id: CellId) -> String {
    format!("{:013x}", id.as_u64()).chars().rev().collect()
}

/// A number of things, such as `1 row`.
pub fn some(count: usize, thing: &str) -> String {
    format!("{count} {thing}{}", if count == 1 { "" } else { "s" })
}

/// How a cell is named to the agent: the first digits of its id, as many as tell it apart.
pub fn id(desk: &Desk, cell: CellId) -> String {
    let own = whole(cell);
    let others = desk
        .document()
        .cells()
        .iter()
        .filter(|other| other.id != cell);
    let shared = others.map(|other| {
        let other = whole(other.id);
        let pairs = own.bytes().zip(other.bytes());
        pairs.take_while(|(a, b)| a == b).count()
    });
    let digits = shared.max().map_or(DIGITS, |shared| DIGITS.max(shared + 1));
    own[..digits.min(own.len())].to_string()
}

/// The cell that the agent calls `name`.
pub fn find(desk: &Desk, name: &str) -> Result<CellId, String> {
    let name = name.trim();
    let range = desk.range();
    if let Some(id) = desk.program(&range).named(name) {
        return Ok(id);
    }
    let cells = desk.document().cells().iter().map(|cell| cell.id);
    let like = |id: &CellId| name.len() >= 4 && whole(*id).starts_with(name);
    let found: Vec<CellId> = cells.filter(like).collect();
    match found[..] {
        [id] => Ok(id),
        [] => Err(format!(
            "There is no cell {name}. It may have been deleted: read the notebook again."
        )),
        _ => Err(format!(
            "Several cells begin with {name}: give more of its id."
        )),
    }
}

fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// What a cell is, in a few words.
pub fn label(desk: &Desk, cell: CellId) -> String {
    let id = id(desk, cell);
    match desk.document().cell(cell).map(|cell| &cell.content) {
        Some(Content::Sql { name, .. }) => format!("{id} sql {name}"),
        Some(Content::Python { .. }) => format!("{id} python"),
        Some(Content::Markdown { .. }) => format!("{id} markdown"),
        Some(Content::Panel { widget, source, .. }) => {
            let kind = if widget == "plot" { "graph" } else { widget };
            match source {
                Some(source) => format!("{id} {kind} of {source}"),
                None => format!("{id} {kind} of live telemetry"),
            }
        }
        None => id,
    }
}

/// How a cell stands, in a few words. `None` for one that doesn't run.
pub fn status(desk: &Desk, cell: CellId) -> Option<String> {
    let content = &desk.document().cell(cell)?.content;
    if !matches!(content, Content::Sql { .. } | Content::Python { .. }) {
        return None;
    }
    let status = desk.status(cell);
    let mut said = match &status {
        Status::Never => "never ran".to_string(),
        Status::Running => "running".to_string(),
        Status::Rows(count, truncated) => {
            format!(
                "{}{}",
                some(*count, "row"),
                if *truncated { ", cut there" } else { "" }
            )
        }
        Status::Failed(why) => format!("ERROR: {}", cut(why, VALUE)),
        Status::Python(plots, wrong) => match wrong.first() {
            Some(why) => format!("ERROR: {}", cut(why, VALUE)),
            None if *plots > 0 => format!("ran, {}", some(*plots, "plot")),
            None => "ran".to_string(),
        },
    };
    let checked = desk.checked(cell).map_or(0, |checked| checked.errors.len());
    if checked > 0 {
        said = "ERROR: it doesn't compile".to_string();
    }
    if desk.is_edited(cell) {
        said.push_str(", edited since and not run");
    } else if !matches!(status, Status::Never | Status::Running) && desk.is_outdated(cell) {
        said.push_str(", OUT OF DATE");
    }
    if let Some(run) = desk.shown_run(cell) {
        let by = desk.peer().name_of(run.by);
        let you = run.by == desk.peer().company.me();
        let _ = write!(said, ", run by {}", if you { "you" } else { &by });
    }
    Some(said)
}

/// A whole notebook, or those of its cells that are asked for.
pub fn notebook(desk: &Desk, only: &[CellId]) -> String {
    let mut out = format!(
        "Notebook {:?}. Time range: {}.\n",
        desk.name(),
        desk.range()
    );
    for person in desk.peer().company.people().iter() {
        let name = desk.peer().name_of(person.me);
        let does = match &person.doing {
            Doing::Typing { cell, .. } => format!("editing {}", id(desk, *cell)),
            Doing::Dragging { .. } => "moving cells".to_string(),
            Doing::Reading(_) | Doing::Away => "here".to_string(),
        };
        let _ = writeln!(out, "{name} is {does}.");
    }
    let document = desk.document();
    if document.cells().is_empty() {
        out.push_str("It has no cells yet.\n");
    }
    let mut left = if only.is_empty() { TEXTS } else { usize::MAX };
    for cell in document.cells() {
        if !only.is_empty() && !only.contains(&cell.id) {
            continue;
        }
        let _ = write!(out, "\n=== {}", label(desk, cell.id));
        if cell.beside {
            out.push_str(" (beside the one before)");
        }
        if let Some(status) = status(desk, cell.id) {
            let _ = write!(out, " [{status}]");
        }
        out.push('\n');
        if let Some(text) = cell.content.text() {
            let size = text.chars().count();
            if size > left {
                let _ = writeln!(
                    out,
                    "(its {size} characters are left out here: ask for this cell in `cells`)"
                );
                continue;
            }
            left -= size;
            out.push_str(text);
            if !text.ends_with('\n') {
                out.push('\n');
            }
        }
    }
    out
}

/// `count` rows from the one at `offset`, as comma-separated values.
pub fn rows(rows: &Rows, offset: usize, count: usize) -> String {
    let more = if rows.truncated { " and more" } else { "" };
    let Some(schema) = rows.schema() else {
        return "0 rows\n".to_string();
    };
    let quoted = |text: &str| match text.contains([',', '"', '\n']) {
        true => format!("\"{}\"", text.replace('"', "\"\"")),
        false => text.to_string(),
    };
    let names = schema.fields().iter();
    let names: Vec<String> = names.map(|field| quoted(field.name())).collect();
    let mut out = String::new();
    let end = rows.count.min(offset.saturating_add(count));
    let mut shown = offset;
    while shown < end && out.len() < RESULT {
        let values = (0..names.len()).map(|column| quoted(&cut(&rows.text(shown, column), VALUE)));
        out.push_str(&values.collect::<Vec<_>>().join(","));
        out.push('\n');
        shown += 1;
    }
    let which = match (offset, shown) {
        _ if offset >= rows.count => "none from there on".to_string(),
        (0, _) if shown == rows.count => "all".to_string(),
        _ => format!("{offset} to {}", shown - 1),
    };
    format!(
        "{}{more}, {which} shown\n{}\n{out}",
        some(rows.count, "row"),
        names.join(",")
    )
}

/// The least and the greatest of every numeric column, for a plot that the agent can't see.
fn extremes(rows: &Rows) -> String {
    let Some(schema) = rows.schema() else {
        return String::new();
    };
    let mut said = Vec::new();
    for (ix, field) in schema.fields().iter().enumerate() {
        if !field.data_type().is_numeric() {
            continue;
        }
        let columns = rows.batches.iter();
        let columns = columns.filter_map(|b| cast(b.column(ix), &DataType::Float64).ok());
        let (mut least, mut greatest) = (f64::INFINITY, f64::NEG_INFINITY);
        for column in columns.filter(|column| column.len() > column.null_count()) {
            let column = column.as_primitive::<Float64Type>();
            least = least.min(min(column).unwrap_or(f64::INFINITY));
            greatest = greatest.max(max(column).unwrap_or(f64::NEG_INFINITY));
        }
        if least <= greatest {
            said.push(format!("{} from {least} to {greatest}", field.name()));
        }
    }
    said.join(", ")
}

fn lines(out: &mut String, lines: &[python::Line]) {
    for line in lines.iter().take(LINES) {
        let _ = writeln!(out, "{:?}: {}", line.level, cut(&line.text, VALUE));
    }
    if lines.len() > LINES {
        let _ = writeln!(out, "({} more lines)", lines.len() - LINES);
    }
}

fn ran(out: &mut String, outcome: &python::Outcome) {
    for (name, done) in &outcome.replays {
        let _ = match &done.rows {
            Ok(rows) => writeln!(
                out,
                "replay {name}: {}; {}",
                some(rows.count, "row"),
                extremes(rows)
            ),
            Err(why) => writeln!(out, "replay {name}: ERROR: {why}"),
        };
        if let Some(why) = &done.stopped {
            let _ = writeln!(out, "replay {name} stopped early: {why}");
        }
        lines(out, &done.lines);
    }
    if let Some(ran) = &outcome.ran {
        for (ix, chart) in ran.charts.iter().enumerate() {
            let name = match chart.name.is_empty() {
                true => (ix + 1).to_string(),
                false => format!("{:?}", chart.name),
            };
            for plot in &chart.plots {
                let _ = writeln!(
                    out,
                    "plot {name}: {}; {}",
                    some(plot.count, "point"),
                    extremes(plot)
                );
            }
        }
        lines(out, &ran.lines);
        for why in &ran.errors {
            let _ = writeln!(out, "ERROR: {}", cut(why, 2000));
        }
    }
}

/// What a cell shows, with at most `count` rows of it.
pub fn answer(desk: &mut Desk, cell: CellId, count: usize) -> String {
    let status = status(desk, cell).unwrap_or_else(|| "it doesn't run".into());
    let mut out = format!("=== {} [{status}]\n", label(desk, cell));
    if let Some(checked) = desk.checked(cell) {
        for error in &checked.errors {
            let _ = writeln!(out, "{}:{}  {}", error.line, error.column, error.message);
        }
        for system in &checked.systems {
            let _ = writeln!(out, "Compiled {system}");
        }
        if let Some(why) = &checked.waiting {
            let _ = writeln!(out, "{why}");
        }
        if !checked.errors.is_empty() {
            return out;
        }
    }
    match desk.answer(cell) {
        Answer::Never => {}
        Answer::Waiting => out.push_str("It isn't there yet: ask for it again later.\n"),
        Answer::Rows(result) => out.push_str(&rows(&result, 0, count)),
        Answer::Failed(why) => {
            let _ = writeln!(out, "{}", cut(&why, 4000));
        }
        Answer::Python(outcome) => ran(&mut out, &outcome),
    }
    out
}
