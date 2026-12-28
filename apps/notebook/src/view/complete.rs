//! Offers names and argument hints in the cell being typed in.

use metor_gpui::completion::{Completion, CompletionKind};
use metor_lang::complete::{self as lang, Call};

use super::*;
use crate::complete::python::{Completer, Place};
use crate::complete::sql::{self, Catalog, Columns};
use crate::complete::{Hint, Offer};
use crate::python::Schemas;

/// How old what the server has can be before asking again.
const CATALOG_AGE: Duration = Duration::from_secs(10);

/// Why to look at what could be offered.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Cause {
    /// One character was typed.
    Typed,
    /// Ctrl+Space.
    Asked,
    /// Anything else happened to the text or the cursor.
    Moved,
}

/// What is offered where the cursor is.
pub(super) struct Typing {
    /// The cell and cursor it is for.
    at: Option<(CellId, usize)>,
    list: Option<Completion>,
    hint: Option<Hint>,
    /// The Python call that `hint` is for, or will be.
    call: Option<Call>,
    /// The start of the word whose list was closed, so that it stays closed.
    closed: Option<usize>,
    /// Away while it works.
    completer: Option<Completer>,
    /// Whether a list, and a hint, were asked for meanwhile.
    again: (bool, bool),
    /// The columns of each replay's result.
    pub replays: Schemas,
    catalog: Catalog,
    fetched: Option<Instant>,
}

impl Default for Typing {
    fn default() -> Self {
        Self {
            at: None,
            list: None,
            hint: None,
            call: None,
            closed: None,
            completer: Some(Completer::default()),
            again: (false, false),
            replays: Schemas::new(),
            catalog: Catalog::default(),
            fetched: None,
        }
    }
}

impl Typing {
    pub fn close(&mut self) {
        (self.list, self.hint, self.call) = (None, None, None);
    }

    /// Shows `items` for what was typed of the word at `start`.
    fn open(&mut self, start: usize, text: &str, cursor: usize, offer: Offer) {
        let Some(query) = text.get(start..cursor) else {
            return;
        };
        self.list = Some(Completion::new(start, query, offer.items));
        self.tidy();
    }

    /// Closes a list that has nothing to add to what was typed.
    fn tidy(&mut self) {
        let useful = self.list.as_ref().is_some_and(|list| {
            let mut rows = (0..).map_while(|row| list.item(row));
            rows.any(|item| item.label != list.query())
        });
        if !useful {
            self.list = None;
        }
    }
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$')
}

/// Whether typing the last character of `before` opens a list.
fn opens(before: &str, start: usize) -> bool {
    let word = &before[start..];
    if word.is_empty() {
        let name = before.strip_suffix('.');
        return name
            .is_some_and(|name| name.ends_with(|c| is_word(c) || matches!(c, ')' | ']' | '"')));
    }
    !word.starts_with(|c: char| c.is_ascii_digit())
}

impl NotebookView {
    /// The cell being typed in, if it is code: whether it is SQL, its text and the cursor.
    fn typing_at(&self) -> Option<(CellId, bool, String, usize)> {
        if self.naming.is_some() {
            return None;
        }
        let id = self.active?;
        let sql = match self.peer.live.document().cell(id)?.content {
            Content::Sql { .. } => true,
            Content::Python { .. } => false,
            _ => return None,
        };
        let field = &self.cells.get(&id)?.editor.as_ref()?.field;
        (!field.has_selection()).then(|| (id, sql, field.text.clone(), field.cursor))
    }

    /// Notices a cursor that moved without a key, as by the mouse.
    pub(super) fn follow_cursor(&mut self, cx: &mut Context<Self>) {
        let cursor = |id: CellId| {
            let editor = self.cells.get(&id)?.editor.as_ref()?;
            Some((id, editor.field.cursor))
        };
        let at = self
            .active
            .filter(|_| self.naming.is_none())
            .and_then(cursor);
        if at != self.typing.at {
            self.suggest(Cause::Moved, cx);
        }
    }

    /// Updates what is offered.
    pub(super) fn suggest(&mut self, cause: Cause, cx: &mut Context<Self>) {
        let Some((id, sql, text, cursor)) = self.typing_at() else {
            self.typing.close();
            self.typing.at = None;
            return;
        };
        if self.typing.at.is_none_or(|(at, _)| at != id) {
            self.typing.close();
            self.typing.closed = None;
        }
        self.typing.at = Some((id, cursor));
        if sql {
            self.fetch_catalog(cx);
        }
        let start = match sql {
            true => sql::word(&text, cursor),
            false => lang::word(&text, cursor).start,
        };
        let typing = &mut self.typing;
        if cause == Cause::Asked || typing.closed != Some(start) {
            typing.closed = None;
        }
        if let Some(list) = &mut typing.list {
            let word = text.get(list.start()..cursor);
            match word.filter(|word| word.chars().all(|c| is_word(c) || matches!(c, '.' | '·'))) {
                Some(word) if word == list.query() => {}
                Some(word) => list.filter(word),
                None => typing.list = None,
            }
            typing.tidy();
        }
        let asked = match cause {
            Cause::Asked => true,
            Cause::Typed => typing.closed.is_none() && opens(&text[..cursor], start),
            Cause::Moved => false,
        };
        let wants_list = asked && typing.list.is_none();
        if sql {
            typing.hint = sql::hint(&text, cursor, &typing.catalog);
            if wants_list {
                let results = self.columns(id);
                let offer = sql::offer(&text, cursor, &self.typing.catalog, &results);
                self.typing.open(offer.start, &text, cursor, offer);
            }
            return;
        }
        let call = lang::call_at(&text, cursor);
        let wants_hint = call != typing.call;
        if wants_hint {
            let callee = call
                .as_ref()
                .map(|call| (call.callee.start, &text[call.callee.clone()]));
            let old = typing.hint.as_ref();
            if callee != old.map(|hint| (hint.shown.at, &*hint.callee)) {
                typing.hint = None;
            }
        }
        let wants_hint = wants_hint && call.is_some();
        typing.call = call;
        if wants_list || wants_hint {
            self.ask(wants_list, wants_hint, cx);
        }
    }

    /// Asks metor-lang for a list, a hint, or both, in the background.
    fn ask(&mut self, list: bool, hint: bool, cx: &mut Context<Self>) {
        let Some((id, false, text, cursor)) = self.typing_at() else {
            return;
        };
        let Some(mut completer) = self.typing.completer.take() else {
            self.typing.again.0 |= list;
            self.typing.again.1 |= hint;
            return;
        };
        let mut schemas = self.typing.replays.clone();
        for (name, rows) in self.results() {
            schemas.extend(rows.ok().and_then(|rows| Some((name, rows.schema()?))));
        }
        let cells = self.peer.live.document().cells().iter();
        let cells = cells.filter_map(|cell| match &cell.content {
            Content::Python { text } => Some((cell.id, text.clone())),
            _ => None,
        });
        let cells: Vec<(CellId, String)> = cells.collect();
        let active = cells.iter().position(|(cell, _)| *cell == id);
        let place = Place {
            cells,
            active: active.unwrap_or_default(),
            cursor,
            schemas,
        };
        let call = self.typing.call.clone();
        let work = cx.background_spawn(async move {
            let offer = list.then(|| completer.offer(&place));
            let hint = hint.then(|| completer.hint(&place));
            (completer, offer, hint)
        });
        cx.spawn(async move |this, cx| {
            let (completer, offer, hint) = work.await;
            let _ = this.update(cx, |view, cx| {
                view.typing.completer = Some(completer);
                let now = view.typing_at().filter(|(now, ..)| *now == id);
                if let Some((_, _, now, cursor)) = now {
                    if let Some(offer) = offer {
                        // More of the word may have been typed, but not something else.
                        let start = offer.start;
                        let same = now.get(..start) == text.get(..start);
                        if same && lang::word(&now, cursor).start == start {
                            view.typing.open(start, &now, cursor, offer);
                        }
                    }
                    if let Some(hint) = hint
                        && view.typing.call == call
                    {
                        view.typing.hint = hint;
                    }
                }
                let (list, hint) = std::mem::take(&mut view.typing.again);
                if list || hint {
                    view.ask(list, hint, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The columns of every query's result but that of `id`, for SQL.
    fn columns(&self, id: CellId) -> std::collections::BTreeMap<String, Columns> {
        let own = match self.peer.live.document().cell(id).map(|cell| &cell.content) {
            Some(Content::Sql { name, .. }) => name.as_str(),
            _ => "",
        };
        let results = self.results().into_iter();
        let results = results.filter(|(name, _)| name != own).map(|(name, rows)| {
            let schema = rows.ok().and_then(|rows| rows.schema());
            let fields = schema.iter().flat_map(|schema| schema.fields());
            let columns = fields.map(|field| {
                let ty = sql::plain_type(&field.data_type().to_string());
                (field.name().clone(), ty)
            });
            (name, columns.collect())
        });
        results.collect()
    }

    /// Asks the server what it has, now and then.
    pub(super) fn fetch_catalog(&mut self, cx: &mut Context<Self>) {
        let fetched = self.typing.fetched;
        if fetched.is_some_and(|at| at.elapsed() < CATALOG_AGE) {
            return;
        }
        self.typing.fetched = Some(Instant::now());
        let source = self.source();
        cx.spawn(async move |this, cx| {
            // Without an answer, what it had before is the best guess.
            if let Ok(catalog) = Catalog::fetch(source).await {
                let _ = this.update(cx, |view, _| view.typing.catalog = catalog);
            }
        })
        .detach();
    }

    /// Takes a key that is for the list. Returns whether it was.
    pub(super) fn completion_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let keystroke = &event.keystroke;
        let mods = &keystroke.modifiers;
        let key = keystroke.key.as_str();
        if key == "space" && mods.control && !mods.alt && !mods.shift {
            self.suggest(Cause::Asked, cx);
            return self.active.is_some();
        }
        let Some(list) = &mut self.typing.list else {
            return false;
        };
        if mods.modified() {
            return false;
        }
        match key {
            "up" | "down" => list.step(key == "down"),
            "escape" => {
                self.typing.closed = Some(list.start());
                self.typing.list = None;
            }
            // A word that is written in full is done, so Enter ends the line.
            "enter"
                if list
                    .selected()
                    .is_some_and(|item| item.label == list.query()) =>
            {
                self.typing.list = None;
                return false;
            }
            "enter" | "tab" => self.accept(None, cx),
            _ => return false,
        }
        true
    }

    /// Writes the candidate at `row`, or the selected one.
    fn accept(&mut self, row: Option<usize>, cx: &mut Context<Self>) {
        let Some(list) = self.typing.list.take() else {
            return;
        };
        let item = match row {
            Some(row) => list.item(row),
            None => list.selected(),
        };
        let (Some(item), Some((id, sql, text, cursor))) = (item, self.typing_at()) else {
            return;
        };
        let mut insert = item.insert.clone();
        let query = list.query();
        let shouts = !query.is_empty() && !query.contains(|c: char| !c.is_ascii_uppercase());
        if sql && item.kind == CompletionKind::Keyword && shouts {
            insert.make_ascii_uppercase();
        }
        if text[cursor..].starts_with('=') && insert.ends_with('=') {
            insert.pop();
        }
        self.typing.closed = Some(list.start());
        let cell = self.cells.get_mut(&id);
        if let Some(editor) = cell.and_then(|cell| cell.editor.as_mut())
            && list.start() <= cursor
        {
            editor.field.replace(list.start()..cursor, &insert);
        }
        self.typed(cx);
        cx.notify();
    }

    /// The list and the hint, for an element with the active editor at its top left.
    pub(super) fn render_typing(
        &self,
        editor: &Editor,
        window: &Window,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let hint = self.typing.hint.as_ref();
        let hint = hint.and_then(|hint| hint.shown.element(editor, window, cx));
        let view = cx.weak_entity();
        let pick = move |row, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| view.accept(Some(row), cx));
        };
        let view = cx.weak_entity();
        let close = move |cx: &mut App| {
            let _ = view.update(cx, |view, cx| {
                view.typing.list = None;
                cx.notify();
            });
        };
        let list = self.typing.list.as_ref();
        let list = list.and_then(|list| list.element(editor, pick, close, window, cx));
        hint.into_iter().chain(list).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::opens;

    #[test]
    fn a_list_opens_for_names_and_their_parts() {
        for (before, start, expected) in [
            ("ra", 0, true),
            ("x = r", 4, true),
            ("rate.", 5, true),
            ("f(x).", 5, true),
            ("x = 1", 4, false),
            ("x = ", 4, false),
            (" .", 2, false),
        ] {
            assert_eq!(opens(before, start), expected, "{before}");
        }
    }
}
