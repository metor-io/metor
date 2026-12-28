//! Renames query results, and renames and deletes whole notebooks.

use std::ops::Range;

use super::*;
use crate::cells;
use crate::log::Listing;
#[cfg(not(target_family = "wasm"))]
use crate::store::Moved;

/// Where a cell with this content names the result `old`. `None` if it can't be read.
fn places(content: &Content, text: &str, old: &str, new: &str) -> Option<Vec<Range<usize>>> {
    match content {
        Content::Sql { .. } => query::rename(text, old, new),
        Content::Python { .. } => cells::places(text, old),
        _ => Some(Vec::new()),
    }
}

/// Whether `text` has `name` as a whole word.
fn mentions(text: &str, name: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| {
        !text[..at].ends_with(is_word) && !text[at + name.len()..].starts_with(is_word)
    })
}

impl NotebookView {
    /// Whether a Python cell has something of its own called `name`.
    pub(super) fn python_has(&self, name: &str) -> bool {
        let cells = self.peer.live.document().cells().iter();
        let mut texts = cells.filter_map(|cell| match &cell.content {
            Content::Python { text } => Some(text),
            _ => None,
        });
        texts.any(|text| cells::places(text, name).is_some_and(|places| !places.is_empty()))
    }

    /// Calls a query's result `new`, and makes the cells that use it follow, deleted ones too,
    /// for when they come back. Says which could not be changed.
    pub(super) fn rename_result(
        &mut self,
        id: CellId,
        old: &str,
        new: &str,
        cx: &mut Context<Self>,
    ) {
        let name = new.to_string();
        let mut edits = vec![Edit::SetName { id, name }];
        let mut texts = Vec::new();
        let mut left = Vec::new();
        // Of two cells with the old name, others use the first one's result.
        let owner = self.program().named(old) == Some(id);
        let document = self.peer.live.document();
        let all = document.cells().iter().chain(document.gone());
        for cell in all.filter(|_| owner) {
            let label = match &cell.content {
                Content::Panel { source, .. } if source.as_deref() == Some(old) => {
                    let source = Some(new.to_string());
                    edits.push(Edit::SetSource {
                        id: cell.id,
                        source,
                    });
                    continue;
                }
                Content::Sql { name, .. } => name.as_str(),
                Content::Python { .. } => "a Python cell",
                _ => continue,
            };
            let text = cell.content.text().unwrap_or_default();
            match places(&cell.content, text, old, new) {
                Some(places) if places.is_empty() => {}
                Some(places) => {
                    let ran = self.peer.live.committed(cell.id).as_deref() == Some(text);
                    texts.push((cell.id, places, ran));
                }
                None if mentions(text, old) => left.push(label.to_string()),
                None => {}
            }
        }
        let mut amended = Vec::new();
        for cell in self.peer.live.document().cells() {
            // What last ran may not be what is written now.
            let committed = self.peer.committed(cell.id);
            if owner && let Some(places) = places(&cell.content, committed, old, new) {
                amended.push((cell.id, query::replaced(committed, &places, new)));
            }
        }
        for (id, text) in amended {
            self.peer.amend(id, text);
        }
        let change = |live: &mut Live| {
            live.together(|live| {
                live.edit(edits);
                for (id, places, ran) in texts {
                    let places = places.into_iter().rev().map(|place| (place, new));
                    live.end_typing(id);
                    live.type_in(id, &places.collect::<Vec<_>>(), crate::peer::now());
                    live.end_typing(id);
                    if ran {
                        live.commit(id);
                    }
                }
            });
        };
        self.change(change, cx);
        if !left.is_empty() {
            let said = format!(
                "{old} is still named in {}: change it there.",
                left.join(", ")
            );
            Toasts::push(StateTone::Failure, said, cx);
        }
    }

    pub(super) fn start_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(cx);
        let Some(place) = &self.stored.place else {
            return;
        };
        let mut field = TextField::new("Name", cx);
        field.set_text(place.label());
        self.naming = Some((Named::Renamed, field));
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Calls the notebook `to`, for everyone.
    pub(super) fn rename_notebook(&mut self, to: String, cx: &mut Context<Self>) {
        let Some(place) = self.stored.place.clone() else {
            return;
        };
        if to == place.label() || to.is_empty() {
            return;
        }
        let refused = match &place {
            Place::Server(_) if !crate::log::is_name(&to) => {
                "A name is up to 100 letters on one line."
            }
            Place::Server(_) if self.peer.is_taken(&to) => {
                "There is already a notebook with that name."
            }
            Place::Server(_) if !self.peer.is_shared() => {
                // It isn't there yet.
                self.stored.place = Some(Place::Server(to));
                self.place_changed();
                return;
            }
            Place::Server(_) => {
                // The new name shows once it is the notebook's.
                self.list(|id| Listing::Renamed { id, name: to }, cx);
                return;
            }
            #[cfg(not(target_family = "wasm"))]
            Place::File(_) if to.contains(['/', '\\']) => "A file's name has no slashes.",
            #[cfg(not(target_family = "wasm"))]
            Place::File(path) => {
                if self.move_file(path, Some(&to), cx) {
                    self.stored.place = Some(Place::File(path.with_file_name(&to)));
                    cx.notify();
                }
                return;
            }
        };
        Toasts::push(StateTone::Failure, refused, cx);
    }

    fn delete_notebook(&mut self, cx: &mut Context<Self>) {
        let Some(place) = self.stored.place.clone() else {
            return;
        };
        match &place {
            Place::Server(_) => {
                if self.peer.is_shared() && !self.list(|id| Listing::Deleted { id }, cx) {
                    return;
                }
            }
            #[cfg(not(target_family = "wasm"))]
            Place::File(path) => {
                if self.stored.saved.is_some() && !self.move_file(path, None, cx) {
                    return;
                }
            }
        }
        self.clear(cx);
        self.open_new(cx);
        let said = format!("{} was deleted.", place.label());
        Toasts::push(StateTone::Success, said, cx);
    }

    /// Renames the notebook's file, or deletes it. Returns whether it was, and says why not.
    #[cfg(not(target_family = "wasm"))]
    fn move_file(
        &mut self,
        path: &std::path::Path,
        to: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        // What is there has to be what is shown.
        self.save(cx);
        let Some(text) = &self.stored.saved else {
            return true;
        };
        let label = path.display();
        let said = match store::move_file(path, to, text) {
            Ok(Moved::Done) => return true,
            Ok(Moved::Taken) => "There is already a file with that name.".to_string(),
            Ok(Moved::Changed) => format!("{label} was changed by someone else, so it was kept."),
            Err(err) => format!("{label} was kept as it was: {err}"),
        };
        Toasts::push(StateTone::Failure, said, cx);
        false
    }

    /// Asks whether to delete the notebook.
    pub(super) fn render_confirm(&self, cx: &mut Context<Self>) -> Option<Modal> {
        let place = self.stored.place.as_ref().filter(|_| self.confirming)?;
        Some(Modal::confirm(
            format!("Delete {}?", place.label()),
            match place {
                Place::Server(_) => {
                    "It goes for everyone who has it open. Its content stays in the database, and \
                     the notebook menu can restore it."
                }
                #[cfg(not(target_family = "wasm"))]
                Place::File(_) => "The file is deleted, and can't be brought back.",
            },
            "Delete notebook",
            StateTone::Failure,
            cx.listener(|view, _, _, cx| {
                view.confirming = false;
                view.delete_notebook(cx);
                cx.notify();
            }),
            cx.listener(|view, _, _, cx| {
                view.confirming = false;
                cx.notify();
            }),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_say_where_they_name_a_result() {
        let renamed = |content: Content| {
            let text = content.text().unwrap();
            let places = places(&content, text, "rates", "gyro").unwrap();
            query::replaced(text, &places, "gyro")
        };
        let sql = Content::Sql {
            name: "a".into(),
            text: "select * from rates".into(),
            refresh: None,
        };
        assert_eq!(renamed(sql), "select * from gyro");
        let text = "plot(rates.time, rates.x)\n".into();
        assert_eq!(
            renamed(Content::Python { text }),
            "plot(gyro.time, gyro.x)\n"
        );
    }

    #[test]
    fn a_name_is_mentioned_as_a_word() {
        assert!(mentions("from rates (", "rates"));
        assert!(!mentions("from my_rates, rates2", "rates"));
    }
}
