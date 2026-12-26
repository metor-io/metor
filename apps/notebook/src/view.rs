//! Draws a notebook and edits it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AnyEntity, App, Bounds, Context, DispatchPhase, Entity, FocusHandle, Focusable,
    HitboxBehavior, KeyDownEvent, MouseButton, Pixels, Point, ScrollEvent, ScrollHandle,
    SharedString, Task, Window, WindowBounds, WindowOptions, canvas, div, point, prelude::*, px,
    size,
};
use metor_gpui::button::{icon_button, pressable};
use metor_gpui::table::{Column, ColumnSort, Table, TableDelegate};
use metor_gpui::{Editor, Icon, StateTone, TextField, TextFieldHost, Theme, Toasts, theme};
use metor_panel::connections::ConnectionStatus;
use metor_panel::inspector::rows::{CommandRow, InspectorRow};
use metor_panel::inspector::{
    InspectEntity, Inspector, InspectorMode, InspectorRequest, OpenInspectorGlobal,
    reflect::rows_for_any_entity,
};
use metor_panel::temporal::{TimeAction, model};
use metor_panel::views::dashboard::{WidgetKind, WidgetLive, WidgetRegistry};
use metor_panel::{Session, temporal};

use crate::chart::{self, Published};
use crate::document::{Cell, CellId, Content, Document, Edit};
use crate::file;
use crate::python::{Checked, Python};
use crate::query::{self, Queries};
use crate::sql::{Rows, Source};

const PAGE_WIDTH: f32 = 960.0;
const PANEL_HEIGHT: f32 = 300.0;
const ROW_HEIGHT: f32 = 24.0;
/// The most rows a result shows without scrolling.
const ROWS_SHOWN: usize = 12;
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// Typing with no pause longer than this is undone in one step.
const UNDO_PAUSE: Duration = Duration::from_millis(600);

/// The panel views offered as blocks: the name in the menu and the widget kind.
const PANELS: [(&str, &str); 8] = [
    ("Plot", "plot"),
    ("XY plot", "xy_plot"),
    ("List plot", "list_plot"),
    ("Spectrogram", "spectrogram"),
    ("Timeline", "timeline"),
    ("Table", "table"),
    ("Gauge", "gauge"),
    ("Meter", "meter"),
];

/// Where a notebook is stored, and what is there.
#[derive(Default)]
pub struct File {
    pub path: Option<PathBuf>,
    /// The file as last read or written; `None` while there is none.
    pub saved: Option<String>,
}

/// Opens a window on `document`. Its queries run on `server`, or on the session's own
/// database without one.
pub fn open(
    session: Session,
    server: Option<SocketAddr>,
    document: Document,
    file: File,
    cx: &mut App,
) {
    let bounds = Bounds::centered(None, size(px(1200.0), px(860.0)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(gpui::TitlebarOptions {
            title: Some("Metor Notebook".into()),
            ..gpui::TitlebarOptions::default()
        }),
        app_id: Some("metor-notebook".into()),
        ..WindowOptions::default()
    };
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
    cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| NotebookView::new(session, server, document, file, cx));
        let host = view.downgrade();
        cx.set_global(OpenInspectorGlobal(Arc::new(move |request, window, cx| {
            // Asked for by views the notebook may be drawing.
            let host = host.clone();
            window.defer(cx, move |window, cx| {
                let _ = host.update(cx, |view, cx| view.inspect(request, window, cx));
            });
        })));
        let closing = view.downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = closing.update(cx, |view, cx| view.save(cx));
            true
        });
        view.focus_handle(cx).focus(window, cx);
        view
    })
    .detach_and_log_err(cx);
    cx.activate(true);
}

/// A query's rows, drawn by [`Table`].
struct RowsTable(Arc<Rows>);

impl TableDelegate for RowsTable {
    fn columns(&self) -> Vec<Column> {
        let Some(schema) = self.0.schema() else {
            return Vec::new();
        };
        schema
            .fields()
            .iter()
            .map(|field| Column::new(field.name().clone(), 240.0))
            .collect()
    }

    fn rows_count(&self) -> usize {
        self.0.count
    }

    fn row_height(&self) -> Pixels {
        px(ROW_HEIGHT)
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        div()
            .px(px(8.0))
            .truncate()
            .child(self.0.text(row_ix, col_ix))
            .into_any_element()
    }

    fn sort_column(&mut self, _: usize, _: ColumnSort, _: &mut Context<Table<Self>>) {}
}

/// How often a query can repeat: the menu's label and the seconds.
const REFRESH: [(&str, Option<u32>); 4] = [
    ("Run on request", None),
    ("Run every 5 s", Some(5)),
    ("Run every 30 s", Some(30)),
    ("Run every 5 min", Some(300)),
];

struct Answer {
    rows: Arc<Rows>,
    took: Duration,
    table: Entity<Table<RowsTable>>,
    /// Made when the first plot shows the result.
    published: Option<Result<Rc<Published>, SharedString>>,
}

/// A query cell's last result, which stays while the next one runs.
#[derive(Default)]
struct Output {
    /// Dropping the task stops waiting for the query.
    running: Option<Task<()>>,
    result: Option<Result<Answer, SharedString>>,
    /// When the last run ended.
    ended: Option<Instant>,
}

/// The texts an editor can go back and forward to.
#[derive(Default)]
struct History {
    /// Each with the cursor at the time.
    undo: Vec<(String, usize)>,
    redo: Vec<(String, usize)>,
    last: Option<Instant>,
}

impl History {
    /// Notes that the text was `text` before an edit at `now`.
    fn record(&mut self, text: &str, cursor: usize, now: Instant) {
        let typing = self.last.is_some_and(|last| now - last < UNDO_PAUSE);
        if !typing {
            self.undo.push((text.to_string(), cursor));
        }
        self.last = Some(now);
        self.redo.clear();
    }

    /// The text to go to, given the one there now.
    fn step(&mut self, back: bool, text: &str, cursor: usize) -> Option<(String, usize)> {
        let (from, to) = match back {
            true => (&mut self.undo, &mut self.redo),
            false => (&mut self.redo, &mut self.undo),
        };
        let next = from.pop()?;
        to.push((text.to_string(), cursor));
        self.last = None;
        Some(next)
    }
}

/// What a cell needs to be drawn beside its [`Content`].
#[derive(Default)]
struct CellView {
    editor: Option<Editor>,
    history: History,
    /// The query as last run, which is what other cells use while this one is edited.
    committed: String,
    output: Output,
    panel: Option<Result<WidgetLive, SharedString>>,
    /// The result `panel` was built on.
    bound: Option<Rc<Published>>,
    checked: Checked,
}

/// A notebook in a window.
pub struct NotebookView {
    session: Session,
    server: Option<SocketAddr>,
    document: Document,
    file: File,
    /// Whether the file was found changed by someone else, which stops saving over it.
    conflict: bool,
    cells: HashMap<CellId, CellView>,
    /// The cell being typed in.
    active: Option<CellId>,
    /// The query cell whose name is being typed, and the field for it.
    naming: Option<(CellId, TextField)>,
    /// The time range as last seen.
    range: String,
    /// Whether the cells ran after opening.
    opened: bool,
    /// Away while it checks in the background.
    python: Option<Python>,
    /// Whether the Python cells changed since the last check began.
    stale: bool,
    inspector: Option<Entity<Inspector>>,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl Focusable for NotebookView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TextFieldHost for NotebookView {
    fn text_field(&mut self) -> Option<&mut TextField> {
        if let Some((_, field)) = &mut self.naming {
            return Some(field);
        }
        let cell = self.cells.get_mut(&self.active?)?;
        cell.editor.as_mut().map(|editor| &mut editor.field)
    }

    fn text_field_changed(&mut self, cx: &mut Context<Self>) {
        match self.naming {
            Some(_) => cx.notify(),
            None => self.typed(cx),
        }
    }
}

impl NotebookView {
    pub fn new(
        session: Session,
        server: Option<SocketAddr>,
        document: Document,
        file: File,
        cx: &mut Context<Self>,
    ) -> Self {
        let range = document.range();
        if let Some(range) = range
            && let Err(err) = model::parse_range(range, &model::ParseContext::utc())
                .and_then(|range| temporal::dispatch(&session, TimeAction::Range(range), cx))
        {
            let said = format!("The time range `{range}` was not used: {err}");
            Toasts::push(StateTone::Failure, said, cx);
        }
        cx.observe(session.connections(), |view, _, cx| {
            view.open_cells(cx);
            cx.notify();
        })
        .detach();
        cx.observe(session.temporal(), |view, _, cx| view.follow_range(cx))
            .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SAVE_EVERY).await;
                let tick = this.update(cx, |view, cx| {
                    view.save(cx);
                    view.repeat(cx);
                });
                if tick.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.on_app_quit(|view, cx| {
            view.save(cx);
            async {}
        })
        .detach();
        let mut view = Self {
            range: temporal::config(&session, cx).range.to_string(),
            session,
            server,
            naming: None,
            opened: false,
            document: Document::default(),
            file,
            conflict: false,
            cells: HashMap::new(),
            active: None,
            python: Some(Python::default()),
            stale: false,
            inspector: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        };
        view.document.apply(Edit::SetRange {
            range: document.range().map(str::to_string),
        });
        let mut after = None;
        for cell in document.cells() {
            view.insert(after, cell.clone(), cx);
            after = Some(cell.id);
        }
        view.open_cells(cx);
        view
    }

    /// Runs every query once there is something to run them on.
    fn open_cells(&mut self, cx: &mut Context<Self>) {
        let connections = self.session.connections().read(cx);
        let mut active = connections.active().iter();
        let ready = self.server.is_none()
            || active.any(|active| active.status() == ConnectionStatus::Connected);
        if ready && !self.opened {
            self.opened = true;
            self.run_all(cx);
        }
    }

    /// Keeps the document's time range, and runs the queries that use it when it changes.
    fn follow_range(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let range = temporal::config(&self.session, cx).range.to_string();
        if range == self.range {
            return;
        }
        self.range = range.clone();
        self.document.apply(Edit::SetRange { range: Some(range) });
        let queries = self.queries();
        self.run_where(|_, text| query::uses(text, &queries).range, cx);
    }

    /// Runs the queries whose time to repeat has come.
    fn repeat(&mut self, cx: &mut Context<Self>) {
        let due: Vec<CellId> = self
            .document
            .cells()
            .iter()
            .filter(|cell| match (&cell.content, self.cells.get(&cell.id)) {
                (
                    Content::Sql {
                        refresh: Some(seconds),
                        ..
                    },
                    Some(live),
                ) => {
                    let wait = Duration::from_secs((*seconds).into());
                    let ended = live.output.ended;
                    live.output.running.is_none() && ended.is_some_and(|at| at.elapsed() >= wait)
                }
                _ => false,
            })
            .map(|cell| cell.id)
            .collect();
        for id in due {
            self.run_with_users(id, cx);
        }
    }

    /// The queries other cells can use. Of two with one name, the first has it.
    fn queries(&self) -> Queries {
        let mut queries = Queries::new();
        for cell in self.document.cells() {
            if let Content::Sql { name, .. } = &cell.content
                && let Some(live) = self.cells.get(&cell.id)
            {
                let query = || live.committed.clone();
                queries.entry(name.clone()).or_insert_with(query);
            }
        }
        queries
    }

    /// The query cell whose result is called `name`.
    fn named(&self, name: &str) -> Option<CellId> {
        let mut cells = self.document.cells().iter();
        cells
            .find(|cell| matches!(&cell.content, Content::Sql { name: n, .. } if n == name))
            .map(|cell| cell.id)
    }

    fn unused_name(&self) -> String {
        (1..)
            .map(|n| format!("query_{n}"))
            .find(|name| self.named(name).is_none())
            .expect("there are more names than cells")
    }

    fn insert(&mut self, after: Option<CellId>, cell: Cell, cx: &mut Context<Self>) {
        let editor = cell.content.text().map(|text| {
            let mut editor = match cell.content {
                Content::Sql { .. } => Editor::code("sql", "select …", cx),
                Content::Python { .. } => Editor::code("python", "@system …", cx),
                _ => Editor::new("Write something…", cx),
            };
            editor.field.set_text(text);
            editor.field.take_edits();
            editor
        });
        let panel = match &cell.content {
            Content::Panel {
                widget,
                config,
                source: None,
            } => Some(self.build(widget, config, cx)),
            _ => None,
        };
        let bound = matches!(
            cell.content,
            Content::Panel {
                source: Some(_),
                ..
            }
        );
        let id = cell.id;
        let python = matches!(cell.content, Content::Python { .. });
        self.cells.insert(
            cell.id,
            CellView {
                editor,
                panel,
                committed: cell.content.text().unwrap_or_default().to_string(),
                ..CellView::default()
            },
        );
        self.document.apply(Edit::Insert { after, cell });
        if python {
            self.check(cx);
        }
        if bound {
            self.bind(id, cx);
        }
        cx.notify();
    }

    /// Builds a panel view from the config the panel saves for it.
    fn build(&self, widget: &str, config: &str, cx: &mut App) -> Result<WidgetLive, SharedString> {
        let kind = WidgetKind::new(widget.to_string());
        let spec = cx.global::<WidgetRegistry>().spec(&kind);
        let spec = spec.ok_or_else(|| format!("There is no panel view called {widget}."))?;
        Ok((spec.build)(config, &self.session, cx))
    }

    /// Adds an empty cell and starts on it: typing, or its settings for a panel view.
    fn add(
        &mut self,
        after: Option<CellId>,
        content: Content,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let types = content.text().is_some();
        let cell = Cell::new(content);
        let id = cell.id;
        self.insert(after, cell, cx);
        if types {
            self.activate(id, 0, window, cx);
        } else if let Some(Ok(live)) = &self.cells[&id].panel {
            let rows = rows_for_any_entity(&live.inspect, &self.session, cx).unwrap_or_default();
            let mode = InspectorMode::Centered;
            self.inspect(InspectorRequest { rows, mode }, window, cx);
        }
    }

    fn remove(&mut self, id: CellId, cx: &mut Context<Self>) {
        let users = self.users(id);
        self.document.apply(Edit::Remove { id });
        self.cells.remove(&id);
        if self.active == Some(id) {
            self.active = None;
        }
        if self.naming.as_ref().is_some_and(|(cell, _)| *cell == id) {
            self.naming = None;
        }
        self.check(cx);
        self.settle(users, cx);
        cx.notify();
    }

    /// Moves a cell one place up or down.
    fn shift(&mut self, id: CellId, down: bool, cx: &mut Context<Self>) {
        let cells = self.document.cells();
        let Some(ix) = self.document.position(id) else {
            return;
        };
        let after = match down {
            true => match cells.get(ix + 1) {
                Some(next) => Some(next.id),
                None => return,
            },
            false if ix == 0 => return,
            false => ix.checked_sub(2).map(|before| cells[before].id),
        };
        self.document.apply(Edit::Move { id, after });
        self.check(cx);
        cx.notify();
    }

    /// Stops typing, and runs what was typed if it changed.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.finish_naming(cx);
        if let Some(id) = self.active.take()
            && self.changed(id)
        {
            self.commit(id, cx);
        }
        cx.notify();
    }

    /// Whether a query was edited since it last ran.
    fn changed(&self, id: CellId) -> bool {
        let content = self.document.cell(id).map(|cell| &cell.content);
        let committed = self.cells.get(&id).map(|cell| &cell.committed);
        matches!(content, Some(Content::Sql { text, .. }) if Some(text) != committed)
    }

    fn start_naming(&mut self, id: CellId, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(cx);
        if let Some(Content::Sql { name, .. }) = self.document.cell(id).map(|c| &c.content) {
            let mut field = TextField::new("name", cx);
            field.set_text(name.clone());
            self.naming = Some((id, field));
            self.focus.focus(window, cx);
        }
    }

    /// Takes the typed name, if it can be one. Plots of the result follow it.
    fn finish_naming(&mut self, cx: &mut Context<Self>) {
        let Some((id, field)) = self.naming.take() else {
            return;
        };
        let new = field.text.trim().to_string();
        let Some(Content::Sql { name: old, .. }) = self.document.cell(id).map(|c| &c.content)
        else {
            return;
        };
        if *old == new {
            return;
        }
        let refused = match self.named(&new) {
            _ if !query::is_name(&new) => "A name is lowercase letters, digits and underscores.",
            Some(_) => "Another query has that name.",
            None => "",
        };
        if !refused.is_empty() {
            Toasts::push(StateTone::Failure, refused, cx);
            return;
        }
        // Of two cells with the old name, plots show the first one's result.
        let owner = self.named(old) == Some(id);
        let mut edits = vec![Edit::SetName {
            id,
            name: new.clone(),
        }];
        for cell in self.document.cells() {
            if let Content::Panel { source, .. } = &cell.content
                && owner
                && source.as_ref() == Some(old)
            {
                edits.push(Edit::SetSource {
                    id: cell.id,
                    source: Some(new.clone()),
                });
            }
        }
        let mut affected = self.users(id);
        for edit in edits {
            self.document.apply(edit);
        }
        affected.extend(self.users(id));
        affected.push(id);
        self.settle(affected, cx);
    }

    fn activate(&mut self, id: CellId, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active != Some(id) || self.naming.is_some() {
            self.leave(cx);
        }
        self.active = Some(id);
        if let Some(field) = self.text_field() {
            field.press(offset.min(field.text.len()), 1, false);
            field.release();
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Takes what was typed in the active editor into the document.
    fn typed(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.active else { return };
        let Some(cell) = self.cells.get_mut(&id) else {
            return;
        };
        let Some(editor) = &mut cell.editor else {
            return;
        };
        let edits = editor.field.take_edits();
        let before = self.document.cell(id).and_then(|c| c.content.text());
        if let Some(before) = before
            && before != editor.field.text
        {
            let cursor = edits.first().map_or(before.len(), |edit| edit.range.end);
            cell.history
                .record(before, cursor.min(before.len()), Instant::now());
            let text = editor.field.text.clone();
            self.set_text(id, text, cx);
        }
        cx.notify();
    }

    fn set_text(&mut self, id: CellId, text: String, cx: &mut Context<Self>) {
        self.document.apply(Edit::SetText { id, text });
        let content = self.document.cell(id).map(|cell| &cell.content);
        if matches!(content, Some(Content::Python { .. })) {
            self.check(cx);
        }
    }

    fn undo(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(id) = self.active else { return };
        let Some(cell) = self.cells.get_mut(&id) else {
            return;
        };
        let Some(editor) = &mut cell.editor else {
            return;
        };
        let field = &mut editor.field;
        let Some((text, cursor)) = cell.history.step(back, &field.text, field.cursor) else {
            return;
        };
        field.set_text(text.clone());
        field.take_edits();
        (field.cursor, field.mark) = (cursor, cursor);
        self.set_text(id, text, cx);
        cx.notify();
    }

    /// Compiles the Python cells in the background. Changes made meanwhile are checked after.
    fn check(&mut self, cx: &mut Context<Self>) {
        self.stale = true;
        let Some(mut python) = self.python.take() else {
            return;
        };
        self.stale = false;
        let cells: Vec<(CellId, String)> = self
            .document
            .cells()
            .iter()
            .filter_map(|cell| match &cell.content {
                Content::Python { text } => Some((cell.id, text.clone())),
                _ => None,
            })
            .collect();
        let check = cx.background_spawn(async move {
            let texts: Vec<_> = cells.iter().map(|(id, text)| (*id, &text[..])).collect();
            let checked = python.check(&texts);
            (python, checked)
        });
        cx.spawn(async move |this, cx| {
            let (python, checked) = check.await;
            let _ = this.update(cx, |view, cx| {
                view.python = Some(python);
                for (id, checked) in checked {
                    if let Some(cell) = view.cells.get_mut(&id) {
                        cell.checked = checked;
                    }
                }
                if view.stale {
                    view.check(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The query cells that use `id`'s result, directly or through others.
    fn users(&self, id: CellId) -> Vec<CellId> {
        let name = match self.document.cell(id).map(|cell| &cell.content) {
            Some(Content::Sql { name, .. }) if self.named(name) == Some(id) => name,
            _ => return Vec::new(),
        };
        let queries = self.queries();
        let cells = self.document.cells().iter();
        cells
            .filter(|cell| cell.id != id && matches!(cell.content, Content::Sql { .. }))
            .filter(|cell| {
                let text = self.cells.get(&cell.id).map(|cell| &cell.committed);
                text.is_some_and(|text| query::uses(text, &queries).results.contains(name))
            })
            .map(|cell| cell.id)
            .collect()
    }

    /// Runs `ids` again, and draws the plots whose result came or went.
    fn settle(&mut self, mut ids: Vec<CellId>, cx: &mut Context<Self>) {
        ids.sort_by_key(|id| self.document.position(*id));
        ids.dedup();
        for id in ids {
            self.run(id, cx);
        }
        self.bind_all(None, cx);
    }

    /// Runs a cell as it is now, and those that use its result.
    fn commit(&mut self, id: CellId, cx: &mut Context<Self>) {
        let Some(Content::Sql { text, .. }) = self.document.cell(id).map(|c| &c.content) else {
            return;
        };
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.committed = text.clone();
        }
        self.run_with_users(id, cx);
    }

    fn run_with_users(&mut self, id: CellId, cx: &mut Context<Self>) {
        for id in std::iter::once(id).chain(self.users(id)) {
            self.run(id, cx);
        }
    }

    /// Runs the query cells whose committed text `pick` takes.
    fn run_where(&mut self, pick: impl Fn(CellId, &str) -> bool, cx: &mut Context<Self>) {
        let cells = self.document.cells().iter();
        let ids: Vec<CellId> = cells
            .filter(|cell| matches!(cell.content, Content::Sql { .. }))
            .filter(|cell| {
                let text = self.cells.get(&cell.id).map(|live| &live.committed);
                text.is_some_and(|text| pick(cell.id, text))
            })
            .map(|cell| cell.id)
            .collect();
        for id in ids {
            self.run(id, cx);
        }
    }

    /// Runs a cell's committed query.
    fn run(&mut self, id: CellId, cx: &mut Context<Self>) {
        let Some(Content::Sql { name, .. }) = self.document.cell(id).map(|c| &c.content) else {
            return;
        };
        let taken = self.named(name) != Some(id);
        let queries = self.queries();
        let Some(cell) = self.cells.get_mut(&id) else {
            return;
        };
        if cell.committed.trim().is_empty() {
            cell.output = Output::default();
            return self.answered(id, cx);
        }
        let range = temporal::snapshot(&self.session, cx).range;
        let range = range.map(|range| range.start.0..range.end.0);
        let composed = match taken {
            true => Err(format!("Another query is already called {name}.")),
            false => query::compose(&cell.committed, &queries, range),
        };
        let query = match composed {
            Ok(query) => query,
            Err(err) => {
                cell.output = Output {
                    result: Some(Err(err.into())),
                    ended: Some(Instant::now()),
                    running: None,
                };
                return self.answered(id, cx);
            }
        };
        let source = match self.server {
            Some(addr) => Source::Remote(addr),
            None => Source::Local(self.session.db().clone()),
        };
        let started = Instant::now();
        let query = source.run(query);
        cell.output.running = Some(cx.spawn(async move |this, cx| {
            let result = query.await;
            let _ = this.update(cx, |view, cx| {
                let Some(cell) = view.cells.get_mut(&id) else {
                    return;
                };
                let took = started.elapsed();
                cell.output.running = None;
                cell.output.ended = Some(Instant::now());
                match (result, &mut cell.output.result) {
                    // The same rows again: the plots of them stay as they are.
                    (Ok(rows), Some(Ok(old))) if rows.batches == old.rows.batches => {
                        old.took = took;
                        cx.notify();
                        return;
                    }
                    (Ok(rows), result) => {
                        let rows = Arc::new(rows);
                        *result = Some(Ok(Answer {
                            table: cx.new(|_| Table::new(RowsTable(rows.clone()))),
                            rows,
                            took,
                            published: None,
                        }));
                    }
                    (Err(err), result) => *result = Some(Err(err.into())),
                }
                view.answered(id, cx);
            });
        }));
        cx.notify();
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        for (id, cell) in &mut self.cells {
            if let Some(Content::Sql { text, .. }) = self.document.cell(*id).map(|c| &c.content) {
                cell.committed = text.clone();
            }
        }
        self.run_where(|_, _| true, cx);
    }

    /// Draws the plots of a cell's new result.
    fn answered(&mut self, id: CellId, cx: &mut Context<Self>) {
        if let Some(Content::Sql { name, .. }) = self.document.cell(id).map(|c| &c.content) {
            let name = name.clone();
            self.bind_all(Some(&name), cx);
        }
        cx.notify();
    }

    /// Draws the plots of the result called `name`, or of any result.
    fn bind_all(&mut self, name: Option<&str>, cx: &mut Context<Self>) {
        let cells = self.document.cells().iter();
        let plots: Vec<CellId> = cells
            .filter(|cell| match &cell.content {
                Content::Panel {
                    source: Some(source),
                    ..
                } => name.is_none_or(|name| name == source),
                _ => false,
            })
            .map(|cell| cell.id)
            .collect();
        for id in plots {
            self.bind(id, cx);
        }
    }

    /// Writes the result called `name` where plots can draw it. `None` while it has none.
    fn publish(&mut self, name: &str) -> Option<Result<Rc<Published>, SharedString>> {
        let Some(id) = self.named(name) else {
            return Some(Err(format!("There is no query called {name}.").into()));
        };
        match self.cells.get_mut(&id)?.output.result.as_mut()? {
            Err(_) => Some(Err(format!("{name} has an error.").into())),
            Ok(answer) => {
                let publish = || {
                    chart::publish(&answer.rows, self.session.db())
                        .map(Rc::new)
                        .map_err(SharedString::from)
                };
                Some(answer.published.get_or_insert_with(publish).clone())
            }
        }
    }

    /// Builds a plot on the latest run of its result, if that is new to it.
    fn bind(&mut self, id: CellId, cx: &mut Context<Self>) {
        // What was changed in the old plot goes on in the new one.
        self.read_panels(cx);
        let Some(Content::Panel {
            widget,
            source: Some(source),
            ..
        }) = self.document.cell(id).map(|cell| cell.content.clone())
        else {
            return;
        };
        let published = self.publish(&source);
        let (panel, bound) = match published {
            None => (None, None),
            Some(Err(err)) => (Some(Err(err)), None),
            Some(Ok(published)) => {
                let old = self.cells.get(&id).and_then(|cell| cell.bound.as_ref());
                if old.is_some_and(|old| Rc::ptr_eq(old, &published)) {
                    return;
                }
                let config = self.stored_config(id, &published, cx);
                let panel = config
                    .and_then(|config| chart::bind(&config, &published))
                    .map_err(SharedString::from)
                    .and_then(|config| self.build(&widget, &config, cx));
                (Some(panel), Some(published))
            }
        };
        if let Some(cell) = self.cells.get_mut(&id) {
            (cell.panel, cell.bound) = (panel, bound);
        }
        cx.notify();
    }

    /// A plot's stored config, which starts with every line of its result.
    fn stored_config(
        &mut self,
        id: CellId,
        published: &Published,
        cx: &App,
    ) -> Result<String, String> {
        match self.document.cell(id).map(|cell| &cell.content) {
            Some(Content::Panel { config, .. }) if !config.is_empty() => Ok(config.clone()),
            _ => {
                let config = chart::all_lines(published, &theme(cx))?;
                self.document.apply(Edit::SetConfig {
                    id,
                    config: config.clone(),
                });
                Ok(config)
            }
        }
    }

    /// Adds a line to a plot of a result, or takes it out.
    fn toggle_line(&mut self, id: CellId, line: &chart::Line, cx: &mut Context<Self>) {
        self.read_panels(cx);
        let Some(Content::Panel { config, .. }) = self.document.cell(id).map(|c| &c.content) else {
            return;
        };
        match chart::toggle_line(config, line, &theme(cx)) {
            Ok(config) => {
                self.document.apply(Edit::SetConfig { id, config });
                if let Some(cell) = self.cells.get_mut(&id) {
                    (cell.panel, cell.bound) = (None, None);
                }
                self.bind(id, cx);
            }
            Err(err) => {
                Toasts::push(StateTone::Failure, err, cx);
            }
        }
    }

    /// Takes the settings changed in panel views into the document.
    fn read_panels(&mut self, cx: &App) {
        let registry = cx.global::<WidgetRegistry>();
        let mut edits = Vec::new();
        for cell in self.document.cells() {
            if let Content::Panel { widget, config, .. } = &cell.content
                && let Some(view) = self.cells.get(&cell.id)
                && let Some(Ok(live)) = &view.panel
                && let Some(spec) = registry.spec(&WidgetKind::new(widget.clone()))
                && let Some(new) = (spec.snapshot)(&live.state, config, cx)
                && let Some(new) = match &view.bound {
                    Some(published) => chart::unbind(&new, published).ok(),
                    None => Some(new),
                }
                && new != *config
            {
                edits.push(Edit::SetConfig {
                    id: cell.id,
                    config: new,
                });
            }
        }
        for edit in edits {
            self.document.apply(edit);
        }
    }

    /// Writes the notebook to its file if it changed.
    fn save(&mut self, cx: &mut Context<Self>) {
        self.read_panels(cx);
        let Some(path) = self.file.path.clone() else {
            return;
        };
        let text = file::write(&self.document);
        if self.conflict || self.file.saved.as_ref() == Some(&text) {
            return;
        }
        let failed = match std::fs::read_to_string(&path) {
            Ok(there) if self.file.saved.as_ref() != Some(&there) => {
                self.conflict = true;
                "it was changed by something else. Save it under another name to keep this one"
                    .to_string()
            }
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => err.to_string(),
            _ => {
                // Renamed into place, so that a crash leaves one whole file or the other.
                let mut partial = path.clone().into_os_string();
                partial.push(".partial");
                let written =
                    std::fs::write(&partial, &text).and_then(|()| std::fs::rename(&partial, &path));
                match written {
                    Ok(()) => {
                        self.file.saved = Some(text);
                        cx.notify();
                        return;
                    }
                    Err(err) => err.to_string(),
                }
            }
        };
        // Tried again under another name, not every second.
        self.conflict = true;
        Toasts::push(
            StateTone::Failure,
            format!("{} was not saved: {failed}.", path.display()),
            cx,
        );
        cx.notify();
    }

    /// Asks where to store the notebook.
    fn save_as(&mut self, cx: &mut Context<Self>) {
        let directory = self
            .file
            .path
            .as_ref()
            .and_then(|path| path.parent().map(PathBuf::from))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&directory, Some("notebook.py"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                // The dialog asked before giving a name that is taken.
                view.file = File {
                    saved: std::fs::read_to_string(&path).ok(),
                    path: Some(path),
                };
                view.conflict = false;
                view.save(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn inspect(
        &mut self,
        InspectorRequest { rows, mode }: InspectorRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if rows.is_empty() {
            return;
        }
        let parent = self.focus.clone();
        let inspector = cx.new(|cx| {
            let mut inspector = Inspector::new(rows, mode, cx);
            inspector.set_parent_focus(parent);
            inspector
        });
        cx.subscribe(
            &inspector,
            |view, closed, _: &metor_gpui::motion::Closed, cx| {
                if view.inspector.as_ref() == Some(&closed) {
                    view.inspector = None;
                    cx.notify();
                }
            },
        )
        .detach();
        inspector.focus_handle(cx).focus(window, cx);
        self.inspector = Some(inspector);
        cx.notify();
    }

    /// A menu row that acts on the notebook.
    fn row(
        label: impl Into<SharedString>,
        cx: &Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Box<dyn InspectorRow> {
        let view = cx.weak_entity();
        let act = Rc::new(act);
        let run = move |window: &mut Window, cx: &mut App| {
            // After the menu has closed and given the focus back.
            let (view, act) = (view.clone(), act.clone());
            window.defer(cx, move |window, cx| {
                let _ = view.update(cx, |view, cx| act(view, window, cx));
            });
        };
        Box::new(CommandRow::new(label, Arc::new(run)))
    }

    fn add_rows(&self, after: Option<CellId>, cx: &Context<Self>) -> Vec<Box<dyn InspectorRow>> {
        let text = String::new;
        let mut kinds = vec![
            ("Text", Content::Markdown { text: text() }),
            (
                "SQL query",
                Content::Sql {
                    name: self.unused_name(),
                    text: text(),
                    refresh: None,
                },
            ),
            ("Python", Content::Python { text: text() }),
        ];
        kinds.extend(PANELS.map(|(label, widget)| {
            let widget = widget.to_string();
            let config = String::new();
            let source = None;
            let content = Content::Panel {
                widget,
                config,
                source,
            };
            (label, content)
        }));
        kinds
            .into_iter()
            .map(|(label, content)| {
                Self::row(label, cx, move |view, window, cx| {
                    view.add(after, content.clone(), window, cx)
                })
            })
            .collect()
    }

    fn open_add_menu(
        &mut self,
        after: Option<CellId>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = InspectorRequest {
            rows: self.add_rows(after, cx),
            mode: InspectorMode::Anchored(position),
        };
        self.inspect(request, window, cx);
    }

    fn open_cell_menu(
        &mut self,
        id: CellId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.read_panels(cx);
        let Some(cell) = self.document.cell(id) else {
            return;
        };
        let live = self.cells.get(&id);
        let mut rows = Vec::new();
        if let Content::Panel { config, .. } = &cell.content
            && let Some(published) = live.and_then(|cell| cell.bound.as_ref())
        {
            for line in published.lines() {
                let checked = chart::has_line(config, &line);
                let view = cx.weak_entity();
                let label = line.label.clone();
                let toggle = move |_: bool, _: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |view, cx| view.toggle_line(id, &line, cx));
                };
                rows.push(
                    Box::new(CommandRow::toggle(label, checked, Arc::new(toggle)))
                        as Box<dyn InspectorRow>,
                );
            }
        }
        if let Some(Ok(live)) = live.and_then(|cell| cell.panel.as_ref()) {
            rows.extend(rows_for_any_entity(&live.inspect, &self.session, cx).unwrap_or_default());
        }
        if let Content::Sql { refresh, .. } = &cell.content {
            rows.push(Self::row(
                "Rename the result",
                cx,
                move |view, window, cx| view.start_naming(id, window, cx),
            ));
            for (label, every) in REFRESH.into_iter().filter(|(_, every)| every != refresh) {
                rows.push(Self::row(label, cx, move |view, _, cx| {
                    let refresh = every;
                    view.document.apply(Edit::SetRefresh { id, refresh });
                    cx.notify();
                }));
            }
        }
        if self.document.position(id) != Some(0) {
            let beside = !cell.beside;
            let label = match beside {
                true => "Place beside the block above",
                false => "Place on its own row",
            };
            rows.push(Self::row(label, cx, move |view, _, cx| {
                view.document.apply(Edit::SetBeside { id, beside });
                cx.notify();
            }));
        }
        rows.push(Self::row("Move up", cx, move |view, _, cx| {
            view.shift(id, false, cx)
        }));
        rows.push(Self::row("Move down", cx, move |view, _, cx| {
            view.shift(id, true, cx)
        }));
        rows.push(Self::row("Delete block", cx, move |view, _, cx| {
            view.remove(id, cx)
        }));
        let mode = InspectorMode::Anchored(position);
        self.inspect(InspectorRequest { rows, mode }, window, cx);
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // An open menu has the focus inside this view, and its keys come up through it.
        if !self.focus.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = &keystroke.modifiers;
        let primary = metor_gpui::primary_modifier(mods);
        if let Some((_, field)) = &mut self.naming {
            match keystroke.key.as_str() {
                "enter" => self.finish_naming(cx),
                "escape" => self.naming = None,
                _ if !field.handle_key_down(event, cx) => return,
                _ => {}
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }
        match keystroke.key.as_str() {
            "s" if primary && (mods.shift || self.conflict || self.file.path.is_none()) => {
                self.save_as(cx)
            }
            "s" if primary => self.save(cx),
            "enter" if primary || mods.shift => match self.active {
                Some(id) => self.commit(id, cx),
                None => return,
            },
            "z" if primary => self.undo(!mods.shift, cx),
            "escape" if self.active.is_some() => self.leave(cx),
            _ => {
                let Some(id) = self.active else { return };
                let Some(editor) = self.cells.get_mut(&id).and_then(|c| c.editor.as_mut()) else {
                    return;
                };
                if !editor.handle_key_down(event, cx) {
                    return;
                }
                self.typed(cx);
                self.follow_caret(window, cx);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// Scrolls the page to the caret once the next frame has laid it out.
    fn follow_caret(&self, window: &mut Window, cx: &Context<Self>) {
        cx.on_next_frame(window, |view, _, cx| {
            let Some(id) = view.active else { return };
            let Some(editor) = view.cells.get(&id).and_then(|c| c.editor.as_ref()) else {
                return;
            };
            let Some(caret) = editor.point_of(editor.field.cursor) else {
                return;
            };
            let page = view.scroll.bounds();
            let margin = px(40.0);
            let below = caret.y + margin - page.bottom();
            let above = page.top() + margin - caret.y;
            if below > px(0.0) {
                scroll_by(&view.scroll, -below);
            } else if above > px(0.0) {
                scroll_by(&view.scroll, above);
            } else {
                return;
            }
            cx.notify();
        });
    }

    fn render_toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.file.path.as_ref().and_then(|path| path.file_name());
        let name = name.map_or("Not saved yet".into(), |name| name.to_string_lossy());
        let connections = self.session.connections().read(cx);
        let status = connections.active().first().map(|active| active.status());
        let (tone, status) = match (self.server, status) {
            (None, _) => (StateTone::Idle, "No server".to_string()),
            (Some(addr), Some(ConnectionStatus::Connected)) => {
                (StateTone::Success, addr.to_string())
            }
            (Some(addr), Some(ConnectionStatus::Failed(err))) => {
                (StateTone::Failure, format!("{addr}: {err}"))
            }
            (Some(addr), _) => (StateTone::Queued, format!("Connecting to {addr}")),
        };
        let range = temporal::config(&self.session, cx).range.to_string();
        let button = |id: &'static str, icon: Icon, label: SharedString| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .h(px(metor_gpui::CONTROL_HEIGHT))
                .px(px(10.0))
                .rounded(px(metor_gpui::CONTROL_RADIUS))
                .border_1()
                .border_color(theme.border_primary)
                .bg(theme.bg_elevated)
                .cursor_pointer()
                .hover(|s| s.bg(theme.selection_bg))
                .child(icon.svg(12.0, theme.text_secondary))
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .h(px(44.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(theme.border_primary)
            .child(div().truncate().child(name.to_string()))
            .when(self.conflict, |bar| {
                bar.child(
                    div()
                        .text_color(theme.state_color(StateTone::Failure))
                        .child("not saved"),
                )
            })
            .child(div().flex_1())
            .child(Icon::Dot.svg(10.0, theme.state_color(tone)))
            .child(
                div()
                    .truncate()
                    .text_color(theme.text_secondary)
                    .child(status),
            )
            .child(
                button("range", Icon::Calendar, range.into()).on_click(cx.listener(
                    |view, event: &gpui::ClickEvent, window, cx| {
                        let session = view.session.clone();
                        temporal::open_range_editor(&session, event.position(), window, cx);
                    },
                )),
            )
            .child(
                button("run-all", Icon::Play, "Run all".into())
                    .on_click(cx.listener(|view, _, _, cx| view.run_all(cx))),
            )
            .child(button("add", Icon::Add, "Add".into()).on_click(cx.listener(
                |view, event: &gpui::ClickEvent, window, cx| {
                    let after = view
                        .active
                        .or_else(|| view.document.cells().last().map(|cell| cell.id));
                    view.open_add_menu(after, event.position(), window, cx);
                },
            )))
    }

    fn render_cell(&self, cell: &Cell, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let id = cell.id;
        let Some(live) = self.cells.get(&id) else {
            return div().into_any_element();
        };
        let active = self.active == Some(id);
        let framed = !matches!(cell.content, Content::Markdown { .. });
        let label = match &cell.content {
            Content::Markdown { .. } => "Text",
            Content::Sql { .. } => "SQL",
            Content::Python { .. } => "Python",
            Content::Panel { widget, .. } => PANELS
                .iter()
                .find(|(_, kind)| kind == widget)
                .map_or(widget.as_str(), |(label, _)| label),
        };
        let name = match (&cell.content, &self.naming) {
            (Content::Sql { .. }, Some((naming, field))) if *naming == id => Some(
                div()
                    .w(px(200.0))
                    .text_color(theme.text_primary)
                    .child(field.input_element(&self.focus, cx.weak_entity()))
                    .into_any_element(),
            ),
            (Content::Sql { name, .. }, _) => Some(
                div()
                    .id(("name", id.as_u64()))
                    .cursor_pointer()
                    .text_color(theme.text_secondary)
                    .hover(|s| s.text_color(theme.text_primary))
                    .child(name.clone())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.start_naming(id, window, cx);
                        cx.stop_propagation();
                    }))
                    .into_any_element(),
            ),
            (
                Content::Panel {
                    source: Some(source),
                    ..
                },
                _,
            ) => Some(format!("of {source}").into_any_element()),
            _ => None,
        };
        let clear = gpui::transparent_black();
        let tool = |name: &'static str, icon: Icon, tooltip: &'static str| {
            let key = (name, id.as_u64());
            pressable(
                icon_button(key, icon, theme.text_secondary, clear, tooltip, 22.0),
                theme,
            )
        };
        let mut head = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .h(px(26.0))
            .pl(px(10.0))
            .pr(px(4.0))
            .text_size(px(11.0))
            .text_color(theme.text_tertiary)
            .child(label.to_string())
            .children(name)
            .child(div().flex_1());
        if let Content::Sql { name, refresh, .. } = &cell.content {
            if self.changed(id) {
                head = head.child("edited");
            }
            if let Some(seconds) = refresh {
                head = head.child(format!("every {seconds} s"));
            }
            let source = Some(name.clone());
            head = head
                .child(
                    tool("graph", Icon::Chart, "Add a graph of the result").on_click(cx.listener(
                        move |view, _, _, cx| {
                            let widget = "plot".to_string();
                            let content = Content::Panel {
                                widget,
                                config: String::new(),
                                source: source.clone(),
                            };
                            view.insert(Some(id), Cell::new(content), cx);
                        },
                    )),
                )
                .child(
                    tool("run", Icon::Play, "Run the query (Shift+Enter)")
                        .on_click(cx.listener(move |view, _, _, cx| view.commit(id, cx))),
                );
        }
        head = head
            .child(
                tool("add-below", Icon::Add, "Add a block below").on_click(cx.listener(
                    move |view, event: &gpui::ClickEvent, window, cx| {
                        view.open_add_menu(Some(id), event.position(), window, cx)
                    },
                )),
            )
            .child(
                tool("menu", Icon::Setting, "Settings").on_click(cx.listener(
                    move |view, event: &gpui::ClickEvent, window, cx| {
                        view.open_cell_menu(id, event.position(), window, cx)
                    },
                )),
            );

        let mut body = div()
            .id(("cell", id.as_u64()))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .rounded(px(6.0))
            .border_1()
            .border_color(match (active, framed) {
                (true, _) => theme.focus_ring(),
                (false, true) => theme.border_primary,
                (false, false) => clear,
            })
            .when(framed, |body| body.bg(theme.bg_secondary))
            .child(head);
        if let Some(editor) = &live.editor {
            let text = match active {
                true => editor
                    .input_element(&self.focus, cx.weak_entity())
                    .into_any_element(),
                false => {
                    let view = cx.weak_entity();
                    editor
                        .idle_element(move |offset, _, window, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.activate(id, offset, window, cx);
                            });
                            cx.stop_propagation();
                        })
                        .into_any_element()
                }
            };
            body = body.child(div().w_full().px(px(10.0)).pb(px(10.0)).child(text));
        }
        match &cell.content {
            Content::Python { .. } => body = body.child(render_checked(&live.checked, theme)),
            Content::Sql { .. } => body = body.children(render_output(&live.output, theme)),
            _ => {}
        }
        match &live.panel {
            Some(Ok(panel)) => body = body.child(self.render_widget(id, panel, cx)),
            Some(Err(err)) => body = body.child(message(err.clone(), StateTone::Failure, theme)),
            None => {
                if let Content::Panel {
                    source: Some(source),
                    ..
                } = &cell.content
                {
                    let text = format!("Waiting for {source}");
                    body = body.child(message(text.into(), StateTone::Idle, theme));
                }
            }
        }
        body.into_any_element()
    }

    fn render_widget(&self, id: CellId, live: &WidgetLive, cx: &mut Context<Self>) -> AnyElement {
        self.widget_frame(id, live, cx)
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    view.open_cell_menu(id, event.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// A panel view at its size in the page. The wheel scrolls the page over it, and reaches
    /// the view, which may zoom with it, while the primary modifier is held.
    fn widget_frame(
        &self,
        id: CellId,
        live: &WidgetLive,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let scroll = self.scroll.clone();
        let page = cx.entity_id();
        let guard = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture
                        || metor_gpui::primary_modifier(&event.modifiers)
                        || !hitbox.should_handle_scroll(window)
                    {
                        return;
                    }
                    scroll_by(&scroll, event.delta.pixel_delta(px(20.0)).y);
                    cx.stop_propagation();
                    cx.notify(page);
                });
            },
        );
        div()
            .id(("widget", id.as_u64()))
            .relative()
            .w_full()
            .h(px(PANEL_HEIGHT))
            .overflow_hidden()
            .child(live.view.clone())
            .child(guard.absolute().inset_0().size_full())
    }

    fn inspect_entity(
        &mut self,
        InspectEntity { entity, position }: &InspectEntity,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity: &AnyEntity = entity;
        let rows = rows_for_any_entity(entity, &self.session, cx).unwrap_or_default();
        let mode = InspectorMode::Anchored(*position);
        self.inspect(InspectorRequest { rows, mode }, window, cx);
    }
}

fn scroll_by(handle: &ScrollHandle, by: Pixels) {
    let offset = handle.offset();
    let y = (offset.y + by).clamp(-handle.max_offset().y, px(0.0));
    handle.set_offset(point(offset.x, y));
}

fn message(text: SharedString, tone: StateTone, theme: &Theme) -> AnyElement {
    div()
        .px(px(10.0))
        .py(px(6.0))
        .text_size(px(12.0))
        .text_color(match tone {
            StateTone::Idle => theme.text_tertiary,
            tone => theme.state_color(tone),
        })
        .child(text)
        .into_any_element()
}

/// A query's rows, or what went wrong. The last ones stay while it runs again.
fn render_output(output: &Output, theme: &Theme) -> Option<AnyElement> {
    let running = output.running.is_some();
    let answer = match &output.result {
        None if running => return Some(message("Running…".into(), StateTone::Idle, theme)),
        None => return None,
        Some(Err(err)) => return Some(message(err.clone(), StateTone::Failure, theme)),
        Some(Ok(answer)) => answer,
    };
    let rows = &answer.rows;
    let mut count = match rows.count {
        1 => "1 row".to_string(),
        n => format!("{n} rows"),
    };
    if rows.truncated {
        count = format!("The first {count}; there are more");
    }
    let table = (rows.count > 0).then(|| {
        // The rows, the header, and room for the horizontal scroll bar.
        let height = (rows.count.min(ROWS_SHOWN) as f32 + 2.0) * ROW_HEIGHT;
        div()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .child(answer.table.clone())
    });
    let mut took = format!("{count} in {:.0} ms", answer.took.as_secs_f64() * 1000.0);
    if running {
        took.push_str(", running again…");
    }
    Some(
        div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme.border_primary)
            .children(table)
            .child(message(took.into(), StateTone::Idle, theme))
            .into_any_element(),
    )
}

/// The errors in a Python cell, or the systems it compiled to.
fn render_checked(checked: &Checked, theme: &Theme) -> AnyElement {
    let errors = checked.errors.iter().map(|error| {
        let text = format!("{}:{}  {}", error.line, error.column, error.message);
        message(text.into(), StateTone::Failure, theme)
    });
    let systems = checked.systems.iter().map(|system| {
        message(
            format!("Compiled {system}").into(),
            StateTone::Success,
            theme,
        )
    });
    div()
        .flex()
        .flex_col()
        .children(errors.chain(systems))
        .into_any_element()
}

impl Render for NotebookView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let document = self.document.clone();
        let mut rows: Vec<Vec<AnyElement>> = Vec::new();
        for cell in document.cells() {
            let drawn = self.render_cell(cell, &theme, cx);
            match rows.last_mut() {
                Some(row) if cell.beside => row.push(drawn),
                _ => rows.push(vec![drawn]),
            }
        }
        let empty = rows.is_empty();
        let page = div()
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .max_w(px(PAGE_WIDTH))
            .gap(px(10.0))
            .pt(px(20.0))
            .pb(px(200.0))
            .px(px(16.0))
            .children(rows.into_iter().map(|row| {
                div()
                    .flex()
                    .flex_none()
                    .items_start()
                    .gap(px(10.0))
                    .children(row)
            }))
            .when(empty, |page| {
                page.child(message(
                    "This notebook is empty. Add text, a query, Python or a panel view.".into(),
                    StateTone::Idle,
                    &theme,
                ))
            });
        div()
            .id("notebook")
            .key_context("Notebook")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(Self::inspect_entity))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg_primary)
            .text_color(theme.text_primary)
            .text_size(px(13.0))
            .font_family(metor_gpui::font_family(cx))
            .child(self.render_toolbar(&theme, cx))
            .child(
                div()
                    .id("page")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| view.leave(cx)),
                    )
                    .child(page),
            )
            .children(self.inspector.clone())
            .children(Toasts::render(window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_is_undone_in_one_step() {
        let mut history = History::default();
        let start = Instant::now();
        history.record("", 0, start);
        history.record("a", 1, start + Duration::from_millis(100));
        history.record("ab", 2, start + Duration::from_secs(5));
        assert_eq!(history.step(true, "abc", 3), Some(("ab".into(), 2)));
        assert_eq!(history.step(true, "ab", 2), Some((String::new(), 0)));
        assert_eq!(history.step(true, "", 0), None);
        assert_eq!(history.step(false, "", 0), Some(("ab".into(), 2)));
        history.record("ab", 2, start + Duration::from_secs(9));
        assert_eq!(history.step(false, "x", 1), None, "an edit ends redo");
    }
}
