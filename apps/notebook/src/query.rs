//! Turns a cell's query into one the server can run alone.
//!
//! A query can use another cell's result as a table: that cell's query becomes a `WITH`
//! clause. `$start` and `$end` become the ends of the notebook's time range.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{ControlFlow, Range};

use sqlparser::ast::{Expr, ObjectName, Query, Statement, Value, VisitMut, VisitorMut, With};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;

/// The queries of a notebook by the name of their result.
pub type Queries = BTreeMap<String, String>;

/// What a query takes from the notebook.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Uses {
    /// Other results, including those used by the ones it names.
    pub results: BTreeSet<String>,
    /// Whether any of them, or the query, has `$start` or `$end`.
    pub range: bool,
}

/// Whether `name` can be a result's: a word SQL and Python both take without quotes.
pub fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// What `text` uses. A query that can't be read uses nothing.
pub fn uses(text: &str, queries: &Queries) -> Uses {
    let mut uses = Uses::default();
    let mut left = vec![text.to_string()];
    while let Some(text) = left.pop() {
        let Ok(mut query) = parse(&text) else {
            continue;
        };
        let found = Scan::run(&mut query, queries, None);
        uses.range |= found.range;
        for name in found.results {
            if uses.results.insert(name.clone()) {
                left.push(queries[&name].clone());
            }
        }
    }
    uses
}

/// `text` with the results it uses spelled out, and `range` in microseconds filled in.
pub fn compose(text: &str, queries: &Queries, range: Option<Range<i64>>) -> Result<String, String> {
    // The server says what is wrong with a query, or runs what isn't a `select`.
    let Ok(mut query) = parse(text) else {
        return Ok(text.to_string());
    };
    let found = Scan::run(&mut query, queries, range.clone());
    if !found.range && found.results.is_empty() {
        return Ok(text.to_string());
    }
    if found.range && range.is_none() {
        return Err("The notebook's time range is empty, so $start and $end have no value.".into());
    }
    // Each result after those it uses.
    let mut order = Vec::new();
    for name in &found.results {
        visit(name, queries, &mut Vec::new(), &mut order)?;
    }
    let mut added = Vec::new();
    for name in order {
        let mut inner = parse(&queries[&name]).map_err(|err| format!("In {name}: {err}"))?;
        let found = Scan::run(&mut inner, queries, range.clone());
        if found.range && range.is_none() {
            return Err(format!(
                "{name} uses the notebook's time range, which is empty."
            ));
        }
        let with = parse(&format!("with {name} as ({inner}) select 1"));
        let with = with.map_err(|err| format!("In {name}: {err}"))?.with;
        added.extend(with.into_iter().flat_map(|with| with.cte_tables));
    }
    match &mut query.with {
        Some(With { cte_tables, .. }) => {
            cte_tables.splice(..0, added);
        }
        with @ None => {
            let empty = parse("with a as (select 1) select 1").map_err(|err| err.to_string())?;
            *with = empty.with.map(|with| With {
                cte_tables: added,
                ..with
            });
            if with.as_ref().is_some_and(|with| with.cte_tables.is_empty()) {
                *with = None;
            }
        }
    }
    Ok(query.to_string())
}

fn visit(
    name: &str,
    queries: &Queries,
    path: &mut Vec<String>,
    order: &mut Vec<String>,
) -> Result<(), String> {
    if path.iter().any(|on| on == name) {
        return Err(format!("{name} uses its own result."));
    }
    if order.iter().any(|done| done == name) {
        return Ok(());
    }
    path.push(name.to_string());
    if let Ok(mut query) = parse(&queries[name]) {
        for inner in Scan::run(&mut query, queries, None).results {
            visit(&inner, queries, path, order)?;
        }
    }
    path.pop();
    order.push(name.to_string());
    Ok(())
}

fn parse(text: &str) -> Result<Query, String> {
    let mut statements =
        Parser::parse_sql(&GenericDialect {}, text).map_err(|err| err.to_string())?;
    match (statements.pop(), statements.is_empty()) {
        (Some(Statement::Query(query)), true) => Ok(*query),
        _ => Err("it has to be one query".into()),
    }
}

/// Finds what one query uses itself, and fills in the range if there is one.
struct Scan<'a> {
    queries: &'a Queries,
    fill: Option<Range<i64>>,
    /// The names of the `WITH` clauses around the current place, which hide results.
    hidden: Vec<String>,
    found: Uses,
}

impl Scan<'_> {
    fn run(query: &mut Query, queries: &Queries, fill: Option<Range<i64>>) -> Uses {
        let mut scan = Scan {
            queries,
            fill,
            hidden: Vec::new(),
            found: Uses::default(),
        };
        let _ = query.visit(&mut scan);
        scan.found
    }
}

fn clauses(query: &Query) -> impl Iterator<Item = String> {
    let with = query.with.iter().flat_map(|with| &with.cte_tables);
    with.map(|cte| cte.alias.name.value.to_lowercase())
}

impl VisitorMut for Scan<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        self.hidden.extend(clauses(query));
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        let left = self.hidden.len() - clauses(query).count();
        self.hidden.truncate(left);
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, ObjectName(parts): &mut ObjectName) -> ControlFlow<()> {
        if let [part] = &parts[..] {
            let name = match part.quote_style {
                Some(_) => part.value.clone(),
                None => part.value.to_lowercase(),
            };
            if self.queries.contains_key(&name) && !self.hidden.contains(&name) {
                self.found.results.insert(name);
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        if let Expr::Value(Value::Placeholder(name)) = expr {
            let time = match name.as_str() {
                "$start" => self.fill.as_ref().map(|range| range.start),
                "$end" => self.fill.as_ref().map(|range| range.end),
                _ => return ControlFlow::Continue(()),
            };
            self.found.range = true;
            if let Some(time) = time {
                let sql = format!("to_timestamp_micros({time})");
                let parser = Parser::new(&GenericDialect {}).try_with_sql(&sql);
                if let Ok(time) = parser.and_then(|mut parser| parser.parse_expr()) {
                    *expr = time;
                }
            }
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queries(all: &[(&str, &str)]) -> Queries {
        all.iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect()
    }

    #[test]
    fn a_result_becomes_a_with_clause_after_what_it_uses() {
        let all = queries(&[
            ("a", "select * from b where time > $start"),
            ("b", "select time, value from x.y"),
        ]);
        let sql = compose("select max(value) from a join b on true", &all, Some(5..9)).unwrap();
        assert_eq!(
            sql,
            "WITH b AS (SELECT time, value FROM x.y), \
             a AS (SELECT * FROM b WHERE time > to_timestamp_micros(5)) \
             SELECT max(value) FROM a JOIN b ON true"
        );
        let uses = uses("select 1 from a", &all);
        assert!(uses.range);
        assert_eq!(uses.results.into_iter().collect::<Vec<_>>(), ["a", "b"]);
    }

    #[test]
    fn a_query_that_uses_nothing_is_left_as_written() {
        let all = queries(&[("a", "select 1")]);
        for text in [
            "select  1 -- a comment",
            "select * from s.a",
            "with a as (select 2) select * from a",
            "selec nonsense",
            "show tables",
        ] {
            assert_eq!(compose(text, &all, None).as_deref(), Ok(text));
            assert_eq!(uses(text, &all), Uses::default(), "{text}");
        }
    }

    #[test]
    fn its_own_with_clauses_come_last() {
        let all = queries(&[("a", "select 1")]);
        let sql = compose("with c as (select * from a) select * from c", &all, None).unwrap();
        assert_eq!(
            sql,
            "WITH a AS (SELECT 1), c AS (SELECT * FROM a) SELECT * FROM c"
        );
    }

    #[test]
    fn a_range_alone_adds_no_with_clause() {
        let text = "select 1 where time between $start and $end";
        let sql = compose(text, &Queries::new(), Some(1..2)).unwrap();
        assert_eq!(
            sql,
            "SELECT 1 WHERE time BETWEEN to_timestamp_micros(1) AND to_timestamp_micros(2)"
        );
        assert!(compose(text, &Queries::new(), None).is_err());
    }

    #[test]
    fn results_that_use_each_other_are_refused() {
        let all = queries(&[("a", "select * from b"), ("b", "select * from a")]);
        let err = compose("select * from a", &all, None).unwrap_err();
        assert!(err.contains("own result"), "{err}");
        assert_eq!(uses("select * from a", &all).results.len(), 2);
    }

    #[test]
    fn names_are_plain_words() {
        assert!(is_name("rates_2") && is_name("_x"));
        assert!(!is_name("") && !is_name("2x") && !is_name("Rates") && !is_name("a.b"));
    }
}
