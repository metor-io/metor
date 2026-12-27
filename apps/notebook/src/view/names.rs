//! Renames query results, and renames and deletes whole notebooks.

use metor_gpui::Modal;
use metor_proto_wkt::NotebookMoved;

use super::*;
use crate::cells;

/// Makes a deleted cell use the result `new` where it used `old`, for when it comes back.
fn rename_in(cell: &mut Cell, old: &str, new: &str) {
    let (places, text) = match &mut cell.content {
        Content::Sql { text, .. } => (query::rename(text, old, new), text),
        Content::Python { text } => (cells::places(text, old), text),
        Content::Panel { source, .. } => {
            if source.as_deref() == Some(old) {
                *source = Some(new.into());
            }
            return;
        }
        _ => return,
    };
    if let Some(places) = places {
        *text = query::replaced(text, &places, new);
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
        let cells = self.document.cells().iter();
        let mut texts = cells.filter_map(|cell| match &cell.content {
            Content::Python { text } => Some(text),
            _ => None,
        });
        texts.any(|text| cells::places(text, name).is_some_and(|places| !places.is_empty()))
    }

    /// Makes the cells that use the result `old` use `new`, and says which could not be changed.
    pub(super) fn rename_uses(&mut self, old: &str, new: &str, cx: &mut Context<Self>) {
        for cell in self.blocks.gone() {
            rename_in(cell, old, new);
        }
        let mut left = Vec::new();
        for cell in self.document.cells().to_vec() {
            let (sql, label, text) = match &cell.content {
                Content::Sql { name, text, .. } => (true, name.as_str(), text),
                Content::Python { text } => (false, "a Python cell", text),
                _ => continue,
            };
            let places = |text: &str| match sql {
                true => query::rename(text, old, new),
                false => cells::places(text, old),
            };
            let Some(live) = self.cells.get_mut(&cell.id) else {
                continue;
            };
            // What last ran may not be what is written now.
            if let Some(places) = places(&live.committed) {
                live.committed = query::replaced(&live.committed, &places, new);
            }
            match places(text) {
                Some(places) if places.is_empty() => {}
                Some(places) => {
                    if let Some(editor) = &mut live.editor {
                        let cursor = editor.field.cursor;
                        live.history.record(text, cursor, Instant::now());
                        for place in places.iter().rev() {
                            editor.field.replace(place.clone(), new);
                        }
                        editor.field.take_edits();
                    }
                    let (id, text) = (cell.id, query::replaced(text, &places, new));
                    self.document.apply(Edit::SetText { id, text });
                }
                None if mentions(text, old) => left.push(label.to_string()),
                None => {}
            }
        }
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

    /// Calls the notebook `to` where it is stored, or deletes it there when that is `None`.
    pub(super) fn move_notebook(&mut self, to: Option<String>, cx: &mut Context<Self>) {
        let Some(place) = self.stored.place.clone() else {
            return;
        };
        if let Some(to) = &to {
            if *to == place.label() {
                return;
            }
            let fits = match &place {
                Place::Server { .. } => metor_db::notebooks::is_name(to),
                #[cfg(not(target_family = "wasm"))]
                Place::File(_) => !to.is_empty() && !to.contains(['/', '\\']),
            };
            if !fits {
                let said = "A name is letters, digits, spaces, `-` and `_`.";
                Toasts::push(StateTone::Failure, said, cx);
                return;
            }
        }
        if self.stored.moving {
            return;
        }
        // Nothing is saved meanwhile, or the old name could come back.
        self.stored.moving = true;
        let saving = self.stored.saving.take();
        cx.spawn(async move |this, cx| {
            if let Some((_, saving)) = saving {
                saving.await;
            }
            let saved = this.update(cx, |view, _| view.stored.saved.clone());
            let moved = match saved {
                Ok(Some(text)) => place.clone().rename(to.clone(), text).await,
                // It was never written.
                Ok(None) => Ok(NotebookMoved::Done),
                Err(_) => return,
            };
            let _ = this.update(cx, |view, cx| {
                if view.stored.place.as_ref() == Some(&place) {
                    view.moved_notebook(&place, to, moved, cx);
                }
            });
        })
        .detach();
    }

    fn moved_notebook(
        &mut self,
        place: &Place,
        to: Option<String>,
        moved: Result<NotebookMoved, String>,
        cx: &mut Context<Self>,
    ) {
        self.stored.moving = false;
        let label = place.label();
        let done = if to.is_some() { "renamed" } else { "deleted" };
        let said = match (moved, to) {
            (Ok(NotebookMoved::Done), Some(to)) => {
                self.stored.place = Some(place.renamed(&to));
                self.place_changed();
                self.list(cx);
                cx.notify();
                return;
            }
            (Ok(NotebookMoved::Done), None) => {
                // Before the new one opens, which saves the old one.
                self.stored = Stored::default();
                self.open_new(cx);
                format!("{label} was deleted.")
            }
            (Ok(NotebookMoved::Taken), to) => {
                let to = to.unwrap_or_default();
                format!("There is already a notebook called {to}. Pick another name.")
            }
            (Ok(NotebookMoved::Changed), _) => {
                format!("{label} was changed by someone else, so it was not {done}.")
            }
            (Err(err), _) => format!("{label} was not {done}: {err}"),
        };
        let tone = match self.stored.place {
            None => StateTone::Success,
            Some(_) => StateTone::Failure,
        };
        Toasts::push(tone, said, cx);
        cx.notify();
    }

    /// Asks whether to delete the notebook.
    pub(super) fn render_confirm(&self, cx: &mut Context<Self>) -> Option<Modal> {
        let place = self.stored.place.as_ref().filter(|_| self.confirming)?;
        Some(Modal::confirm(
            format!("Delete {}?", place.label()),
            "Its text, queries and code are gone for everyone, and can't be brought back. The \
             telemetry stays.",
            "Delete notebook",
            StateTone::Failure,
            cx.listener(|view, _, _, cx| {
                view.confirming = false;
                view.move_notebook(None, cx);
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
    fn a_deleted_cell_follows_a_rename() {
        let renamed = |content| {
            let mut cell = Cell::new(content);
            rename_in(&mut cell, "rates", "gyro");
            cell.content.text().map(str::to_string)
        };
        let sql = Content::Sql {
            name: "a".into(),
            text: "select * from rates".into(),
            refresh: None,
        };
        assert_eq!(renamed(sql).as_deref(), Some("select * from gyro"));
        let text = "plot(rates.time, rates.x)\n".into();
        assert_eq!(
            renamed(Content::Python { text }).as_deref(),
            Some("plot(gyro.time, gyro.x)\n")
        );
    }

    #[test]
    fn a_name_is_mentioned_as_a_word() {
        assert!(mentions("from rates (", "rates"));
        assert!(!mentions("from my_rates, rates2", "rates"));
    }
}
