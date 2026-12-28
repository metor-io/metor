//! Shares the notebook with everyone who has it open on the same server.

use std::collections::HashSet;

use super::*;
use crate::feed::Heard;
use crate::live::News;
use crate::log::{Listing, LogId};
use crate::peer::{Entries, Happened};
use crate::program::Recipes;

/// How the notebook was before a change, to tell what depends on it.
#[derive(Default)]
pub(super) struct Before {
    document: Document,
    recipes: Recipes,
}

/// A block that someone else deleted while it was typed in, and the one it was after.
pub(super) type Lost = (Cell, Option<CellId>);

pub(super) fn field_edits(changes: Vec<Change>) -> Vec<metor_gpui::Edit> {
    let edit = |Change { range, text }| metor_gpui::Edit { range, text };
    changes.into_iter().map(edit).collect()
}

/// Hears the server that keeps notebooks.
pub(super) fn connect(addr: SocketAddr, cx: &mut Context<NotebookView>) -> Feed {
    let (feed, heard) = Feed::new(addr);
    cx.spawn(async move |this, cx| {
        while let Ok(heard) = heard.recv().await {
            if this.update(cx, |view, cx| view.hear(heard, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
    feed
}

impl NotebookView {
    /// Changes the list of notebooks for everyone. Returns whether it could.
    pub(super) fn list(&self, change: impl FnOnce(LogId) -> Listing, cx: &mut App) -> bool {
        self.list_for(self.peer.id(), change, cx)
    }

    pub(super) fn list_for(
        &self,
        id: Option<LogId>,
        change: impl FnOnce(LogId) -> Listing,
        cx: &mut App,
    ) -> bool {
        let could = id.is_some_and(|id| self.peer.list(&change(id)));
        if !could {
            let said = "That needs a connection to the server, and there is none now.";
            Toasts::push(StateTone::Failure, said, cx);
        }
        could
    }

    fn hear(&mut self, heard: Heard, cx: &mut Context<Self>) {
        match self.peer.hear(heard) {
            Happened::Nothing => {}
            Happened::Listed => self.enter_place(cx),
            Happened::Named(name) => {
                let place = Some(Place::Server(name));
                if self.stored.place != place {
                    self.stored.place = place;
                    self.place_changed();
                }
            }
            Happened::Ended(said) => self.strand(said, cx),
            Happened::Entries(entries) => self.read_log(entries, cx),
            Happened::Pieces => self.load(cx),
        }
        cx.notify();
    }

    /// Goes into the notebook that is to be opened, once the server has said what there is.
    pub(super) fn enter_place(&mut self, cx: &mut Context<Self>) {
        let (Some(Place::Server(name)), Some(Ok(_))) = (&self.stored.place, &self.opening) else {
            return;
        };
        // It is made once there is something in it.
        if self.peer.enter(name) == Some(false) {
            self.opening = None;
            self.open_cells(cx);
        }
    }

    /// Puts the notebook on the server under the name it was given.
    pub(super) fn share(&mut self, cx: &mut Context<Self>) {
        let Some(Place::Server(name)) = self.stored.place.clone() else {
            return;
        };
        if self.opening.is_none()
            && !self.peer.live.document().cells().is_empty()
            && self.peer.share(name, &self.range)
        {
            cx.notify();
        }
    }

    /// Keeps a notebook that is no longer on the server.
    fn strand(&mut self, said: &'static str, cx: &mut Context<Self>) {
        self.peer.leave();
        self.stored = Stored::default();
        self.opening = None;
        self.place_changed();
        Toasts::push(StateTone::Failure, said, cx);
    }

    /// Takes what is new in the notebook's log.
    fn read_log(&mut self, entries: Entries, cx: &mut Context<Self>) {
        let before = entries.change_blocks().then(|| {
            self.read_panels(cx);
            self.before()
        });
        let read = self.peer.read(entries);
        for news in read.news {
            self.take(news, cx);
        }
        for id in &read.ran {
            self.wanted.remove(id);
            if let Some(cell) = self.cells.get_mut(id) {
                cell.output.running = None;
            }
        }
        self.shown(before, false, cx);
        if read.entered && self.opening.take().is_some() {
            self.open_cells(cx);
        }
        if !read.ran.is_empty() {
            self.load(cx);
        }
    }

    /// Takes what a batch changed into the editors.
    fn take(&mut self, news: News, cx: &mut Context<Self>) {
        for (id, changes) in news.texts {
            if let Some(live) = self.cells.get_mut(&id)
                && let Some(editor) = &mut live.editor
            {
                editor.field.apply(&field_edits(changes));
            }
            let content = self.peer.live.document().cell(id).map(|cell| &cell.content);
            if matches!(content, Some(Content::Python { .. })) {
                self.check(cx);
            }
        }
    }

    pub(super) fn before(&self) -> Before {
        Before {
            recipes: self.program().recipes(),
            document: self.peer.live.document().clone(),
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
        self.peer.change(change);
        self.shown(Some(before), true, cx);
        let cells = self.peer.live.document().cells().iter().map(|cell| cell.id);
        cells.filter(|id| !had.contains(id)).collect()
    }

    /// Brings the page up to the document, which was as `before` says. `here` tells whether it
    /// was changed on this page.
    pub(super) fn shown(&mut self, before: Option<Before>, here: bool, cx: &mut Context<Self>) {
        cx.notify();
        let Some(Before { document, recipes }) = before else {
            return;
        };
        let new = self.peer.live.document().clone();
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
        let now = self.program().recipes();
        let changed = |id: &CellId| now.get(id) != recipes.get(id);
        let affected: Vec<CellId> = now.keys().copied().filter(changed).collect();
        self.judge();
        if here || !self.peer.is_shared() {
            self.settle(affected, cx);
            return self.run_python(true, true, cx);
        }
        // Whoever changed them runs them.
        for id in affected {
            if let Some(cell) = self.cells.get_mut(&id) {
                cell.output.running = None;
                if self.peer.committed(id).trim().is_empty() {
                    cell.output = Output::default();
                    cell.run = None;
                    self.peer.shelf.clear(id);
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
                if !self.peer.is_shared() {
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
