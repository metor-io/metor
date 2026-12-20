use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Entity, ListOffset, VisualTestContext, px, size};

use super::layout::{RunStyle, finds_on, runs};
use super::*;
use crate::Token;

fn header(path: &str) -> DiffRow {
    DiffRow::File(FileHeader {
        path: path.to_owned().into(),
        ..FileHeader::default()
    })
}

fn line(kind: LineKind, n: u32, text: &str) -> DiffRow {
    let (old, new) = match kind {
        LineKind::Context => (Some(n), Some(n)),
        LineKind::Added => (None, Some(n)),
        LineKind::Removed => (Some(n), None),
    };
    DiffRow::Line(DiffLine::new(kind, old, new, text.to_owned()))
}

/// A file with a change of two removed lines into three added ones, between context.
fn sample() -> Vec<DiffRow> {
    use LineKind::*;
    vec![
        header("a.rs"),
        line(Context, 1, "fn a() {"),
        line(Removed, 2, "    one();"),
        line(Removed, 3, "    two();"),
        line(Added, 2, "    uno();"),
        line(Added, 3, "    dos();"),
        line(Added, 4, "    tres();"),
        DiffRow::Block {
            side: Some(Side::Right),
        },
        line(Context, 5, "}"),
        header("b.rs"),
        DiffRow::Fold(Fold {
            hidden: 9,
            ..Fold::default()
        }),
        line(Added, 1200, "x"),
    ]
}

fn pair(left: Option<usize>, right: Option<usize>) -> Slot {
    Slot::Pair { left, right }
}

#[test]
fn unified_has_a_slot_per_row() {
    let rows = sample();
    let layout = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Unified);
    let expected: Vec<Slot> = (0..rows.len()).map(Slot::Row).collect();
    assert_eq!(layout.slots, expected);
    assert_eq!(layout.headers, vec![0, 9]);
}

#[test]
fn split_pairs_removed_lines_with_added_ones() {
    let rows = sample();
    let layout = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Split);
    assert_eq!(
        layout.slots,
        vec![
            Slot::Row(0),
            pair(Some(1), Some(1)),
            pair(Some(2), Some(4)),
            pair(Some(3), Some(5)),
            pair(None, Some(6)),
            Slot::Row(7),
            pair(Some(8), Some(8)),
            Slot::Row(9),
            Slot::Row(10),
            pair(None, Some(11)),
        ]
    );
    // Every row knows its slot, and every slot its file.
    assert_eq!(layout.slot_of, vec![0, 1, 2, 3, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert_eq!(layout.file_of(4), Some(0));
    assert_eq!(layout.file_of(9), Some(9));
    assert_eq!(layout.headers, vec![0, 7]);
    // The second file's gutter fits four digits; the first's one.
    assert_eq!(layout.metrics(9).digits, 4);
    assert_eq!(layout.metrics(1).digits, 1);
    assert_eq!(layout.metrics(1).widest, "    tres();".len());
}

#[test]
fn a_removal_after_additions_starts_a_new_pairing() {
    use LineKind::*;
    let rows = [
        line(Added, 1, "a"),
        line(Removed, 1, "b"),
        line(Added, 2, "c"),
    ];
    let layout = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Split);
    assert_eq!(
        layout.slots,
        vec![pair(None, Some(0)), pair(Some(1), Some(2))]
    );
    assert_eq!(layout.file_of(0), None);
}

#[test]
fn a_splice_keeps_the_slots_around_it() {
    let mut rows = sample();
    let old = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Split);
    // A composer opens after the first context line.
    rows.insert(2, DiffRow::Block { side: None });
    let new = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Split);
    let (replaced, count) = Layout::changed(&old, &new, 2..2, 1);
    assert_eq!((replaced, count), (2..2, 1));

    // Folding the first file drops its rows: only its slots go.
    let rows = sample();
    let mut folded = rows.clone();
    folded.drain(1..9);
    let new = Layout::new(folded.len(), |ix| &folded[ix], DiffMode::Split);
    let (replaced, count) = Layout::changed(&old, &new, 1..9, 0);
    assert_eq!((replaced, count), (1..7, 0));
}

#[test]
fn the_cursor_steps_through_slots_keeping_its_side() {
    let rows = sample();
    let layout = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Split);
    // From the left of the change, down: the left side while it has lines.
    assert_eq!(layout.step(2, Side::Left, 1), Some((3, Side::Left)));
    // The left side runs out: the right side's line.
    assert_eq!(layout.step(3, Side::Left, 1), Some((6, Side::Right)));
    // A block spans both sides.
    assert_eq!(layout.step(6, Side::Right, 1), Some((7, Side::Right)));
    // The ends hold.
    assert_eq!(layout.step(0, Side::Right, -1), Some((0, Side::Right)));
    assert_eq!(layout.step(11, Side::Right, 5), Some((11, Side::Right)));
}

#[test]
fn the_header_of_the_file_at_the_top_sticks() {
    let rows = sample();
    let layout = Layout::new(rows.len(), |ix| &rows[ix], DiffMode::Unified);
    // At a header's own place, nothing sticks.
    assert_eq!(Sticky::new(&layout, 0, 0.0, |_| None, 32.0), None);
    // Scrolled into the first file, its header sticks, the next one far below.
    assert_eq!(
        Sticky::new(&layout, 3, 4.0, |_| Some(300.0), 32.0),
        Some(Sticky { header: 0, y: 0.0 })
    );
    // The next header comes up under it and pushes it.
    let next = Rc::new(Cell::new(None));
    let seen = next.clone();
    let sticky = Sticky::new(
        &layout,
        8,
        0.0,
        move |slot| {
            seen.set(Some(slot));
            Some(20.0)
        },
        32.0,
    );
    assert_eq!(next.get(), Some(9));
    assert_eq!(
        sticky,
        Some(Sticky {
            header: 0,
            y: -12.0
        })
    );
    // Inside the second file, scrolled past its header.
    assert_eq!(
        Sticky::new(&layout, 9, 5.0, |_| None, 32.0),
        Some(Sticky { header: 9, y: 0.0 })
    );
}

#[test]
#[allow(clippy::single_range_in_vec_init)]
fn runs_layer_tokens_words_and_finds() {
    // "let x = 1;": a keyword, a changed word over part of it and the space, and a find.
    let tokens = [(0..3, Token::Keyword), (8..9, Token::Number)];
    let words = [2..5];
    let finds = [4..9];
    let out = runs(10, &tokens, &words, &finds, Some(4..9));
    let style = |token, word, find| RunStyle { token, word, find };
    assert_eq!(
        out,
        vec![
            (0..2, style(Some(Token::Keyword), false, None)),
            (2..3, style(Some(Token::Keyword), true, None)),
            (3..4, style(None, true, None)),
            (4..5, style(None, true, Some(true))),
            (5..8, style(None, false, Some(true))),
            (8..9, style(Some(Token::Number), false, Some(true))),
        ]
    );
    // Ranges past the end are clamped.
    assert_eq!(runs(2, &[(0..9, Token::String)], &[], &[], None).len(), 1);
}

#[test]
fn finds_are_looked_up_by_row() {
    let finds: Vec<FindMatch> = [(1, 0..1), (3, 0..2), (3, 4..5), (7, 0..1)]
        .into_iter()
        .map(|(row, range)| FindMatch { row, range })
        .collect();
    assert_eq!(finds_on(&finds, 3).len(), 2);
    assert!(finds_on(&finds, 2).is_empty());
    assert_eq!(finds_on(&finds, 7)[0].row, 7);
}

/// 50,000 rows: files of a header and 499 lines, half of them changed.
struct Big {
    rows: Vec<DiffRow>,
    reads: Rc<Cell<usize>>,
}

impl Big {
    fn new(reads: Rc<Cell<usize>>) -> Self {
        let rows = (0..50_000)
            .map(|ix| match ix % 500 {
                0 => header(&format!("src/file{}.rs", ix / 500)),
                n if n % 4 == 1 => line(
                    LineKind::Removed,
                    n as u32,
                    "    let value = compute(input);",
                ),
                n if n % 4 == 2 => line(
                    LineKind::Added,
                    n as u32,
                    "    let value = compute(&input)?;",
                ),
                n => line(LineKind::Context, n as u32, "    // unchanged"),
            })
            .collect();
        Self { rows, reads }
    }
}

impl DiffDelegate for Big {
    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row(&self, ix: usize) -> &DiffRow {
        self.reads.set(self.reads.get() + 1);
        &self.rows[ix]
    }
}

struct Host {
    diff: Entity<DiffView<Big>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.diff.clone())
    }
}

fn big(
    cx: &mut gpui::TestAppContext,
) -> (
    Entity<DiffView<Big>>,
    Rc<Cell<usize>>,
    &mut VisualTestContext,
) {
    let reads = Rc::new(Cell::new(0));
    let delegate = Big::new(reads.clone());
    let (host, cx) = cx.add_window_view(|_, cx| {
        crate::set_theme(cx, Arc::new(crate::DARK.clone()));
        Host {
            diff: cx.new(|cx| DiffView::new(delegate, cx)),
        }
    });
    cx.simulate_resize(size(px(1000.0), px(800.0)));
    cx.refresh().unwrap();
    let diff = cx.update(|_, cx| host.read(cx).diff.clone());
    (diff, reads, cx)
}

/// How many rows one fresh frame reads after `f` changes the view.
fn rows_read(
    diff: &Entity<DiffView<Big>>,
    reads: &Cell<usize>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&mut DiffView<Big>, &mut Context<DiffView<Big>>),
) -> usize {
    cx.update(|_, cx| diff.update(cx, f));
    reads.set(0);
    cx.update(|_, cx| diff.update(cx, |_, cx| cx.notify()));
    cx.refresh().unwrap();
    reads.get()
}

#[gpui::test]
fn a_50k_row_diff_builds_only_the_rows_in_view(cx: &mut gpui::TestAppContext) {
    let (diff, reads, cx) = big(cx);
    // An 800px view of 20px rows, with 400px of overdraw below: about 60 rows, nowhere near
    // the 50,000 there are.
    let budget = 150;
    for (mode, at) in [
        (DiffMode::Unified, 0),
        (DiffMode::Unified, 25_003),
        (DiffMode::Split, 49_000),
        (DiffMode::Unified, 49_990),
    ] {
        let read = rows_read(&diff, &reads, cx, |view, cx| {
            view.set_mode(mode, cx);
            let slot = view.layout().slot_of[at] as usize;
            view.list.scroll_to(ListOffset {
                item_ix: slot,
                offset_in_item: px(0.0),
            });
        });
        assert!(
            read > 20,
            "{mode:?} at {at}: the rows in view are built: {read}"
        );
        assert!(
            read < budget,
            "{mode:?} at {at}: only the rows in view are built: {read}"
        );
    }
    // Scrolling by wheel-sized steps stays as cheap.
    for _ in 0..10 {
        let read = rows_read(&diff, &reads, cx, |view, _| view.list.scroll_by(px(600.0)));
        assert!(
            read < budget,
            "a scroll step builds only the rows in view: {read}"
        );
    }
    // The file in view is reported, and its header sticks.
    let top = cx.update(|_, cx| diff.read(cx).top_file());
    assert!(top.is_some_and(|row| row % 500 == 0), "{top:?}");
}

#[gpui::test]
fn keys_move_and_extend_the_cursor(cx: &mut gpui::TestAppContext) {
    let (diff, _, cx) = big(cx);
    cx.update(|window, cx| {
        diff.update(cx, |view, cx| {
            view.focus.focus(window, cx);
        })
    });
    cx.simulate_keystrokes("down");
    let first = cx.update(|_, cx| diff.read(cx).selection());
    assert_eq!(first, Some(DiffSelection::at(0)));
    cx.simulate_keystrokes("down shift-down shift-down");
    let selection = cx.update(|_, cx| diff.read(cx).selection()).unwrap();
    assert_eq!(selection.rows(), 1..=3);
    let text = cx.update(|_, cx| diff.read(cx).selected_text()).unwrap();
    assert_eq!(text.lines().count(), 3);
}
