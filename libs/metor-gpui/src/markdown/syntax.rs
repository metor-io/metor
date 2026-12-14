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
        raw.sort_by_key(|s| (std::cmp::Reverse(s.end.saturating_sub(s.start)), s.pattern_index));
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
            spans.iter().filter(|(_, t)| *t == token).map(|(r, _)| &code[r.clone()]).collect()
        };
        assert!(of(Token::Keyword).contains(&"fn"), "{spans:?}");
        assert!(of(Token::String).iter().any(|s| s.contains("hi")), "{spans:?}");
        assert!(of(Token::Comment).iter().any(|s| s.contains("done")), "{spans:?}");
        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start), "sorted and disjoint");
        assert!(Token::spans("no-such-language", code).is_empty());
        // Aliases resolve, and the cache answers the second time.
        assert!(!Token::spans("rs", code).is_empty());
        assert!(Rc::ptr_eq(&Token::spans("rust", code), &spans));
    }
}
