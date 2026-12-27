//! Shares the notebook with everyone who has it open on the same server.

use std::collections::HashSet;

use super::*;
use crate::feed::{Heard, Record};
use crate::live::{Batch, News, Op};
use crate::log::{self, Catalog, Entry, Listing, Log, LogId, Notebook, Said};
use crate::presence;
use crate::results;
use crate::store::CATALOG;

/// A notebook goes on in a new log once its own is this long, or opening it would get slow.
const LONG: u32 = 20_000;

/// The connection to the server that keeps the notebooks.
pub(super) struct Shared {
    feed: Feed,
    up: bool,
    /// Whether the catalog is as the server has it.
    listed: bool,
    catalog: Catalog,
    room: Option<Room>,
}

/// The shared notebook this page is in.
struct Room {
    /// What the catalog knows it by.
    id: LogId,
    log: LogId,
    read: Log,
    /// A random number for this visit.
    person: u64,
    /// Whether this page began the log, with the notebook as it has it.
    mine: bool,
    /// Whether the page was in the log before this one, and may have changes that aren't in it.
    carries: bool,
    joined: bool,
    /// What the log held before this page joined.
    held: Option<(Document, Vec<Batch>)>,
    /// Whether what is sent now will be heard.
    caught: bool,
    /// The last batch sent on this connection.
    sent: u32,
    /// The log to go on in, once it is stored, and the batches it covers.
    next: Option<(LogId, u32)>,
}

impl Room {
    fn new(id: LogId, log: LogId) -> Self {
        Self {
            id,
            log,
            read: Log::default(),
            person: fastrand::u64(..),
            mine: false,
            carries: false,
            joined: false,
            held: None,
            caught: false,
            sent: 0,
            next: None,
        }
    }
}

/// How the notebook was before a change, to tell what depends on it.
#[derive(Default)]
pub(super) struct Before {
    document: Document,
    /// What each query was, with the queries it uses in it.
    recipes: HashMap<CellId, (bool, Result<String, String>)>,
}

/// A block that someone else deleted while it was typed in, and the one it was after.
pub(super) type Lost = (Cell, Option<CellId>);

/// The milliseconds a text's undo steps are told apart by.
pub(super) fn now() -> u64 {
    u64::try_from(metor_proto::types::Timestamp::now().0 / 1000).unwrap_or(0)
}

/// A copy of a notebook that is its own.
pub(super) fn copy(document: &Document) -> Live {
    Live::open(metor_text::FIRST_USER, document.clone(), [])
}

pub(super) fn field_edits(changes: Vec<Change>) -> Vec<metor_gpui::Edit> {
    let edit = |Change { range, text }| metor_gpui::Edit { range, text };
    changes.into_iter().map(edit).collect()
}

impl Shared {
    pub fn new(addr: SocketAddr, cx: &mut Context<NotebookView>) -> Self {
        let (feed, heard) = Feed::new(addr);
        feed.follow(CATALOG, vec![Vec::new()]);
        cx.spawn(async move |this, cx| {
            while let Ok(heard) = heard.recv().await {
                if this.update(cx, |view, cx| view.hear(heard, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            feed,
            up: false,
            listed: false,
            catalog: Catalog::default(),
            room: None,
        }
    }

    pub fn feed(&self) -> &Feed {
        &self.feed
    }

    /// The log for the people in the notebook, once this page is one of them.
    pub fn presence(&self) -> Option<LogId> {
        let room = self.room.as_ref()?;
        let here = self.up && room.caught && room.joined;
        here.then(|| presence::log_of(room.id))
    }

    /// The notebook's id and its log, while what is sent there will be heard.
    pub fn place(&self) -> Option<(LogId, LogId)> {
        let room = self.room.as_ref()?;
        let here = self.up && room.caught && room.joined;
        here.then_some((room.id, room.log))
    }

    fn list(&self, listing: &Listing) {
        self.feed.push(CATALOG, log::write(listing));
    }

    fn enter(&mut self, room: Room, first: Option<Document>) {
        let join = Entry::Join {
            person: room.person,
        };
        let start = first.map(Entry::Start);
        let hello = start.iter().chain([&join]).map(log::write).collect();
        self.feed.follow(room.log, hello);
        self.feed.gather(results::log_of(room.id));
        self.room = Some(room);
    }

    fn leave(&mut self) {
        if let Some(room) = self.room.take() {
            self.feed.leave(room.log);
            self.feed.leave(results::log_of(room.id));
            if let Some((next, _)) = room.next {
                self.feed.leave(next);
            }
        }
    }
}

impl NotebookView {
    /// Whether the notebook is one that others can open.
    pub(super) fn is_shared(&self) -> bool {
        self.shared.as_ref().is_some_and(|s| s.room.is_some())
    }

    /// Whether there are changes that would be lost if the page closed now.
    pub(super) fn has_unsent(&self) -> bool {
        self.is_shared() && (self.live.pending().next().is_some() || self.kept.has_unsent())
    }

    pub(super) fn is_offline(&self) -> bool {
        self.shared.as_ref().is_some_and(|shared| !shared.up)
    }

    /// The names of the notebooks on the server.
    pub(super) fn names(&self) -> Vec<String> {
        let all = self.shared.iter().flat_map(|s| s.catalog.notebooks());
        let there = all.filter(|notebook| !notebook.deleted);
        let mut names: Vec<_> = there.map(|notebook| notebook.name.clone()).collect();
        names.sort();
        names
    }

    pub(super) fn is_taken(&self, name: &str) -> bool {
        let shared = self.shared.as_ref();
        shared.is_some_and(|shared| shared.catalog.named(name).is_some())
    }

    /// The notebooks deleted last, newest first.
    pub(super) fn deleted(&self) -> Vec<Notebook> {
        let all = self.shared.iter().flat_map(|s| s.catalog.notebooks());
        let mut deleted: Vec<_> = all.filter(|notebook| notebook.deleted).cloned().collect();
        deleted.reverse();
        deleted
    }

    /// Changes the list of notebooks for everyone. Returns whether it could.
    pub(super) fn list(&self, change: impl FnOnce(LogId) -> Listing, cx: &mut App) -> bool {
        let shared = self.shared.as_ref();
        let room = shared.and_then(|shared| Some((shared, shared.room.as_ref()?)));
        self.list_for(room.map(|(_, room)| room.id), change, cx)
    }

    pub(super) fn list_for(
        &self,
        id: Option<LogId>,
        change: impl FnOnce(LogId) -> Listing,
        cx: &mut App,
    ) -> bool {
        match (&self.shared, id) {
            (Some(shared), Some(id)) if shared.up && shared.listed => {
                shared.list(&change(id));
                true
            }
            _ => {
                let said = "That needs a connection to the server, and there is none now.";
                Toasts::push(StateTone::Failure, said, cx);
                false
            }
        }
    }

    fn hear(&mut self, heard: Heard, cx: &mut Context<Self>) {
        let Some(shared) = &mut self.shared else {
            return;
        };
        let room = shared.room.as_mut();
        let here = room.as_ref().map(|room| room.log);
        match heard {
            Heard::Connected => shared.up = true,
            Heard::Lost(_) => {
                (shared.up, shared.listed) = (false, false);
                self.company.lose();
                self.kept.lose();
                if let Some(room) = room {
                    room.caught = false;
                }
            }
            Heard::Gone(CATALOG) => shared.catalog = Catalog::default(),
            Heard::Gone(log) if Some(log) == here => {
                self.strand(
                    "The server has another database now, without this notebook.",
                    cx,
                );
            }
            Heard::Gone(_) => {}
            Heard::Piece(_, at, bytes) => return self.take_piece(at, &bytes, cx),
            Heard::Fetched { at, pieces, .. } => return self.take_pieces(at, pieces, cx),
            Heard::Caught(CATALOG, records) => {
                shared.listed = true;
                if let Some(room) = &shared.room
                    && room.mine
                    && let Some(Place::Server(name)) = &self.stored.place
                {
                    // It is skipped if it arrived before.
                    let name = name.clone();
                    shared.list(&Listing::Made { id: room.id, name });
                }
                self.read_catalog(records, cx);
            }
            Heard::New(CATALOG, record) => self.read_catalog(vec![record], cx),
            Heard::Caught(log, records) if Some(log) == here => {
                self.read_log(records, cx);
                let room = self.shared.as_mut().and_then(|s| s.room.as_mut());
                if let Some(room) = room
                    && room.log == log
                {
                    room.caught = true;
                    room.sent = 0;
                }
                self.send();
            }
            Heard::New(log, record) if Some(log) == here => self.read_log(vec![record], cx),
            Heard::Caught(log, _) => {
                self.company.caught(log);
                // A log to go on in is stored now, so this one can end.
                if let Some(room) = room
                    && let Some((next, taken)) = room.next
                    && next == log
                {
                    let end = log::write(&Entry::Next { log, taken });
                    shared.feed.push(room.log, end);
                }
            }
            Heard::New(log, record) => self.company.hear(log, &record),
        }
        cx.notify();
    }

    fn read_catalog(&mut self, records: Vec<Record>, cx: &mut Context<Self>) {
        let Some(shared) = &mut self.shared else {
            return;
        };
        for record in records {
            if let Some(listing) = log::parse(&record.body) {
                shared.catalog.read(listing);
            }
        }
        let room = shared.room.as_ref().map(|room| room.id);
        match room.and_then(|id| shared.catalog.get(id)) {
            Some(notebook) if notebook.deleted => {
                let said = "This notebook was deleted by someone else. Save it to keep it.";
                self.strand(said, cx);
            }
            Some(notebook) => {
                let place = Some(Place::Server(notebook.name.clone()));
                if self.stored.place != place {
                    self.stored.place = place;
                    self.place_changed();
                }
            }
            None => self.enter_place(cx),
        }
    }

    /// Goes into the notebook that is to be opened, once the server has said what there is.
    pub(super) fn enter_place(&mut self, cx: &mut Context<Self>) {
        let (Some(shared), Some(Place::Server(name)), Some(Ok(_))) =
            (&mut self.shared, &self.stored.place, &self.opening)
        else {
            return;
        };
        if !shared.listed || shared.room.is_some() {
            return;
        }
        match shared.catalog.named(name) {
            Some(notebook) => {
                let room = Room::new(notebook.id, notebook.log);
                shared.enter(room, None);
            }
            // It is made once there is something in it.
            None => {
                self.opening = None;
                self.open_cells(cx);
            }
        }
    }

    /// Puts the notebook on the server under the name it was given.
    pub(super) fn share(&mut self, cx: &mut Context<Self>) {
        let ready = self.shared.as_ref().is_some_and(|s| s.up && s.listed);
        let Some(Place::Server(name)) = self.stored.place.clone() else {
            return;
        };
        if !ready
            || self.is_shared()
            || self.opening.is_some()
            || self.live.document().cells().is_empty()
        {
            return;
        }
        // One that never had its time range changed keeps the range it was made with.
        if self.live.document().range().is_none() {
            let range = Some(self.range.clone());
            self.live.edit([Edit::SetRange { range }]);
        }
        let Some(shared) = &mut self.shared else {
            return;
        };
        let id = log::new_log();
        let room = Room {
            mine: true,
            ..Room::new(id, id)
        };
        // All that was done to it here follows, so that it can still be undone.
        shared.enter(room, Some(self.live.confirmed().clone()));
        shared.list(&Listing::Made { id, name });
        cx.notify();
    }

    /// Leaves the shared notebook. What is on screen stays, and is this page's own.
    pub(super) fn leave_room(&mut self) {
        if let Some(shared) = &mut self.shared
            && shared.room.is_some()
        {
            self.company.leave(&shared.feed);
            shared.leave();
            self.kept = Kept::default();
            self.live = copy(self.live.document());
        }
    }

    /// Keeps a notebook that is no longer on the server.
    fn strand(&mut self, said: &'static str, cx: &mut Context<Self>) {
        self.leave_room();
        self.stored = Stored::default();
        self.opening = None;
        self.place_changed();
        Toasts::push(StateTone::Failure, said, cx);
    }

    /// Sends what was changed here.
    pub(super) fn send(&mut self) {
        let Some(shared) = &mut self.shared else {
            return;
        };
        let Some(room) = &mut shared.room else { return };
        if !(shared.up && room.caught && room.joined) {
            return;
        }
        for batch in self.live.pending() {
            if batch.number > room.sent {
                room.sent = batch.number;
                let entry = log::write(&Entry::Batch(batch.clone()));
                shared.feed.push(room.log, entry);
            }
        }
        self.send_results();
    }

    /// Takes what is new in the notebook's log.
    fn read_log(&mut self, records: Vec<Record>, cx: &mut Context<Self>) {
        let entries: Vec<(u64, Entry)> = records
            .into_iter()
            .filter_map(|record| Some((record.writer, log::parse(&record.body)?)))
            .collect();
        // Typing, which is most of it, changes nothing but texts.
        let types = |entry: &Entry| match entry {
            Entry::Batch(batch) => batch.ops.iter().all(|op| matches!(op, Op::Text { .. })),
            Entry::Ran(_) => true,
            _ => false,
        };
        let before = (!entries.iter().all(|(_, entry)| types(entry))).then(|| {
            self.read_panels(cx);
            self.before()
        });
        let mut entered = false;
        let mut next = None;
        for (writer, entry) in entries {
            let room = self.shared.as_mut().and_then(|s| s.room.as_mut());
            let Some(room) = room else { return };
            match room.read.read(writer, entry) {
                Some(Said::Start(start)) if !room.mine => room.held = Some((start, Vec::new())),
                Some(Said::Joined { person, replica }) if person == room.person => {
                    room.joined = true;
                    if let Some((start, batches)) = room.held.take() {
                        let mut live = Live::open(replica, start, batches);
                        if room.carries {
                            live.carry(&self.live, now());
                        }
                        self.live = live;
                        entered = true;
                    }
                }
                Some(Said::Batch(batch)) if room.joined => {
                    let types = batch.ops.iter().any(|op| matches!(op, Op::Text { .. }));
                    if types && batch.replica != self.live.replica() {
                        self.company.typed(batch.replica);
                    }
                    let news = self.live.receive(&batch);
                    self.take(news, cx);
                }
                Some(Said::Batch(batch)) => {
                    if let Some((_, batches)) = &mut room.held {
                        batches.push(batch);
                    }
                }
                Some(Said::Next(log)) => next = Some(log),
                Some(Said::Ran(ran)) => self.take_run(ran, cx),
                _ => {}
            }
        }
        if entered && self.opening.take().is_some() {
            self.shown(before, false, cx);
            self.open_cells(cx);
        } else {
            self.shown(before, false, cx);
        }
        if let Some(next) = next {
            self.go_on(next);
        } else if entered {
            self.shorten();
        }
        self.send();
    }

    /// Takes what a batch changed into the editors.
    fn take(&mut self, news: News, cx: &mut Context<Self>) {
        for (id, changes) in news.texts {
            if let Some(live) = self.cells.get_mut(&id)
                && let Some(editor) = &mut live.editor
            {
                editor.field.apply(&field_edits(changes));
            }
            let content = self.live.document().cell(id).map(|cell| &cell.content);
            if matches!(content, Some(Content::Python { .. })) {
                self.check(cx);
            }
        }
        for id in news.committed {
            if let Some(text) = self.live.committed(id)
                && let Some(live) = self.cells.get_mut(&id)
            {
                live.committed = text;
            }
        }
    }

    /// Follows the notebook into another log.
    fn go_on(&mut self, log: LogId) {
        let Some(shared) = &mut self.shared else {
            return;
        };
        let Some(old) = &shared.room else { return };
        let (id, carries) = (old.id, old.joined || old.carries);
        if old.next.is_some_and(|(next, _)| next == log) {
            shared.list(&Listing::Moved { id, log });
        }
        shared.leave();
        // What was on its way went to the log that ended.
        self.kept.lose();
        let room = Room {
            carries,
            ..Room::new(id, log)
        };
        shared.enter(room, None);
    }

    /// Begins a new log if this one is long.
    fn shorten(&mut self) {
        let Some(shared) = &mut self.shared else {
            return;
        };
        let Some(room) = &mut shared.room else { return };
        let taken = room.read.taken();
        if taken > LONG && self.live.pending().next().is_none() {
            let next = log::new_log();
            let document = self.live.document();
            let start = Entry::Start(document.clone());
            let runs = self.kept.runs(document);
            let hello = std::iter::once(&start).chain(&runs).map(log::write);
            shared.feed.follow(next, hello.collect());
            room.next = Some((next, taken));
        }
    }

    pub(super) fn before(&self) -> Before {
        let queries = self.queries();
        let cells = self.live.document().cells().iter();
        let recipes = cells.filter_map(|cell| {
            let Content::Sql { name, .. } = &cell.content else {
                return None;
            };
            let text = &self.cells.get(&cell.id)?.committed;
            // The range is no part of it.
            let query = query::compose(text, &queries, Some(0..0));
            Some((cell.id, (self.named(name) == Some(cell.id), query)))
        });
        Before {
            recipes: recipes.collect(),
            document: self.live.document().clone(),
        }
    }

    /// Changes blocks, and sends it. Returns the cells that are new.
    pub(super) fn change(
        &mut self,
        change: impl FnOnce(&mut Live),
        cx: &mut Context<Self>,
    ) -> Vec<CellId> {
        // A view that goes keeps the settings it had.
        self.read_panels(cx);
        let before = self.before();
        let had: HashSet<CellId> = before.document.cells().iter().map(|cell| cell.id).collect();
        change(&mut self.live);
        self.shown(Some(before), true, cx);
        self.send();
        let cells = self.live.document().cells().iter().map(|cell| cell.id);
        cells.filter(|id| !had.contains(id)).collect()
    }

    /// Brings the page up to the document, which was as `before` says. `here` tells whether it
    /// was changed on this page.
    pub(super) fn shown(&mut self, before: Option<Before>, here: bool, cx: &mut Context<Self>) {
        cx.notify();
        let Some(Before { document, recipes }) = before else {
            return;
        };
        let new = self.live.document().clone();
        for (ix, cell) in document.cells().iter().enumerate() {
            if new.cell(cell.id).is_none() {
                if self.active == Some(cell.id) && !here {
                    let after = ix.checked_sub(1).map(|ix| document.cells()[ix].id);
                    self.lost = Some((cell.clone(), after));
                }
                self.forget(cell.id);
            }
        }
        for cell in new.cells() {
            let Some(live) = self.cells.get_mut(&cell.id) else {
                self.add_view(cell, cx);
                continue;
            };
            if let Some(editor) = &mut live.editor
                && let Some(text) = cell.content.text()
                && text != editor.field.text
            {
                let changes = Change::hunks(&editor.field.text, text);
                editor.field.apply(&field_edits(changes));
            }
            let was = document.cell(cell.id).map(|cell| &cell.content);
            if let Content::Panel {
                widget,
                config,
                source,
            } = &cell.content
                && was != Some(&cell.content)
            {
                // One that shows a result is built when it is bound to it.
                (live.panel, live.bound) = (None, None);
                if source.is_none() {
                    let panel = self.build(widget, config, cx);
                    if let Some(live) = self.cells.get_mut(&cell.id) {
                        live.panel = Some(panel);
                    }
                }
            }
        }
        let cells = &self.cells;
        self.blocks.keep(|id| cells.contains_key(&id));
        if new.range() != document.range() && !here {
            self.take_range(new.range(), cx);
        }
        self.check(cx);
        if !self.opened {
            return;
        }
        let now = self.before().recipes;
        let changed = |id: &CellId| now.get(id) != recipes.get(id);
        let affected: Vec<CellId> = now.keys().copied().filter(changed).collect();
        self.judge();
        if here || !self.is_shared() {
            self.settle(affected, cx);
            return self.run_python(true, true, cx);
        }
        // Whoever changed them runs them.
        for id in affected {
            if let Some(cell) = self.cells.get_mut(&id) {
                cell.output.running = None;
                if cell.committed.trim().is_empty() {
                    cell.output = Output::default();
                    (cell.run, cell.unstored) = (None, false);
                }
            }
        }
        self.settle(Vec::new(), cx);
        self.load(cx);
    }

    /// Shows the time range someone chose.
    fn take_range(&mut self, range: Option<&str>, cx: &mut Context<Self>) {
        let Some(range) = range else { return };
        let taken = model::parse_range(range, &model::ParseContext::utc())
            .and_then(|range| temporal::dispatch(&self.session, TimeAction::Range(range), cx));
        match taken {
            Ok(_) => {
                self.range = temporal::config(&self.session, cx).range.to_string();
                self.range_moved = false;
                self.judge();
                if !self.is_shared() {
                    self.run_ranged(cx);
                }
            }
            Err(err) => {
                let said = format!("The time range `{range}` was not used: {err}");
                Toasts::push(StateTone::Failure, said, cx);
            }
        }
    }

    /// Asks whether to bring back the block that was being typed in.
    pub(super) fn render_lost(&self, cx: &mut Context<Self>) -> Option<Modal> {
        self.lost.as_ref()?;
        Some(Modal::confirm(
            "The block you were typing in was deleted",
            "Someone else deleted it. What you typed is kept, and restoring it brings it back for \
             everyone.",
            "Restore block",
            StateTone::Success,
            cx.listener(|view, _, _, cx| {
                if let Some((cell, after)) = view.lost.take() {
                    let id = cell.id;
                    view.change(|live| live.edit([Edit::Insert { after, cell }]), cx);
                    view.blocks.select(id);
                }
            }),
            cx.listener(|view, _, _, cx| {
                view.lost = None;
                cx.notify();
            }),
        ))
    }
}
