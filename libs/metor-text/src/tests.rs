use proptest::prelude::*;

use super::*;

fn seeded(text: &str, replicas: &[u16]) -> Vec<Doc> {
    let mut outside = Doc::new(BASE);
    let base = outside.edit_as(BASE, &Version::default(), &[(0..0, text)]);
    replicas
        .iter()
        .map(|r| {
            let mut doc = Doc::new(*r);
            doc.apply_all(base.clone());
            doc
        })
        .collect()
}

#[test]
fn concurrent_inserts_converge_and_keep_runs_together() {
    let mut docs = seeded("ac", &[2, 3]);
    let a = docs[0].edit(&[(1..1, "XX")], 0);
    let b = docs[1].edit(&[(1..1, "yy")], 0);
    docs[0].apply_all(b.clone());
    docs[1].apply_all(a.clone());
    assert_eq!(docs[0].text(), docs[1].text());
    let text = docs[0].text().to_string();
    assert!(text == "aXXyyc" || text == "ayyXXc", "{text}");
}

#[test]
fn deletes_and_inserts_inside_a_deleted_range_both_survive() {
    let mut docs = seeded("hello world", &[2, 3]);
    let a = docs[0].edit(&[(0..5, "")], 0);
    let b = docs[1].edit(&[(2..2, "!")], 0);
    docs[0].apply_all(b);
    docs[1].apply_all(a);
    assert_eq!(
        docs[0].text(),
        "! world",
        "the insert's anchor was deleted, not the insert"
    );
    assert_eq!(docs[1].text(), "! world");
    let _ = docs[0].edit(&[(0..0, "x")], 0);
}

#[test]
fn undo_reverts_only_your_own_edit() {
    let mut docs = seeded("one", &[2, 3]);
    let a = docs[0].edit(&[(3..3, " two")], 0);
    docs[1].apply_all(a);
    let b = docs[1].edit(&[(7..7, " three")], 0);
    docs[0].apply_all(b);
    assert_eq!(docs[0].text(), "one two three");
    let (undo, changes) = docs[0].undo().unwrap();
    assert_eq!(docs[0].text(), "one three");
    let mut shown = "one two three".to_string();
    for c in &changes {
        shown.replace_range(c.range.clone(), &c.text);
    }
    assert_eq!(
        shown, "one three",
        "the change takes the editor to the new text"
    );
    docs[1].apply(undo);
    assert_eq!(docs[1].text(), "one three");
    let (redo, _) = docs[0].redo().unwrap();
    docs[1].apply(redo);
    assert_eq!(docs[0].text(), "one two three");
    assert_eq!(docs[1].text(), "one two three");
}

#[test]
fn typing_close_together_undoes_as_one() {
    let mut doc = seeded("", &[2]).remove(0);
    doc.edit(&[(0..0, "a")], 0);
    doc.edit(&[(1..1, "b")], 100);
    doc.edit(&[(2..2, "c")], 1000);
    doc.undo();
    assert_eq!(doc.text(), "ab");
    doc.undo();
    assert_eq!(doc.text(), "");
    assert!(doc.undo().is_none());
}

#[test]
fn ops_wait_for_what_they_depend_on_and_duplicates_are_skipped() {
    let mut docs = seeded("", &[2, 3]);
    let first = docs[0].edit(&[(0..0, "a")], 0);
    let second = docs[0].edit(&[(1..1, "b")], 0);
    assert!(docs[1].apply_all(second.clone()).is_empty());
    assert!(docs[1].has_deferred());
    let changes = docs[1].apply_all(first.clone());
    assert_eq!(docs[1].text(), "ab");
    assert_eq!(
        changes,
        vec![Change {
            range: 0..0,
            text: "ab".into()
        }]
    );
    assert!(docs[1].apply_all(first).is_empty());
    assert!(!docs[1].has_deferred());
}

#[test]
fn anchors_hold_across_splits_and_lean_their_way() {
    let mut docs = seeded("abcd", &[2, 3]);
    let left = docs[0].anchor(2, Bias::Left);
    let right = docs[0].anchor(2, Bias::Right);
    let ops = docs[1].edit(&[(2..2, "XY"), (0..1, "")], 0);
    docs[0].apply_all(ops);
    assert_eq!(docs[0].text(), "bXYcd");
    assert_eq!(docs[0].resolve_anchor(&left), 1, "before the insert");
    assert_eq!(docs[0].resolve_anchor(&right), 3, "after it");
    assert_eq!(docs[0].resolve_anchor(&Anchor::START), 0);
    assert_eq!(docs[0].resolve_anchor(&Anchor::END), 5);
}

#[test]
fn an_edit_made_outside_joins_without_losing_it() {
    let mut docs = seeded("The plan is short.", &[2]);
    let synced = docs[0].version().clone();
    let outside_text = docs[0].text_at(&synced);
    docs[0].edit(&[(12..17, "long")], 0);
    assert_eq!(docs[0].text(), "The plan is long.");
    // The text outside changed to "The big plan is short." meanwhile.
    let mut server = docs[0].clone();
    let ops = server.edit_as(BASE, &synced, &[(4..4, "big ")]);
    let synced = Doc::version_after(&synced, &ops);
    assert_eq!(server.text(), "The big plan is long.");
    assert_eq!(server.text_at(&synced), "The big plan is short.");
    assert_ne!(server.text_at(&synced), outside_text);
    docs[0].apply_all(ops);
    assert_eq!(docs[0].text(), server.text());
}

#[test]
fn text_at_an_old_version_ignores_what_came_after() {
    let mut doc = seeded("abc", &[2]).remove(0);
    let v1 = doc.version().clone();
    doc.edit(&[(1..2, "")], 0);
    let v2 = doc.version().clone();
    doc.undo();
    assert_eq!(doc.text(), "abc");
    assert_eq!(doc.text_at(&v1), "abc");
    assert_eq!(doc.text_at(&v2), "ac");
}

#[test]
fn diffs_stay_on_character_boundaries() {
    assert_eq!(
        Change::between("aé", "aè"),
        vec![Change {
            range: 1..3,
            text: "è".into()
        }]
    );
    assert_eq!(
        Change::between("abab", "ab"),
        vec![Change {
            range: 2..4,
            text: String::new()
        }]
    );
    assert!(Change::between("same", "same").is_empty());
}

#[test]
fn ops_round_trip_as_json() {
    let mut doc = seeded("x", &[2]).remove(0);
    let ops = doc.edit(&[(0..1, "yz")], 0);
    let json = serde_json::to_string(&ops).unwrap();
    let back: Vec<Op> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, ops);
}

/// One step of a simulated session.
#[derive(Clone, Debug)]
enum Step {
    Edit {
        replica: usize,
        at: f64,
        len: usize,
        text: String,
        wait: u64,
    },
    Undo(usize),
    Redo(usize),
    /// Delivers a pending op, chosen by position, to a replica.
    Deliver {
        replica: usize,
        pick: f64,
    },
    /// Delivers an op the replica already has, again.
    Duplicate {
        replica: usize,
        pick: f64,
    },
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => (0..5usize, 0.0..1.0f64, 0..4usize, "[a-cé ]{0,3}", 0..600u64)
            .prop_map(|(replica, at, len, text, wait)| Step::Edit { replica, at, len, text, wait }),
        1 => (0..5usize).prop_map(Step::Undo),
        1 => (0..5usize).prop_map(Step::Redo),
        4 => (0..5usize, 0.0..1.0f64).prop_map(|(replica, pick)| Step::Deliver { replica, pick }),
        1 => (0..5usize, 0.0..1.0f64).prop_map(|(replica, pick)| Step::Duplicate { replica, pick }),
    ]
}

/// The char boundary at fraction `at` of `text`.
fn boundary(text: &str, at: f64) -> usize {
    let bounds: Vec<usize> = text
        .char_indices()
        .map(|(i, _)| i)
        .chain([text.len()])
        .collect();
    bounds[((bounds.len() - 1) as f64 * at).round() as usize]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    /// Every replica ends with the same text, whatever order ops arrive in, duplicates and
    /// undos included, and it equals applying every op in the order they were made.
    #[test]
    fn replicas_converge(count in 2..=5usize, base in "[a-c ]{0,6}", steps in prop::collection::vec(step(), 0..40)) {
        let ids: Vec<u16> = (0..count as u16).map(|i| FIRST_USER + i).collect();
        let mut docs = seeded(&base, &ids);
        let mut log: Vec<(usize, Op)> = Vec::new();
        let mut delivered: Vec<Vec<usize>> = vec![Vec::new(); count];
        let mut now = 0u64;
        for step in steps {
            let made = match step {
                Step::Edit { replica, at, len, text, wait } => {
                    let r = replica % count;
                    now += wait;
                    let doc = &mut docs[r];
                    let start = boundary(doc.text(), at);
                    let end = doc.text()[start..].char_indices().map(|(i, _)| start + i).chain([doc.text().len()]).nth(len).unwrap_or(doc.text().len());
                    let ops = doc.edit(&[(start..end, text.as_str())], now);
                    ops.into_iter().map(|op| (r, op)).collect()
                }
                Step::Undo(replica) => {
                    let r = replica % count;
                    docs[r].undo().map(|(op, _)| (r, op)).into_iter().collect()
                }
                Step::Redo(replica) => {
                    let r = replica % count;
                    docs[r].redo().map(|(op, _)| (r, op)).into_iter().collect()
                }
                Step::Deliver { replica, pick } => {
                    let r = replica % count;
                    let pending: Vec<usize> = (0..log.len()).filter(|i| log[*i].0 != r && !delivered[r].contains(i)).collect();
                    if let Some(i) = pending.get(((pending.len() as f64 - 1.0) * pick).round().max(0.0) as usize) {
                        docs[r].apply(log[*i].1.clone());
                        delivered[r].push(*i);
                    }
                    Vec::new()
                }
                Step::Duplicate { replica, pick } => {
                    let r = replica % count;
                    let had = &delivered[r];
                    if let Some(i) = had.get(((had.len() as f64 - 1.0) * pick).round().max(0.0) as usize) {
                        docs[r].apply(log[*i].1.clone());
                    }
                    Vec::new()
                }
            };
            log.extend(made);
        }
        // Everything else arrives, newest first, to exercise deferral.
        for (r, doc) in docs.iter_mut().enumerate() {
            for (i, (from, op)) in log.iter().enumerate().rev() {
                if *from != r && !delivered[r].contains(&i) {
                    doc.apply(op.clone());
                }
            }
            prop_assert!(!doc.has_deferred());
        }
        let mut reference = seeded(&base, &[99]).remove(0);
        reference.apply_all(log.iter().map(|(_, op)| op.clone()));
        for doc in &docs {
            prop_assert_eq!(doc.text(), reference.text());
        }
    }

    /// Joining a new text from outside at the synced version reproduces it there, and keeps every
    /// draft edit made after.
    #[test]
    fn an_edit_made_outside_gives_its_text(base in "[a-c ]{0,8}", draft in "[a-c ]{0,8}", outside in "[a-c ]{0,8}") {
        let mut doc = seeded(&base, &[2]).remove(0);
        let synced = doc.version().clone();
        doc.edit(&[(0..doc.text().len(), draft.as_str())], 0);
        let hunks = Change::between(&base, &outside);
        let edits: Vec<(Range<usize>, &str)> = hunks.iter().map(|c| (c.range.clone(), c.text.as_str())).collect();
        let ops = doc.edit_as(BASE, &synced, &edits);
        let synced = Doc::version_after(&synced, &ops);
        prop_assert_eq!(doc.text_at(&synced), outside);
        if draft.is_empty() || base.is_empty() {
            return Ok(());
        }
        // Text typed in the draft survives the merge: it was inserted concurrently.
        let draft_insertion = &draft;
        prop_assert!(doc.text().contains(draft_insertion.as_str()) || draft == base);
    }
}

#[test]
fn merge_keeps_offline_text_across_an_epoch() {
    assert_eq!(
        Doc::merge("one two", "one big two", "one two three"),
        "one big two three"
    );
    assert_eq!(Doc::merge("a", "a", "b"), "b");
    assert_eq!(Doc::merge("", "mine", ""), "mine");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// A snapshot's epoch reads as the old draft, its synced version as the base, and a
    /// later edit from outside joins the same way before and after it.
    #[test]
    fn snapshots_keep_the_draft_and_the_base(
        base in "[a-c ]{0,8}",
        draft in "[a-c ]{0,8}",
        outside in "[a-c ]{0,8}",
    ) {
        let mut before = seeded(&base, &[2]).remove(0);
        let synced_before = before.version().clone();
        let edits = Change::between(&base, &draft);
        for c in &edits {
            before.edit(&[(c.range.clone(), c.text.as_str())], 0);
        }
        let (ops, synced_after) = Doc::snapshot(&base, before.text());
        let mut after = Doc::new(FIRST_USER);
        after.apply_all(ops);
        prop_assert_eq!(after.text(), before.text());
        prop_assert_eq!(after.text_at(&synced_after), base.clone());

        let hunks = Change::between(&base, &outside);
        let hunks: Vec<(Range<usize>, &str)> = hunks.iter().map(|c| (c.range.clone(), c.text.as_str())).collect();
        let a = before.edit_as(BASE, &synced_before, &hunks);
        let b = after.edit_as(BASE, &synced_after, &hunks);
        prop_assert_eq!(before.text_at(&Doc::version_after(&synced_before, &a)), outside.clone());
        prop_assert_eq!(after.text_at(&Doc::version_after(&synced_after, &b)), outside);
        prop_assert_eq!(after.text(), before.text());
    }
}

#[test]
fn ingest_by_hunks_keeps_a_deletion_between_two_outside_edits() {
    let base = "alpha beta gamma delta";
    let mut doc = seeded(base, &[2]).remove(0);
    let synced = doc.version().clone();
    doc.edit(&[(6..11, "")], 0);
    assert_eq!(doc.text(), "alpha gamma delta");
    let outside = "ALPHA beta gamma DELTA";
    let hunks = Change::hunks(base, outside);
    assert_eq!(hunks.len(), 2, "{hunks:?}");
    let edits: Vec<(Range<usize>, &str)> = hunks
        .iter()
        .map(|c| (c.range.clone(), c.text.as_str()))
        .collect();
    let ops = doc.edit_as(BASE, &synced, &edits);
    assert_eq!(doc.text(), "ALPHA gamma DELTA");
    assert_eq!(doc.text_at(&Doc::version_after(&synced, &ops)), outside);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    /// Making the hunks in order turns the old text into the new.
    #[test]
    fn hunks_rebuild_the_new_text(before in "[ab é.\n]{0,24}", after in "[ab é.\n]{0,24}") {
        let mut text = before.clone();
        for c in Change::hunks(&before, &after) {
            text.replace_range(c.range.clone(), &c.text);
        }
        prop_assert_eq!(text, after);
    }
}

/// A long session's cost per edit: a 100 KB document typed into until it
/// holds `n` fragments, then one more local edit and one remote op.
///
/// Run with `cargo test -p metor-text --release --lib long_session -- --ignored
/// --nocapture`.
#[test]
#[ignore]
fn long_session() {
    use std::time::Instant;

    let base: String = "Some words of a document, typed in a long session.\n".repeat(2000);
    // Circular takes a snapshot every 5,000 ops, which bounds a session near 15,000.
    for n in [1_000usize, 5_000, 15_000] {
        let mut doc = Doc::new(2);
        doc.edit(&[(0..0, base.as_str())], 0);
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let start = Instant::now();
        // Typing at scattered places: each keystroke splits a fragment and adds one.
        while doc.fragments.len() < n {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let mut at = (seed as usize) % doc.text().len();
            while !doc.text().is_char_boundary(at) {
                at -= 1;
            }
            doc.edit(&[(at..at, "x")], 0);
        }
        let build = start.elapsed();
        let at = doc.text().len() / 2;
        let start = Instant::now();
        doc.edit(&[(at..at, "y")], 0);
        let local = start.elapsed();
        // A remote replica that has the same history applies one op.
        let mut remote = doc.clone();
        let theirs = {
            let mut from = doc.clone();
            from.edit(&[(at..at, "z")], 0)
        };
        let start = Instant::now();
        remote.apply_all(theirs);
        let apply = start.elapsed();
        eprintln!(
            "{n:>7} fragments: build {:>7.1}ms  local edit {:>7.3}ms  remote op {:>7.3}ms",
            build.as_secs_f64() * 1000.0,
            local.as_secs_f64() * 1000.0,
            apply.as_secs_f64() * 1000.0,
        );
    }
}

/// Circular stores and sends ops in this form.
#[test]
fn ops_are_written_by_name_in_json_and_compactly_in_postcard() {
    let id = |value, replica| Lamport { value, replica };
    let mut version = Version::default();
    version.observe(id(4, 0));
    version.observe(id(9, 2));
    let edit = Op::Edit {
        id: id(10, 2),
        version: version.clone(),
        deletes: vec![Span {
            insertion: id(4, 0),
            start: 2,
            end: 5,
        }],
        after: Some(Anchor {
            insertion: id(4, 0),
            offset: 2,
            bias: Bias::Left,
        }),
        text: "hi".into(),
    };
    let first = Op::Edit {
        id: id(1, 0),
        version: Version::default(),
        deletes: Vec::new(),
        after: None,
        text: "a".into(),
    };
    let undo = Op::Undo {
        id: id(11, 2),
        version,
        counts: vec![(id(10, 2), 1)],
    };
    let ops = vec![edit, first, undo];
    let want = serde_json::json!([
        {
            "kind": "edit",
            "id": {"value": 10, "replica": 2},
            "version": [[0, 4], [2, 9]],
            "deletes": [{"insertion": {"value": 4, "replica": 0}, "start": 2, "end": 5}],
            "after": {"insertion": {"value": 4, "replica": 0}, "offset": 2, "bias": "left"},
            "text": "hi"
        },
        {"kind": "edit", "id": {"value": 1, "replica": 0}, "version": [], "text": "a"},
        {
            "kind": "undo",
            "id": {"value": 11, "replica": 2},
            "version": [[0, 4], [2, 9]],
            "counts": [[{"value": 10, "replica": 2}, 1]]
        }
    ]);
    assert_eq!(serde_json::to_value(&ops).unwrap(), want);
    assert_eq!(serde_json::from_value::<Vec<Op>>(want).unwrap(), ops);
    let bytes = postcard::to_allocvec(&ops).unwrap();
    assert_eq!(postcard::from_bytes::<Vec<Op>>(&bytes).unwrap(), ops);
}
