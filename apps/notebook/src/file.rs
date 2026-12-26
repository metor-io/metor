//! The file a notebook is stored in: Python with a `# %%` line before each cell.
//!
//! Python cells are plain code. Text, queries and panel settings are strings, so other tools
//! see valid Python. Cells have no ids here: reading a file gives them new ones.
//!
//! ```python
//! # metor notebook 1
//! # range: last 10m
//!
//! # %% sql rates refresh=5
//! """
//! select time, gyro_b from adcs.sensors
//! """
//!
//! # %% panel plot from=rates beside
//! """
//! {}
//! """
//! ```

use std::fmt::Write;

use crate::document::{Cell, Content, Document, Edit};

const HEADER: &str = "# metor notebook ";
const VERSION: &str = "1";
const RANGE: &str = "# range: ";
const MARKER: &str = "# %%";
const QUOTES: &str = "\"\"\"";

pub fn write(document: &Document) -> String {
    let mut out = format!("{HEADER}{VERSION}\n");
    if let Some(range) = document.range() {
        let _ = writeln!(out, "{RANGE}{range}");
    }
    for cell in document.cells() {
        let mut marker = match &cell.content {
            Content::Markdown { .. } => "[markdown]".to_string(),
            Content::Python { .. } => "python".to_string(),
            Content::Sql { name, refresh, .. } => match refresh {
                Some(seconds) => format!("sql {name} refresh={seconds}"),
                None => format!("sql {name}"),
            },
            Content::Panel { widget, source, .. } => match source {
                Some(source) => format!("panel {widget} from={source}"),
                None => format!("panel {widget}"),
            },
        };
        if cell.beside {
            marker.push_str(" beside");
        }
        let _ = write!(out, "\n{MARKER} {marker}\n");
        match &cell.content {
            Content::Python { text } => {
                let _ = writeln!(out, "{}", text.trim_end());
            }
            Content::Markdown { text } | Content::Sql { text, .. } => quote(&mut out, text),
            Content::Panel { config, .. } => quote(&mut out, config),
        }
    }
    out
}

/// Writes `text` as a string on lines of its own.
fn quote(out: &mut String, text: &str) {
    let (prefix, text) = match (text.contains(QUOTES), text.contains('\\')) {
        (true, _) => {
            let escaped = text.replace('\\', r"\\").replace('"', "\\\"");
            ("", escaped)
        }
        (false, true) => ("r", text.to_string()),
        (false, false) => ("", text.to_string()),
    };
    let _ = write!(out, "{prefix}{QUOTES}\n{text}\n{QUOTES}\n");
}

/// Reads what [`write`] wrote. An error names its line.
pub fn read(text: &str) -> Result<Document, String> {
    let mut lines = text.lines().enumerate().peekable();
    let version = lines.next().and_then(|(_, line)| line.strip_prefix(HEADER));
    match version.map(str::trim) {
        Some(VERSION) => {}
        Some(other) => {
            return Err(format!(
                "this notebook is version {other}, and only {VERSION} can be read"
            ));
        }
        None => {
            return Err(format!(
                "line 1: a notebook starts with `{HEADER}{VERSION}`"
            ));
        }
    }
    let mut document = Document::default();
    if let Some((_, line)) = lines.next_if(|(_, line)| line.starts_with(RANGE)) {
        let range = Some(line[RANGE.len()..].trim().to_string());
        document.apply(Edit::SetRange { range });
    }

    let mut after = None;
    // Code before the first marker is a cell too.
    let mut marker = Some((0, " python"));
    while let Some((at, words)) = marker.take() {
        let err = |message: &str| format!("line {}: {message}", at + 1);
        let mut words = words.split_whitespace();
        let kind = words.next().unwrap_or("python");
        let (mut names, mut refresh, mut source, mut beside) = (Vec::new(), None, None, false);
        for word in words {
            match word.split_once('=') {
                Some(("refresh", value)) => {
                    let seconds = value.parse().ok().filter(|seconds| *seconds > 0);
                    refresh = Some(seconds.ok_or_else(|| err("`refresh` is whole seconds"))?);
                }
                Some(("from", value)) => source = Some(value.to_string()),
                None if word == "beside" => beside = true,
                None => names.push(word.to_string()),
                _ => return Err(err(&format!("`{word}` is not a setting"))),
            }
        }
        let name = names.pop();
        if !names.is_empty() {
            return Err(err("a cell has one name"));
        }
        let mut body = String::new();
        if kind == "python" {
            while let Some((_, line)) = lines.next_if(|(_, line)| !line.starts_with(MARKER)) {
                body.push_str(line);
                body.push('\n');
            }
            body = body.trim_matches('\n').to_string();
        } else {
            while lines.next_if(|(_, line)| line.trim().is_empty()).is_some() {}
            let open = lines.next().map(|(_, line)| line.trim_end());
            let raw = match open {
                Some(line) if line == QUOTES => false,
                Some(line) if line.strip_prefix('r') == Some(QUOTES) => true,
                _ => return Err(err(&format!("this cell's text has to be in {QUOTES}"))),
            };
            let mut text = Vec::new();
            loop {
                match lines.next() {
                    Some((_, line)) if line.trim_end() == QUOTES => break,
                    Some((_, line)) => text.push(line),
                    None => return Err(err(&format!("this cell's {QUOTES} is never closed"))),
                }
            }
            body = text.join("\n");
            if !raw {
                body = unescape(&body);
            }
            while lines.next_if(|(_, line)| line.trim().is_empty()).is_some() {}
        }
        let content = match kind {
            "python" => Content::Python { text: body },
            "[markdown]" => Content::Markdown { text: body },
            "sql" => Content::Sql {
                name: name.ok_or_else(|| err("a query needs a name"))?,
                text: body,
                refresh,
            },
            "panel" => Content::Panel {
                widget: name.ok_or_else(|| err("say which panel view this is"))?,
                config: body,
                source,
            },
            other => return Err(err(&format!("there are no `{other}` cells"))),
        };
        let leading = after.is_none() && at == 0;
        if !(leading && content.text().is_some_and(str::is_empty)) {
            let cell = Cell {
                beside,
                ..Cell::new(content)
            };
            let id = cell.id;
            document.apply(Edit::Insert { after, cell });
            after = Some(id);
        }
        if let Some((at, line)) = lines.next() {
            let words = line.strip_prefix(MARKER);
            let words = words.ok_or(format!("line {}: a cell starts with `{MARKER}`", at + 1))?;
            marker = Some((at, words));
        }
    }
    Ok(document)
}

/// Undoes the escapes [`quote`] writes. Any other backslash is itself.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match chars.next_if(|next| c == '\\' && matches!(next, '\\' | '"')) {
            Some(escaped) => out.push(escaped),
            None => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(contents: Vec<Content>) -> Document {
        let mut document = Document::default();
        let mut after = None;
        for (ix, content) in contents.into_iter().enumerate() {
            let cell = Cell {
                beside: ix == 2,
                ..Cell::new(content)
            };
            let id = cell.id;
            document.apply(Edit::Insert { after, cell });
            after = Some(id);
        }
        document
    }

    fn parts(document: &Document) -> Vec<(Content, bool)> {
        let cells = document.cells().iter();
        cells.map(|c| (c.content.clone(), c.beside)).collect()
    }

    #[test]
    fn a_document_survives_its_file() {
        let sql = |name: &str, text: &str, refresh| Content::Sql {
            name: name.into(),
            text: text.into(),
            refresh,
        };
        let mut document = document(vec![
            Content::Markdown {
                text: "# Title\n\n# %% not a cell\n".into(),
            },
            sql("rates", "select 1\nfrom a", Some(5)),
            sql("odd", r#"select '"""', '\d', "x""#, None),
            sql("raw", r"select '\d'", None),
            sql("empty", "", None),
            Content::Python {
                text: "x: i64 = 1\n\n\ny: i64 = 2".into(),
            },
            Content::Panel {
                widget: "plot".into(),
                config: r#"{"a": "b"}"#.into(),
                source: Some("rates".into()),
            },
        ]);
        document.apply(Edit::SetRange {
            range: Some("last 10m".into()),
        });
        let text = write(&document);
        let back = read(&text).unwrap();
        assert_eq!(parts(&back), parts(&document), "{text}");
        assert_eq!(back.range(), Some("last 10m"));
        assert_eq!(write(&back), text);
    }

    #[test]
    fn a_file_edited_by_hand_reads() {
        let text = "# metor notebook 1\n\nx: i64 = 1\n# %%\ny: i64 = 2\n# %% sql a\n\n\"\"\"\nselect 1\n\"\"\"";
        let kinds = parts(&read(text).unwrap());
        assert_eq!(kinds.len(), 3);
        assert_eq!(kinds[0].0.text(), Some("x: i64 = 1"));
        assert_eq!(kinds[2].0.text(), Some("select 1"));
    }

    #[test]
    fn what_cannot_be_read_names_its_line() {
        for (body, said) in [
            ("# %% sql\n\"\"\"\n\"\"\"", "line 2: a query needs a name"),
            ("# %% shell\n\"\"\"\n\"\"\"", "`shell`"),
            ("# %% sql a\nselect 1", "line 2"),
            ("# %% sql a\n\"\"\"\nselect 1", "never closed"),
            ("# %% sql a colour=red\n\"\"\"\n\"\"\"", "`colour=red`"),
            ("# %% sql a\n\"\"\"\n\"\"\"\nstray", "line 5"),
        ] {
            let err = read(&format!("# metor notebook 1\n{body}")).unwrap_err();
            assert!(err.contains(said), "{body}: {err}");
        }
        assert!(
            read("# metor notebook 2\n")
                .unwrap_err()
                .contains("version 2")
        );
        assert!(read("print('hi')").is_err());
    }
}
