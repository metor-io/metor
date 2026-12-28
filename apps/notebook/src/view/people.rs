//! Shows who else is in the notebook, and tells them what is done here.

use gpui::{Div, Hsla, Stateful};
use metor_gpui::{Avatar, Remote, TooltipText};
use metor_text::{Anchor, Bias, Doc};

use super::*;
use crate::document::Landing;
use crate::peer::now;
use crate::presence::{Doing, Person};

/// How long a caret has its name after its owner types, in milliseconds.
const NAMED: u64 = 3_000;
/// How many people the header shows.
const SHOWN: usize = 6;

/// What a caret and a drag need to be drawn again.
#[derive(Default)]
pub(super) struct Timers {
    /// Whether what is new will be said soon.
    waits: bool,
    /// Whether the page is drawn again when the names on carets go.
    fades: bool,
}

fn color(color: u8, theme: &Theme) -> Hsla {
    theme.line_colors[usize::from(color) % theme.line_colors.len()]
}

/// Where `anchor` is, unless the text it is in hasn't come yet.
fn place(doc: &Doc, anchor: &Anchor) -> Option<usize> {
    let fixed = [Anchor::START.insertion, Anchor::END.insertion];
    let here = fixed.contains(&anchor.insertion) || doc.version().observed(anchor.insertion);
    here.then(|| doc.resolve_anchor(anchor))
}

fn is_hidden() -> bool {
    #[cfg(target_family = "wasm")]
    return crate::web::is_hidden();
    #[cfg(not(target_family = "wasm"))]
    false
}

impl NotebookView {
    fn doing(&mut self) -> Doing {
        let doing = if is_hidden() {
            Doing::Away
        } else if let Some((cells, to)) = self.blocks.dragged() {
            let cells = cells.to_vec();
            Doing::Dragging { cells, to }
        } else if let Some(cell) = self.active
            && self.naming.is_none()
            && let Some(doc) = self.peer.live.text(cell)
            && let Some(editor) = self.cells.get(&cell).and_then(|c| c.editor.as_ref())
        {
            let anchor = |offset: usize| doc.anchor(offset, Bias::Left);
            let (tail, head) = (anchor(editor.field.mark), anchor(editor.field.cursor));
            Doing::Typing { cell, tail, head }
        } else {
            let last = self.blocks.head().or(self.peer.company.last);
            Doing::Reading(last.filter(|id| self.cells.contains_key(id)))
        };
        self.peer.company.last = doing.cell().or(self.peer.company.last);
        doing
    }

    /// Those who drag something: whose color it is, what they drag, and where to.
    pub(super) fn drags(&self, theme: &Theme) -> Vec<(Hsla, &[CellId], Option<Landing>)> {
        let people = self.peer.company.people().iter();
        let drags = people.filter_map(|person| match &person.doing {
            Doing::Dragging { cells, to } => Some((color(person.color, theme), &cells[..], *to)),
            _ => None,
        });
        drags.collect()
    }

    /// Tells the others what is done here, if it is new to them or they may think this page left.
    pub(super) fn say(&mut self, cx: &mut Context<Self>) {
        if !self.peer.is_ready() {
            return;
        }
        let doing = self.doing();
        if let Some(wait) = self.peer.say(doing)
            && !std::mem::replace(&mut self.timers.waits, true)
        {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |view, cx| {
                    view.timers.waits = false;
                    view.say(cx);
                });
            })
            .detach();
        }
    }

    /// Keeps up with the others: greets them again until that came back, and forgets those who
    /// went without saying so.
    pub(super) fn keep_company(&mut self, cx: &mut Context<Self>) {
        self.peer.company.greet_again();
        self.say(cx);
        if self.peer.company.forget_silent(now()) {
            cx.notify();
        }
    }

    /// Gives the editors the others' carets for this frame.
    pub(super) fn show_people(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        let now = now();
        let mut carets: HashMap<CellId, Vec<Remote>> = HashMap::new();
        for person in self.peer.company.people().iter() {
            let caret = |doing: &Doing| {
                let Doing::Typing { cell, tail, head } = doing else {
                    return None;
                };
                let doc = self.peer.live.text(*cell)?;
                Some((*cell, place(doc, tail)?, place(doc, head)?))
            };
            if !matches!(person.doing, Doing::Typing { .. }) {
                continue;
            }
            let Some((cell, tail, head)) = caret(&person.doing).or_else(|| caret(&person.before))
            else {
                continue;
            };
            let typed = self.peer.company.typed.get(&person.replica);
            carets.entry(cell).or_default().push(Remote {
                range: tail.min(head)..tail.max(head),
                caret: head,
                color: color(person.color, theme),
                name: self.peer.name_of(person.me).into(),
                flag: typed.is_some_and(|at| now.saturating_sub(*at) < NAMED),
            });
        }
        let named = carets.values().flatten().any(|remote| remote.flag);
        for (id, cell) in &mut self.cells {
            if let Some(editor) = &mut cell.editor {
                editor.remote = carets.remove(id).unwrap_or_default();
            }
        }
        if named && !std::mem::replace(&mut self.timers.fades, true) {
            cx.spawn(async move |this, cx| {
                let wait = Duration::from_millis(NAMED + 100);
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |view, cx| {
                    view.timers.fades = false;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The people in the notebook, once there is someone else in it.
    pub(super) fn render_people(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let people: Vec<&Person> = self.peer.company.people().iter().collect();
        if people.is_empty() {
            return None;
        }
        let mark = |me: u64, by: u8, busy: bool, tip: String| {
            let tip = SharedString::from(tip);
            let color = color(by, theme);
            div()
                .id(("person", me))
                .p(px(1.0))
                .rounded(px(CONTROL_RADIUS))
                .border_1()
                .border_color(if busy {
                    color
                } else {
                    gpui::transparent_black()
                })
                .tooltip(move |_, cx| TooltipText::build(tip.clone(), cx))
                .child(Avatar::new(self.peer.name_of(me)).color(color).size(18.0))
        };
        let more = people.len().saturating_sub(SHOWN);
        let others = people.iter().take(SHOWN).map(|person| -> Stateful<Div> {
            let (does, busy) = match person.doing {
                Doing::Typing { .. } => ("editing", true),
                Doing::Dragging { .. } => ("moving blocks", true),
                Doing::Reading(_) | Doing::Away => ("viewing", false),
            };
            let me = person.me;
            let tip = format!("{}, {does}", self.peer.name_of(me));
            let mark = mark(me, person.color, busy, tip);
            mark.when(person.doing.cell().is_some(), |mark| {
                mark.cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| view.find(me, window, cx)))
            })
        });
        let others: Vec<_> = others.collect();
        let me = self.peer.company.me();
        let own = format!("{} (you)", self.peer.name_of(me));
        let own = mark(me, self.peer.company.color().unwrap_or(0), false, own);
        Some(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .children(others)
                .when(more > 0, |row| {
                    let more = div().text_size(px(SMALL)).child(format!("+{more}"));
                    row.child(more)
                })
                .child(own),
        )
    }

    /// Scrolls to where someone is.
    fn find(&mut self, me: u64, window: &mut Window, cx: &mut Context<Self>) {
        let person = self
            .peer
            .company
            .people()
            .iter()
            .find(|person| person.me == me);
        let Some(cell) = person.and_then(|person| person.doing.cell()) else {
            return;
        };
        let editor = self.cells.get(&cell).and_then(|c| c.editor.as_ref());
        let name = self.peer.name_of(me);
        let caret = editor.and_then(|editor| {
            let remote = editor.remote.iter().find(|remote| remote.name == name)?;
            editor.point_of(remote.caret)
        });
        let top = self.blocks.top(cell);
        if let Some(y) = caret.map(|caret| caret.y).or(top) {
            let page = self.scroll.bounds();
            let margin = px(40.0);
            if y < page.top() + margin || y > page.bottom() - margin {
                scroll_by(&self.scroll, page.top() + page.size.height / 3.0 - y);
            }
        }
        window.refresh();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metor_text::FIRST_USER;

    #[test]
    fn a_caret_waits_for_its_text() {
        let (ops, _) = Doc::snapshot("one two", "one two");
        let mut theirs = Doc::new(FIRST_USER);
        let mut ours = Doc::new(FIRST_USER + 1);
        theirs.apply_all(ops.clone());
        ours.apply_all(ops);
        let before = theirs.anchor(3, Bias::Left);
        assert_eq!(place(&ours, &before), Some(3));
        let typed = theirs.edit(&[(3..3, " and")], 0);
        let after = theirs.anchor(7, Bias::Left);
        assert_eq!(place(&ours, &after), None);
        ours.apply_all(typed);
        assert_eq!(place(&ours, &after), Some(7));
        assert_eq!(place(&ours, &theirs.anchor(0, Bias::Left)), Some(0));
    }
}
