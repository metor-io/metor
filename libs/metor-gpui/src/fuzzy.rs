//! Fuzzy matching for pickers and palettes: a query matches a label when every query character
//! appears in it in order, ignoring case. Matches at word starts and in runs score higher, so
//! `cs` ranks "Change status" above "Comments".

use smallvec::SmallVec;

/// Byte offsets of matched characters; most labels match in a handful.
pub type Positions = SmallVec<[usize; 8]>;

/// A query's match in one label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher is better. Only comparable between matches of the same query.
    pub score: i32,
    /// Byte offsets into the label of each matched character, for highlighting.
    pub positions: Positions,
}

const WORD_START: i32 = 8;
const RUN: i32 = 5;
const FIRST: i32 = 6;
const GAP: i32 = 1;

impl FuzzyMatch {
    /// How `query` matches `label`, or `None` when it doesn't. An empty query matches
    /// everything with score 0.
    ///
    /// Each query character takes the next word start that has it, when one comes before any
    /// later need for it, and otherwise its next occurrence. That keeps the scan linear and
    /// finds the matches people expect from initials.
    pub fn new(query: &str, label: &str) -> Option<Self> {
        let query: Vec<char> = query
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        if query.is_empty() {
            return Some(Self {
                score: 0,
                positions: Positions::new(),
            });
        }
        let chars: Vec<(usize, char, bool)> = {
            let mut prev: Option<char> = None;
            label
                .char_indices()
                .map(|(i, c)| {
                    let start = prev.is_none_or(|p| {
                        !p.is_alphanumeric() || (p.is_lowercase() && c.is_uppercase())
                    });
                    prev = Some(c);
                    (i, c.to_lowercase().next().unwrap_or(c), start)
                })
                .collect()
        };
        let mut positions = Positions::new();
        let mut score = 0;
        let mut at = 0;
        let mut last: Option<usize> = None;
        for (qi, &q) in query.iter().enumerate() {
            let rest = &chars[at..];
            let next = rest.iter().position(|&(_, c, _)| c == q)?;
            // Prefer a word start, unless taking it would leave the rest of the query unmatched.
            let pick = rest
                .iter()
                .enumerate()
                .skip(next)
                .find(|&(k, &(_, c, start))| {
                    c == q && start && Self::fits(&query[qi + 1..], &chars[at + k + 1..])
                })
                .map_or(next, |(k, _)| k);
            let ix = at + pick;
            let (byte, _, start) = chars[ix];
            if start {
                score += WORD_START;
            }
            match last {
                Some(l) if l + 1 == ix => score += RUN,
                Some(l) => score -= GAP * i32::try_from(ix - l - 1).unwrap_or(i32::MAX).min(8),
                None if ix == 0 => score += FIRST,
                None => {}
            }
            score += 1;
            positions.push(byte);
            last = Some(ix);
            at = ix + 1;
        }
        Some(Self { score, positions })
    }

    /// Whether `query` still matches in order within `chars`.
    fn fits(query: &[char], chars: &[(usize, char, bool)]) -> bool {
        let mut it = chars.iter();
        query.iter().all(|q| it.any(|&(_, c, _)| c == *q))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(q: &str, l: &str) -> i32 {
        FuzzyMatch::new(q, l).map_or(i32::MIN, |m| m.score)
    }

    #[test]
    fn matches_in_order_ignoring_case() {
        assert!(FuzzyMatch::new("cs", "Change status").is_some());
        assert!(FuzzyMatch::new("SC", "Change status").is_none());
        assert!(
            FuzzyMatch::new("", "anything")
                .unwrap()
                .positions
                .is_empty()
        );
        let m = FuzzyMatch::new("chst", "Change status").unwrap();
        assert_eq!(m.positions.as_slice(), &[0, 1, 7, 8]);
    }

    #[test]
    fn word_starts_and_runs_rank_higher() {
        assert!(score("cs", "Change status") > score("cs", "Comments"));
        assert!(score("stat", "Status") > score("stat", "Set the start"));
        assert!(score("gi", "Go to issues") > score("gi", "Configure"));
        // A word start that would strand the rest of the query isn't taken.
        let m = FuzzyMatch::new("ab", "a b-a").unwrap();
        assert_eq!(m.positions.as_slice(), &[0, 2]);
    }

    #[test]
    fn positions_are_byte_offsets() {
        let m = FuzzyMatch::new("é", "Café").unwrap();
        assert_eq!(m.positions.as_slice(), &[3]);
    }
}
