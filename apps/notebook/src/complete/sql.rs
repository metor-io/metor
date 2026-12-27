//! Completes SQL cells.
//!
//! A query being typed seldom parses, so this reads its words and brackets: which `select` the
//! cursor is in, what that one selects from, and what can come after the word before.

use std::collections::BTreeMap;
use std::ops::Range;

use metor_gpui::completion::{CallHint, CompletionItem, CompletionKind};

use super::{Hint, Offer};
use crate::sql::{Rows, Source};

/// A column's name and its type.
pub type Columns = Vec<(String, String)>;

/// What a database has.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub tables: BTreeMap<String, Columns>,
    pub functions: BTreeMap<String, Function>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Function {
    /// How to call it, such as `date_trunc(precision, expression)`.
    pub usage: String,
    /// Empty if it depends on the arguments.
    pub returns: String,
}

const TABLES: &str = "select table_name, column_name, data_type from information_schema.columns \
                      where table_schema = 'public' order by table_name, ordinal_position";
const FUNCTIONS: &str = "select routine_name, min(syntax_example), \
                         case when count(distinct data_type) = 1 then min(data_type) else '' end \
                         from information_schema.routines where routine_name <> '' \
                         group by routine_name";

impl Catalog {
    /// Asks a database what it has.
    pub async fn fetch(source: Source) -> Result<Self, String> {
        let mut catalog = Self::default();
        let rows = source.clone().run(TABLES.into()).await?;
        for [table, column, ty] in texts(&rows) {
            let columns = catalog.tables.entry(table).or_default();
            columns.push((column, plain_type(&ty)));
        }
        for [name, usage, returns] in texts(&source.run(FUNCTIONS.into()).await?) {
            let usage = if usage == "null" {
                String::new()
            } else {
                usage
            };
            let returns = plain_type(&returns);
            catalog.functions.insert(name, Function { usage, returns });
        }
        Ok(catalog)
    }
}

fn texts(rows: &Rows) -> impl Iterator<Item = [String; 3]> {
    (0..rows.count).map(|row| [0, 1, 2].map(|column| rows.text(row, column)))
}

/// An Arrow type in fewer words, such as `Float64[3]` for a list of three.
pub fn plain_type(ty: &str) -> String {
    let list = ty
        .strip_prefix("FixedSizeList(")
        .and_then(|ty| ty.strip_suffix(')'));
    if let Some(list) = list
        && let Some((item, len)) = list.rsplit_once(", ")
        && let Some((_, item)) = item.split_once("data_type: ")
    {
        let end = item.find(", nullable").unwrap_or(item.len());
        return format!("{}[{len}]", plain_type(&item[..end]));
    }
    let end = ty.find('(').unwrap_or(ty.len());
    ty[..end].to_string()
}

const STARTS: [&str; 5] = ["select", "with", "explain", "describe", "show"];
const KEYWORDS: [&str; 54] = [
    "select",
    "from",
    "where",
    "group",
    "order",
    "by",
    "having",
    "limit",
    "offset",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "outer",
    "cross",
    "on",
    "using",
    "as",
    "and",
    "or",
    "not",
    "in",
    "is",
    "null",
    "like",
    "ilike",
    "between",
    "exists",
    "case",
    "when",
    "then",
    "else",
    "end",
    "distinct",
    "asc",
    "desc",
    "nulls",
    "first",
    "last",
    "union",
    "all",
    "intersect",
    "except",
    "over",
    "partition",
    "rows",
    "with",
    "interval",
    "cast",
    "true",
    "false",
    "window",
    "explain",
];
const TYPES: [&str; 11] = [
    "bigint",
    "boolean",
    "date",
    "double",
    "float",
    "int",
    "interval",
    "smallint",
    "text",
    "timestamp",
    "varchar",
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Word,
    /// `"a name"`.
    Quoted,
    /// A number or text.
    Literal,
    Symbol(u8),
}

struct Token {
    at: Range<usize>,
    kind: Kind,
    /// The bracket it is in, by index.
    parent: Option<usize>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

/// A query's words and brackets.
struct Query<'a> {
    text: &'a str,
    tokens: Vec<Token>,
}

impl<'a> Query<'a> {
    /// Reads `text`. Also returns the comment or unclosed text that reaches past `cursor`, if
    /// one does.
    fn read(text: &'a str, cursor: usize) -> (Self, bool) {
        let mut tokens: Vec<Token> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut quoted = false;
        let mut at = 0;
        while let Some(c) = text[at..].chars().next() {
            let rest = &text[at..];
            let until = |end: &str, from: usize| {
                let found = rest[from..].find(end);
                (
                    found.map_or(rest.len(), |ix| from + ix + end.len()),
                    found.is_some(),
                )
            };
            let (len, closed, kind) = if rest.starts_with("--") {
                // The end of the line is still in the comment.
                (rest.find('\n').unwrap_or(rest.len()), false, None)
            } else if rest.starts_with("/*") {
                let (len, closed) = until("*/", 2);
                (len, closed, None)
            } else if c == '\'' {
                let (len, closed) = until("'", 1);
                (len, closed, Some(Kind::Literal))
            } else if c == '"' {
                let (len, closed) = until("\"", 1);
                (len, closed, Some(Kind::Quoted))
            } else if is_word(c) {
                let len = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
                if c.is_ascii_digit() {
                    (len, false, Some(Kind::Literal))
                } else {
                    (len, true, Some(Kind::Word))
                }
            } else if c.is_whitespace() || !c.is_ascii() {
                (c.len_utf8(), true, None)
            } else {
                (1, true, Some(Kind::Symbol(c as u8)))
            };
            let inside = at < cursor && (cursor < at + len || (!closed && cursor == at + len));
            quoted |=
                inside && !matches!(kind, Some(Kind::Word | Kind::Symbol(_))) && !c.is_whitespace();
            if let Some(kind) = kind {
                if matches!(kind, Kind::Symbol(b')' | b']')) {
                    open.pop();
                }
                tokens.push(Token {
                    at: at..at + len,
                    kind,
                    parent: open.last().copied(),
                });
                if matches!(kind, Kind::Symbol(b'(' | b'[')) {
                    open.push(tokens.len() - 1);
                }
            }
            at += len;
        }
        (Self { text, tokens }, quoted)
    }

    fn is(&self, ix: usize, symbol: u8) -> bool {
        self.tokens
            .get(ix)
            .is_some_and(|token| token.kind == Kind::Symbol(symbol))
    }

    /// The word at `ix`, in lower case.
    fn word(&self, ix: usize) -> Option<String> {
        let token = self.tokens.get(ix)?;
        (token.kind == Kind::Word).then(|| self.text[token.at.clone()].to_lowercase())
    }

    fn is_any(&self, ix: usize, words: &[&str]) -> bool {
        self.word(ix)
            .is_some_and(|word| words.contains(&word.as_str()))
    }

    /// The name at `ix`, unless it is a keyword.
    fn name(&self, ix: usize) -> Option<String> {
        let token = self.tokens.get(ix)?;
        match token.kind {
            Kind::Quoted => Some(self.text[token.at.clone()].trim_matches('"').to_string()),
            Kind::Word => self
                .word(ix)
                .filter(|word| !KEYWORDS.contains(&word.as_str())),
            _ => None,
        }
    }

    /// Whether there is nothing on either side of the token at `ix`.
    fn touches(&self, ix: usize) -> bool {
        let near = |a: usize, b: usize| match (self.tokens.get(a), self.tokens.get(b)) {
            (Some(a), Some(b)) => a.at.end == b.at.start,
            _ => false,
        };
        ix > 0 && near(ix - 1, ix) && near(ix, ix + 1)
    }

    /// The names joined by dots that start at `ix`, and where they end.
    fn path(&self, ix: usize) -> Option<(String, usize)> {
        let mut path = self.name(ix)?;
        let mut end = ix + 1;
        while self.is(end, b'.')
            && self.touches(end)
            && let Some(name) = self.name(end + 1).or_else(|| self.word(end + 1))
        {
            path.push('.');
            path.push_str(&name);
            end += 2;
        }
        Some((path, end))
    }

    /// What is directly in the bracket `open`, or in none, within the statement around `near`.
    fn level(&self, open: Option<usize>, near: usize) -> Vec<usize> {
        let first = open.map_or(0, |open| open + 1);
        let all = (first..self.tokens.len()).filter(|ix| self.tokens[*ix].parent == open);
        let all: Vec<usize> = all.collect();
        if open.is_some() {
            return all;
        }
        self.around(&all, near, |ix| self.is(ix, b';'))
    }

    /// The part of `level` that has `near`, between tokens that `ends`.
    fn around(&self, level: &[usize], near: usize, ends: impl Fn(usize) -> bool) -> Vec<usize> {
        let split = level.partition_point(|ix| *ix < near);
        let (before, after) = level.split_at(split);
        let start = before
            .iter()
            .rposition(|ix| ends(*ix))
            .map_or(0, |ix| ix + 1);
        let end = after.iter().position(|ix| ends(*ix)).unwrap_or(after.len());
        [&before[start..], &after[..end]].concat()
    }

    fn is_select(&self, level: &[usize]) -> bool {
        level.first().is_some_and(|ix| self.is_any(*ix, &STARTS))
    }

    /// The part of `level` that one `select` is: the one with `near`.
    fn select(&self, level: &[usize], near: usize) -> Vec<usize> {
        let ends = |ix| self.is_any(ix, &["union", "intersect", "except"]);
        self.around(level, near, ends)
    }

    /// The `with` clauses of `level`: each name and its bracket.
    fn clauses(&self, level: &[usize]) -> Vec<(String, usize)> {
        if !level.first().is_some_and(|ix| self.is_any(*ix, &["with"])) {
            return Vec::new();
        }
        let mut clauses = Vec::new();
        let mut name = None;
        for pair in level.windows(2) {
            let (ix, next) = (pair[0], pair[1]);
            if self.is_any(ix, &["with", "recursive"]) || self.is(ix, b',') {
                name = self.name(next).or(name);
            } else if self.is_any(ix, &["as"]) && self.is(next, b'(') {
                clauses.extend(name.take().map(|name| (name, next)));
            } else if self.is_any(ix, &["select"]) {
                break;
            }
        }
        clauses
    }
}

/// One thing a query selects from.
#[derive(Clone, Debug)]
struct From {
    /// The table's name, unless it is a query in brackets.
    table: Option<String>,
    alias: Option<String>,
    columns: Columns,
}

/// What the parts of a query have.
struct Scope<'a> {
    query: &'a Query<'a>,
    catalog: &'a Catalog,
    results: &'a BTreeMap<String, Columns>,
    clauses: Vec<(String, usize)>,
}

impl Scope<'_> {
    fn columns_of(&self, table: &str, depth: usize) -> Columns {
        let clause = self.clauses.iter().rev().find(|(name, _)| name == table);
        if let Some((_, open)) = clause {
            return self.selected(*open, depth);
        }
        let result = self.results.get(table);
        let columns = result.or_else(|| self.catalog.tables.get(table));
        columns.cloned().unwrap_or_default()
    }

    /// What `select` selects from. Also returns whether a table comes next at the token `at`.
    fn from(&self, select: &[usize], at: usize, depth: usize) -> (Vec<From>, bool) {
        let query = self.query;
        let mut found = Vec::new();
        let (mut listing, mut expects, mut next) = (false, false, false);
        let mut ix = 0;
        while ix < select.len() {
            let token = select[ix];
            if token < at {
                next = false;
            }
            ix += 1;
            match query.word(token).as_deref() {
                Some("from") => (listing, expects) = (true, true),
                Some("join") => expects = true,
                Some("where" | "group" | "order" | "having" | "limit" | "window" | "select") => {
                    (listing, expects) = (false, false);
                }
                Some("on" | "using") => expects = false,
                _ if listing && query.is(token, b',') => expects = true,
                _ if expects => {
                    let (table, columns) = if query.is(token, b'(') {
                        (None, self.selected(token, depth))
                    } else if let Some((path, end)) = query.path(token) {
                        while select.get(ix).is_some_and(|token| *token < end) {
                            ix += 1;
                        }
                        (Some(path.clone()), self.columns_of(&path, depth))
                    } else {
                        continue;
                    };
                    // The brackets of a query, or of a function that makes a table.
                    while select
                        .get(ix)
                        .is_some_and(|ix| query.is(*ix, b'(') || query.is(*ix, b')'))
                    {
                        ix += 1;
                    }
                    if select.get(ix).is_some_and(|ix| query.is_any(*ix, &["as"])) {
                        ix += 1;
                    }
                    let alias = select.get(ix).and_then(|ix| query.name(*ix));
                    ix += usize::from(alias.is_some());
                    expects = false;
                    found.push(From {
                        table,
                        alias,
                        columns,
                    });
                }
                _ => {}
            }
            if token < at {
                next = expects;
            }
        }
        (found, next)
    }

    /// The columns that the query in the bracket `open` gives.
    fn selected(&self, open: usize, depth: usize) -> Columns {
        // One can use itself.
        if depth == 0 {
            return Vec::new();
        }
        let query = self.query;
        let level = query.level(Some(open), open);
        let inner = Scope {
            clauses: [self.clauses.clone(), query.clauses(&level)].concat(),
            ..*self
        };
        let select = query.select(&level, open);
        let Some(first) = select.iter().position(|ix| query.is_any(*ix, &["select"])) else {
            return Vec::new();
        };
        let (from, _) = inner.from(&select, 0, depth - 1);
        let list = &select[first + 1..];
        let end = list.iter().position(|ix| query.is_any(*ix, &["from"]));
        let list = &list[..end.unwrap_or(list.len())];
        let mut columns = Columns::new();
        for item in list.split(|ix| query.is(*ix, b',')) {
            let item = match item {
                [first, rest @ ..] if query.is_any(*first, &["distinct", "all"]) => rest,
                item => item,
            };
            let (Some(&first), Some(&last)) = (item.first(), item.last()) else {
                continue;
            };
            let path = query.path(first);
            if query.is(last, b'*') {
                // `*`, or `name.*`.
                let of = path.map(|(path, _)| path);
                let from = from
                    .iter()
                    .filter(|from| of.is_none() || from.is_called(of.as_deref()));
                columns.extend(from.flat_map(|from| from.columns.iter().cloned()));
                continue;
            }
            let Some(name) = query.name(last) else {
                continue;
            };
            // A column on its own keeps its type.
            let end = path.as_ref().map(|(_, end)| *end);
            let source = path.filter(|_| {
                end == Some(last + 1)
                    || end == Some(last)
                    || (end == Some(last - 1) && query.is_any(last - 1, &["as"]))
            });
            let ty = source.and_then(|(path, _)| {
                let column = path.rsplit('.').next()?.to_string();
                let mut all = from.iter().flat_map(|from| &from.columns);
                all.find(|(name, _)| *name == column)
                    .map(|(_, ty)| ty.clone())
            });
            columns.push((name, ty.unwrap_or_default()));
        }
        columns
    }
}

impl From {
    fn is_called(&self, name: Option<&str>) -> bool {
        match &self.alias {
            Some(alias) => Some(alias.as_str()) == name,
            None => self.table.as_deref() == name,
        }
    }
}

/// How deep queries are followed into those they select from.
const DEPTH: usize = 8;

/// Where the word at `cursor` starts.
pub fn word(text: &str, cursor: usize) -> usize {
    text[..cursor].trim_end_matches(is_word).len()
}

/// `name` as a query has to write it.
fn written(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.'))
        && !KEYWORDS.contains(&name);
    if plain {
        name.into()
    } else {
        format!("\"{name}\"")
    }
}

fn column((name, ty): &(String, String)) -> CompletionItem {
    let mut item = CompletionItem::new(name, CompletionKind::Field, ty);
    item.insert = written(name);
    item
}

fn table(name: &str, columns: &Columns) -> CompletionItem {
    let columns: Vec<&str> = columns.iter().map(|(name, _)| name.as_str()).collect();
    let mut item = CompletionItem::new(name, CompletionKind::Table, columns.join(", "));
    item.insert = written(name);
    item
}

fn keywords(words: &[&str]) -> Vec<CompletionItem> {
    let words = words.iter();
    let items = words.map(|word| CompletionItem::new(*word, CompletionKind::Keyword, ""));
    items.collect()
}

/// What can go at `cursor`, given the results that other cells have.
pub fn offer(
    text: &str,
    cursor: usize,
    catalog: &Catalog,
    results: &BTreeMap<String, Columns>,
) -> Offer {
    let start = word(text, cursor);
    let nothing = Offer {
        start,
        items: Vec::new(),
    };
    let (query, quoted) = Query::read(text, cursor);
    if quoted {
        return nothing;
    }
    // The tokens before the word, and those of its path.
    let here = query.tokens.partition_point(|token| token.at.end <= start);
    let mut head = here;
    while head >= 2
        && query.is(head - 1, b'.')
        && matches!(query.tokens[head - 2].kind, Kind::Word | Kind::Quoted)
    {
        head -= 2;
    }
    let of = (head < here).then(|| {
        let names = (head..here - 1).step_by(2);
        let names = names.filter_map(|ix| query.name(ix).or_else(|| query.word(ix)));
        names.collect::<Vec<_>>().join(".")
    });
    if head == here && here > 0 && query.is(here - 1, b'.') {
        return nothing;
    }

    // Every select around the cursor, the innermost first.
    let mut opens = vec![None];
    for (ix, token) in query.tokens[..here].iter().enumerate() {
        match token.kind {
            Kind::Symbol(b'(' | b'[') => opens.push(Some(ix)),
            Kind::Symbol(b')' | b']') if opens.len() > 1 => drop(opens.pop()),
            _ => {}
        }
    }
    let levels = opens.iter().rev();
    let levels: Vec<_> = levels
        .map(|open| (*open, query.level(*open, here)))
        .collect();
    let selects = levels.iter();
    let selects = selects.filter(|(open, level)| open.is_none() || query.is_select(level));
    let clauses = selects.clone().rev();
    let clauses = clauses.flat_map(|(_, level)| query.clauses(level));
    let scope = Scope {
        query: &query,
        catalog,
        results,
        clauses: clauses.collect(),
    };
    let mut from = Vec::new();
    let mut wants_table = false;
    for (open, level) in selects {
        let (found, next) = scope.from(&query.select(level, here), head, DEPTH);
        // Brackets that aren't a query, as after `max`, hold no tables.
        wants_table |= next && opens.last() == Some(open);
        from.extend(found);
    }

    let previous = head.checked_sub(1);
    let after = |words: &[&str]| previous.is_some_and(|ix| query.is_any(ix, words));
    if wants_table || after(&["describe"]) {
        // The whole path is one name.
        let start = query
            .tokens
            .get(head)
            .map_or(start, |token| token.at.start.min(start));
        let clauses = scope
            .clauses
            .iter()
            .map(|(name, open)| (name, scope.selected(*open, DEPTH)));
        let mut tables: BTreeMap<&String, Columns> = clauses.collect();
        for (name, columns) in results.iter().chain(&catalog.tables) {
            tables.entry(name).or_insert_with(|| columns.clone());
        }
        let first = |name: &str| !catalog.tables.contains_key(name);
        let mut items: Vec<_> = tables
            .iter()
            .map(|(name, columns)| table(name, columns))
            .collect();
        // The notebook's own before the server's.
        items.sort_by_key(|item| !first(&item.label));
        return Offer { start, items };
    }
    if let Some(of) = of {
        let mut items: Vec<CompletionItem> = from
            .iter()
            .filter(|from| from.is_called(Some(&of)))
            .flat_map(|from| from.columns.iter().map(column))
            .collect();
        // The rest of a table's name.
        for table in from.iter().filter_map(|from| from.table.as_deref()) {
            if let Some(rest) = table
                .strip_prefix(&of)
                .and_then(|rest| rest.strip_prefix('.'))
            {
                items.push(CompletionItem::new(rest, CompletionKind::Table, ""));
            }
        }
        return Offer { start, items };
    }
    let Some(previous) = previous.filter(|ix| !query.is(*ix, b';')) else {
        return Offer {
            start,
            items: keywords(&STARTS),
        };
    };
    if after(&["as"]) {
        let open = query.tokens[previous].parent;
        let casts =
            open.is_some_and(|open| open > 0 && query.is_any(open - 1, &["cast", "try_cast"]));
        let items = if casts { keywords(&TYPES) } else { Vec::new() };
        return Offer { start, items };
    }
    // The name of a `with` clause.
    let (_, level) = &levels[0];
    let with = level.first().is_some_and(|ix| query.is_any(*ix, &["with"]));
    let started = level
        .iter()
        .any(|ix| *ix < here && query.is_any(*ix, &["select"]));
    if after(&["with", "recursive"]) || (with && !started && query.is(previous, b',')) {
        return nothing;
    }
    if after(&["group", "order", "partition"]) {
        return Offer {
            start,
            items: keywords(&["by"]),
        };
    }
    // After a value comes an operator or the next clause.
    let before_star = previous > 0
        && (query.is_any(previous - 1, &["select", "distinct"])
            || query.is(previous - 1, b',')
            || query.is(previous - 1, b'.')
            || query.is(previous - 1, b'('));
    let ended = match query.tokens[previous].kind {
        Kind::Word => {
            query.name(previous).is_some()
                || after(&["end", "null", "true", "false", "asc", "desc"])
        }
        Kind::Symbol(b'*') => before_star,
        Kind::Symbol(symbol) => matches!(symbol, b')' | b']'),
        _ => true,
    };
    if ended {
        return Offer {
            start,
            items: keywords(&KEYWORDS),
        };
    }

    let mut items: Vec<CompletionItem> = Vec::new();
    let mut add = |item: CompletionItem| {
        if !items.iter().any(|other| other.label == item.label) {
            items.push(item);
        }
    };
    for from in &from {
        from.columns.iter().map(column).for_each(&mut add);
    }
    if from.iter().all(|from| from.columns.is_empty()) {
        // Nothing to select from yet, so whatever there is, with where it is.
        for (name, columns) in results.iter().chain(&catalog.tables) {
            for found in columns {
                let mut item = column(found);
                item.detail = format!("{} in {name}", found.1);
                add(item);
            }
        }
    }
    for from in &from {
        if let Some(name) = from.alias.as_ref().or(from.table.as_ref()) {
            add(table(name, &from.columns));
        }
    }
    for name in ["$start", "$end"] {
        let what = "of the notebook's time range";
        add(CompletionItem::new(name, CompletionKind::Variable, what));
    }
    for (name, function) in &catalog.functions {
        let args = function
            .usage
            .find('(')
            .map_or("", |at| &function.usage[at..]);
        let detail = match function.returns.is_empty() {
            true => args.to_string(),
            false => format!("{args} -> {}", function.returns),
        };
        add(CompletionItem::new(name, CompletionKind::Function, detail));
    }
    items.extend(keywords(&KEYWORDS));
    Offer { start, items }
}

/// How to call the function whose arguments `cursor` is in.
pub fn hint(text: &str, cursor: usize, catalog: &Catalog) -> Option<Hint> {
    let (query, _) = Query::read(text, cursor);
    let before = query.tokens.partition_point(|token| token.at.end <= cursor);
    let mut open: Vec<(usize, usize)> = Vec::new();
    for (ix, token) in query.tokens[..before].iter().enumerate() {
        match token.kind {
            Kind::Symbol(b'(' | b'[') => open.push((ix, 0)),
            Kind::Symbol(b')' | b']') => drop(open.pop()),
            Kind::Symbol(b',') => {
                if let Some((_, commas)) = open.last_mut() {
                    *commas += 1;
                }
            }
            _ => {}
        }
    }
    let calls = open.into_iter().rev();
    let mut calls = calls.filter_map(|(open, index)| {
        let callee = query.word(open.checked_sub(1)?)?;
        let function = catalog.functions.get(&callee)?;
        let at = query.tokens[open - 1].at.start;
        Some((callee, function, at, index))
    });
    let (callee, function, at, index) = calls.next()?;
    let usage = &function.usage;
    let params = parameters(usage);
    let last = params.last().filter(|_| usage.contains("..."));
    let active = params.get(index).or(last).cloned();
    let text = match function.returns.is_empty() {
        true => usage.clone(),
        false => format!("{usage} -> {}", function.returns),
    };
    (!usage.is_empty()).then_some(Hint {
        callee,
        shown: CallHint { text, active, at },
    })
}

/// Where each parameter is in `usage`, such as `ltrim(str[, trim_str])`.
fn parameters(usage: &str) -> Vec<Range<usize>> {
    let (Some(start), Some(end)) = (usage.find('('), usage.rfind(')')) else {
        return Vec::new();
    };
    let mut at = start + 1;
    let parts = usage[at..end.max(at)].split(',').filter_map(|part| {
        let from = at + part.len() - part.trim_start_matches([' ', '[']).len();
        let name = part.trim_matches([' ', '[', ']']);
        at += part.len() + 1;
        (!name.is_empty()).then(|| from..from + name.len())
    });
    parts.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns(columns: &[(&str, &str)]) -> Columns {
        let columns = columns.iter();
        columns
            .map(|(name, ty)| (name.to_string(), ty.to_string()))
            .collect()
    }

    fn catalog() -> Catalog {
        let sensors = columns(&[
            ("time", "Timestamp"),
            ("gyro_b", "Float64[3]"),
            ("Temp", "Float64"),
        ]);
        let bus = columns(&[("time", "Timestamp"), ("voltage", "Float64")]);
        let function = |usage: &str, returns: &str| Function {
            usage: usage.into(),
            returns: returns.into(),
        };
        Catalog {
            tables: BTreeMap::from([("adcs.sensors".into(), sensors), ("power.bus".into(), bus)]),
            functions: BTreeMap::from([
                ("max".into(), function("max(expression)", "")),
                (
                    "concat".into(),
                    function("concat(str[, ..., str_n])", "Utf8"),
                ),
                (
                    "date_trunc".into(),
                    function("date_trunc(precision, expression)", "Timestamp"),
                ),
            ]),
        }
    }

    fn at(text: &str) -> Offer {
        let cursor = text.find('¦').unwrap();
        let results = BTreeMap::from([("rates".into(), columns(&[("x", "Float64")]))]);
        offer(&text.replace('¦', ""), cursor, &catalog(), &results)
    }

    fn labels(text: &str) -> Vec<String> {
        at(text).items.into_iter().map(|item| item.label).collect()
    }

    /// The labels but for functions, keywords and the time range.
    fn names(text: &str) -> Vec<String> {
        let items = at(text).items.into_iter();
        let names =
            items.filter(|item| matches!(item.kind, CompletionKind::Field | CompletionKind::Table));
        names.map(|item| item.label).collect()
    }

    #[test]
    fn tables_come_after_from() {
        let all = ["rates", "adcs.sensors", "power.bus"];
        for text in [
            "select * from ¦",
            "select * from ra¦",
            "select x from rates, ¦",
            "select x from rates join ¦ on true",
            "select x from rates where x in (select max(voltage) from ¦",
            "select 1; select x from ¦",
        ] {
            assert_eq!(labels(text), all, "{text}");
        }
        assert_eq!(
            labels("with a as (select x from rates) select * from ¦")[0],
            "a"
        );
        // A dotted name is replaced whole.
        let dotted = at("select * from adcs.se¦");
        assert_eq!((dotted.start, dotted.items.len()), (14, 3));
    }

    #[test]
    fn columns_are_those_of_the_tables() {
        for (text, expected) in [
            ("select ¦ from rates", vec!["x", "rates"]),
            ("select max(¦) from rates", vec!["x", "rates"]),
            ("select x from rates where max(x, ¦", vec!["x", "rates"]),
            (
                "select 1 from power.bus; select x from rates where max(¦",
                vec!["x", "rates"],
            ),
            ("select x from rates where ¦", vec!["x", "rates"]),
            ("select r.¦ from rates r", vec!["x"]),
            (
                "select r.¦ from rates as r join power.bus b on true",
                vec!["x"],
            ),
            (
                "select b.vo¦ from rates as r join power.bus b on true",
                vec!["time", "voltage"],
            ),
            (
                "select adcs.sensors.¦ from adcs.sensors",
                vec!["time", "gyro_b", "Temp"],
            ),
            ("select adcs.¦ from adcs.sensors", vec!["sensors"]),
            (
                "select ¦ from (select voltage as v, time from power.bus) q",
                vec!["v", "time", "q"],
            ),
            (
                "with a as (select *, max(x) m from rates) select ¦ from a",
                vec!["x", "m", "a"],
            ),
            (
                "with a as (select x from a union all select 1) select ¦ from a",
                vec!["x", "a"],
            ),
            (
                "select x from rates union select ¦ from power.bus",
                vec!["time", "voltage", "power.bus"],
            ),
            (
                "select 1 from rates where x > (select ¦ from power.bus)",
                vec!["time", "voltage", "x", "power.bus", "rates"],
            ),
            ("select x from rates order by ¦", vec!["x", "rates"]),
        ] {
            assert_eq!(names(text), expected, "{text}");
        }
        let items = at("select ¦ from (select time t, gyro_b from adcs.sensors) q").items;
        assert_eq!(
            (&*items[0].detail, &*items[1].detail),
            ("Timestamp", "Float64[3]")
        );
        let items = at("select ¦ from adcs.sensors").items;
        assert_eq!(items[2].insert, "\"Temp\"");
        // Before there is a table, every column says where it is.
        let items = at("select vol¦").items;
        let voltage = items.iter().find(|item| item.label == "voltage").unwrap();
        assert_eq!(voltage.detail, "Float64 in power.bus");
    }

    #[test]
    fn only_what_fits_is_offered() {
        for text in [
            "select 'fr¦om'",
            "select 'fr¦",
            "select x -- fr¦",
            "select /* ¦ */ x",
            "select 12¦",
            "select x as ¦",
            "with ¦",
            "with a as (select 1), ¦",
        ] {
            assert_eq!(labels(text), [] as [&str; 0], "{text}");
        }
        assert_eq!(labels("¦"), STARTS);
        assert_eq!(labels("select x from rates order ¦"), ["by"]);
        assert_eq!(labels("select cast(x as ¦"), TYPES);
        for text in [
            "select x ¦ from rates",
            "select * ¦",
            "select max(x) ¦",
            "select x from rates ¦",
        ] {
            assert_eq!(labels(text), KEYWORDS, "{text}");
        }
        let values = labels("select x * ¦ from rates");
        for name in ["x", "max", "$start", "case"] {
            assert!(values.iter().any(|value| value == name), "{name}");
        }
    }

    #[test]
    fn a_function_shows_its_parameters() {
        let hint = |text: &str| {
            let cursor = text.find('¦').unwrap();
            let shown = hint(&text.replace('¦', ""), cursor, &catalog())?.shown;
            let active = shown.active.map(|range| shown.text[range].to_string());
            Some((shown.text, active.unwrap_or_default(), shown.at))
        };
        let trunc = "date_trunc(precision, expression) -> Timestamp".to_string();
        assert_eq!(
            hint("select date_trunc('min¦"),
            Some((trunc.clone(), "precision".into(), 7))
        );
        assert_eq!(
            hint("select date_trunc('a, b', (x + ¦"),
            Some((trunc, "expression".into(), 7))
        );
        let (_, active, _) = hint("select concat(a, b, c, d¦)").unwrap();
        assert_eq!(active, "str_n");
        assert_eq!(hint("select max(x) ¦"), None);
    }

    #[test]
    fn a_database_says_what_it_has() {
        let (_dir, db) = crate::sql::tests::database(3);
        let catalog = Catalog::fetch(Source::Local(db));
        let catalog = futures_lite::future::block_on(catalog).unwrap();
        let expected = columns(&[("time", "Timestamp"), ("rate", "Float64[2]")]);
        assert_eq!(catalog.tables["adcs"], expected);
        assert!(catalog.tables.contains_key("adcs.rate"));
        assert_eq!(
            catalog.functions["date_trunc"].usage,
            "date_trunc(precision, expression)"
        );
        assert_eq!(catalog.functions["median"].returns, "");
        assert!(catalog.functions.contains_key("count"));
    }
}
