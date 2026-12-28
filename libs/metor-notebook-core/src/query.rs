//! Turns a cell's query into one the server can run alone.
//!
//! A query can use another cell's result as a table: that cell's query becomes a `WITH`
//! clause. `$start` and `$end` become the ends of the notebook's time range.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{ControlFlow, Range};

use sqlparser::ast::{
    Expr, Ident, ObjectName, Query, Select, SelectItem, SetExpr, Statement, TableFactor, Value,
    VisitMut, VisitorMut, With,
};
use sqlparser::dialect::GenericDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Location;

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

/// The places in `text` that name the result `old`, to name it `new` there. `None` if `text`
/// can't be read, or can't be changed, as when a `with` clause of its own has the new name.
pub fn rename(text: &str, old: &str, new: &str) -> Option<Vec<Range<usize>>> {
    let known = |name: &str| Queries::from([(name.to_string(), String::new())]);
    let mut query = parse(text).ok()?;
    if !uses(text, &known(old)).results.contains(old) {
        return Some(Vec::new());
    }
    let mut places = Places {
        old,
        scopes: Vec::new(),
        found: Vec::new(),
    };
    let _ = query.visit(&mut places);
    let places = places.found.into_iter();
    let mut places = places
        .map(|(start, end)| Some(offset(text, start)?..offset(text, end)?))
        .collect::<Option<Vec<_>>>()?;
    places.sort_by_key(|place| place.start);
    places.dedup();
    let renamed = replaced(text, &places, new);
    let after = uses(&renamed, &known(new)).results.contains(new);
    let left = uses(&renamed, &known(old)).results.contains(old);
    (after && !left).then_some(places)
}

/// `text` with `new` at each of `places`, which are in order.
pub fn replaced(text: &str, places: &[Range<usize>], new: &str) -> String {
    let mut text = text.to_string();
    for place in places.iter().rev() {
        text.replace_range(place.clone(), new);
    }
    text
}

fn offset(text: &str, at: Location) -> Option<usize> {
    let line = usize::try_from(at.line).ok()?.checked_sub(1)?;
    let column = usize::try_from(at.column).ok()?.checked_sub(1)?;
    let start = match line.checked_sub(1) {
        None => 0,
        Some(before) => text.match_indices('\n').nth(before)?.0 + 1,
    };
    let rest = &text[start..];
    let within = rest.char_indices().map(|(at, _)| at).chain([rest.len()]);
    Some(start + within.into_iter().nth(column)?)
}

/// What a name before a dot stands for in one query.
struct Scope {
    /// The names of its `WITH` clauses.
    clauses: Vec<String>,
    /// Whether something it selects from goes by the name, and if so whether that is the
    /// result itself.
    named: Option<bool>,
}

/// Finds where a query names a result.
struct Places<'a> {
    old: &'a str,
    scopes: Vec<Scope>,
    found: Vec<(Location, Location)>,
}

impl Places<'_> {
    fn is_old(&self, ident: &Ident) -> bool {
        match ident.quote_style {
            Some(_) => ident.value == self.old,
            None => ident.value.eq_ignore_ascii_case(self.old),
        }
    }

    fn is_hidden(&self) -> bool {
        let mut clauses = self.scopes.iter().flat_map(|scope| &scope.clauses);
        clauses.any(|name| name == self.old)
    }

    fn found(&mut self, ident: &Ident) {
        self.found.push((ident.span.start, ident.span.end));
    }

    /// Whether `old.` means the result here.
    fn is_result(&self) -> bool {
        let mut named = self.scopes.iter().rev().filter_map(|scope| scope.named);
        named.next().unwrap_or(false)
    }

    fn look(&self, select: &Select) -> Option<bool> {
        let tables = select.from.iter().flat_map(|from| {
            let joined = from.joins.iter().map(|join| &join.relation);
            std::iter::once(&from.relation).chain(joined)
        });
        let named = tables.filter_map(|table| match table {
            TableFactor::Table { name, alias, .. } => match (alias, &name.0[..]) {
                (Some(alias), _) => self.is_old(&alias.name).then_some(false),
                (None, [name]) => self.is_old(name).then(|| !self.is_hidden()),
                _ => None,
            },
            TableFactor::Derived {
                alias: Some(alias), ..
            } => self.is_old(&alias.name).then_some(false),
            _ => None,
        });
        named.into_iter().next()
    }
}

fn selects<'q>(body: &'q SetExpr, found: &mut Vec<&'q Select>) {
    match body {
        SetExpr::Select(select) => found.push(select),
        SetExpr::SetOperation { left, right, .. } => {
            selects(left, found);
            selects(right, found);
        }
        // One in brackets is a query of its own.
        _ => {}
    }
}

impl VisitorMut for Places<'_> {
    type Break = ();

    fn pre_visit_query(&mut self, query: &mut Query) -> ControlFlow<()> {
        self.scopes.push(Scope {
            clauses: clauses(query).collect(),
            named: None,
        });
        let mut all = Vec::new();
        selects(&query.body, &mut all);
        let named = all.iter().filter_map(|select| self.look(select)).next();
        if let Some(scope) = self.scopes.last_mut() {
            scope.named = named;
        }
        if self.is_result() {
            for item in all.iter().flat_map(|select| &select.projection) {
                if let SelectItem::QualifiedWildcard(ObjectName(parts), _) = item
                    && let [part] = &parts[..]
                    && self.is_old(part)
                {
                    self.found(part);
                }
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_query(&mut self, _: &mut Query) -> ControlFlow<()> {
        self.scopes.pop();
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, ObjectName(parts): &mut ObjectName) -> ControlFlow<()> {
        if let [part] = &parts[..]
            && self.is_old(part)
            && !self.is_hidden()
        {
            self.found(part);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<()> {
        if let Expr::CompoundIdentifier(parts) = expr
            && let [first, _, ..] = &parts[..]
            && self.is_old(first)
            && self.is_result()
        {
            self.found(first);
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_is_renamed_where_it_is_meant() {
        let renamed = |text: &str| {
            let places = rename(text, "rates", "gyro")?;
            Some(replaced(text, &places, "gyro"))
        };
        for (text, expected) in [
            ("select * from rates", "select * from gyro"),
            (
                "-- é rates\nselect Rates.x, rates.*,\n 'rates' as rates\nfrom rates join b on rates.x = b.rates",
                "-- é rates\nselect gyro.x, gyro.*,\n 'rates' as rates\nfrom gyro join b on gyro.x = b.rates",
            ),
            (
                "select r.x from \"rates\" r, adcs.rates",
                "select r.x from gyro r, adcs.rates",
            ),
            // The name is something else here.
            (
                "select rates.x, (select max(x) from rates) from b as rates",
                "select rates.x, (select max(x) from gyro) from b as rates",
            ),
            (
                "select x from rates where exists (select 1 from b where b.x = rates.x)",
                "select x from gyro where exists (select 1 from b where b.x = gyro.x)",
            ),
            (
                "with rates as (select 1) select rates.x from rates",
                "with rates as (select 1) select rates.x from rates",
            ),
            ("select rates from b", "select rates from b"),
        ] {
            assert_eq!(renamed(text).as_deref(), Some(expected), "{text}");
        }
        // It would be hidden by the clause.
        assert_eq!(
            renamed("with gyro as (select 1) select * from rates, gyro"),
            None
        );
    }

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
