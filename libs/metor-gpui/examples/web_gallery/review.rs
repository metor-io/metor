//! The review page: a made-up pull request's files in a [`PathTree`] beside a [`DiffView`] of
//! them, with a [`RangeStrip`] of revisions, a [`SplitButton`] and a [`FindBar`]. The last file
//! is 40,000 lines long, to show the diff scrolls only what is in view.

use std::rc::Rc;

use gpui::{AnyElement, Context, Entity, Focusable, SharedString, Window, div, prelude::*, px};
use metor_gpui::button::header_button;
use metor_gpui::diff::{
    DiffLine, DiffMode, DiffRow, FileHeader, FileStatus, FindMatch, Fold, LineKind, MoveMark,
    Notice, Side,
};
use metor_gpui::markdown::syntax::Spans;
use metor_gpui::path_tree::TreeItem;
use metor_gpui::{
    DiffDelegate, DiffEvent, DiffView, FindBar, FindEvent, Icon, PathTree, PathTreeDelegate,
    PathTreeEvent, RangeChip, RangeStrip, SplitButton, StateTone, Toasts, Token, theme, ui_px,
};

const OLD: &str = "fn toolbar(&self, cx: &App) -> Div {
    let mode = Mode::Unified;
    div().flex().child(selector(mode))
}";

const NEW: &str = "fn toolbar(&self, cx: &App) -> Div {
    let mode = Settings::get(cx).diff_mode;
    div().flex().child(selector(mode))
}";

/// One file of the made-up pull request.
struct File {
    header: FileHeader,
    /// The file's rows after its header, while unfolded.
    rows: Vec<DiffRow>,
}

fn line(
    kind: LineKind,
    old: Option<u32>,
    new: Option<u32>,
    text: &str,
    tokens: &[Spans],
    at: usize,
) -> DiffRow {
    let mut line = DiffLine::new(kind, old, new, text.to_owned());
    line.tokens = tokens.get(at).cloned().unwrap_or_else(|| Rc::from([]));
    line.commentable = true;
    DiffRow::Line(line)
}

fn files() -> Vec<File> {
    let old = Token::lines("rust", OLD);
    let new = Token::lines("rust", NEW);
    let old_text: Vec<&str> = OLD.lines().collect();
    let new_text: Vec<&str> = NEW.lines().collect();
    let mut changed = line(LineKind::Added, None, Some(89), new_text[1], &new, 1);
    if let DiffRow::Line(l) = &mut changed {
        l.changed.push(15..42);
    }
    let mut removed = line(LineKind::Removed, Some(89), None, old_text[1], &old, 1);
    if let DiffRow::Line(l) = &mut removed {
        l.changed.push(15..28);
    }
    let changes = vec![
        DiffRow::Fold(Fold {
            hidden: 87,
            up: true,
            down: false,
            scope: Some("impl ChangesView".into()),
        }),
        line(LineKind::Context, Some(88), Some(88), new_text[0], &new, 0),
        removed,
        changed,
        line(LineKind::Context, Some(90), Some(90), new_text[2], &new, 2),
        DiffRow::Block {
            side: Some(Side::Right),
        },
        line(LineKind::Context, Some(91), Some(91), new_text[3], &new, 3),
        DiffRow::Fold(Fold {
            hidden: 221,
            up: false,
            down: true,
            scope: None,
        }),
    ];
    let mut moved = Vec::new();
    for n in 0..4u32 {
        let mut l = DiffLine::new(
            LineKind::Added,
            None,
            Some(120 + n),
            format!("    step_{n}();"),
        );
        l.moved = Some(MoveMark {
            label: (n == 0).then(|| "moved from line 400 ↗".into()),
        });
        moved.push(DiffRow::Line(l));
    }
    let big = (0..40_000u32)
        .map(|n| {
            let kind = match n % 7 {
                2 => LineKind::Removed,
                3 | 4 => LineKind::Added,
                _ => LineKind::Context,
            };
            let text = format!("    let value_{n} = compute({n});");
            let (old, new) = match kind {
                LineKind::Added => (None, Some(n + 1)),
                LineKind::Removed => (Some(n + 1), None),
                LineKind::Context => (Some(n + 1), Some(n + 1)),
            };
            DiffRow::Line(DiffLine::new(kind, old, new, text))
        })
        .collect();
    vec![
        File {
            header: FileHeader {
                path: "crates/circular-ui/src/views/changes.rs".into(),
                status: FileStatus::Modified,
                additions: 312,
                deletions: 4,
                ..FileHeader::default()
            },
            rows: changes,
        },
        File {
            header: FileHeader {
                path: "crates/circular-ui/src/app.rs".into(),
                old_path: Some("crates/circular-ui/src/root.rs".into()),
                status: FileStatus::Renamed,
                additions: 4,
                ..FileHeader::default()
            },
            rows: moved,
        },
        File {
            header: FileHeader {
                path: "Cargo.lock".into(),
                status: FileStatus::Modified,
                tag: Some("generated".into()),
                additions: 1204,
                deletions: 880,
                ..FileHeader::default()
            },
            rows: vec![DiffRow::Notice(Notice {
                text: "Lockfile · 2,084 lines".into(),
                action: Some("Load diff".into()),
            })],
        },
        File {
            header: FileHeader {
                path: "crates/circular-types/src/large.rs".into(),
                status: FileStatus::Added,
                additions: 40_000,
                ..FileHeader::default()
            },
            rows: big,
        },
    ]
}

/// The diff's delegate: the files, flattened into rows.
pub struct Changes {
    files: Vec<File>,
    rows: Vec<DiffRow>,
    /// The file each header row starts.
    starts: Vec<(usize, usize)>,
}

impl Changes {
    fn new() -> Self {
        let mut this = Self {
            files: files(),
            rows: Vec::new(),
            starts: Vec::new(),
        };
        this.build();
        this
    }

    fn build(&mut self) {
        self.rows.clear();
        self.starts.clear();
        for (ix, file) in self.files.iter().enumerate() {
            self.starts.push((self.rows.len(), ix));
            self.rows.push(DiffRow::File(file.header.clone()));
            if !file.header.folded {
                self.rows.extend(file.rows.iter().cloned());
            }
        }
    }

    fn file_at(&self, row: usize) -> Option<usize> {
        self.starts.iter().find(|(r, _)| *r == row).map(|(_, f)| *f)
    }

    /// Matches of `query` in every line.
    fn find(&self, query: &str, case: bool) -> Vec<FindMatch> {
        if query.is_empty() {
            return Vec::new();
        }
        let query = match case {
            true => query.to_owned(),
            false => query.to_lowercase(),
        };
        let mut out = Vec::new();
        for (row, r) in self.rows.iter().enumerate() {
            let DiffRow::Line(line) = r else { continue };
            let text = match case {
                true => line.text.to_string(),
                false => line.text.to_lowercase(),
            };
            out.extend(text.match_indices(&query).map(|(at, m)| FindMatch {
                row,
                range: at..at + m.len(),
            }));
        }
        out
    }
}

impl DiffDelegate for Changes {
    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row(&self, ix: usize) -> &DiffRow {
        &self.rows[ix]
    }

    fn render_block(
        &mut self,
        _ix: usize,
        _window: &mut Window,
        cx: &mut Context<DiffView<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        div()
            .p(ui_px(8.0))
            .child(
                div()
                    .p(ui_px(10.0))
                    .rounded(ui_px(6.0))
                    .bg(theme.bg_secondary)
                    .border_1()
                    .border_color(theme.border_primary)
                    .flex()
                    .flex_col()
                    .gap(ui_px(6.0))
                    .child(div().text_color(theme.text_secondary).child("alice · 20h"))
                    .child("Should this be remembered per repo instead?"),
            )
            .into_any_element()
    }

    fn render_header_end(
        &mut self,
        ix: usize,
        _window: &mut Window,
        cx: &mut Context<DiffView<Self>>,
    ) -> Option<AnyElement> {
        let theme = theme(cx);
        let file = self.file_at(ix)?;
        Some(
            div()
                .id(("viewed", file))
                .flex()
                .items_center()
                .gap(ui_px(4.0))
                .text_color(theme.text_secondary)
                .child(Icon::Eye.svg(12.0, theme.text_secondary))
                .child("Viewed")
                .into_any_element(),
        )
    }
}

/// The tree's delegate: each file's counts at its end.
pub struct Tree {
    counts: Vec<(u32, u32)>,
}

impl PathTreeDelegate for Tree {
    fn trailing(
        &mut self,
        item: &TreeItem,
        _window: &mut Window,
        cx: &mut Context<PathTree<Self>>,
    ) -> Option<AnyElement> {
        let TreeItem::File(ix) = item else {
            return None;
        };
        let theme = theme(cx);
        let syntax = theme.syntax_colors();
        let (add, del) = self.counts[*ix];
        Some(
            div()
                .flex()
                .gap(ui_px(4.0))
                .text_size(ui_px(11.0))
                .when(add > 0, |d| {
                    d.child(div().text_color(syntax.inserted).child(format!("+{add}")))
                })
                .when(del > 0, |d| {
                    d.child(div().text_color(syntax.deleted).child(format!("−{del}")))
                })
                .into_any_element(),
        )
    }
}

pub struct ReviewPage {
    diff: Entity<DiffView<Changes>>,
    tree: Entity<PathTree<Tree>>,
    find: Entity<FindBar>,
    finding: bool,
    range: (usize, usize),
}

impl ReviewPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let changes = Changes::new();
        let paths: Vec<SharedString> = changes
            .files
            .iter()
            .map(|f| f.header.path.clone())
            .collect();
        let counts = changes
            .files
            .iter()
            .map(|f| (f.header.additions, f.header.deletions))
            .collect();
        let diff = cx.new(|cx| DiffView::new(changes, cx));
        let tree = cx.new(|cx| PathTree::new(paths, Tree { counts }, cx));
        let find = cx.new(FindBar::new);
        cx.subscribe(&diff, Self::on_diff).detach();
        cx.subscribe(&tree, |this, _, event: &PathTreeEvent, cx| {
            if let PathTreeEvent::Select(file) = event {
                let row = this.diff.read(cx).delegate().starts[*file].0;
                this.diff.update(cx, |diff, cx| diff.scroll_to(row, cx));
            }
        })
        .detach();
        cx.subscribe(&find, Self::on_find).detach();
        Self {
            diff,
            tree,
            find,
            finding: false,
            range: (0, 3),
        }
    }

    fn on_diff(
        &mut self,
        diff: Entity<DiffView<Changes>>,
        event: &DiffEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            DiffEvent::ToggleFile { row } => diff.update(cx, |view, cx| {
                let changes = view.delegate_mut();
                let Some(file) = changes.file_at(*row) else {
                    return;
                };
                let len = changes.files[file].rows.len();
                let folded = !changes.files[file].header.folded;
                changes.files[file].header.folded = folded;
                changes.build();
                match folded {
                    true => view.splice(*row..row + 1 + len, 1, cx),
                    false => view.splice(*row..row + 1, 1 + len, cx),
                }
            }),
            DiffEvent::TopFile(Some(row)) => {
                let file = diff.read(cx).delegate().file_at(*row);
                self.tree.update(cx, |tree, cx| tree.set_current(file, cx));
            }
            DiffEvent::Expand { direction, .. } => {
                Toasts::push(StateTone::Idle, format!("expand {direction:?}"), cx);
            }
            DiffEvent::Action { .. } => {
                Toasts::push(StateTone::Idle, "load diff", cx);
            }
            DiffEvent::Comment { rows } => {
                Toasts::push(StateTone::Idle, format!("comment on rows {rows:?}"), cx);
            }
            _ => {}
        }
    }

    fn on_find(&mut self, _: Entity<FindBar>, event: &FindEvent, cx: &mut Context<Self>) {
        match event {
            FindEvent::Changed {
                query,
                case_sensitive,
            } => {
                let matches = self.diff.read(cx).delegate().find(query, *case_sensitive);
                let total = matches.len();
                let first = matches.first().map(|m| m.row);
                self.diff.update(cx, |diff, cx| {
                    diff.set_find(matches, (total > 0).then_some(0), cx);
                    if let Some(row) = first {
                        diff.reveal(row, cx);
                    }
                });
                let current = (total > 0).then_some(0);
                self.find.update(cx, |find, cx| {
                    find.set_count((!query.is_empty()).then_some((current, total)), cx)
                });
            }
            FindEvent::Close => {
                self.finding = false;
                cx.notify();
            }
            FindEvent::Next | FindEvent::Previous => {}
        }
    }
}

impl Render for ReviewPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let mode = self.diff.read(cx).mode();
        let chips = ["base", "v1", "v2", "v3", "v4"]
            .into_iter()
            .enumerate()
            .map(|(ix, label)| {
                RangeChip::new(label)
                    .tooltip(format!("Pushed by sphw, {} days ago", 5 - ix))
                    .fresh(ix == 4)
                    .struck(ix == 1)
            })
            .collect();
        let pick = cx.listener(|this: &mut Self, range: &(usize, usize), _, cx| {
            this.range = *range;
            cx.notify();
        });
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .px(px(12.0))
            .h(px(36.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(
                RangeStrip::new("revisions", chips, self.range)
                    .on_pick(move |range, window, cx| pick(&range, window, cx)),
            )
            .child(
                header_button(
                    match mode {
                        DiffMode::Unified => "Split",
                        DiffMode::Split => "Unified",
                    },
                    &theme,
                )
                .id("diff-mode")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let next = match mode {
                        DiffMode::Unified => DiffMode::Split,
                        DiffMode::Split => DiffMode::Unified,
                    };
                    this.diff.update(cx, |diff, cx| diff.set_mode(next, cx));
                })),
            )
            .child(
                header_button("Find", &theme)
                    .id("diff-find")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.finding = true;
                        let focus = this.find.read(cx).focus_handle(cx);
                        focus.focus(window, cx);
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                SplitButton::new("merge", "Squash and merge")
                    .icon(Icon::Merge)
                    .tone(StateTone::Success)
                    .on_click(|_, _, cx| {
                        Toasts::push(StateTone::Success, "merged", cx);
                    })
                    .on_menu(|_, _, cx| {
                        Toasts::push(StateTone::Idle, "merge methods…", cx);
                    }),
            );
        div().size_full().flex().flex_col().child(toolbar).child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_row()
                .child(
                    div()
                        .w(px(260.0))
                        .h_full()
                        .py(px(6.0))
                        .border_r_1()
                        .border_color(theme.border_primary)
                        .child(self.tree.clone()),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(self.diff.clone())
                        .when(self.finding, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .top(px(8.0))
                                    .right(px(16.0))
                                    .child(self.find.clone()),
                            )
                        }),
                ),
        )
    }
}

impl gpui::Focusable for ReviewPage {
    fn focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.diff.read(cx).focus_handle(cx)
    }
}
