//! A virtualized tree of file paths, such as a pull request's changed files: folders that hold
//! one folder are compressed into one row (`crates/ui/src/`), folders fold, and a fuzzy filter
//! narrows the tree to the paths that match, keeping their folders.
//!
//! The host gives the paths and, through a [`PathTreeDelegate`], what each row shows before and
//! after its name, such as a "viewed" box, counts and a status letter. Rows are one height, so
//! the tree is a [`uniform_list`](gpui::uniform_list) and only the rows in view are built.

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, HighlightStyle, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Point, Render, ScrollStrategy, SharedString, StyledText,
    UniformListScrollHandle, Window, div, prelude::*, uniform_list,
};

use crate::fuzzy::{FuzzyMatch, Positions};
use crate::{Icon, theme, ui_px};

/// A row's height.
pub const ROW_HEIGHT: f32 = 24.0;

/// How far each level is indented.
const INDENT: f32 = 12.0;

/// A file, by its index in the paths, or a folder, by its path with a trailing `/`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TreeItem {
    File(usize),
    Folder(SharedString),
}

/// A row of the tree as it is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeRow {
    pub item: TreeItem,
    pub depth: usize,
    /// A file's name, or a folder's name with the single folders inside it, each with a
    /// trailing `/`.
    pub label: SharedString,
    /// Whether a folder is folded; false for files.
    pub folded: bool,
    /// Byte offsets into the label of the characters the filter matched.
    pub matched: Positions,
}

#[derive(Clone, Debug)]
enum Kind {
    Folder(Vec<usize>),
    File(usize),
}

#[derive(Clone, Debug)]
struct Node {
    label: SharedString,
    /// A file's path, or a folder's with a trailing `/`.
    path: SharedString,
    kind: Kind,
}

/// The tree's structure, built once from the paths.
#[derive(Clone, Debug, Default)]
pub struct PathNodes {
    nodes: Vec<Node>,
    roots: Vec<usize>,
    paths: Vec<SharedString>,
}

impl PathNodes {
    /// The tree of `paths`: folders before files at each level, each by name, and folders
    /// holding only one folder compressed into it.
    pub fn new(paths: Vec<SharedString>) -> Self {
        let mut nodes: Vec<Node> = Vec::new();
        let mut roots = Vec::new();
        let mut folders: HashMap<String, usize> = HashMap::new();
        for (ix, path) in paths.iter().enumerate() {
            let mut parent: Option<usize> = None;
            let mut at = 0;
            let parts: Vec<&str> = path.split('/').collect();
            for (depth, part) in parts.iter().enumerate() {
                at += part.len() + 1;
                let last = depth + 1 == parts.len();
                let node = match last {
                    true => {
                        nodes.push(Node {
                            label: SharedString::from(part.to_string()),
                            path: path.clone(),
                            kind: Kind::File(ix),
                        });
                        nodes.len() - 1
                    }
                    false => {
                        let folder = &path[..at];
                        if let Some(&node) = folders.get(folder) {
                            parent = Some(node);
                            continue;
                        }
                        nodes.push(Node {
                            label: SharedString::from(format!("{part}/")),
                            path: SharedString::from(folder.to_string()),
                            kind: Kind::Folder(Vec::new()),
                        });
                        folders.insert(folder.to_string(), nodes.len() - 1);
                        nodes.len() - 1
                    }
                };
                match parent {
                    Some(p) => {
                        if let Kind::Folder(children) = &mut nodes[p].kind {
                            children.push(node);
                        }
                    }
                    None => roots.push(node),
                }
                parent = Some(node);
            }
        }
        let mut tree = Self {
            nodes,
            roots,
            paths,
        };
        let roots = std::mem::take(&mut tree.roots);
        tree.roots = roots.into_iter().map(|n| tree.compress(n)).collect();
        tree.sort_level(None);
        tree
    }

    /// Merges a folder holding just one folder into it, all the way down, and returns the
    /// node that stands for it.
    fn compress(&mut self, node: usize) -> usize {
        let Kind::Folder(children) = self.nodes[node].kind.clone() else {
            return node;
        };
        if let [only] = children[..]
            && let Kind::Folder(_) = self.nodes[only].kind
        {
            let label = format!("{}{}", self.nodes[node].label, self.nodes[only].label);
            self.nodes[only].label = label.into();
            return self.compress(only);
        }
        let children = children.into_iter().map(|c| self.compress(c)).collect();
        self.nodes[node].kind = Kind::Folder(children);
        node
    }

    fn sort_level(&mut self, folder: Option<usize>) {
        let mut level = match folder {
            None => std::mem::take(&mut self.roots),
            Some(f) => match &mut self.nodes[f].kind {
                Kind::Folder(children) => std::mem::take(children),
                Kind::File(_) => return,
            },
        };
        level.sort_by(|a, b| {
            let (a, b) = (&self.nodes[*a], &self.nodes[*b]);
            let is_file = |n: &Node| matches!(n.kind, Kind::File(_));
            (is_file(a), &a.label).cmp(&(is_file(b), &b.label))
        });
        for &child in &level {
            self.sort_level(Some(child));
        }
        match folder {
            None => self.roots = level,
            Some(f) => self.nodes[f].kind = Kind::Folder(level),
        }
    }

    /// The paths, in the order given.
    pub fn paths(&self) -> &[SharedString] {
        &self.paths
    }

    /// Every folder's path, from the top down.
    pub fn folders(&self) -> impl Iterator<Item = &SharedString> {
        self.nodes.iter().filter_map(|n| match n.kind {
            Kind::Folder(_) => Some(&n.path),
            Kind::File(_) => None,
        })
    }

    /// The rows shown with the folders in `folded` folded. With a `filter`, only the files
    /// whose paths match it show, under their folders, which are all open.
    pub fn rows(&self, folded: &HashSet<SharedString>, filter: &str) -> Vec<TreeRow> {
        let filter = filter.trim();
        let matches: Option<Vec<Option<FuzzyMatch>>> = (!filter.is_empty()).then(|| {
            self.paths
                .iter()
                .map(|p| FuzzyMatch::new(filter, p))
                .collect()
        });
        let mut rows = Vec::new();
        for &root in &self.roots {
            self.push(root, 0, folded, matches.as_deref(), &mut rows);
        }
        rows
    }

    /// Pushes `node`'s row and its children's, and returns whether it showed.
    fn push(
        &self,
        node: usize,
        depth: usize,
        folded: &HashSet<SharedString>,
        matches: Option<&[Option<FuzzyMatch>]>,
        rows: &mut Vec<TreeRow>,
    ) -> bool {
        let n = &self.nodes[node];
        match &n.kind {
            Kind::File(ix) => {
                let matched = match matches.map(|m| m[*ix].as_ref()) {
                    None => Positions::new(),
                    Some(None) => return false,
                    Some(Some(m)) => {
                        let start = n.path.len() - n.label.len();
                        m.positions
                            .iter()
                            .filter(|p| **p >= start)
                            .map(|p| p - start)
                            .collect()
                    }
                };
                rows.push(TreeRow {
                    item: TreeItem::File(*ix),
                    depth,
                    label: n.label.clone(),
                    folded: false,
                    matched,
                });
                true
            }
            Kind::Folder(children) => {
                let is_folded = matches.is_none() && folded.contains(&n.path);
                let at = rows.len();
                rows.push(TreeRow {
                    item: TreeItem::Folder(n.path.clone()),
                    depth,
                    label: n.label.clone(),
                    folded: is_folded,
                    matched: Positions::new(),
                });
                if is_folded {
                    return true;
                }
                let mut any = false;
                for &child in children {
                    any |= self.push(child, depth + 1, folded, matches, rows);
                }
                if matches.is_some() && !any {
                    rows.truncate(at);
                    return false;
                }
                true
            }
        }
    }
}

/// What a [`PathTree`] tells its host.
#[derive(Clone, Debug, PartialEq)]
pub enum PathTreeEvent {
    /// The file at this index of the paths was chosen, by a click or `enter`.
    Select(usize),
    /// A folder was folded or unfolded.
    Fold { folder: SharedString, folded: bool },
    /// A row was right-clicked at `position`, in window coordinates.
    ContextMenu {
        item: TreeItem,
        position: Point<Pixels>,
    },
}

/// What a [`PathTree`]'s rows show besides their names.
pub trait PathTreeDelegate: Sized + 'static {
    /// What comes before the name, such as a "viewed" box. Its clicks should stop
    /// propagating, so the row isn't chosen.
    fn leading(
        &mut self,
        _item: &TreeItem,
        _window: &mut Window,
        _cx: &mut Context<PathTree<Self>>,
    ) -> Option<AnyElement> {
        None
    }

    /// What ends the row, such as `+12 −3`, a status letter or a thread count.
    fn trailing(
        &mut self,
        _item: &TreeItem,
        _window: &mut Window,
        _cx: &mut Context<PathTree<Self>>,
    ) -> Option<AnyElement> {
        None
    }

    /// Whether the file at `ix` draws dimmed, such as one unchanged in the range shown.
    fn dimmed(&self, _ix: usize) -> bool {
        false
    }
}

/// The tree. See the [module docs](self).
pub struct PathTree<D: PathTreeDelegate> {
    delegate: D,
    nodes: PathNodes,
    folded: HashSet<SharedString>,
    filter: String,
    rows: Vec<TreeRow>,
    /// The row the keys move, shown once they have.
    cursor: Option<usize>,
    lit: bool,
    /// The file the host is showing, tinted.
    current: Option<usize>,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
}

impl<D: PathTreeDelegate> Focusable for PathTree<D> {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<D: PathTreeDelegate> EventEmitter<PathTreeEvent> for PathTree<D> {}

impl<D: PathTreeDelegate> PathTree<D> {
    pub fn new(paths: Vec<SharedString>, delegate: D, cx: &mut Context<Self>) -> Self {
        let nodes = PathNodes::new(paths);
        let rows = nodes.rows(&HashSet::new(), "");
        Self {
            delegate,
            nodes,
            folded: HashSet::new(),
            filter: String::new(),
            rows,
            cursor: None,
            lit: false,
            current: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    pub fn delegate(&self) -> &D {
        &self.delegate
    }

    /// The delegate, to change what rows show; the tree draws again.
    pub fn delegate_mut(&mut self, cx: &mut Context<Self>) -> &mut D {
        cx.notify();
        &mut self.delegate
    }

    /// The tree's structure.
    pub fn nodes(&self) -> &PathNodes {
        &self.nodes
    }

    /// The rows shown.
    pub fn rows(&self) -> &[TreeRow] {
        &self.rows
    }

    /// Replaces the paths, keeping the folds of folders still there.
    pub fn set_paths(&mut self, paths: Vec<SharedString>, cx: &mut Context<Self>) {
        self.nodes = PathNodes::new(paths);
        let folders: HashSet<&SharedString> = self.nodes.folders().collect();
        self.folded.retain(|f| folders.contains(f));
        self.current = self.current.filter(|c| *c < self.nodes.paths.len());
        self.rebuild(cx);
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Narrows the tree to the paths that fuzzily match `filter`; empty shows them all.
    pub fn set_filter(&mut self, filter: &str, cx: &mut Context<Self>) {
        if filter != self.filter {
            self.filter = filter.to_owned();
            self.rebuild(cx);
        }
    }

    pub fn is_folded(&self, folder: &str) -> bool {
        self.folded.contains(folder)
    }

    /// Folds or unfolds `folder`, a path with a trailing `/` as [`TreeItem::Folder`] holds,
    /// without telling the host.
    pub fn set_folded(&mut self, folder: SharedString, folded: bool, cx: &mut Context<Self>) {
        let changed = match folded {
            true => self.folded.insert(folder),
            false => self.folded.remove(&folder),
        };
        if changed {
            self.rebuild(cx);
        }
    }

    /// Marks the file at `ix` as the one shown, and scrolls to it.
    pub fn set_current(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        if ix == self.current {
            return;
        }
        self.current = ix;
        if let Some(row) = self.row_of_file(ix) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn row_of_file(&self, ix: Option<usize>) -> Option<usize> {
        let ix = ix?;
        self.rows.iter().position(|r| r.item == TreeItem::File(ix))
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let cursor = self
            .cursor
            .and_then(|c| self.rows.get(c))
            .map(|r| r.item.clone());
        self.rows = self.nodes.rows(&self.folded, &self.filter);
        self.cursor = cursor
            .and_then(|item| self.rows.iter().position(|r| r.item == item))
            .or_else(|| (!self.rows.is_empty() && self.cursor.is_some()).then_some(0));
        cx.notify();
    }

    fn toggle(&mut self, folder: SharedString, cx: &mut Context<Self>) {
        let folded = !self.folded.contains(&folder);
        self.set_folded(folder.clone(), folded, cx);
        cx.emit(PathTreeEvent::Fold { folder, folded });
    }

    fn choose(&mut self, row: usize, cx: &mut Context<Self>) {
        self.cursor = Some(row);
        match self.rows.get(row).map(|r| r.item.clone()) {
            Some(TreeItem::File(ix)) => cx.emit(PathTreeEvent::Select(ix)),
            Some(TreeItem::Folder(folder)) => self.toggle(folder, cx),
            None => {}
        }
        cx.notify();
    }

    /// Moves the cursor `by` rows and shows it.
    pub fn move_cursor(&mut self, by: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() as isize - 1;
        let next = match self.cursor {
            None if by >= 0 => 0,
            None => last,
            Some(c) => (c as isize + by).clamp(0, last),
        };
        self.cursor = Some(next as usize);
        self.lit = true;
        self.scroll
            .scroll_to_item(next as usize, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let row = self.cursor.and_then(|c| self.rows.get(c)).cloned();
        match (event.keystroke.key.as_str(), row) {
            ("down" | "j", _) => self.move_cursor(1, cx),
            ("up" | "k", _) => self.move_cursor(-1, cx),
            ("enter" | "space", Some(_)) => self.choose(self.cursor.unwrap_or(0), cx),
            ("left" | "h", Some(row)) => match row.item {
                TreeItem::Folder(folder) if !row.folded => self.toggle(folder, cx),
                _ => {
                    // To the parent: the nearest row above, one level up.
                    let at = self.cursor.unwrap_or(0);
                    if let Some(parent) = self.rows[..at]
                        .iter()
                        .rposition(|r| r.depth + 1 == row.depth)
                    {
                        self.move_cursor(parent as isize - at as isize, cx);
                    }
                }
            },
            ("right" | "l", Some(row)) => match row.item {
                TreeItem::Folder(folder) if row.folded => self.toggle(folder, cx),
                TreeItem::Folder(_) => self.move_cursor(1, cx),
                TreeItem::File(_) => return,
            },
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_rows(
        &mut self,
        range: std::ops::Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = theme(cx);
        range
            .filter_map(|ix| {
                let row = self.rows.get(ix)?.clone();
                let leading = self.delegate.leading(&row.item, window, cx);
                let trailing = self.delegate.trailing(&row.item, window, cx);
                let (chevron, color) = match &row.item {
                    TreeItem::Folder(_) => (
                        Some(match row.folded {
                            true => Icon::ChevronRight,
                            false => Icon::ChevronDown,
                        }),
                        theme.text_secondary,
                    ),
                    TreeItem::File(f) if self.delegate.dimmed(*f) => (None, theme.text_tertiary),
                    TreeItem::File(_) => (None, theme.text_primary),
                };
                let current = matches!(row.item, TreeItem::File(f) if Some(f) == self.current);
                let cursor = self.lit && self.cursor == Some(ix);
                let label = StyledText::new(row.label.clone()).with_highlights(
                    row.matched
                        .iter()
                        .filter_map(|&p| {
                            let c = row.label[p..].chars().next()?;
                            Some((
                                p..p + c.len_utf8(),
                                HighlightStyle {
                                    color: Some(theme.text_primary),
                                    font_weight: Some(gpui::FontWeight::BOLD),
                                    ..HighlightStyle::default()
                                },
                            ))
                        })
                        .collect::<Vec<_>>(),
                );
                let hover = theme.selection_bg;
                let item = row.item.clone();
                let row = div()
                    .id(("path-tree-row", ix))
                    .size_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(ui_px(6.0))
                    .pl(ui_px(8.0 + row.depth as f32 * INDENT))
                    .pr(ui_px(8.0))
                    .rounded(ui_px(crate::CONTROL_RADIUS))
                    .when(current, |d| d.bg(theme.selection_bg))
                    .when(cursor, |d| d.border_1().border_color(theme.focus_ring()))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(
                        div()
                            .flex_none()
                            .w(ui_px(12.0))
                            .children(chevron.map(|c| c.svg(10.0, theme.text_secondary))),
                    )
                    .children(leading)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(color)
                            .child(label),
                    )
                    .children(trailing)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.lit = false;
                        this.choose(ix, cx);
                    }))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.cursor = Some(ix);
                            cx.stop_propagation();
                            cx.emit(PathTreeEvent::ContextMenu {
                                item: item.clone(),
                                position: event.position,
                            });
                            cx.notify();
                        }),
                    );
                // The list sizes an item to its content unless told, and the row's tint and
                // trailing content belong to the tree's whole width.
                Some(
                    div()
                        .w_full()
                        .h(ui_px(ROW_HEIGHT))
                        .px(ui_px(4.0))
                        .child(row)
                        .into_any_element(),
                )
            })
            .collect()
    }
}

impl<D: PathTreeDelegate> Render for PathTree<D> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        div()
            .id("path-tree")
            .key_context("PathTree")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .size_full()
            .text_size(ui_px(12.0))
            .text_color(theme.text_primary)
            .child(
                uniform_list(
                    "path-tree-rows",
                    self.rows.len(),
                    cx.processor(Self::render_rows),
                )
                .track_scroll(&self.scroll)
                .size_full(),
            )
            .child(crate::Scrollbar::following(
                "path-tree-scrollbar",
                gpui::Axis::Vertical,
                &self.scroll.0.borrow().base_handle,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(paths: &[&str]) -> PathNodes {
        PathNodes::new(
            paths
                .iter()
                .map(|p| SharedString::from(p.to_string()))
                .collect(),
        )
    }

    fn labels(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|r| format!("{}{}", "  ".repeat(r.depth), r.label))
            .collect()
    }

    const PATHS: &[&str] = &[
        "crates/circular-ui/src/views/changes.rs",
        "crates/circular-ui/src/app.rs",
        "crates/circular-ui/src/views/thread.rs",
        "Cargo.lock",
        "crates/circular-types/src/pull.rs",
        "plans/17-pr-review-ui.md",
    ];

    #[test]
    fn single_folders_compress_and_folders_come_first() {
        let rows = tree(PATHS).rows(&HashSet::new(), "");
        assert_eq!(
            labels(&rows),
            vec![
                "crates/",
                "  circular-types/src/",
                "    pull.rs",
                "  circular-ui/src/",
                "    views/",
                "      changes.rs",
                "      thread.rs",
                "    app.rs",
                "plans/",
                "  17-pr-review-ui.md",
                "Cargo.lock",
            ]
        );
        // A compressed folder is known by its deepest path.
        assert_eq!(
            rows[1].item,
            TreeItem::Folder("crates/circular-types/src/".into())
        );
        assert_eq!(rows[2].item, TreeItem::File(4));
    }

    #[test]
    fn a_chain_of_single_folders_from_the_root_compresses() {
        let rows = tree(&["a/b/c/one.rs", "a/b/c/two.rs"]).rows(&HashSet::new(), "");
        assert_eq!(labels(&rows), vec!["a/b/c/", "  one.rs", "  two.rs"]);
    }

    #[test]
    fn folded_folders_hide_their_rows() {
        let nodes = tree(PATHS);
        let folded: HashSet<SharedString> = ["crates/circular-ui/src/".into()].into();
        let rows = nodes.rows(&folded, "");
        assert_eq!(
            labels(&rows),
            vec![
                "crates/",
                "  circular-types/src/",
                "    pull.rs",
                "  circular-ui/src/",
                "plans/",
                "  17-pr-review-ui.md",
                "Cargo.lock",
            ]
        );
        assert!(rows[3].folded);
    }

    #[test]
    fn the_filter_keeps_matching_files_and_their_folders_open() {
        let nodes = tree(PATHS);
        // Folds don't hide matches.
        let folded: HashSet<SharedString> = ["crates/".into()].into();
        let rows = nodes.rows(&folded, "thread");
        assert_eq!(
            labels(&rows),
            vec![
                "crates/",
                "  circular-ui/src/",
                "    views/",
                "      thread.rs"
            ]
        );
        // The match is marked in the file's name.
        assert_eq!(&rows[3].matched[..], &[0, 1, 2, 3, 4, 5]);
        assert!(nodes.rows(&HashSet::new(), "zzz").is_empty());
        // Fuzzy: initials across the path.
        let rows = nodes.rows(&HashSet::new(), "cuapp");
        assert_eq!(rows.last().map(|r| r.label.as_ref()), Some("app.rs"));
    }
}
