//! Syntax highlighting for fenced code, with arborium's tree-sitter grammars (feature
//! `syntax`). Without the feature, nothing is highlighted.
//!
//! A block is highlighted whole, and the result is cached by its language and text, so a
//! document parsed again after an edit elsewhere doesn't parse its code again.

use std::ops::Range;
use std::rc::Rc;

use crate::Token;

/// Spans of one block's code, relative to its start, sorted and disjoint.
pub type Spans = Rc<[(Range<usize>, Token)]>;

impl Token {
    /// The tokens of `code` in `language`, a fence's info string such as `rust` or `sh`.
    /// Empty for a language without a bundled grammar.
    pub fn spans(language: &str, code: &str) -> Spans {
        imp::spans(language, code)
    }

    /// The tokens of each line of `text` in `language`, relative to the line's start, for a
    /// view that draws lines apart, such as a diff.
    ///
    /// The text is highlighted whole, so a line inside a block comment or a multi-line string
    /// is colored as the file has it, and a span across a line break is split at it. Lines end
    /// at `\n`; a `\r` before it belongs to the line. Every line gets an entry, so the result
    /// has one more than `text` has line breaks.
    pub fn lines(language: &str, text: &str) -> Vec<Spans> {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        let end_of = |line: usize| starts.get(line + 1).map_or(text.len(), |next| next - 1);
        let mut lines: Vec<Vec<(Range<usize>, Token)>> = vec![Vec::new(); starts.len()];
        for (range, token) in Self::spans(language, text).iter() {
            let mut line = starts
                .partition_point(|&s| s <= range.start)
                .saturating_sub(1);
            while line < starts.len() && starts[line] < range.end {
                let (start, end) = (starts[line], end_of(line));
                let (s, e) = (range.start.max(start), range.end.min(end));
                if s < e {
                    lines[line].push((s - start..e - start, *token));
                }
                line += 1;
            }
        }
        lines.into_iter().map(Rc::from).collect()
    }

    /// The fence name of the grammar for a file at `path`, from its extension or name, such
    /// as `rust` for `src/lib.rs`. `None` for a file no bundled grammar reads, which draws
    /// plain.
    pub fn language_for_path(path: &str) -> Option<&'static str> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = match name.rsplit_once('.') {
            Some((_, ext)) => ext.to_ascii_lowercase(),
            None => String::new(),
        };
        Some(match (name, ext.as_str()) {
            (_, "rs") => "rust",
            ("Cargo.lock" | "flake.lock", _) => return None,
            (_, "toml") => "toml",
            (_, "json" | "jsonc") => "json",
            (_, "yaml" | "yml") => "yaml",
            (_, "sh" | "bash" | "zsh") => "bash",
            (_, "py" | "pyi") => "python",
            (_, "ts" | "tsx" | "mts" | "cts") => "typescript",
            (_, "js" | "jsx" | "mjs" | "cjs") => "javascript",
            (_, "c" | "h") => "c",
            (_, "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx") => "cpp",
            (_, "nix") => "nix",
            (_, "sql") => "sql",
            (_, "diff" | "patch") => "diff",
            _ => return None,
        })
    }
}

#[cfg(feature = "syntax")]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use arborium_theme::highlights::{ThemeSlot, capture_to_slot};

    use super::{Spans, Token};

    /// How many blocks the cache keeps before it starts again.
    const CACHED: usize = 512;

    thread_local! {
        static HIGHLIGHTER: RefCell<arborium::Highlighter> = RefCell::new(arborium::Highlighter::new());
        static CACHE: RefCell<HashMap<(String, String), Spans>> = RefCell::default();
    }

    pub(super) fn spans(language: &str, code: &str) -> Spans {
        let language = language.to_ascii_lowercase();
        let key = (language, code.to_owned());
        if let Some(spans) = CACHE.with_borrow(|c| c.get(&key).cloned()) {
            return spans;
        }
        let spans = highlight(&key.0, code);
        CACHE.with_borrow_mut(|c| {
            if c.len() >= CACHED {
                c.clear();
            }
            c.insert(key, spans.clone());
        });
        spans
    }

    fn highlight(language: &str, code: &str) -> Spans {
        let Ok(mut raw) = HIGHLIGHTER.with_borrow_mut(|h| h.highlight_spans(language, code)) else {
            return Rc::from([]);
        };
        // Captures nest, as an interpolation inside a string. Wider spans are painted first so
        // narrower ones win, and among equal spans the later pattern wins, as tree-sitter's
        // own highlighter decides.
        raw.sort_by_key(|s| {
            (
                std::cmp::Reverse(s.end.saturating_sub(s.start)),
                s.pattern_index,
            )
        });
        let mut bytes: Vec<Option<Token>> = vec![None; code.len()];
        for span in &raw {
            let (start, end) = (span.start as usize, (span.end as usize).min(code.len()));
            let token = token(&span.capture);
            for b in &mut bytes[start.min(end)..end] {
                *b = token;
            }
        }
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let token = bytes[at];
            let end = at + bytes[at..].iter().take_while(|b| **b == token).count();
            if let Some(token) = token {
                out.push((at..end, token));
            }
            at = end;
        }
        Rc::from(out)
    }

    /// The token a capture name such as `keyword.return` or `string.special` draws as.
    fn token(capture: &str) -> Option<Token> {
        Some(match capture_to_slot(capture) {
            ThemeSlot::Keyword => Token::Keyword,
            ThemeSlot::String | ThemeSlot::Literal => Token::String,
            ThemeSlot::Comment => Token::Comment,
            ThemeSlot::Function | ThemeSlot::Macro | ThemeSlot::Constructor => Token::Function,
            ThemeSlot::Type | ThemeSlot::Namespace | ThemeSlot::Tag => Token::Type,
            ThemeSlot::Number => Token::Number,
            ThemeSlot::Constant | ThemeSlot::Label => Token::Constant,
            ThemeSlot::Operator => Token::Operator,
            ThemeSlot::Punctuation => Token::Punctuation,
            ThemeSlot::DiffAdd => Token::Inserted,
            ThemeSlot::DiffDelete => Token::Deleted,
            _ => return None,
        })
    }
}

#[cfg(not(feature = "syntax"))]
mod imp {
    use std::rc::Rc;

    use super::Spans;

    pub(super) fn spans(_language: &str, _code: &str) -> Spans {
        Rc::from([])
    }
}

#[cfg(all(test, feature = "syntax"))]
mod tests {
    use super::*;

    #[test]
    fn rust_is_tokenized_and_unknown_languages_are_plain() {
        let code = "fn main() { let x = \"hi\"; // done\n}";
        let spans = Token::spans("rust", code);
        let of = |token: Token| -> Vec<&str> {
            spans
                .iter()
                .filter(|(_, t)| *t == token)
                .map(|(r, _)| &code[r.clone()])
                .collect()
        };
        assert!(of(Token::Keyword).contains(&"fn"), "{spans:?}");
        assert!(
            of(Token::String).iter().any(|s| s.contains("hi")),
            "{spans:?}"
        );
        assert!(
            of(Token::Comment).iter().any(|s| s.contains("done")),
            "{spans:?}"
        );
        assert!(
            spans.windows(2).all(|w| w[0].0.end <= w[1].0.start),
            "sorted and disjoint"
        );
        assert!(Token::spans("no-such-language", code).is_empty());
        // Aliases resolve, and the cache answers the second time.
        assert!(!Token::spans("rs", code).is_empty());
        assert!(Rc::ptr_eq(&Token::spans("rust", code), &spans));
    }
}

#[cfg(all(test, feature = "syntax"))]
mod line_tests {
    use super::*;

    #[test]
    fn a_block_comment_is_split_across_its_lines() {
        let code = "let a = 1;\n/* one\ntwo */\nlet b = 2;";
        let lines = Token::lines("rust", code);
        assert_eq!(lines.len(), 4);
        let text: Vec<&str> = code.split('\n').collect();
        for (line, spans) in text.iter().zip(&lines) {
            assert!(
                spans.iter().all(|(r, _)| r.end <= line.len()),
                "{line}: {spans:?}"
            );
        }
        assert!(
            lines[1]
                .iter()
                .any(|(r, t)| *t == Token::Comment && &text[1][r.clone()] == "/* one")
        );
        assert!(
            lines[2]
                .iter()
                .any(|(r, t)| *t == Token::Comment && &text[2][r.clone()] == "two */")
        );
        assert!(lines[3].iter().any(|(_, t)| *t == Token::Keyword));
    }
}

#[cfg(test)]
mod path_tests {
    use crate::Token;

    #[test]
    fn languages_come_from_extensions() {
        assert_eq!(
            Token::language_for_path("crates/ui/src/lib.rs"),
            Some("rust")
        );
        assert_eq!(Token::language_for_path("web/app.TSX"), Some("typescript"));
        assert_eq!(Token::language_for_path("Cargo.toml"), Some("toml"));
        assert_eq!(Token::language_for_path("Cargo.lock"), None);
        assert_eq!(Token::language_for_path("README"), None);
        assert_eq!(Token::language_for_path("docs/notes.md"), None);
    }
}
