//! The tables SQL sees: one per component, and one per group of components.
//!
//! The table `adcs.sensors` has a column for each component directly under that name, such as
//! `gyro_b` for `adcs.sensors.gyro_b`, and a column `value` if there is a component called
//! exactly `adcs.sensors`. Names need no quotes, however many dots they have.

use std::any::Any;
use std::collections::BTreeMap;
use std::ops::ControlFlow;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, RecordBatch, RecordBatchOptions, TimestampMicrosecondArray, UInt32Array,
    new_null_array,
};
use arrow::compute::take;
use arrow::datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit};
use datafusion::catalog::{Session, TableProvider};
use datafusion::datasource::MemTable;
use datafusion::error::{DataFusionError, Result};
use datafusion::logical_expr::{Expr as LogicalExpr, SortExpr, TableType};
use datafusion::physical_plan::ExecutionPlan;
use datafusion::prelude::{DataFrame, SQLOptions, SessionContext, col};
use datafusion::sql::parser::Statement;
use datafusion::sql::sqlparser::ast::{
    Expr, Ident, ObjectName, Query, SelectItem, SetExpr, VisitMut, VisitorMut,
};

use crate::Component;

const TIME: &str = "time";
const VALUE: &str = "value";
/// The most rows merged into one batch where timestamps differ.
const MERGE_ROWS: usize = 8192;

/// Every table by name.
pub(super) fn tables(
    components: impl IntoIterator<Item = (String, Component)>,
) -> BTreeMap<String, Table> {
    let mut tables: BTreeMap<String, BTreeMap<String, Component>> = BTreeMap::new();
    for (name, component) in components {
        if let Some((group, leaf)) = name.rsplit_once('.') {
            // Every table already has a `time`.
            let leaf = if leaf == TIME { "time_" } else { leaf };
            let columns = tables.entry(group.to_string()).or_default();
            columns.insert(leaf.to_string(), component.clone());
        }
        let columns = tables.entry(name).or_default();
        columns.insert(VALUE.to_string(), component);
    }
    tables
        .into_iter()
        .map(|(name, columns)| (name, Table::new(columns)))
        .collect()
}

/// Components side by side, a row for each timestamp any of them has. A component without a
/// sample there is null.
#[derive(Clone)]
pub(super) struct Table {
    components: Vec<Component>,
    /// `time`, then a field for each component.
    schema: SchemaRef,
}

impl std::fmt::Debug for Table {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Table").field(&self.schema).finish()
    }
}

/// Part of one component's samples: as many times as values.
#[derive(Clone)]
struct Run {
    times: TimestampMicrosecondArray,
    values: ArrayRef,
}

impl Run {
    fn slice(&self, from: usize, len: usize) -> Self {
        Self {
            times: self.times.slice(from, len),
            values: self.values.slice(from, len),
        }
    }
}

impl Table {
    fn new(columns: BTreeMap<String, Component>) -> Self {
        let time = DataType::Timestamp(TimeUnit::Microsecond, None);
        let mut fields = vec![Field::new(TIME, time, false)];
        let mut components = Vec::new();
        for (name, component) in columns {
            let data = component.schema.arrow_type(VALUE);
            fields.push(Field::new(name, data, true));
            components.push(component);
        }
        Self {
            components,
            schema: Arc::new(Schema::new(fields)),
        }
    }

    /// Every row, oldest first, with only the columns in `keep`, which index the schema.
    fn read(&self, keep: &[usize]) -> Result<Vec<RecordBatch>> {
        let schema = Arc::new(self.schema.project(keep)?);
        let mut left: Vec<Vec<Run>> = self
            .components
            .iter()
            .zip(&self.schema.fields()[1..])
            .map(|(component, field)| runs(component, field.data_type()))
            .collect();
        let mut batches = Vec::new();
        loop {
            // The next run of each component that has any left.
            left.iter_mut().for_each(|runs| {
                while runs.last().is_some_and(|run| run.times.is_empty()) {
                    runs.pop();
                }
            });
            let heads: Vec<Option<&Run>> = left.iter().map(|runs| runs.last()).collect();
            if heads.iter().all(Option::is_none) {
                return Ok(batches);
            }
            let (batch, used) = match aligned(&heads) {
                Some(rows) => {
                    let used = vec![rows; heads.len()];
                    let columns = keep.iter().map(|ix| -> ArrayRef {
                        // Every run there starts with the same times.
                        let run = match ix.checked_sub(1) {
                            Some(ix) => heads[ix].map(|run| run.values.slice(0, rows)),
                            None => heads.iter().flatten().next().map(|run| {
                                let times: ArrayRef = Arc::new(run.times.slice(0, rows));
                                times
                            }),
                        };
                        run.unwrap_or_else(|| {
                            new_null_array(self.schema.field(*ix).data_type(), rows)
                        })
                    });
                    let columns = columns.collect();
                    (batch(&schema, columns, rows)?, used)
                }
                None => merge(&heads, &self.schema, keep, &schema)?,
            };
            batches.push(batch);
            for (runs, used) in left.iter_mut().zip(used) {
                if let Some(run) = runs.last_mut() {
                    *run = run.slice(used, run.times.len() - used);
                }
            }
        }
    }
}

/// A batch whose row count is known even without columns, as for `count(*)`.
fn batch(schema: &SchemaRef, columns: Vec<ArrayRef>, rows: usize) -> Result<RecordBatch> {
    let options = RecordBatchOptions::new().with_row_count(Some(rows));
    Ok(RecordBatch::try_new_with_options(
        schema.clone(),
        columns,
        &options,
    )?)
}

/// A component's samples, newest run first.
fn runs(component: &Component, data: &DataType) -> Vec<Run> {
    component
        .time_series
        .list()
        .iter()
        .map(|node| {
            let batch = node.as_record_batch(VALUE, &component.schema);
            let times = batch.column(0).as_any().downcast_ref();
            let times: &TimestampMicrosecondArray = times.expect("times are timestamps");
            debug_assert_eq!(batch.column(1).data_type(), data);
            Run {
                times: times.clone(),
                values: batch.column(1).clone(),
            }
        })
        .collect()
}

/// How many rows every component with samples left starts with at the same timestamps, if that
/// is all of the shortest run. Those need no copy.
fn aligned(heads: &[Option<&Run>]) -> Option<usize> {
    let heads: Vec<&Run> = heads.iter().flatten().copied().collect();
    let rows = heads.iter().map(|run| run.times.len()).min()?;
    let first = &heads[0].times.values()[..rows];
    heads[1..]
        .iter()
        .all(|run| run.times.values()[..rows] == *first)
        .then_some(rows)
}

/// Lines up rows until a run ends, and returns them with how many of each run they used.
/// Equal timestamps within one component stay separate rows.
fn merge(
    heads: &[Option<&Run>],
    all: &SchemaRef,
    keep: &[usize],
    schema: &SchemaRef,
) -> Result<(RecordBatch, Vec<usize>)> {
    let mut used = vec![0; heads.len()];
    let mut times = Vec::new();
    let mut picks: Vec<Vec<Option<u32>>> = vec![Vec::new(); heads.len()];
    let next =
        |ix: usize, used: &[usize]| heads[ix].map(|run| run.times.values().get(used[ix]).copied());
    'rows: while times.len() < MERGE_ROWS {
        let mut earliest = i64::MAX;
        for ix in 0..heads.len() {
            match next(ix, &used) {
                // The run after this one may hold the earliest time.
                Some(None) => break 'rows,
                Some(Some(time)) => earliest = earliest.min(time),
                None => {}
            }
        }
        times.push(earliest);
        for ix in 0..heads.len() {
            let here = next(ix, &used) == Some(Some(earliest));
            picks[ix].push(here.then_some(used[ix] as u32));
            used[ix] += usize::from(here);
        }
    }
    let rows = times.len();
    let times: ArrayRef = Arc::new(TimestampMicrosecondArray::from(times));
    let columns = keep
        .iter()
        .map(|ix| match ix.checked_sub(1) {
            None => Ok(times.clone()),
            Some(ix) => {
                let indices = UInt32Array::from(std::mem::take(&mut picks[ix]));
                Ok(match heads[ix] {
                    Some(run) => take(&run.values, &indices, None)?,
                    None => new_null_array(all.field(ix + 1).data_type(), rows),
                })
            }
        })
        .collect::<Result<_>>()?;
    Ok((batch(schema, columns, rows)?, used))
}

#[async_trait::async_trait]
impl TableProvider for Table {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[LogicalExpr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        let all: Vec<usize> = (0..self.schema.fields().len()).collect();
        let keep = projection.unwrap_or(&all);
        let batches = self.read(keep)?;
        let mut table = MemTable::try_new(Arc::new(self.schema.project(keep)?), vec![batches])?;
        if keep.contains(&0) {
            table = table.with_sort_order(vec![vec![SortExpr::new(col(TIME), true, false)]]);
        }
        table.scan(state, None, filters, limit).await
    }
}

/// Plans `query` in `context`, with dotted names standing for `tables`.
pub(super) async fn plan(
    context: &SessionContext,
    tables: &BTreeMap<String, Table>,
    query: &str,
) -> Result<DataFrame> {
    let state = context.state();
    let mut statement = state.sql_to_statement(query, "generic")?;
    if let Statement::Statement(statement) = &mut statement {
        let _ = statement.visit(&mut Names(tables));
    }
    let plan = state.statement_to_plan(statement).await?;
    // Anyone who can reach the server can ask, so a query only reads: no `COPY` to a file.
    let read_only = SQLOptions::new()
        .with_allow_ddl(false)
        .with_allow_dml(false)
        .with_allow_statements(false);
    read_only.verify_plan(&plan)?;
    context.execute_logical_plan(plan).await
}

/// Rewrites `adcs.sensors` to `"adcs.sensors"`: SQL reads the first as a schema and a table,
/// and refuses more than three parts.
struct Names<'a>(&'a BTreeMap<String, Table>);

impl Names<'_> {
    /// The table that `parts` spell. Case is ignored if nothing matches exactly, as SQL
    /// ignores it for names without quotes.
    fn find(&self, parts: &[Ident]) -> Option<Ident> {
        let words: Vec<&str> = parts.iter().map(|part| part.value.as_str()).collect();
        let name = words.join(".");
        let found = match self.0.contains_key(&name) {
            true => name,
            false => self
                .0
                .keys()
                .find(|k| k.eq_ignore_ascii_case(&name))?
                .clone(),
        };
        Some(Ident::with_quote('"', found))
    }

    fn rewrite(&self, name: &mut ObjectName) {
        if name.0.len() > 1
            && let Some(table) = self.find(&name.0)
        {
            name.0 = vec![table];
        }
    }
}

impl VisitorMut for Names<'_> {
    type Break = ();

    fn pre_visit_relation(&mut self, relation: &mut ObjectName) -> ControlFlow<()> {
        self.rewrite(relation);
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        if let SetExpr::Select(select) = &mut *query.body {
            for item in &mut select.projection {
                if let SelectItem::QualifiedWildcard(name, _) = item {
                    self.rewrite(name);
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        // The longest table name wins, and a column has to follow it.
        if let Expr::CompoundIdentifier(parts) = expr
            && let Some((len, table)) = (2..parts.len())
                .rev()
                .find_map(|len| Some((len, self.find(&parts[..len])?)))
        {
            parts.splice(..len, [table]);
        }
        ControlFlow::Continue(())
    }
}

/// Registers `tables` for `context`.
pub(super) fn register(
    context: &SessionContext,
    tables: &BTreeMap<String, Table>,
) -> Result<(), DataFusionError> {
    use datafusion::sql::TableReference;
    for (name, table) in tables {
        context.register_table(TableReference::bare(name.as_str()), Arc::new(table.clone()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::SpanSource;
    use crate::{ComponentSchema, DB};
    use arrow::util::pretty::pretty_format_batches;
    use metor_proto::types::{ComponentId, PrimType, Timestamp};
    use metor_proto_wkt::ComponentMetadata;

    fn add(db: &DB, name: &str, dim: &[usize], samples: &[(i64, f64)]) {
        let id = ComponentId::new(name);
        db.insert_component(id, ComponentSchema::new(PrimType::F64, dim))
            .unwrap();
        db.set_component_metadata(ComponentMetadata {
            component_id: id,
            name: name.into(),
            metadata: Default::default(),
        })
        .unwrap();
        let width = dim.iter().product::<usize>();
        let samples: Vec<(Timestamp, Vec<u8>)> = samples
            .iter()
            .map(|(time, value)| (Timestamp(*time), value.to_le_bytes().repeat(width)))
            .collect();
        let component = db.with_state(|s| s.get_component(id).cloned()).unwrap();
        // In two nodes, split at a different place for each width.
        let (old, new) = samples.split_at(samples.len().min(width));
        for part in [old, new] {
            let part = part.iter().map(|(time, bytes)| (*time, &bytes[..]));
            component
                .time_series
                .install_samples(width * 8, part, SpanSource::LocalIngest)
                .unwrap();
        }
    }

    /// A component's name, shape and samples.
    type Samples<'a> = (&'a str, &'a [usize], &'a [(i64, f64)]);

    fn database(components: &[Samples]) -> (tempfile::TempDir, DB) {
        let dir = tempfile::tempdir().unwrap();
        let db = DB::create(dir.path().join("db")).unwrap();
        for (name, dim, samples) in components {
            add(&db, name, dim, samples);
        }
        (dir, db)
    }

    async fn query(db: &DB, query: &str) -> Result<String> {
        let batches = db.sql(query).await?.collect().await?;
        Ok(pretty_format_batches(&batches)?.to_string())
    }

    /// The cells of `query`'s result, a line for each row.
    async fn rows(db: &DB, sql: &str) -> Vec<String> {
        let table = query(db, sql)
            .await
            .unwrap_or_else(|err| panic!("{sql}: {err}"));
        let lines = table.lines().filter(|line| line.starts_with('|')).skip(1);
        lines
            .map(|line| {
                let cells: Vec<&str> = line.split('|').map(str::trim).collect();
                cells[1..cells.len() - 1].join(" ")
            })
            .collect()
    }

    const EVEN: &[(i64, f64)] = &[(1, 1.0), (2, 2.0), (3, 3.0), (4, 4.0)];

    #[tokio::test]
    async fn queries_only_read() {
        let (dir, db) = database(&[("rate", &[], &[(1, 1.0)])]);
        let file = dir.path().join("out.csv");
        let path = file.display();
        std::fs::write(dir.path().join("in.csv"), "a\n1\n").unwrap();
        for refused in [
            format!("copy (select * from rate) to '{path}' stored as csv"),
            format!("explain analyze copy (select * from rate) to '{path}' stored as csv"),
            format!(
                "create external table t stored as csv location '{}'",
                dir.path().join("in.csv").display()
            ),
            "create table t as select * from rate".to_string(),
            "insert into rate select * from rate".to_string(),
            "drop table rate".to_string(),
            "set datafusion.execution.batch_size = 1".to_string(),
        ] {
            assert!(query(&db, &refused).await.is_err(), "ran {refused}");
        }
        assert!(!file.exists());
        for allowed in [
            "with r as (select * from rate) select * from r",
            "explain select * from rate",
            "show tables",
        ] {
            query(&db, allowed).await.unwrap();
        }
    }

    #[tokio::test]
    async fn components_of_a_frame_are_columns() {
        let (_dir, db) = database(&[
            ("sat.adcs.sensors.gyro_b", &[3], EVEN),
            ("sat.adcs.sensors.temp", &[], EVEN),
        ]);
        let sql = "select temp, gyro_b[1] from sat.adcs.sensors where temp > 2 order by time";
        assert_eq!(rows(&db, sql).await, ["3.0 3.0", "4.0 4.0"]);
        assert_eq!(
            rows(&db, "select count(*) from sat.adcs.sensors").await,
            ["4"]
        );
        let sql = "select value from sat.adcs.sensors.temp order by time desc limit 1";
        assert_eq!(rows(&db, sql).await, ["4.0"]);
    }

    #[tokio::test]
    async fn samples_that_do_not_line_up_are_null() {
        let (_dir, db) = database(&[
            ("f.a", &[], &[(1, 1.0), (2, 2.0), (2, 2.5), (5, 5.0)]),
            ("f.b", &[2], &[(2, 20.0), (3, 30.0), (5, 50.0)]),
            ("f.c", &[], &[]),
        ]);
        let sql = "select cast(time as bigint), a, b, c from f";
        let expected = [
            "1 1.0  ",
            "2 2.0 [20.0, 20.0] ",
            "2 2.5  ",
            "3  [30.0, 30.0] ",
            "5 5.0 [50.0, 50.0] ",
        ];
        assert_eq!(rows(&db, sql).await, expected);
        assert_eq!(
            rows(
                &db,
                "select b[1] from f where time = to_timestamp_micros(3)"
            )
            .await,
            ["30.0"]
        );
        assert_eq!(rows(&db, "select count(*) from f").await, ["5"]);
    }

    #[tokio::test]
    async fn names_work_wherever_sql_takes_them() {
        let (_dir, db) = database(&[("Sat.imu.rate", &[], EVEN), ("sat.gps.time", &[], EVEN)]);
        for sql in [
            "select sat.imu.rate from sat.imu where time = to_timestamp_micros(1)",
            "select i.rate from Sat.imu i where i.time = to_timestamp_micros(1)",
            "select sat.imu.* from sat.imu limit 1",
            "with r as (select rate from sat.imu) select min(r.rate) from r",
            "select sat.imu.rate from sat.imu join sat.gps on sat.imu.time = sat.gps.time limit 1",
            "select time_ from sat.gps limit 1",
            r#"select value from "Sat.imu.rate" limit 1"#,
            "select (select min(rate) from sat.imu)",
        ] {
            let rows = rows(&db, sql).await;
            assert!(
                rows.len() == 1 && rows[0].ends_with("1.0"),
                "{sql}: {rows:?}"
            );
        }
        let error = query(&db, "select * from sat.nothing").await.unwrap_err();
        assert!(error.to_string().contains("nothing"), "{error}");
        let listed =
            "select table_name from information_schema.tables where table_name = 'sat.gps'";
        assert_eq!(rows(&db, listed).await, ["sat.gps"]);
    }

    #[tokio::test]
    async fn a_component_with_others_under_it_has_both() {
        let (_dir, db) = database(&[("wheel", &[], EVEN), ("wheel.speed", &[], EVEN)]);
        let sql = "select value + speed from wheel order by time limit 2";
        assert_eq!(rows(&db, sql).await, ["2.0", "4.0"]);
    }
}
