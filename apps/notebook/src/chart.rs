//! Shows a query's result in a panel plot.
//!
//! Panel plots draw components of the session's database, so a result is written there first,
//! as hidden components. Every run writes new ones, so a notebook stores a plot of a result
//! with an id for each *column* instead, and [`bind`] and [`unbind`] change between the two.

use std::sync::atomic::{AtomicU64, Ordering};

use arrow::array::{Array, AsArray, Float64Array, RecordBatch, UInt64Array};
use arrow::compute::{SortColumn, cast, concat_batches, lexsort_to_indices, take};
use arrow::datatypes::{DataType, Float64Type, Int64Type, TimeUnit};
use metor_db::manifest::SpanSource;
use metor_db::{AtomicTimestampExt, ComponentSchema, DB};
use metor_gpui::Theme;
use metor_panel::views::time_series::time_range::Offset;
use metor_panel::views::time_series::{PlotPanelConfig, TimeRangeBehavior, TraceConfig};
use metor_proto::types::{ComponentId, PrimType, Timestamp};
use metor_proto_wkt::ComponentMetadata;

use crate::sql::Rows;

/// The most lines one plot draws.
const MAX_TRACES: usize = 32;

/// A numeric column's values: `width` a row, row by row.
struct Series {
    width: usize,
    /// Whether the column holds lists, whose lines are named by index.
    list: bool,
    values: Vec<f64>,
}

impl Series {
    /// `None` for a column that isn't numbers or fixed-size lists of them.
    fn read(column: &dyn Array) -> Option<Self> {
        let (width, list, numbers) = match column.data_type() {
            DataType::FixedSizeList(_, width) => {
                let list = column.as_fixed_size_list();
                (*width as usize, true, list.values().clone())
            }
            _ => (1, false, column.slice(0, column.len())),
        };
        let numeric = numbers.data_type().is_numeric() || *numbers.data_type() == DataType::Boolean;
        if width == 0 || !numeric {
            return None;
        }
        let numbers = cast(&numbers, &DataType::Float64).ok()?;
        let numbers: &Float64Array = numbers.as_primitive::<Float64Type>();
        Some(Self {
            width,
            list,
            values: numbers.iter().map(|v| v.unwrap_or(f64::NAN)).collect(),
        })
    }
}

/// The result ordered by its time column, with rows that have no time left out.
pub(crate) fn by_time(rows: &Rows) -> Result<(Vec<Timestamp>, RecordBatch, usize), String> {
    let schema = rows.schema().ok_or("There are no rows to plot.")?;
    let batch = concat_batches(&schema, &rows.batches).map_err(|err| err.to_string())?;
    let time = schema
        .fields()
        .iter()
        .position(|field| matches!(field.data_type(), DataType::Timestamp(..)))
        .ok_or("A plot needs a timestamp column, such as `time`.")?;
    let order = lexsort_to_indices(
        &[SortColumn {
            values: batch.column(time).clone(),
            options: None,
        }],
        None,
    )
    .map_err(|err| err.to_string())?;
    let valid: UInt64Array = order
        .values()
        .iter()
        .filter(|ix| batch.column(time).is_valid(**ix as usize))
        .map(|ix| u64::from(*ix))
        .collect();
    let columns = batch
        .columns()
        .iter()
        .map(|column| take(column, &valid, None))
        .collect::<Result<_, _>>()
        .and_then(|columns| RecordBatch::try_new(schema, columns))
        .map_err(|err| err.to_string())?;
    let micros = cast(
        columns.column(time),
        &DataType::Timestamp(TimeUnit::Microsecond, None),
    )
    .and_then(|times| cast(&times, &DataType::Int64))
    .map_err(|err| err.to_string())?;
    let times = micros
        .as_primitive::<Int64Type>()
        .values()
        .iter()
        .map(|t| Timestamp(*t))
        .collect();
    Ok((times, columns, time))
}

/// A result's numbers in the session's database.
pub struct Published {
    columns: Vec<PublishedColumn>,
    range: TimeRangeBehavior,
}

struct PublishedColumn {
    name: String,
    /// Where this run's values are.
    component: ComponentId,
    width: usize,
    list: bool,
}

impl PublishedColumn {
    /// What a stored plot calls the column, whichever run fills it.
    fn stored(&self) -> ComponentId {
        ComponentId::new(&self.name)
    }

    fn label(&self, element: usize) -> String {
        match self.list {
            true => format!("{}[{element}]", self.name),
            false => self.name.clone(),
        }
    }
}

/// One line a plot of a result can have.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub label: String,
    column: ComponentId,
    element: usize,
}

impl Published {
    /// Every line there is to draw.
    pub fn lines(&self) -> Vec<Line> {
        let of = |column: &PublishedColumn, element| Line {
            label: column.label(element),
            column: column.stored(),
            element,
        };
        let columns = self.columns.iter();
        columns
            .flat_map(|column| (0..column.width).map(move |element| of(column, element)))
            .collect()
    }
}

/// Writes every numeric column of `rows` to `db`, over the first timestamp column. The error
/// says what the result lacks.
pub fn publish(rows: &Rows, db: &DB) -> Result<Published, String> {
    /// Each run gets components of its own: a component's samples can't be replaced.
    static RUNS: AtomicU64 = AtomicU64::new(0);

    let (times, batch, time) = by_time(rows)?;
    let (Some(first), Some(last)) = (times.first(), times.last()) else {
        return Err("There are no rows to plot.".into());
    };
    let schema = batch.schema();
    let run = RUNS.fetch_add(1, Ordering::Relaxed);
    let mut columns = Vec::new();
    for (ix, (field, column)) in schema.fields().iter().zip(batch.columns()).enumerate() {
        if ix == time {
            continue;
        }
        let Some(series) = Series::read(column) else {
            continue;
        };
        let component = store(db, &format!("notebook.{run}.{ix}"), &series, &times)
            .map_err(|err| err.to_string())?;
        columns.push(PublishedColumn {
            name: field.name().clone(),
            component,
            width: series.width,
            list: series.list,
        });
    }
    if columns.is_empty() {
        return Err("A plot needs a column of numbers beside the time.".into());
    }
    Ok(Published {
        columns,
        range: range(*first, *last),
    })
}

fn range(first: Timestamp, last: Timestamp) -> TimeRangeBehavior {
    TimeRangeBehavior {
        start: Offset::Fixed(first),
        // A lone sample still needs a range with some width.
        end: Offset::Fixed(Timestamp(last.0.max(first.0 + 1))),
    }
}

/// A plot's config as the notebook stores it: empty for one that was never drawn.
fn parse(config: &str) -> Result<Option<PlotPanelConfig>, String> {
    if config.is_empty() {
        return Ok(None);
    }
    serde_json::from_str(config)
        .map(Some)
        .map_err(|err| format!("The plot's settings can't be read: {err}"))
}

fn print(config: &PlotPanelConfig) -> Result<String, String> {
    serde_json::to_string(config).map_err(|err| err.to_string())
}

fn trace(line: &Line, ix: usize, theme: &Theme) -> TraceConfig {
    TraceConfig {
        component_id: line.column,
        element_index: line.element,
        color: theme.line_colors[ix % theme.line_colors.len()],
        label: line.label.clone(),
        ..TraceConfig::default()
    }
}

/// The stored config of a new plot: every line there is.
pub fn all_lines(published: &Published, theme: &Theme) -> Result<String, String> {
    let lines = published.lines();
    let traces = lines.iter().take(MAX_TRACES).enumerate();
    print(&PlotPanelConfig {
        traces: traces.map(|(ix, line)| trace(line, ix, theme)).collect(),
        ..PlotPanelConfig::default()
    })
}

/// The config of a plot that draws every line of each of `results`, which are written to `db`.
pub fn figure(results: &[Rows], db: &DB, theme: &Theme) -> Result<String, String> {
    let mut config = PlotPanelConfig::default();
    for rows in results {
        let published = publish(rows, db)?;
        for line in published.lines() {
            let columns = &mut published.columns.iter();
            if let Some(column) = columns.find(|column| column.stored() == line.column) {
                let mut trace = trace(&line, config.traces.len(), theme);
                trace.component_id = column.component;
                config.traces.push(trace);
            }
        }
    }
    config.traces.truncate(MAX_TRACES);
    if let Some((first, last)) = crate::python::span(results) {
        config.x_range = range(first, last).to_string();
    }
    print(&config)
}

/// The config that draws the stored `config` from this run.
pub fn bind(config: &str, published: &Published) -> Result<String, String> {
    let mut config = parse(config)?.unwrap_or_default();
    for trace in &mut config.traces {
        let columns = &mut published.columns.iter();
        if let Some(column) = columns.find(|column| column.stored() == trace.component_id) {
            trace.component_id = column.component;
        }
    }
    config.x_range = published.range.to_string();
    print(&config)
}

/// The config to store for a plot that draws `config` from this run.
pub fn unbind(config: &str, published: &Published) -> Result<String, String> {
    let mut config = parse(config)?.unwrap_or_default();
    for trace in &mut config.traces {
        let columns = &mut published.columns.iter();
        if let Some(column) = columns.find(|column| column.component == trace.component_id) {
            trace.component_id = column.stored();
        }
    }
    // Made from the names of the lines, which each page has its own of.
    config.label = String::new();
    config.x_range = String::new();
    print(&config)
}

fn draws(trace: &TraceConfig, line: &Line) -> bool {
    trace.component_id == line.column && trace.element_index == line.element
}

/// Whether the stored `config` draws `line`.
pub fn has_line(config: &str, line: &Line) -> bool {
    let config = parse(config).ok().flatten().unwrap_or_default();
    config.traces.iter().any(|trace| draws(trace, line))
}

/// The stored `config` with `line` added, or removed if it was there.
pub fn toggle_line(config: &str, line: &Line, theme: &Theme) -> Result<String, String> {
    let mut config = parse(config)?.unwrap_or_default();
    let count = config.traces.len();
    config.traces.retain(|trace| !draws(trace, line));
    if config.traces.len() == count {
        config.traces.push(trace(line, count, theme));
    }
    print(&config)
}

fn store(
    db: &DB,
    name: &str,
    series: &Series,
    times: &[Timestamp],
) -> Result<ComponentId, metor_db::Error> {
    let id = ComponentId::new(name);
    let shape: &[usize] = if series.list { &[series.width] } else { &[] };
    db.insert_component(id, ComponentSchema::new(PrimType::F64, shape))?;
    db.set_component_metadata(
        ComponentMetadata {
            component_id: id,
            name: name.to_string(),
            metadata: Default::default(),
        }
        .with_hidden(),
    )?;
    let bytes: Vec<u8> = series.values.iter().flat_map(|v| v.to_le_bytes()).collect();
    let size = series.width * size_of::<f64>();
    if let Some(component) = db.with_state(|state| state.get_component(id).cloned())
        && let Some(seal) = component.time_series.install_samples(
            size,
            times.iter().copied().zip(bytes.chunks_exact(size)),
            SpanSource::LocalIngest,
        )?
    {
        db.earliest_timestamp.update_min(seal.start_ts);
    }
    // Wakes the views waiting for a component to appear.
    db.vtable_gen.fetch_add(1, Ordering::SeqCst);
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::Source;
    use crate::sql::tests::database;

    fn run(db: &std::sync::Arc<DB>, query: &str) -> Rows {
        futures_lite::future::block_on(Source::Local(db.clone()).run(query.into())).unwrap()
    }

    const RATES: &str = "select time, rate, sqrt(rate[1]) * 2 as twice
                         from adcs order by time desc";

    fn traces(config: &str) -> Vec<(ComponentId, usize)> {
        let config = parse(config).unwrap().unwrap();
        let traces = config.traces.iter();
        traces.map(|t| (t.component_id, t.element_index)).collect()
    }

    #[test]
    fn a_result_becomes_one_line_per_number() {
        let (_dir, db) = database(10);
        let published = publish(&run(&db, RATES), &db).unwrap();
        let labels: Vec<_> = published.lines().into_iter().map(|l| l.label).collect();
        assert_eq!(labels, ["rate[0]", "rate[1]", "twice"]);

        let twice = published.columns[1].component;
        let component = db.with_state(|s| s.get_component(twice).cloned()).unwrap();
        let node = component.time_series.list().iter().next().unwrap();
        let batch = node.as_record_batch("twice", &component.schema);
        let values = batch.column(1).as_primitive::<Float64Type>();
        assert_eq!(
            values.values()[..3],
            [0.0, 2.0, 8f64.sqrt()],
            "ordered by time"
        );
    }

    #[test]
    fn a_stored_plot_draws_from_any_run() {
        let (_dir, db) = database(10);
        let theme = &metor_gpui::DARK;
        let first = publish(&run(&db, RATES), &db).unwrap();
        let second = publish(&run(&db, RATES), &db).unwrap();
        let stored = all_lines(&first, theme).unwrap();
        assert_eq!(traces(&stored)[2], (ComponentId::new("twice"), 0));

        let bound = bind(&stored, &second).unwrap();
        assert_eq!(traces(&bound)[1], (second.columns[0].component, 1));
        assert_eq!(unbind(&bound, &second).unwrap(), stored);

        let line = &first.lines()[0];
        let without = toggle_line(&stored, line, theme).unwrap();
        assert!(has_line(&stored, line) && !has_line(&without, line));
        assert_eq!(traces(&without).len(), 2);
        assert!(has_line(&toggle_line(&without, line, theme).unwrap(), line));
    }

    #[test]
    fn the_range_covers_the_rows() {
        let (_dir, db) = database(10);
        let query = "select * from adcs.rate where time > to_timestamp(3)";
        let bound = bind("", &publish(&run(&db, query), &db).unwrap()).unwrap();
        let range = parse(&bound).unwrap().unwrap().x_range;
        let range: TimeRangeBehavior = range.parse().unwrap();
        let range = range.calculate_range(Timestamp(0), Timestamp(0));
        assert_eq!((range.start.0, range.end.0), (4_000_000, 9_000_000));
    }

    #[test]
    fn what_cannot_be_plotted_says_why() {
        let (_dir, db) = database(3);
        for (query, reason) in [
            ("select 1 as x", "timestamp"),
            ("select time, 'a' as x from adcs.rate", "numbers"),
            ("select * from adcs.rate where false", "no rows"),
        ] {
            let Err(error) = publish(&run(&db, query), &db) else {
                panic!("{query} was published");
            };
            assert!(error.contains(reason), "{query}: {error}");
        }
    }
}
