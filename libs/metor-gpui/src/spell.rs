//! Spell checking of prose in the [`Editor`](crate::Editor).
//!
//! A host turns it on with [`Spelling::set`]. The editor then draws a wavy underline under
//! each misspelled word of prose, leaving code, links, markers and identifier-like words
//! alone, and reports a right-click on one to its [`SpellHandler`]. The words come from the
//! bundled en_US Hunspell dictionary (SCOWL, `assets/dictionaries`), read by `spellbook`
//! (feature `spell`), and a list of technical words it lacks: cspell's software terms, with
//! flight software, aerospace and robotics terms added. Without the feature, every word is
//! spelled right.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::{App, Global, Pixels, Point, Window};

/// Technical words, one per line with en_US affix flags; `#` starts a comment line.
#[cfg(feature = "spell")]
const TECHNICAL: &str = include_str!("../assets/dictionaries/technical.txt");

/// The most suggestions a misspelling offers.
const MAX_SUGGESTIONS: usize = 6;

/// A dictionary, with the words a person added to it.
pub struct Speller {
    #[cfg(feature = "spell")]
    dictionary: spellbook::Dictionary,
    added: HashSet<String>,
}

impl Speller {
    /// The bundled American English dictionary, with technical words.
    pub fn english() -> Self {
        #[cfg(feature = "spell")]
        let dictionary = {
            let mut dictionary = spellbook::Dictionary::new(
                include_str!("../assets/dictionaries/en_US.aff"),
                include_str!("../assets/dictionaries/en_US.dic"),
            )
            .expect("the bundled dictionary parses");
            for entry in Self::technical() {
                // A test checks that every entry parses.
                let _ = dictionary.add(entry);
            }
            dictionary
        };
        Self {
            #[cfg(feature = "spell")]
            dictionary,
            added: HashSet::new(),
        }
    }

    /// The technical words' entries, flags included.
    #[cfg(feature = "spell")]
    fn technical() -> impl Iterator<Item = &'static str> {
        TECHNICAL
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
    }

    /// Whether `word` is spelled right.
    pub fn check(&self, word: &str) -> bool {
        if self.added.contains(word) || self.added.contains(&word.to_lowercase()) {
            return true;
        }
        #[cfg(feature = "spell")]
        return self.dictionary.check(word);
        #[cfg(not(feature = "spell"))]
        true
    }

    /// Words `word` may have meant, best first.
    pub fn suggest(&self, word: &str) -> Vec<String> {
        #[cfg(feature = "spell")]
        {
            let mut out = Vec::new();
            self.dictionary.suggest(word, &mut out);
            out.truncate(MAX_SUGGESTIONS);
            out
        }
        #[cfg(not(feature = "spell"))]
        {
            let _ = (word, MAX_SUGGESTIONS);
            Vec::new()
        }
    }

    /// Accepts `word` from now on. Returns whether it was new.
    pub fn add(&mut self, word: &str) -> bool {
        self.added.insert(word.to_owned())
    }
}

/// Spell checking for every editor in the app, held as a [`Global`].
pub struct Spelling {
    speller: Rc<RefCell<Speller>>,
    enabled: bool,
    /// Bumped whenever what is misspelled may have changed, so editors check again.
    generation: u64,
}

impl Global for Spelling {}

impl Spelling {
    /// Turns spell checking on, accepting exactly `words` besides the dictionary's, or off.
    /// The dictionary is read the first time it is turned on.
    pub fn set<'a>(cx: &mut App, enabled: bool, words: impl IntoIterator<Item = &'a str>) {
        if !enabled && !cx.has_global::<Self>() {
            return;
        }
        let spelling = cx.default_global::<Self>();
        let words: HashSet<String> = words.into_iter().map(str::to_owned).collect();
        let mut speller = spelling.speller.borrow_mut();
        let changed = spelling.enabled != enabled || speller.added != words;
        speller.added = words;
        drop(speller);
        spelling.enabled = enabled;
        if changed {
            spelling.generation += 1;
        }
    }

    /// Accepts `word` from now on.
    pub fn add(cx: &mut App, word: &str) {
        let spelling = cx.default_global::<Self>();
        if spelling.speller.borrow_mut().add(word) {
            spelling.generation += 1;
        }
    }

    /// What an editor checks with now, or `None` while spell checking is off.
    pub(crate) fn current(cx: &App) -> Option<Check> {
        let spelling = cx.try_global::<Self>().filter(|s| s.enabled)?;
        Some(Check {
            speller: spelling.speller.clone(),
            generation: spelling.generation,
        })
    }
}

impl Default for Spelling {
    fn default() -> Self {
        Self {
            speller: Rc::new(RefCell::new(Speller::english())),
            enabled: false,
            generation: 0,
        }
    }
}

/// The speller as one layout checks with: a layout whose generation differs checks again.
#[derive(Clone)]
pub(crate) struct Check {
    pub(crate) speller: Rc<RefCell<Speller>>,
    pub(crate) generation: u64,
}

impl PartialEq for Check {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.speller, &other.speller) && self.generation == other.generation
    }
}

/// A misspelled word a person right-clicked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Misspelling {
    /// The word's bytes in the editor's text.
    pub range: Range<usize>,
    pub word: String,
    /// Words it may have meant, best first.
    pub suggestions: Vec<String>,
}

/// A host's handler for a right-click on a misspelled word, with the click's position in the
/// window: usually a menu of the suggestions.
pub type SpellHandler = Rc<dyn Fn(Misspelling, Point<Pixels>, &mut Window, &mut App)>;

/// The words of `text` to check, as byte ranges. `checkable` says whether a byte is prose:
/// a byte that isn't, such as a marker or inline code, ends a word. A chunk of text between
/// whitespace that looks like an identifier, a path, a number or a URL is skipped whole, as
/// are acronyms, camelCase and single letters.
pub(crate) fn words(text: &str, checkable: impl Fn(usize) -> bool) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut chunk_start = None;
    let bytes = text.as_bytes();
    for (i, c) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        let inside = i < bytes.len() && !c.is_whitespace() && checkable(i);
        match (inside, chunk_start) {
            (true, None) => chunk_start = Some(i),
            (false, Some(start)) => {
                chunk_words(text, start..i, &mut out);
                chunk_start = None;
            }
            _ => {}
        }
    }
    out
}

/// The words of one chunk, unless the chunk is code-like.
fn chunk_words(text: &str, chunk: Range<usize>, out: &mut Vec<Range<usize>>) {
    let s = &text[chunk.clone()];
    if s.contains("::")
        || s.chars()
            .any(|c| c.is_ascii_digit() || "_/\\@#=<>{}|~$%^&*+`".contains(c))
    {
        return;
    }
    // A dot or colon between letters makes a domain, a path or `a::b`.
    let chars: Vec<char> = s.chars().collect();
    if chars
        .windows(3)
        .any(|w| w[0].is_alphabetic() && (w[1] == '.' || w[1] == ':') && w[2].is_alphabetic())
    {
        return;
    }
    let is_word = |c: char| c.is_alphabetic() || c == '\'' || c == '’';
    let mut start = None;
    for (i, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (is_word(c) && i < s.len(), start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                let word = s[from..i].trim_matches(|c| c == '\'' || c == '’');
                let lead = s[from..i].len() - s[from..i].trim_start_matches(['\'', '’']).len();
                let at = chunk.start + from + lead;
                if worth_checking(word) {
                    out.push(at..at + word.len());
                }
                start = None;
            }
            _ => {}
        }
    }
}

/// Whether a word is prose worth checking: two letters or more, and not an acronym or
/// camelCase, which are names more often than words.
fn worth_checking(word: &str) -> bool {
    word.chars().filter(|c| c.is_alphabetic()).count() > 1
        && !word.chars().skip(1).any(char::is_uppercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(text: &str) -> Vec<&str> {
        words(text, |_| true)
            .into_iter()
            .map(|r| &text[r])
            .collect()
    }

    #[test]
    fn prose_words_skip_code_like_chunks() {
        assert_eq!(
            found("Teh quick-brown fox's 'den', isn't it?"),
            ["Teh", "quick", "brown", "fox's", "den", "isn't", "it"]
        );
        assert_eq!(
            found("see example.com, std::fmt, a_b, v2, CIR-0012, @sphw, #12 and /tmp/x"),
            ["see", "and"]
        );
        assert_eq!(
            found("HTTP and camelCase and I"),
            ["and", "and"],
            "acronyms, camelCase, letters"
        );
        assert_eq!(found("e.g. this"), ["this"]);
        let text = "**bold**`code`word";
        let code = text.find('`').unwrap()..text.rfind('`').unwrap() + 1;
        let markers = |i: usize| text.as_bytes()[i] == b'*';
        let got: Vec<&str> = words(text, |i| !code.contains(&i) && !markers(i))
            .into_iter()
            .map(|r| &text[r])
            .collect();
        assert_eq!(got, ["bold", "word"], "markers and code split words");
    }

    #[cfg(feature = "spell")]
    #[test]
    fn every_technical_entry_parses() {
        let mut dictionary = spellbook::Dictionary::new(
            include_str!("../assets/dictionaries/en_US.aff"),
            include_str!("../assets/dictionaries/en_US.dic"),
        )
        .unwrap();
        for entry in Speller::technical() {
            dictionary
                .add(entry)
                .unwrap_or_else(|e| panic!("{entry}: {e}"));
            let word = entry.split('/').next().unwrap();
            assert!(dictionary.check(word), "{word}");
        }
    }

    #[cfg(feature = "spell")]
    #[test]
    fn the_dictionary_checks_and_suggests() {
        let start = std::time::Instant::now();
        let mut speller = Speller::english();
        eprintln!("read the dictionary in {:?}", start.elapsed());
        assert!(speller.check("Hello") && speller.check("isn't") && speller.check("colors"));
        assert!(!speller.check("teh"));
        let start = std::time::Instant::now();
        let suggestions = speller.suggest("teh");
        eprintln!("suggested in {:?}", start.elapsed());
        assert!(suggestions.iter().any(|s| s == "the"), "{suggestions:?}");
        assert!(!speller.check("metor"));
        for word in [
            "config",
            "configs",
            "async",
            "designator",
            "designators",
            "rebased",
            "rebasing",
            "Telemetry",
            "websockets",
            "quaternions",
            "unwrapped",
            "Kubernetes",
        ] {
            assert!(speller.check(word), "{word}");
        }
        assert!(
            !speller.check("rebaseing")
                && !speller.check("configz")
                && !speller.check("kubernetes"),
            "a name keeps its capital"
        );
        assert!(speller.add("metor"));
        assert!(speller.check("metor") && speller.check("Metor"));
    }
}
