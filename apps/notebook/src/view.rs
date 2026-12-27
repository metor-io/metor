//! Draws a notebook and edits it.

mod blocks;
mod complete;
mod kept;
mod names;
mod people;
mod python;
mod room;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, AnyEntity, App, Bounds, Context, DispatchPhase, Entity, FocusHandle, Focusable,
    HitboxBehavior, KeyDownEvent, MouseButton, Pixels, Point, ScrollEvent, ScrollHandle,
    SharedString, Task, Window, WindowBounds, WindowOptions, canvas, div, point, prelude::*, px,
    size,
};
use metor_gpui::button::{icon_button, pressable};
use metor_gpui::table::{
    CELL_FONT_SIZE, CELL_PAD_X, Column, ColumnSort, HEADER_HEIGHT, ROW_HEIGHT, Table, TableDelegate,
};
use metor_gpui::{
    CONTROL_HEIGHT, CONTROL_RADIUS, Editor, Icon, Modal, PageHeader, StateTone, TextField,
    TextFieldHost, Theme, Toasts, theme,
};
use metor_panel::connections::ConnectionStatus;
use metor_panel::inspector::rows::{CommandRow, InspectorRow};
use metor_panel::inspector::{
    InspectEntity, Inspector, InspectorMode, InspectorRequest, OpenInspectorGlobal,
    reflect::rows_for_any_entity,
};
use metor_panel::temporal::{TimeAction, model};
use metor_panel::theme::PanelThemeExt;
use metor_panel::views::dashboard::{WidgetKind, WidgetLive, WidgetRegistry};
use metor_panel::{Session, temporal};
use metor_text::Change;
use web_time::Instant;

use self::blocks::{BlockDrag, Blocks};
use self::complete::{Cause, Typing};
use self::kept::{Kept, Run};
use self::people::Company;
use self::python::{Drawn, Runner};
use self::room::Shared;
use crate::chart::{self, Published};
use crate::document::{Cell, CellId, Content, Document, Edit};
use crate::feed::Feed;
use crate::file;
use crate::live::Live;
use crate::log;
use crate::python::{Checked, Python};
use crate::query::{self, Queries};
use crate::sql::{Failure, Rows, Source};
#[cfg(not(target_family = "wasm"))]
use crate::store;
use crate::store::Place;

const PAGE_WIDTH: f32 = 960.0;
const PANEL_HEIGHT: f32 = 300.0;
/// The most rows a result shows without scrolling.
const ROWS_SHOWN: usize = 12;
/// How many deleted notebooks the menu offers to restore.
const RESTORABLE: usize = 5;
const SAVE_EVERY: Duration = Duration::from_secs(1);
/// How long to wait before saving again after it failed.
#[cfg(not(target_family = "wasm"))]
const RETRY_AFTER: Duration = Duration::from_secs(5);
/// Body text, as in Circular and metor-ci.
const TEXT: f32 = 12.0;
/// Secondary text: hints, counts and states.
const SMALL: f32 = 11.0;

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

/// Where the notebook is stored, and what is there.
#[derive(Default)]
struct Stored {
    /// `None` until it is given a name.
    place: Option<Place>,
    /// The text last read or written there; `None` while there is none.
    #[cfg_attr(
        target_family = "wasm",
        expect(dead_code, reason = "only files need it")
    )]
    saved: Option<String>,
    state: SaveState,
}

#[derive(Default, PartialEq)]
enum SaveState {
    #[default]
    Fine,
    /// Someone else changed the notebook, which stops saving over it.
    Conflict,
    /// The last write failed at this time, and is tried again.
    #[cfg_attr(
        target_family = "wasm",
        expect(dead_code, reason = "only files need it")
    )]
    Failed(Instant),
}

/// What is being typed a name for.
#[derive(Clone, Copy, PartialEq)]
enum Named {
    Result(CellId),
    /// A notebook to save under that name.
    Notebook,
    /// The stored notebook, to call it something else.
    Renamed,
}

/// Opens a window on the notebook at `place`, or on a new one. Its queries run on `server`, or
/// on the session's own database without one.
pub fn open(session: Session, server: Option<SocketAddr>, place: Option<Place>, cx: &mut App) {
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
        let view = cx.new(|cx| NotebookView::new(session, server, place, cx));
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
            #[cfg(not(target_family = "wasm"))]
            let _ = closing.update(cx, |view, cx| view.save(cx));
            #[cfg(target_family = "wasm")]
            let _ = (&closing, &cx);
            true
        });
        view.focus_handle(cx).focus(window, cx);
        view
    })
    .detach_and_log_err(cx);
    cx.activate(true);
}

/// A query's rows, drawn by [`Table`].
struct RowsTable {
    rows: Arc<Rows>,
    /// How many rows the result has, of which `rows` may be the first.
    total: usize,
    /// Set once someone scrolls past `rows`.
    more: Rc<std::cell::Cell<bool>>,
}

impl TableDelegate for RowsTable {
    fn columns(&self) -> Vec<Column> {
        let Some(schema) = self.rows.schema() else {
            return Vec::new();
        };
        schema
            .fields()
            .iter()
            .map(|field| Column::new(field.name().clone(), 240.0))
            .collect()
    }

    fn rows_count(&self) -> usize {
        self.total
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
        let text = match row_ix < self.rows.count {
            true => self.rows.text(row_ix, col_ix),
            false => {
                self.more.set(true);
                "…".to_string()
            }
        };
        div()
            .flex()
            .items_center()
            .h_full()
            .px(px(CELL_PAD_X))
            .text_size(px(CELL_FONT_SIZE))
            .child(div().truncate().child(text))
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
    /// The rows that are here, from the first on.
    rows: Arc<Rows>,
    /// How many there are.
    total: usize,
    /// Whether someone scrolled to those that aren't here.
    more: Rc<std::cell::Cell<bool>>,
    /// How long the server took, for a query.
    took: Option<Duration>,
    table: Entity<Table<RowsTable>>,
    /// Made when the first plot shows the result.
    published: Option<Result<Rc<Published>, SharedString>>,
}

impl Answer {
    fn new(rows: Arc<Rows>, total: usize, took: Option<Duration>, cx: &mut App) -> Self {
        let more = Rc::default();
        let table = RowsTable {
            rows: rows.clone(),
            total,
            more: Rc::clone(&more),
        };
        Self {
            rows,
            total,
            more,
            took,
            table: cx.new(|_| Table::new(table)),
            published: None,
        }
    }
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

/// What a cell needs to be drawn beside its [`Content`].
#[derive(Default)]
struct CellView {
    editor: Option<Editor>,
    /// The text as last run, which is what other cells use while this one is edited.
    committed: String,
    output: Output,
    panel: Option<Result<WidgetLive, SharedString>>,
    /// The result `panel` was built on.
    bound: Option<Rc<Published>>,
    checked: Checked,
    drawn: Drawn,
    /// The run whose result it shows.
    run: Option<Run>,
    /// Whether that was of something else than the cell is now.
    outdated: bool,
    /// Whether it ran here and is to be stored.
    unstored: bool,
    /// Whether it was to be, but the database couldn't be asked. It runs again once it can.
    unreached: bool,
}

/// A notebook in a window.
pub struct NotebookView {
    session: Session,
    server: Option<SocketAddr>,
    live: Live,
    /// The connection to the server that keeps notebooks.
    shared: Option<Shared>,
    company: Company,
    kept: Kept,
    stored: Stored,
    /// Set until the notebook is here; the error if it can't be opened.
    opening: Option<Result<(), SharedString>>,
    cells: HashMap<CellId, CellView>,
    /// The cell being typed in.
    active: Option<CellId>,
    /// The name being typed, and the field for it.
    naming: Option<(Named, TextField)>,
    /// The time range as last seen.
    range: String,
    /// Whether it changed here since the document was given it.
    range_moved: bool,
    /// Whether the cells ran after opening.
    opened: bool,
    /// Away while it checks in the background.
    python: Option<Python>,
    /// Whether the Python cells changed since the last check began.
    stale: bool,
    runner: Runner,
    typing: Typing,
    blocks: Blocks,
    /// Whether deleting the notebook is being confirmed.
    confirming: bool,
    /// The block being typed in when someone else deleted it.
    lost: Option<room::Lost>,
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
    fn new(
        session: Session,
        server: Option<SocketAddr>,
        place: Option<Place>,
        cx: &mut Context<Self>,
    ) -> Self {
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
                    #[cfg(target_family = "wasm")]
                    crate::web::warn_before_closing(view.has_unsent());
                    view.repeat(cx);
                    view.tend_results(cx);
                    view.keep_company(cx);
                });
                if tick.is_err() {
                    break;
                }
            }
        })
        .detach();
        #[cfg(not(target_family = "wasm"))]
        cx.on_app_quit(|view, cx| {
            view.save(cx);
            view.leave_room();
            async {}
        })
        .detach();
        #[cfg(target_family = "wasm")]
        {
            let (this, app) = (cx.weak_entity(), cx.to_async());
            crate::web::on_visibility(move || {
                let _ = this.update(&mut app.clone(), |view, cx| view.say(cx));
            });
        }
        let mut view = Self {
            range: temporal::config(&session, cx).range.to_string(),
            session,
            server,
            naming: None,
            opened: false,
            live: room::copy(&Document::default()),
            shared: server.map(|addr| Shared::new(addr, cx)),
            company: Company::default(),
            kept: Kept::default(),
            range_moved: false,
            lost: None,
            stored: Stored::default(),
            opening: None,
            cells: HashMap::new(),
            active: None,
            python: Some(Python::default()),
            stale: false,
            runner: Runner::default(),
            typing: Typing::default(),
            blocks: Blocks::default(),
            confirming: false,
            inspector: None,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
        };
        if let Some(place) = place {
            view.open_place(place, cx);
        }
        view
    }

    /// Shows the notebook at `place` in this window, which is a new one if none is there.
    fn open_place(&mut self, place: Place, cx: &mut Context<Self>) {
        if !self.close(cx) {
            return;
        }
        self.stored.place = Some(place.clone());
        self.place_changed();
        match &place {
            Place::Server(_) => {
                self.opening = Some(Ok(()));
                self.enter_place(cx);
            }
            #[cfg(not(target_family = "wasm"))]
            Place::File(path) => {
                let read = store::read_file(path).and_then(|text| {
                    let document = text.as_deref().map(file::read).transpose()?;
                    Ok((text, document.unwrap_or_default()))
                });
                match read {
                    Ok((text, document)) => {
                        self.stored.saved = text;
                        self.live = room::copy(&document);
                        self.shown(Some(room::Before::default()), false, cx);
                        self.open_cells(cx);
                    }
                    Err(err) => {
                        let said = format!("{} could not be opened: {err}", place.label());
                        self.opening = Some(Err(said.into()));
                    }
                }
            }
        }
        cx.notify();
    }

    /// Starts a notebook with no name.
    fn open_new(&mut self, cx: &mut Context<Self>) {
        if self.close(cx) {
            self.place_changed();
            self.open_cells(cx);
            cx.notify();
        }
    }

    /// Leaves the notebook shown. Returns whether it could: not while others lack what was
    /// changed here.
    fn close(&mut self, cx: &mut Context<Self>) -> bool {
        self.leave(cx);
        self.save(cx);
        if self.has_unsent() && self.is_offline() {
            let said = "Your last changes are not on the server yet, and would be lost. Wait for \
                        the connection to come back.";
            Toasts::push(StateTone::Failure, said, cx);
            return false;
        }
        self.clear(cx);
        true
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.leave_room();
        self.live = room::copy(&Document::default());
        self.stored = Stored::default();
        self.opening = None;
        self.cells.clear();
        self.active = None;
        self.naming = None;
        self.blocks = Blocks::default();
        self.confirming = false;
        self.lost = None;
        self.opened = false;
        self.scroll.set_offset(point(px(0.0), px(0.0)));
        self.check(cx);
    }

    /// Keeps the browser's address on the notebook shown.
    fn place_changed(&self) {
        #[cfg(target_family = "wasm")]
        crate::web::set_notebook(self.stored.place.as_ref().map(Place::label).as_deref());
    }

    /// Shows the results once there is something to run queries on.
    fn open_cells(&mut self, cx: &mut Context<Self>) {
        let connections = self.session.connections().read(cx);
        let mut active = connections.active().iter();
        let ready = self.server.is_none()
            || active.any(|active| active.status() == ConnectionStatus::Connected);
        if ready && !self.opened && self.opening.is_none() {
            self.opened = true;
            self.fetch_catalog(cx);
            match self.is_shared() {
                true => self.open_results(cx),
                false => self.run_all(cx),
            }
        }
    }

    /// Notes the time range, and runs the queries that use it when it changes.
    fn follow_range(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let range = temporal::config(&self.session, cx).range.to_string();
        if range != self.range {
            self.range = range;
            // Dragging it changes it many times a second, so it is sent now and then.
            self.range_moved = true;
            self.kept.moved = Some(Instant::now());
            self.judge();
            self.run_ranged(cx);
        }
    }

    /// Runs the queries that use the time range.
    fn run_ranged(&mut self, cx: &mut Context<Self>) {
        let queries = self.queries();
        self.run_where(|_, text| query::uses(text, &queries).range, true, cx);
    }

    /// Runs the queries whose time to repeat has come.
    fn repeat(&mut self, cx: &mut Context<Self>) {
        let due: Vec<CellId> = self
            .live
            .document()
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
            // Each page repeats it for itself, and storing it every time would fill the server.
            self.run_with_users(id, false, cx);
        }
    }

    /// The queries other cells can use. Of two with one name, the first has it.
    fn queries(&self) -> Queries {
        let mut queries = Queries::new();
        for cell in self.live.document().cells() {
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
        let mut cells = self.live.document().cells().iter();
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

    /// Makes what a cell of the document needs to be drawn.
    fn add_view(&mut self, cell: &Cell, cx: &mut Context<Self>) {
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
        // One that shows a result is built when it is bound to it.
        let panel = match &cell.content {
            Content::Panel {
                widget,
                config,
                source: None,
            } => Some(self.build(widget, config, cx)),
            _ => None,
        };
        let view = CellView {
            editor,
            panel,
            committed: self.live.committed(cell.id).unwrap_or_default(),
            ..CellView::default()
        };
        self.cells.insert(cell.id, view);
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
        self.add_below(after, cell, cx);
        if types {
            self.activate(id, 0, window, cx);
        } else if let Some(Ok(live)) = &self.cells[&id].panel {
            let rows = rows_for_any_entity(&live.inspect, &self.session, cx).unwrap_or_default();
            let mode = InspectorMode::Centered;
            self.inspect(InspectorRequest { rows, mode }, window, cx);
        }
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

    /// Whether a cell was edited since it last ran.
    fn changed(&self, id: CellId) -> bool {
        let content = self.live.document().cell(id).map(|cell| &cell.content);
        let committed = self.cells.get(&id).map(|cell| &cell.committed);
        let text = match content {
            Some(Content::Sql { text, .. } | Content::Python { text }) => Some(text),
            _ => return false,
        };
        text != committed
    }

    fn start_naming(&mut self, id: CellId, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(cx);
        if let Some(Content::Sql { name, .. }) = self.live.document().cell(id).map(|c| &c.content) {
            let mut field = TextField::new("name", cx);
            field.set_text(name.clone());
            self.naming = Some((Named::Result(id), field));
            self.focus.focus(window, cx);
        }
    }

    /// Takes the typed name, if it can be one. What uses the result follows it.
    fn finish_naming(&mut self, cx: &mut Context<Self>) {
        let Some((named, field)) = self.naming.take() else {
            return;
        };
        let new = field.text.trim().to_string();
        let id = match named {
            Named::Result(id) => id,
            Named::Notebook => return self.save_under(new, cx),
            Named::Renamed => return self.rename_notebook(new, cx),
        };
        let Some(Content::Sql { name: old, .. }) =
            self.live.document().cell(id).map(|c| &c.content)
        else {
            return;
        };
        if *old == new {
            return;
        }
        let refused = match self.named(&new) {
            _ if !query::is_name(&new) => "A name is lowercase letters, digits and underscores.",
            Some(_) => "Another query has that name.",
            None if self.replays().contains_key(&new) => "A replay has that name.",
            None if self.python_has(&new) => "A Python cell has that name.",
            None => "",
        };
        if !refused.is_empty() {
            Toasts::push(StateTone::Failure, refused, cx);
            return;
        }
        self.rename_result(id, &old.clone(), &new, cx);
    }

    fn activate(&mut self, id: CellId, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active != Some(id) || self.naming.is_some() {
            self.leave(cx);
        }
        self.blocks.deselect();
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
        let before = self.live.document().cell(id).and_then(|c| c.content.text());
        let before = before.map_or(0, str::len);
        let mut cause = Cause::Moved;
        if edits.is_empty() {
            // Typing elsewhere is another step to undo.
            self.live.end_typing(id);
        } else {
            let last = editor.field.text[..editor.field.cursor].chars().next_back();
            if last.is_some_and(|c| editor.field.text.len() == before + c.len_utf8()) {
                cause = Cause::Typed;
            }
            let edits: Vec<_> = edits.iter().map(|e| (e.range.clone(), &*e.text)).collect();
            self.live.type_in(id, &edits, room::now());
            self.retyped(id, cx);
        }
        self.suggest(cause, cx);
        cx.notify();
    }

    /// Checks and sends a cell's new text.
    fn retyped(&mut self, id: CellId, cx: &mut Context<Self>) {
        let content = self.live.document().cell(id).map(|cell| &cell.content);
        if matches!(content, Some(Content::Python { .. })) {
            self.check(cx);
        }
        self.send();
    }

    fn undo(&mut self, back: bool, cx: &mut Context<Self>) {
        let Some(id) = self.active else { return };
        let changes = match back {
            true => self.live.undo_typing(id),
            false => self.live.redo_typing(id),
        };
        let editor = self.cells.get_mut(&id).and_then(|c| c.editor.as_mut());
        if let Some(editor) = editor
            && let Some(last) = changes.last()
        {
            let end = last.range.start + last.text.len();
            editor.field.apply(&room::field_edits(changes));
            (editor.field.cursor, editor.field.mark) = (end, end);
        }
        self.retyped(id, cx);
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
            .live
            .document()
            .cells()
            .iter()
            .filter_map(|cell| match &cell.content {
                Content::Python { text } => Some((cell.id, text.clone())),
                _ => None,
            })
            .collect();
        let results = self.results();
        let check = cx.background_spawn(async move {
            let texts: Vec<_> = cells.iter().map(|(id, text)| (*id, &text[..])).collect();
            let checked = python.check(&texts, &results);
            (python, checked)
        });
        cx.spawn(async move |this, cx| {
            let (python, checked) = check.await;
            let _ = this.update(cx, |view, cx| {
                view.typing.replays = python.replays.clone();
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
        let name = match self.live.document().cell(id).map(|cell| &cell.content) {
            Some(Content::Sql { name, .. }) if self.named(name) == Some(id) => name,
            _ => return Vec::new(),
        };
        let queries = self.queries();
        let cells = self.live.document().cells().iter();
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
        ids.sort_by_key(|id| self.live.document().position(*id));
        ids.dedup();
        for id in ids {
            self.run(id, true, cx);
        }
        self.bind_all(None, cx);
    }

    /// Runs a cell as it is now, and those that use its result. Others run it too if it changed.
    fn commit(&mut self, id: CellId, cx: &mut Context<Self>) {
        self.take_text(id);
        self.send();
        match self.live.document().cell(id).map(|cell| &cell.content) {
            Some(Content::Python { .. }) => self.run_python(true, true, cx),
            Some(Content::Sql { .. }) => self.run_with_users(id, true, cx),
            _ => {}
        }
    }

    /// Makes a cell's text, as it is now, the one to run.
    fn take_text(&mut self, id: CellId) {
        if self.changed(id) {
            self.live.commit(id);
            if let Some(cell) = self.cells.get_mut(&id) {
                cell.committed = self.live.committed(id).unwrap_or_default();
            }
        }
    }

    /// Adds a plot of the result called `name` below a cell.
    fn add_graph(&mut self, after: CellId, name: String, cx: &mut Context<Self>) {
        let content = Content::Panel {
            widget: "plot".to_string(),
            config: String::new(),
            source: Some(name),
        };
        self.add_below(Some(after), Cell::new(content), cx);
    }

    fn run_with_users(&mut self, id: CellId, store: bool, cx: &mut Context<Self>) {
        for id in std::iter::once(id).chain(self.users(id)) {
            self.run(id, store, cx);
        }
    }

    /// Runs the query cells whose committed text `pick` takes.
    fn run_where(
        &mut self,
        pick: impl Fn(CellId, &str) -> bool,
        store: bool,
        cx: &mut Context<Self>,
    ) {
        let cells = self.live.document().cells().iter();
        let ids: Vec<CellId> = cells
            .filter(|cell| matches!(cell.content, Content::Sql { .. }))
            .filter(|cell| {
                let text = self.cells.get(&cell.id).map(|live| &live.committed);
                text.is_some_and(|text| pick(cell.id, text))
            })
            .map(|cell| cell.id)
            .collect();
        for id in ids {
            self.run(id, store, cx);
        }
    }

    /// The database that queries run on.
    fn source(&self) -> Source {
        match self.server {
            Some(addr) => Source::Remote(addr),
            None => Source::Local(self.session.db().clone()),
        }
    }

    /// Runs a cell's committed query. `store` tells whether others get the result.
    fn run(&mut self, id: CellId, store: bool, cx: &mut Context<Self>) {
        let Some(Content::Sql { name, .. }) = self.live.document().cell(id).map(|c| &c.content)
        else {
            return;
        };
        let taken = self.named(name) != Some(id);
        let queries = self.queries();
        let replays: Queries = self
            .replays()
            .into_keys()
            .map(|name| (name, String::new()))
            .collect();
        let source = self.source();
        let recipe = self.recipe(id).unwrap_or_default();
        let Some(cell) = self.cells.get_mut(&id) else {
            return;
        };
        if cell.committed.trim().is_empty() {
            cell.output = Output::default();
            (cell.run, cell.unstored) = (None, false);
            return self.answered(id, store, cx);
        }
        let range = temporal::snapshot(&self.session, cx).range;
        let range = range.map(|range| range.start.0..range.end.0);
        let ranged = query::uses(&cell.committed, &queries).range;
        let used = range.clone().filter(|_| ranged).map(|r| (r.start, r.end));
        let composed = match taken {
            true => Err(format!("Another query is already called {name}.")),
            false => match query::uses(&cell.committed, &replays).results.first() {
                Some(replay) => Err(format!(
                    "{replay} is made here by a replay, and SQL runs on the server, which can't \
                     see it. Python can use it."
                )),
                None => query::compose(&cell.committed, &queries, range),
            },
        };
        let query = match composed {
            Ok(query) => query,
            Err(err) => {
                cell.output = Output {
                    result: Some(Err(err.into())),
                    ended: Some(Instant::now()),
                    running: None,
                };
                self.ran(id, recipe, used, Duration::ZERO, store);
                return self.answered(id, store, cx);
            }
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
                let unreached = matches!(result, Err(Failure::Unreached(_)));
                cell.unreached = unreached && (store || cell.unreached);
                let store = store && !unreached;
                cell.output.running = None;
                cell.output.ended = Some(Instant::now());
                match (result, &mut cell.output.result) {
                    // The same rows again: the plots of them stay as they are.
                    (Ok(rows), Some(Ok(old))) if rows.batches == old.rows.batches => {
                        old.took = Some(took);
                        view.ran(id, recipe, used, took, store);
                        view.store_results();
                        cx.notify();
                        return;
                    }
                    (Ok(rows), result) => {
                        let total = rows.count;
                        *result = Some(Ok(Answer::new(Arc::new(rows), total, Some(took), cx)));
                    }
                    (Err(err), result) => *result = Some(Err(String::from(err).into())),
                }
                view.ran(id, recipe, used, took, store);
                view.answered(id, store, cx);
                view.store_results();
            });
        }));
        cx.notify();
    }

    /// Notes that a cell ran here.
    fn ran(
        &mut self,
        id: CellId,
        recipe: u64,
        range: Option<(i64, i64)>,
        took: Duration,
        store: bool,
    ) {
        self.kept.ran(id);
        let run = self.ran_here(recipe, range, took);
        let now = self.recipe(id);
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.run = Some(run);
            cell.outdated = now != Some(recipe);
            cell.unstored |= store;
        }
    }

    fn run_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<CellId> = self.cells.keys().copied().collect();
        ids.into_iter().for_each(|id| self.take_text(id));
        self.send();
        self.run_where(|_, _| true, true, cx);
        self.run_python(true, true, cx);
    }

    /// Draws the plots of a cell's new result. If it ran here, the Python that uses it runs too,
    /// and `store` tells whether others get what that leaves.
    fn answered(&mut self, id: CellId, store: bool, cx: &mut Context<Self>) {
        if let Some(Content::Sql { name, .. }) = self.live.document().cell(id).map(|c| &c.content) {
            let name = name.clone();
            self.bind_all(Some(&name), cx);
            // Its columns may be others now.
            self.check(cx);
            let here = self.cells.get(&id).and_then(|cell| cell.run);
            if here.is_none_or(|run| self.is_own(run)) || self.runner.waits() {
                self.run_python(false, store, cx);
            }
        }
        cx.notify();
    }

    /// Draws the plots of the result called `name`, or of any result.
    fn bind_all(&mut self, name: Option<&str>, cx: &mut Context<Self>) {
        let cells = self.live.document().cells().iter();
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
        let db = self.session.db().clone();
        let answer = match self.named(name) {
            Some(id) => match self.cells.get_mut(&id)?.output.result.as_mut()? {
                // The rest is on its way, as a plot needs all of it.
                Ok(answer) if answer.rows.count < answer.total => return None,
                Ok(answer) => Ok(answer),
                Err(_) => Err(format!("{name} has an error.").into()),
            },
            None if self.replays().contains_key(name) => self.replay_answer(name)?,
            None => Err(format!("There is no result called {name}.").into()),
        };
        Some(answer.and_then(|answer| {
            let publish = || {
                let published = chart::publish(&answer.rows, &db);
                published.map(Rc::new).map_err(SharedString::from)
            };
            answer.published.get_or_insert_with(publish).clone()
        }))
    }

    /// Builds a plot on the latest run of its result, if that is new to it.
    fn bind(&mut self, id: CellId, cx: &mut Context<Self>) {
        // What was changed in the old plot goes on in the new one.
        self.read_panels(cx);
        let Some(Content::Panel {
            widget,
            source: Some(source),
            ..
        }) = self
            .live
            .document()
            .cell(id)
            .map(|cell| cell.content.clone())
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
        match self.live.document().cell(id).map(|cell| &cell.content) {
            Some(Content::Panel { config, .. }) if !config.is_empty() => Ok(config.clone()),
            _ => {
                let config = chart::all_lines(published, &theme(cx))?;
                let set = config.clone();
                self.live.edit([Edit::SetConfig { id, config: set }]);
                Ok(config)
            }
        }
    }

    /// Adds a line to a plot of a result, or takes it out.
    fn toggle_line(&mut self, id: CellId, line: &chart::Line, cx: &mut Context<Self>) {
        self.read_panels(cx);
        let Some(Content::Panel { config, .. }) = self.live.document().cell(id).map(|c| &c.content)
        else {
            return;
        };
        match chart::toggle_line(config, line, &theme(cx)) {
            Ok(config) => {
                self.live.edit([Edit::SetConfig { id, config }]);
                if let Some(cell) = self.cells.get_mut(&id) {
                    (cell.panel, cell.bound) = (None, None);
                }
                self.bind(id, cx);
                self.send();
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
        for cell in self.live.document().cells() {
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
        if !edits.is_empty() {
            self.live.edit(edits);
        }
    }

    /// Stores or sends what changed since the last time.
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.opening.is_some() {
            return;
        }
        self.read_panels(cx);
        if std::mem::take(&mut self.range_moved) {
            let range = Some(self.range.clone());
            self.live.edit([Edit::SetRange { range }]);
        }
        match &self.stored.place {
            None => {}
            Some(Place::Server(_)) => {
                self.share(cx);
                self.send();
            }
            #[cfg(not(target_family = "wasm"))]
            Some(Place::File(path)) => {
                let path = path.clone();
                self.save_file(&path, cx);
            }
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn save_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        match self.stored.state {
            SaveState::Conflict => return,
            SaveState::Failed(at) if at.elapsed() < RETRY_AFTER => return,
            _ => {}
        }
        let text = file::write(self.live.document());
        if self.stored.saved.as_ref() == Some(&text) {
            self.stored.state = SaveState::Fine;
            return;
        }
        // Opening an empty notebook by name doesn't make one.
        if self.stored.saved.is_none() && self.live.document().cells().is_empty() {
            return;
        }
        let label = path.display();
        let (state, said) = match store::write_file(path, &text, self.stored.saved.as_deref()) {
            Ok(true) => {
                self.stored.saved = Some(text);
                (SaveState::Fine, None)
            }
            Ok(false) => {
                let said = format!(
                    "{label} was changed by someone else. Save it under another name to keep this one."
                );
                (SaveState::Conflict, Some(said))
            }
            Err(err) => {
                // Said once, and tried until it works.
                let first = !matches!(self.stored.state, SaveState::Failed(_));
                let said = first.then(|| format!("{label} was not saved: {err}"));
                (SaveState::Failed(Instant::now()), said)
            }
        };
        self.stored.state = state;
        if let Some(said) = said {
            Toasts::push(StateTone::Failure, said, cx);
        }
        cx.notify();
    }

    /// Asks what to call the notebook, or where to put its file.
    fn save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        if self.server.is_none() || matches!(self.stored.place, Some(Place::File(_))) {
            return self.save_as_file(cx);
        }
        self.leave(cx);
        self.naming = Some((Named::Notebook, TextField::new("Name", cx)));
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Puts the notebook on the server as `name`.
    fn save_under(&mut self, name: String, cx: &mut Context<Self>) {
        let refused = match self.server {
            None => return,
            _ if name.is_empty() => return,
            _ if !log::is_name(&name) => "A name is up to 100 letters on one line.",
            _ if self.is_taken(&name) => "There is already a notebook with that name.",
            _ => "",
        };
        if !refused.is_empty() {
            Toasts::push(StateTone::Failure, refused, cx);
            return;
        }
        self.move_to(Place::Server(name), None, cx);
    }

    /// Keeps the notebook at `place` from here on, over `saved`.
    fn move_to(&mut self, place: Place, saved: Option<String>, cx: &mut Context<Self>) {
        self.save(cx);
        // One that is on the server already stays there, and this is a copy.
        self.leave_room();
        self.stored = Stored {
            place: Some(place),
            saved,
            ..Stored::default()
        };
        self.opening = None;
        self.place_changed();
        self.save(cx);
        cx.notify();
    }

    #[cfg(not(target_family = "wasm"))]
    fn save_as_file(&mut self, cx: &mut Context<Self>) {
        let directory = match &self.stored.place {
            Some(Place::File(path)) => path.parent().map(std::path::PathBuf::from),
            _ => None,
        };
        let directory = directory
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&directory, Some("notebook.py"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let _ = this.update(cx, |view, cx| {
                // The dialog asked before giving a name that is taken.
                let saved = std::fs::read_to_string(&path).ok();
                view.move_to(Place::File(path), saved, cx);
            });
        })
        .detach();
    }

    /// The other notebooks, and what to do with this one.
    fn open_notebook_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut rows = vec![
            Self::row("New notebook", cx, |view, _, cx| view.open_new(cx)),
            Self::row("Save as…", cx, Self::save_as),
        ];
        if self.stored.place.is_some() {
            rows.push(Self::row("Rename…", cx, Self::start_renaming));
            rows.push(Self::row("Delete notebook…", cx, |view, window, cx| {
                view.leave(cx);
                view.confirming = true;
                view.focus.focus(window, cx);
                cx.notify();
            }));
        }
        #[cfg(target_family = "wasm")]
        rows.push(Self::row("Download as Python", cx, |view, _, cx| {
            view.read_panels(cx);
            let place = view.stored.place.as_ref();
            let name = place.map_or_else(|| "notebook".into(), Place::label);
            let text = file::write(view.live.document());
            if let Err(err) = crate::web::download(&format!("{name}.py"), &text) {
                Toasts::push(StateTone::Failure, format!("Not downloaded: {err:?}"), cx);
            }
        }));
        let here = self.stored.place.as_ref();
        for name in self.names() {
            let place = Place::Server(name);
            if here != Some(&place) {
                let label = format!("Open {}", place.label());
                rows.push(Self::row(label, cx, move |view, _, cx| {
                    view.open_place(place.clone(), cx)
                }));
            }
        }
        for deleted in self.deleted().into_iter().take(RESTORABLE) {
            let label = format!("Restore {}", deleted.name);
            rows.push(Self::row(label, cx, move |view, _, cx| {
                let restored = |id| log::Listing::Restored { id };
                view.list_for(Some(deleted.id), restored, cx);
            }));
        }
        let mode = InspectorMode::Anchored(position);
        self.inspect(InspectorRequest { rows, mode }, window, cx);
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
        let Some(cell) = self.live.document().cell(id) else {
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
                    view.change(|live| live.edit([Edit::SetRefresh { id, refresh }]), cx);
                }));
            }
        }
        rows.push(Self::row("Move up", cx, move |view, _, cx| {
            view.move_blocks(&[id], false, cx)
        }));
        rows.push(Self::row("Move down", cx, move |view, _, cx| {
            view.move_blocks(&[id], true, cx)
        }));
        rows.push(Self::row("Delete block", cx, move |view, _, cx| {
            view.delete_blocks(&[id], cx)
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
        if self.confirming {
            self.confirming = keystroke.key != "escape";
            cx.stop_propagation();
            cx.notify();
            return;
        }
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
        let used = match self.active {
            Some(_) => self.completion_key(event, cx),
            None => self.block_key(event, window, cx),
        };
        if used {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        match keystroke.key.as_str() {
            "s" if primary
                && (mods.shift
                    || self.stored.state == SaveState::Conflict
                    || self.stored.place.is_none()) =>
            {
                self.save_as(window, cx)
            }
            "s" if primary => self.save(cx),
            "enter" if primary || mods.shift => match self.active {
                Some(id) => {
                    self.typing.close();
                    self.commit(id, cx);
                }
                None => return,
            },
            "z" if primary => self.undo(!mods.shift, cx),
            "escape" if self.active.is_some() => self.leave_selecting(cx),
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

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> PageHeader {
        let title = match &self.naming {
            Some((Named::Notebook | Named::Renamed, field)) => div()
                .w(px(240.0))
                .child(field.input_element(&self.focus, cx.weak_entity()))
                .into_any_element(),
            _ => {
                let place = self.stored.place.as_ref();
                let label = place.map_or_else(|| "Untitled".into(), Place::label);
                div()
                    .id("title")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .child(label)
                    .child(Icon::ChevronDown.svg(10.0, theme.text_tertiary))
                    .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
                        view.open_notebook_menu(event.position(), window, cx)
                    }))
                    .into_any_element()
            }
        };
        let failure = theme.state_color(StateTone::Failure);
        let unsaved = match (&self.stored.place, &self.stored.state) {
            _ if self.live.document().cells().is_empty() => None,
            (None, _) => Some(("Not saved", theme.text_tertiary)),
            (Some(Place::Server(_)), _) if self.opening.is_some() => None,
            (Some(Place::Server(_)), _) if !self.is_shared() => Some(("Not saved", failure)),
            (Some(Place::Server(_)), _) => {
                let waits = self.has_unsent() && self.is_offline();
                waits.then_some(("Not sent yet", failure))
            }
            #[cfg(not(target_family = "wasm"))]
            (_, SaveState::Fine) => None,
            #[cfg(not(target_family = "wasm"))]
            _ => Some(("Not saved", failure)),
        };
        let unsaved = unsaved.map(|(label, color)| {
            div()
                .id("unsaved")
                .cursor_pointer()
                .text_size(px(SMALL))
                .text_color(color)
                .child(label)
                .on_click(cx.listener(|view, _, window, cx| view.save_as(window, cx)))
        });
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
        let status = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(SMALL))
            .text_color(theme.text_secondary)
            .child(Icon::Dot.svg(8.0, theme.state_color(tone)))
            .child(status);
        let range = temporal::config(&self.session, cx).range.to_string();
        let mut header = PageHeader::new(title);
        if let Some(unsaved) = unsaved {
            header = header.after_title(unsaved);
        }
        if let Some(people) = self.render_people(theme, cx) {
            header = header.action(people);
        }
        header
            .action(status)
            .action(
                button("range", Icon::Calendar, range, theme)
                    .child(Icon::ChevronDown.svg(10.0, theme.text_tertiary))
                    .on_click(cx.listener(|view, event: &gpui::ClickEvent, window, cx| {
                        let session = view.session.clone();
                        temporal::open_range_editor(&session, event.position(), window, cx);
                    })),
            )
            .action(
                button("run-all", Icon::Play, "Run all", theme)
                    .on_click(cx.listener(|view, _, _, cx| view.run_all(cx))),
            )
            .action(button("add", Icon::Add, "Add", theme).on_click(cx.listener(
                |view, event: &gpui::ClickEvent, window, cx| {
                    let after = view
                        .active
                        .or_else(|| view.live.document().cells().last().map(|cell| cell.id));
                    view.open_add_menu(after, event.position(), window, cx);
                },
            )))
    }

    /// What an empty page offers: the notebooks there are.
    fn render_empty(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let text = match &self.opening {
            Some(Ok(())) => return message("Opening…".into(), StateTone::Idle, theme),
            Some(Err(err)) => return message(err.clone(), StateTone::Failure, theme),
            None => "This notebook is empty. Add text, a query, Python or a panel view.",
        };
        let names = match self.stored.place {
            None => self.names(),
            Some(_) => Vec::new(),
        };
        let names: Vec<Place> = names.into_iter().map(Place::Server).collect();
        let hover = theme.selection_bg;
        div()
            .flex()
            .flex_col()
            .child(message(text.into(), StateTone::Idle, theme))
            .when(!names.is_empty(), |list| {
                list.child(message(
                    "Or open one from the server:".into(),
                    StateTone::Idle,
                    theme,
                ))
            })
            .children(names.into_iter().enumerate().map(|(ix, place)| {
                div()
                    .id(("open", ix))
                    .flex()
                    .items_center()
                    .h(px(ROW_HEIGHT))
                    .px(px(CELL_PAD_X))
                    .rounded(px(CONTROL_RADIUS))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .text_color(theme.text_primary)
                    .child(place.label())
                    .on_click(cx.listener(move |view, _, _, cx| view.open_place(place.clone(), cx)))
            }))
            .into_any_element()
    }

    fn render_cell(
        &self,
        cell: &Cell,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = cell.id;
        let Some(live) = self.cells.get(&id) else {
            return div().into_any_element();
        };
        let active = self.active == Some(id);
        let selected = self.blocks.is_selected(id);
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
            (Content::Sql { .. }, Some((naming, field))) if *naming == Named::Result(id) => Some(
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
                    .text_color(theme.text_primary)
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
        let title = match &cell.content {
            Content::Sql { name, .. } => format!("{label} {name}"),
            Content::Panel {
                source: Some(source),
                ..
            } => format!("{label} of {source}"),
            _ => label.to_string(),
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
            .gap(px(8.0))
            .h(px(HEADER_HEIGHT))
            .pl(px(CELL_PAD_X))
            .pr(px(6.0))
            .text_size(px(TEXT))
            .text_color(theme.text_secondary)
            .child(label.to_string())
            .children(name)
            .child(div().flex_1());
        if self.changed(id) {
            head = head.child("edited");
        }
        // Its buttons neither select the block nor drag it.
        let mut tools = div()
            .id(("tools", id.as_u64()))
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_default()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation());
        let run = |tooltip: &'static str| {
            tool("run", Icon::Play, tooltip)
                .on_click(cx.listener(move |view, _, _, cx| view.commit(id, cx)))
        };
        if let Content::Sql { name, refresh, .. } = &cell.content {
            if let Some(seconds) = refresh {
                head = head.child(format!("every {seconds} s"));
            }
            let source = name.clone();
            tools = tools
                .child(
                    tool("graph", Icon::Chart, "Add a graph of the result").on_click(
                        cx.listener(move |view, _, _, cx| view.add_graph(id, source.clone(), cx)),
                    ),
                )
                .child(run("Run the query (Shift+Enter)"));
        }
        if let Content::Python { .. } = &cell.content {
            if self.python_is_slow() {
                head = head.child("Running…");
            }
            tools = tools.child(run("Run the code (Shift+Enter)"));
        }
        if let Some(label) = self.run_label(live) {
            head = head.child(
                div()
                    .truncate()
                    .text_color(match live.outdated {
                        true => theme.alarm_color(1),
                        false => theme.text_tertiary,
                    })
                    .child(label),
            );
        }
        tools = tools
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

        let head = head
            .rounded_t(px(6.0))
            .when(selected, |head| head.bg(theme.selection_bg))
            .child(tools);
        let head = self.handle(id, title.into(), head, cx);

        let mut body = div()
            .id(("cell", id.as_u64()))
            .relative()
            .opacity(self.block_opacity(id, theme))
            .child(self.measure_block(id))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .rounded(px(6.0))
            .border_1()
            .border_color(match (active || selected, framed) {
                (true, _) => theme.focus_ring(),
                (false, true) => theme.border_primary,
                (false, false) => clear,
            })
            .when(framed, |body| body.bg(theme.bg_primary))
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
            let mut text = div().relative().child(text);
            if active {
                text = text.children(self.render_typing(editor, window, cx));
            }
            body = body.child(div().w_full().px(px(CELL_PAD_X)).pb(px(10.0)).child(text));
        }
        match &cell.content {
            Content::Python { .. } => body = body.child(self.render_python(id, live, theme, cx)),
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
        self.widget_frame(("widget", id.as_u64()).into(), live, cx)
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
        id: gpui::ElementId,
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
            .id(id)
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

/// A header's button, as metor-ci draws them.
fn button(
    id: &'static str,
    icon: Icon,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let hover = theme.selection_bg;
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.0))
        .h(px(CONTROL_HEIGHT - 4.0))
        .px(px(10.0))
        .rounded(px(CONTROL_RADIUS))
        .border_1()
        .border_color(theme.border_primary)
        .bg(theme.bg_elevated)
        .text_size(px(TEXT))
        .text_color(theme.text_primary)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(icon.svg(12.0, theme.text_secondary))
        .child(label.into())
}

fn scroll_by(handle: &ScrollHandle, by: Pixels) {
    let offset = handle.offset();
    let y = (offset.y + by).clamp(-handle.max_offset().y, px(0.0));
    handle.set_offset(point(offset.x, y));
}

fn message(text: SharedString, tone: StateTone, theme: &Theme) -> AnyElement {
    div()
        .px(px(CELL_PAD_X))
        .py(px(6.0))
        .text_size(px(SMALL))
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
    Some(
        div()
            .border_t_1()
            .border_color(theme.border_primary)
            .child(render_answer(answer, running, theme))
            .into_any_element(),
    )
}

/// A table of a result, and how much there is.
fn render_answer(answer: &Answer, running: bool, theme: &Theme) -> AnyElement {
    let rows = &answer.rows;
    let mut count = match answer.total {
        1 => "1 row".to_string(),
        n => format!("{n} rows"),
    };
    if rows.truncated {
        count = format!("The first {count}; there are more");
    }
    let table = (answer.total > 0).then(|| {
        // The rows, the header, and room for the horizontal scroll bar.
        let height = answer.total.min(ROWS_SHOWN) as f32 * ROW_HEIGHT + HEADER_HEIGHT + 14.0;
        div()
            .w_full()
            .h(px(height))
            .overflow_hidden()
            .child(answer.table.clone())
    });
    if let Some(took) = answer.took {
        count.push_str(&format!(" in {:.0} ms", took.as_secs_f64() * 1000.0));
    }
    if running {
        count.push_str(", running again…");
    }
    div()
        .flex()
        .flex_col()
        .children(table)
        .child(message(count.into(), StateTone::Idle, theme))
        .into_any_element()
}

impl Render for NotebookView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_cursor(cx);
        let theme = theme(cx);
        let openings = self.follow_drag(&theme, window, cx);
        self.show_people(&theme, cx);
        self.say(cx);
        let rows = self.render_rows(&openings, &theme, window, cx);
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
            .children(rows)
            .when(empty, |page| page.child(self.render_empty(&theme, cx)));
        div()
            .id("notebook")
            .relative()
            .on_drag_move(cx.listener(|_, _: &gpui::DragMoveEvent<BlockDrag>, _, cx| cx.notify()))
            .on_drop(cx.listener(|view, _: &BlockDrag, window, cx| view.drop_blocks(window, cx)))
            .key_context("Notebook")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_action(cx.listener(Self::inspect_entity))
            .size_full()
            .flex()
            .flex_col()
            // The base every surface sits on: the header and the cells are raised above it.
            .bg(theme.bg_secondary)
            .text_color(theme.text_secondary)
            .text_size(px(TEXT))
            .font_family(metor_gpui::font_family(cx))
            .child(self.render_header(&theme, cx))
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
                        cx.listener(|view, _, _, cx| {
                            view.leave(cx);
                            view.blocks.deselect();
                        }),
                    )
                    .child(page),
            )
            .children(self.inspector.clone())
            .children(self.render_confirm(cx))
            .children(self.render_lost(cx))
            .children(Toasts::render(window, cx))
    }
}
