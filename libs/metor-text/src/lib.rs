//! Text that several people can edit at once: an operation-based CRDT, after the design of Zed's
//! `text` crate.
//!
//! A document is a sequence of fragments in document order, deleted ones included. Each
//! fragment is a byte range of one insertion's text, named by the insertion's [`Lamport`]
//! timestamp, so an anchor (an insertion and an offset into it) keeps meaning the same place
//! however the text around it changes. An insertion goes after its anchor, past any concurrent
//! insertion there with a higher timestamp, which is RGA's rule and orders concurrent typing the
//! same way on every replica. A deletion names the bytes it removes. Undo counts edits: an
//! edit is undone while its count is odd, so undoing and redoing commute with everything else.
//!
//! Offsets are byte offsets into UTF-8 text, always on character boundaries.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Who made an op and when, in Lamport order: `value` first, `replica` breaking ties.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub struct Lamport {
    pub value: u32,
    pub replica: u16,
}

/// The replica of the text a document starts from, and of edits made to it outside the document.
pub const BASE: u16 = 0;
/// The snapshot's replica, carrying unsaved edits into a new epoch.
pub const SNAPSHOT: u16 = 1;
/// The first replica handed to a person.
pub const FIRST_USER: u16 = 2;

/// The newest op seen from each replica. Ops from one replica are applied in order, so this
/// names everything a replica has observed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Version(Vec<(u16, u32)>);

impl Version {
    /// The newest value seen from `replica`, 0 for none.
    pub fn get(&self, replica: u16) -> u32 {
        match self.0.binary_search_by_key(&replica, |(r, _)| *r) {
            Ok(ix) => self.0[ix].1,
            Err(_) => 0,
        }
    }

    /// Records `id` as seen.
    pub fn observe(&mut self, id: Lamport) {
        match self.0.binary_search_by_key(&id.replica, |(r, _)| *r) {
            Ok(ix) => self.0[ix].1 = self.0[ix].1.max(id.value),
            Err(ix) => self.0.insert(ix, (id.replica, id.value)),
        }
    }

    /// Whether `id` has been seen.
    pub fn observed(&self, id: Lamport) -> bool {
        id.value <= self.get(id.replica)
    }

    /// Whether everything `other` has seen, this has too.
    pub fn covers(&self, other: &Version) -> bool {
        other.0.iter().all(|(r, v)| self.get(*r) >= *v)
    }

    /// Everything either has seen.
    pub fn join(&mut self, other: &Version) {
        for (replica, value) in &other.0 {
            self.observe(Lamport {
                value: *value,
                replica: *replica,
            });
        }
    }

    /// The replicas and their newest values, in replica order.
    pub fn iter(&self) -> impl Iterator<Item = (u16, u32)> + '_ {
        self.0.iter().copied()
    }
}

/// Which way an anchor leans when text is inserted exactly where it points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bias {
    /// Stays before text inserted at its spot: the end of the byte before it.
    #[default]
    Left,
    /// Stays after it: the start of the byte after it.
    Right,
}

/// A place in a document that holds while the text around it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Anchor {
    pub insertion: Lamport,
    /// A byte offset into the insertion's text. Leaning left, the place just after the byte
    /// before it; leaning right, the place just before the byte at it.
    pub offset: u32,
    pub bias: Bias,
}

impl Anchor {
    /// The start of the document.
    pub const START: Anchor = Anchor {
        insertion: Lamport {
            value: 0,
            replica: 0,
        },
        offset: 0,
        bias: Bias::Left,
    };
    /// The end of the document.
    pub const END: Anchor = Anchor {
        insertion: Lamport {
            value: u32::MAX,
            replica: u16::MAX,
        },
        offset: 0,
        bias: Bias::Right,
    };
}

/// Bytes `start..end` of an insertion's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub insertion: Lamport,
    pub start: u32,
    pub end: u32,
}

/// One change to a document, as sent between replicas and stored.
///
/// In formats people read, such as JSON, its fields are named and empty ones left out; in others,
/// such as postcard, it is compact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Deletes `deletes` and inserts `text` after `after`, or at the start when `None`. `id`
    /// names both, and `text` becomes the insertion `id`.
    Edit {
        id: Lamport,
        /// What the edit's author had seen. The op waits until a replica has seen as much.
        version: Version,
        deletes: Vec<Span>,
        after: Option<Anchor>,
        text: String,
    },
    /// Sets edits' undo counts: an edit is undone while its highest count is odd.
    Undo {
        id: Lamport,
        version: Version,
        counts: Vec<(Lamport, u32)>,
    },
}

mod wire;

impl Op {
    pub fn id(&self) -> Lamport {
        match self {
            Op::Edit { id, .. } | Op::Undo { id, .. } => *id,
        }
    }

    pub fn version(&self) -> &Version {
        match self {
            Op::Edit { version, .. } | Op::Undo { version, .. } => version,
        }
    }
}

/// A change to the visible text: `range`, in the text as it was, became `text`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub range: Range<usize>,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Fragment {
    insertion: Lamport,
    start: u32,
    end: u32,
    /// The edits that deleted these bytes.
    deletions: Vec<Lamport>,
}

impl Fragment {
    fn len(&self) -> usize {
        (self.end - self.start) as usize
    }
}

/// One of this replica's undoable steps: the edits typed close together.
#[derive(Clone, Debug, Default)]
struct Transaction {
    edits: Vec<Lamport>,
    /// When its last edit was made, in the host's milliseconds.
    at: u64,
}

/// Edits closer together than this undo as one.
pub const GROUP_MS: u64 = 300;

/// A replica of a document.
#[derive(Clone, Debug)]
pub struct Doc {
    replica: u16,
    clock: u32,
    version: Version,
    fragments: Vec<Fragment>,
    insertions: HashMap<Lamport, Arc<str>>,
    /// Each edit's undo counts, with the op that set each.
    undos: HashMap<Lamport, Vec<(Lamport, u32)>>,
    /// Ops waiting for ones they depend on.
    deferred: Vec<Op>,
    text: String,
    undo_stack: Vec<Transaction>,
    redo_stack: Vec<Transaction>,
    /// The next edit starts a new transaction.
    break_group: bool,
}

impl Doc {
    /// An empty document, edited as `replica`.
    pub fn new(replica: u16) -> Self {
        Self {
            replica,
            clock: 0,
            version: Version::default(),
            fragments: Vec::new(),
            insertions: HashMap::new(),
            undos: HashMap::new(),
            deferred: Vec::new(),
            text: String::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            break_group: false,
        }
    }

    pub fn replica(&self) -> u16 {
        self.replica
    }

    /// The visible text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// A hash of the visible text (FNV-1a), the same on every platform, which the server sends
    /// so a client can tell its copy has diverged.
    pub fn hash(&self) -> u64 {
        self.text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
    }

    /// Everything applied so far.
    pub fn version(&self) -> &Version {
        &self.version
    }

    /// Whether ops are waiting for ones they depend on.
    pub fn has_deferred(&self) -> bool {
        !self.deferred.is_empty()
    }

    fn tick(&mut self, replica: u16) -> Lamport {
        self.clock += 1;
        Lamport {
            value: self.clock,
            replica,
        }
    }

    fn undo_count(&self, edit: Lamport, at: Option<&Version>) -> u32 {
        self.undos.get(&edit).map_or(0, |entries| {
            entries
                .iter()
                .filter(|(undo, _)| at.is_none_or(|v| v.observed(*undo)))
                .map(|(_, count)| *count)
                .max()
                .unwrap_or(0)
        })
    }

    fn undone(&self, edit: Lamport, at: Option<&Version>) -> bool {
        self.undo_count(edit, at) % 2 == 1
    }

    fn visible(&self, f: &Fragment, at: Option<&Version>) -> bool {
        at.is_none_or(|v| v.observed(f.insertion))
            && !self.undone(f.insertion, at)
            && f.deletions
                .iter()
                .filter(|d| at.is_none_or(|v| v.observed(**d)))
                .all(|d| self.undone(*d, at))
    }

    fn bytes(&self, f: &Fragment) -> &str {
        &self.insertions[&f.insertion][f.start as usize..f.end as usize]
    }

    /// The text as it was at `version`: what had been observed then, with the undos seen then.
    pub fn text_at(&self, version: &Version) -> String {
        self.fragments
            .iter()
            .filter(|f| self.visible(f, Some(version)))
            .map(|f| self.bytes(f))
            .collect()
    }

    fn refresh(&mut self) {
        self.text = self
            .fragments
            .iter()
            .filter(|f| self.visible(f, None))
            .map(|f| self.bytes(f))
            .collect();
    }

    /// Splits fragments so one ends at `offset` of `insertion`, and returns the index of the
    /// fragment that ends there, or `None` when nothing of the insertion ends there.
    fn split(&mut self, insertion: Lamport, offset: u32) -> Option<usize> {
        let ix = self
            .fragments
            .iter()
            .position(|f| f.insertion == insertion && f.start < offset && offset <= f.end)?;
        let f = &self.fragments[ix];
        if f.end > offset {
            let tail = Fragment {
                insertion,
                start: offset,
                end: f.end,
                deletions: f.deletions.clone(),
            };
            self.fragments[ix].end = offset;
            self.fragments.insert(ix + 1, tail);
        }
        Some(ix)
    }

    /// Splits fragments at both ends of `span`, so it is covered by whole fragments.
    fn isolate(&mut self, span: Span) {
        if span.start > 0 {
            self.split(span.insertion, span.start);
        }
        self.split(span.insertion, span.end);
    }

    /// Resolves visible `range` at `at` (everything when `None`) into the spans it covers and
    /// the anchor just before it.
    fn resolve(&self, range: Range<usize>, at: Option<&Version>) -> (Vec<Span>, Option<Anchor>) {
        let mut spans = Vec::new();
        let mut after = None;
        let mut offset = 0;
        for f in &self.fragments {
            if !self.visible(f, at) {
                continue;
            }
            let len = f.len();
            let (start, end) = (offset, offset + len);
            if start < range.start && range.start <= end {
                after = Some(Anchor {
                    insertion: f.insertion,
                    offset: f.start + (range.start - start) as u32,
                    bias: Bias::Left,
                });
            }
            let from = range.start.max(start);
            let to = range.end.min(end);
            if from < to {
                spans.push(Span {
                    insertion: f.insertion,
                    start: f.start + (from - start) as u32,
                    end: f.start + (to - start) as u32,
                });
            }
            offset = end;
            if offset >= range.end && (range.start == 0 || after.is_some()) {
                break;
            }
        }
        (spans, after)
    }

    /// Makes `edits` as this replica, each in the text left by the ones before, and returns
    /// their ops to send. `now` is the host's clock in milliseconds, which groups edits into
    /// undo steps.
    pub fn edit(&mut self, edits: &[(Range<usize>, &str)], now: u64) -> Vec<Op> {
        let mut ops = Vec::new();
        for (range, text) in edits {
            if range.is_empty() && text.is_empty() {
                continue;
            }
            let (deletes, after) = self.resolve(range.clone(), None);
            let version = self.version.clone();
            let id = self.tick(self.replica);
            let op = Op::Edit {
                id,
                version,
                deletes,
                after,
                text: text.to_string(),
            };
            self.integrate(&op);
            ops.push(op);
            let group = !self.break_group
                && self
                    .undo_stack
                    .last()
                    .is_some_and(|t| now.saturating_sub(t.at) < GROUP_MS);
            match self.undo_stack.last_mut() {
                Some(t) if group => {
                    t.edits.push(id);
                    t.at = now;
                }
                _ => self.undo_stack.push(Transaction {
                    edits: vec![id],
                    at: now,
                }),
            }
            self.break_group = false;
            self.redo_stack.clear();
        }
        self.refresh();
        ops
    }

    /// Makes `edits` as `replica` against the text at `at`, concurrent with everything else:
    /// how an edit made outside joins the document. Each edit is in the text at
    /// `at` with the ones before it applied. Returns the ops, in order.
    pub fn edit_as(
        &mut self,
        replica: u16,
        at: &Version,
        edits: &[(Range<usize>, &str)],
    ) -> Vec<Op> {
        let mut version = at.clone();
        let latest = self.version.get(replica);
        if latest > 0 {
            version.observe(Lamport {
                value: latest,
                replica,
            });
        }
        let mut ops = Vec::new();
        for (range, text) in edits {
            if range.is_empty() && text.is_empty() {
                continue;
            }
            let (deletes, after) = self.resolve(range.clone(), Some(&version));
            let id = self.tick(replica);
            let op = Op::Edit {
                id,
                version: version.clone(),
                deletes,
                after,
                text: text.to_string(),
            };
            self.integrate(&op);
            version.observe(id);
            ops.push(op);
        }
        self.refresh();
        ops
    }

    /// The version `edit_as` leaves when its ops are made at `at`: `at` with them observed.
    pub fn version_after(at: &Version, ops: &[Op]) -> Version {
        let mut version = at.clone();
        for op in ops {
            version.observe(op.id());
        }
        version
    }

    /// Applies an op from another replica, and returns how the visible text changed. An op that
    /// depends on ones not yet seen waits for them, and one already seen is skipped.
    pub fn apply(&mut self, op: Op) -> Vec<Change> {
        self.apply_all(std::iter::once(op))
    }

    /// Applies several ops, as [`apply`](Self::apply) does, with one refresh.
    pub fn apply_all(&mut self, ops: impl IntoIterator<Item = Op>) -> Vec<Change> {
        let before = self.text.clone();
        let mut changed = false;
        for op in ops {
            if self.version.observed(op.id()) {
                continue;
            }
            if !self.version.covers(op.version()) {
                self.deferred.push(op);
                continue;
            }
            self.integrate(&op);
            changed = true;
            changed |= self.flush_deferred();
        }
        if !changed {
            return Vec::new();
        }
        self.refresh();
        Change::between(&before, &self.text)
    }

    /// Applies deferred ops that can now go, until none can.
    fn flush_deferred(&mut self) -> bool {
        let mut any = false;
        loop {
            let ready = self
                .deferred
                .iter()
                .position(|op| self.version.covers(op.version()));
            let Some(ix) = ready else { return any };
            let op = self.deferred.swap_remove(ix);
            if !self.version.observed(op.id()) {
                self.integrate(&op);
                any = true;
            }
        }
    }

    /// Applies an op whose dependencies have all been applied.
    fn integrate(&mut self, op: &Op) {
        match op {
            Op::Edit {
                id,
                deletes,
                after,
                text,
                ..
            } => {
                for span in deletes {
                    self.isolate(*span);
                    for f in &mut self.fragments {
                        if f.insertion == span.insertion
                            && span.start <= f.start
                            && f.end <= span.end
                            && !f.deletions.contains(id)
                        {
                            f.deletions.push(*id);
                        }
                    }
                }
                if !text.is_empty() {
                    let mut ix = match after {
                        None => 0,
                        Some(anchor) => self
                            .split(anchor.insertion, anchor.offset)
                            .map_or(self.fragments.len(), |ix| ix + 1),
                    };
                    // RGA: concurrent insertions at the same spot with higher timestamps,
                    // and everything inserted within them, come first.
                    while self.fragments.get(ix).is_some_and(|f| f.insertion > *id) {
                        ix += 1;
                    }
                    self.insertions.insert(*id, Arc::from(text.as_str()));
                    self.fragments.insert(
                        ix,
                        Fragment {
                            insertion: *id,
                            start: 0,
                            end: text.len() as u32,
                            deletions: Vec::new(),
                        },
                    );
                }
            }
            Op::Undo { id, counts, .. } => {
                for (edit, count) in counts {
                    self.undos.entry(*edit).or_default().push((*id, *count));
                }
            }
        }
        self.version.observe(op.id());
        self.clock = self.clock.max(op.id().value);
    }

    /// Ends the current undo step, so the next edit starts another.
    pub fn break_group(&mut self) {
        self.break_group = true;
    }

    /// Undoes this replica's latest step. Returns the op to send and how the text changed.
    pub fn undo(&mut self) -> Option<(Op, Vec<Change>)> {
        let step = self.undo_stack.pop()?;
        let result = self.flip(&step);
        self.redo_stack.push(step);
        self.break_group = true;
        Some(result)
    }

    /// Redoes the step last undone.
    pub fn redo(&mut self) -> Option<(Op, Vec<Change>)> {
        let step = self.redo_stack.pop()?;
        let result = self.flip(&step);
        self.undo_stack.push(step);
        self.break_group = true;
        Some(result)
    }

    fn flip(&mut self, step: &Transaction) -> (Op, Vec<Change>) {
        let counts = step
            .edits
            .iter()
            .map(|edit| (*edit, self.undo_count(*edit, None) + 1))
            .collect();
        let version = self.version.clone();
        let id = self.tick(self.replica);
        let op = Op::Undo {
            id,
            version,
            counts,
        };
        let before = self.text.clone();
        self.integrate(&op);
        self.refresh();
        (op, Change::between(&before, &self.text))
    }

    /// A new epoch's opening ops: replica 0 inserting `base`, then replica 1
    /// turning it into `draft`. Returns the ops in seq order and the version whose text is
    /// `base`. When `draft` is the same there is no
    /// replica-1 op.
    pub fn snapshot(base: &str, draft: &str) -> (Vec<Op>, Version) {
        let mut doc = Doc::new(SNAPSHOT);
        let mut ops = doc.edit_as(BASE, &Version::default(), &[(0..0, base)]);
        let synced = doc.version().clone();
        let edits: Vec<(Range<usize>, String)> = Change::between(base, draft)
            .into_iter()
            .map(|c| (c.range, c.text))
            .collect();
        let edits: Vec<(Range<usize>, &str)> =
            edits.iter().map(|(r, t)| (r.clone(), t.as_str())).collect();
        ops.extend(doc.edit_as(SNAPSHOT, &synced, &edits));
        (ops, synced)
    }

    /// Merges `ours` and `theirs`, both edited from `base`: how a client carries text it hadn't
    /// sent across a new epoch. Both sides' edits survive, as concurrent ones do.
    pub fn merge(base: &str, ours: &str, theirs: &str) -> String {
        let mut doc = Doc::new(FIRST_USER);
        let seed = doc.edit_as(BASE, &Version::default(), &[(0..0, base)]);
        let at = Doc::version_after(&Version::default(), &seed);
        for change in Change::between(base, ours) {
            doc.edit(&[(change.range, change.text.as_str())], 0);
        }
        let theirs: Vec<(Range<usize>, String)> = Change::between(base, theirs)
            .into_iter()
            .map(|c| (c.range, c.text))
            .collect();
        let theirs: Vec<(Range<usize>, &str)> = theirs
            .iter()
            .map(|(r, t)| (r.clone(), t.as_str()))
            .collect();
        doc.edit_as(BASE, &at, &theirs);
        doc.text
    }

    /// Clears this replica's undo history, as a new epoch does.
    pub fn forget_history(&mut self) {
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// An anchor for visible `offset` that keeps its place as the text changes.
    pub fn anchor(&self, offset: usize, bias: Bias) -> Anchor {
        let mut at = 0;
        for f in self.fragments.iter().filter(|f| self.visible(f, None)) {
            let len = f.len();
            let hit = match bias {
                Bias::Left => at < offset && offset <= at + len,
                Bias::Right => at <= offset && offset < at + len,
            };
            if hit {
                return Anchor {
                    insertion: f.insertion,
                    offset: f.start + (offset - at) as u32,
                    bias,
                };
            }
            at += len;
        }
        match bias {
            Bias::Left if offset == 0 => Anchor::START,
            Bias::Left => Anchor::END,
            Bias::Right => Anchor::END,
        }
    }

    /// Where `anchor` is now in the visible text.
    pub fn resolve_anchor(&self, anchor: &Anchor) -> usize {
        if *anchor == Anchor::START {
            return 0;
        }
        if anchor.insertion == Anchor::END.insertion {
            return self.text.len();
        }
        let mut at = 0;
        for f in &self.fragments {
            let visible = self.visible(f, None);
            if f.insertion == anchor.insertion {
                let inside = match anchor.bias {
                    Bias::Left => f.start < anchor.offset && anchor.offset <= f.end,
                    Bias::Right => f.start <= anchor.offset && anchor.offset < f.end,
                };
                if inside {
                    return match visible {
                        true => at + (anchor.offset - f.start) as usize,
                        false => at,
                    };
                }
            }
            if visible {
                at += f.len();
            }
        }
        self.text.len()
    }
}

/// The most token edits [`Change::hunks`] looks for before settling for one hunk.
const MAX_HUNK_EDITS: usize = 2_000;

impl Change {
    /// The changes from `before` to `after` by word: words, runs of space and single other
    /// characters, compared with Myers' algorithm. Ranges are in `before`, last first, so making
    /// them in order leaves each one's range valid. Edits made outside use these rather than
    /// [`between`](Self::between) so text between two of them isn't deleted and
    /// inserted again, which would undo a draft's edits there.
    pub fn hunks(before: &str, after: &str) -> Vec<Change> {
        let a = tokens(before);
        let b = tokens(after);
        let Some(script) = myers(&a, &b) else {
            return Self::between(before, after);
        };
        let start =
            |t: &[(usize, &str)], i: usize, text: &str| t.get(i).map_or(text.len(), |(at, _)| *at);
        let mut hunks = Vec::new();
        let (mut i, mut j) = (0, 0);
        let mut pending: Option<(usize, usize)> = None;
        let flush =
            |pending: &mut Option<(usize, usize)>, i: usize, j: usize, hunks: &mut Vec<Change>| {
                if let Some((i0, j0)) = pending.take() {
                    hunks.push(Change {
                        range: start(&a, i0, before)..start(&a, i, before),
                        text: after[start(&b, j0, after)..start(&b, j, after)].to_string(),
                    });
                }
            };
        for step in script {
            match step {
                Step::Same => {
                    flush(&mut pending, i, j, &mut hunks);
                    i += 1;
                    j += 1;
                }
                Step::Delete => {
                    pending.get_or_insert((i, j));
                    i += 1;
                }
                Step::Insert => {
                    pending.get_or_insert((i, j));
                    j += 1;
                }
            }
        }
        flush(&mut pending, i, j, &mut hunks);
        hunks.reverse();
        hunks
    }

    /// The change from `before` to `after`, as one replaced range between their common prefix
    /// and suffix, or nothing when they are equal.
    pub fn between(before: &str, after: &str) -> Vec<Change> {
        if before == after {
            return Vec::new();
        }
        let prefix = before
            .char_indices()
            .zip(after.chars())
            .find(|((_, a), b)| a != b)
            .map_or(before.len().min(after.len()), |((i, _), _)| i);
        let max_suffix = (before.len() - prefix).min(after.len() - prefix);
        let suffix = before[prefix..]
            .chars()
            .rev()
            .zip(after[prefix..].chars().rev())
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .scan(0, |sum, n| {
                *sum += n;
                Some(*sum)
            })
            .take_while(|sum| *sum <= max_suffix)
            .last()
            .unwrap_or(0);
        vec![Change {
            range: prefix..before.len() - suffix,
            text: after[prefix..after.len() - suffix].to_string(),
        }]
    }
}

/// `text` as tokens with their byte offsets: runs of word characters, runs of whitespace, and
/// single other characters.
fn tokens(text: &str) -> Vec<(usize, &str)> {
    #[derive(PartialEq)]
    enum Class {
        Word,
        Space,
        Other,
    }
    let class = |c: char| match c {
        c if c.is_alphanumeric() || c == '_' => Class::Word,
        c if c.is_whitespace() => Class::Space,
        _ => Class::Other,
    };
    let mut out = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        let kind = class(c);
        let mut end = start + c.len_utf8();
        if kind != Class::Other {
            while let Some((i, next)) = chars.peek().copied() {
                if class(next) != kind {
                    break;
                }
                end = i + next.len_utf8();
                chars.next();
            }
        }
        out.push((start, &text[start..end]));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Same,
    Delete,
    Insert,
}

/// The shortest edit script from `a` to `b` (Myers, 1986), or `None` past
/// [`MAX_HUNK_EDITS`].
fn myers(a: &[(usize, &str)], b: &[(usize, &str)]) -> Option<Vec<Step>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = (n + m) as usize;
    let offset = max as isize + 1;
    let mut v = vec![0isize; 2 * max + 3];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = false;
    for d in 0..=max.min(MAX_HUNK_EDITS) as isize {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let ix = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[ix - 1] < v[ix + 1]) {
                v[ix + 1]
            } else {
                v[ix - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize].1 == b[y as usize].1 {
                x += 1;
                y += 1;
            }
            v[ix] = x;
            if x >= n && y >= m {
                found = true;
                break;
            }
            k += 2;
        }
        if found {
            break;
        }
    }
    if !found {
        return None;
    }
    let mut steps = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let prev_k =
            if k == -d || (k != d && v[(k - 1 + offset) as usize] < v[(k + 1 + offset) as usize]) {
                k + 1
            } else {
                k - 1
            };
        let prev_x = if d == 0 {
            0
        } else {
            v[(prev_k + offset) as usize]
        };
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            steps.push(Step::Same);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            steps.push(if x == prev_x {
                Step::Insert
            } else {
                Step::Delete
            });
        }
        x = prev_x;
        y = prev_y;
    }
    steps.reverse();
    Some(steps)
}

#[cfg(test)]
mod tests;
