//! Shows who else is in the notebook, and tells them what is done here.

use gpui::{Div, Hsla, Stateful};
use metor_gpui::{Avatar, Remote, TooltipText};
use metor_text::{Anchor, Bias, Doc, FIRST_USER};

use super::room::now;
use super::*;
use crate::document::Landing;
use crate::feed::Record;
use crate::log::LogId;
use crate::presence::{self, COLORS, Doing, People, Person, Presence, REPEAT};

/// How often, at most, to say what is done here, in milliseconds.
const EVERY: u64 = 100;
/// How long a caret has its name after its owner types, in milliseconds.
const NAMED: u64 = 3_000;
/// How many people the header shows.
const SHOWN: usize = 6;

/// The others in the notebook, and what they know of this page.
pub(super) struct Company {
    /// A random number for this visit, which its name comes from.
    me: u64,
    color: Option<u8>,
    /// The log it is said in.
    log: Option<LogId>,
    people: People,
    /// What was last said, and when.
    said: Option<(Presence, u64)>,
    /// Whether the others were asked who they are on this connection.
    greeted: bool,
    /// Whether that came back, so that their answers do too.
    answered: bool,
    /// Whether someone asked.
    asked: bool,
    /// The cell something was last done in.
    last: Option<CellId>,
    /// Whether what is new will be said soon.
    waits: bool,
    /// When each replica last typed.
    typed: HashMap<u16, u64>,
    /// Whether the page is drawn again when the names on carets go.
    fades: bool,
}

impl Default for Company {
    fn default() -> Self {
        Self {
            me: fastrand::u64(..),
            color: None,
            log: None,
            people: People::default(),
            said: None,
            greeted: false,
            answered: false,
            asked: false,
            last: None,
            waits: false,
            typed: HashMap::new(),
            fades: false,
        }
    }
}

impl Company {
    /// The number that this visitor's name comes from.
    pub fn me(&self) -> u64 {
        self.me
    }

    /// Takes a message, if it is about people.
    pub fn hear(&mut self, log: LogId, record: &Record) {
        if self.log != Some(log) {
            return;
        }
        if let Some(said) = crate::log::parse::<Presence>(&record.body)
            && said.me != self.me
        {
            self.asked |= said.hello;
            self.people.hear(said, now());
        }
    }

    /// Notes that the connection is gone, and with it what is known of others.
    pub fn lose(&mut self) {
        self.people = People::default();
        self.said = None;
        (self.greeted, self.answered) = (false, false);
    }

    /// Notes that `log` is heard from now on.
    pub fn caught(&mut self, log: LogId) {
        self.answered |= self.log == Some(log);
    }

    pub fn typed(&mut self, replica: u16) {
        self.typed.insert(replica, now());
    }

    /// Tells the others that this page left.
    pub fn leave(&mut self, feed: &Feed) {
        if let Some(log) = self.log {
            if let Some((said, _)) = self.said.take() {
                let doing = Doing::Away;
                feed.push(log, crate::log::write(&Presence { doing, ..said }));
            }
            feed.leave(log);
        }
        // It is the same visit in another notebook.
        *self = Self {
            me: self.me,
            ..Self::default()
        };
    }

    /// Those who drag something: whose color it is, what they drag, and where to.
    pub fn drags(&self, theme: &Theme) -> Vec<(Hsla, &[CellId], Option<Landing>)> {
        let drags = self.people.iter().filter_map(|person| match &person.doing {
            Doing::Dragging { cells, to } => Some((color(person.color, theme), &cells[..], *to)),
            _ => None,
        });
        drags.collect()
    }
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
            && let Some(doc) = self.live.text(cell)
            && let Some(editor) = self.cells.get(&cell).and_then(|c| c.editor.as_ref())
        {
            let anchor = |offset: usize| doc.anchor(offset, Bias::Left);
            let (tail, head) = (anchor(editor.field.mark), anchor(editor.field.cursor));
            Doing::Typing { cell, tail, head }
        } else {
            let last = self.blocks.head().or(self.company.last);
            Doing::Reading(last.filter(|id| self.cells.contains_key(id)))
        };
        self.company.last = doing.cell().or(self.company.last);
        doing
    }

    /// Tells the others what is done here, if it is new to them or they may think this page left.
    pub(super) fn say(&mut self, cx: &mut Context<Self>) {
        let Some(log) = self.shared.as_ref().and_then(Shared::presence) else {
            return;
        };
        let doing = self.doing();
        let company = &mut self.company;
        let away = doing == Doing::Away;
        if away && !company.greeted {
            return;
        }
        let replica = self.live.replica();
        let first = || (replica.saturating_sub(FIRST_USER) % u16::from(COLORS)) as u8;
        let color = company.color.unwrap_or_else(first);
        let color = company.people.color(replica, color);
        company.color = Some(color);
        let mut presence = Presence {
            me: company.me,
            replica,
            color,
            hello: false,
            doing,
        };
        let now = now();
        if let Some((said, at)) = &company.said
            && company.greeted
        {
            let since = now.saturating_sub(*at);
            let stale = company.asked || since >= REPEAT;
            if *said == presence && (away || !stale) {
                return;
            }
            if since < EVERY && !away {
                if !std::mem::replace(&mut company.waits, true) {
                    let wait = Duration::from_millis(EVERY - since);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |view, cx| {
                            view.company.waits = false;
                            view.say(cx);
                        });
                    })
                    .detach();
                }
                return;
            }
        }
        let Some(shared) = &self.shared else { return };
        if company.log != Some(log) {
            shared.feed().listen(log);
            company.log = Some(log);
        }
        presence.hello = !company.greeted;
        shared.feed().push(log, crate::log::write(&presence));
        presence.hello = false;
        company.said = Some((presence, now));
        (company.greeted, company.asked) = (true, false);
    }

    /// Keeps up with the others: greets them again until that came back, and forgets those who
    /// went without saying so.
    pub(super) fn keep_company(&mut self, cx: &mut Context<Self>) {
        // It is lost if the log refuses it, or if someone else wrote to a new log just then.
        self.company.greeted &= self.company.answered;
        self.say(cx);
        if self.company.people.forget_silent(now()) {
            cx.notify();
        }
    }

    /// Gives the editors the others' carets for this frame.
    pub(super) fn show_people(&mut self, theme: &Theme, cx: &mut Context<Self>) {
        let now = now();
        let mut carets: HashMap<CellId, Vec<Remote>> = HashMap::new();
        for person in self.company.people.iter() {
            let caret = |doing: &Doing| {
                let Doing::Typing { cell, tail, head } = doing else {
                    return None;
                };
                let doc = self.live.text(*cell)?;
                Some((*cell, place(doc, tail)?, place(doc, head)?))
            };
            if !matches!(person.doing, Doing::Typing { .. }) {
                continue;
            }
            let Some((cell, tail, head)) = caret(&person.doing).or_else(|| caret(&person.before))
            else {
                continue;
            };
            let typed = self.company.typed.get(&person.replica);
            carets.entry(cell).or_default().push(Remote {
                range: tail.min(head)..tail.max(head),
                caret: head,
                color: color(person.color, theme),
                name: presence::name(person.me).into(),
                flag: typed.is_some_and(|at| now.saturating_sub(*at) < NAMED),
            });
        }
        let named = carets.values().flatten().any(|remote| remote.flag);
        for (id, cell) in &mut self.cells {
            if let Some(editor) = &mut cell.editor {
                editor.remote = carets.remove(id).unwrap_or_default();
            }
        }
        if named && !std::mem::replace(&mut self.company.fades, true) {
            cx.spawn(async move |this, cx| {
                let wait = Duration::from_millis(NAMED + 100);
                cx.background_executor().timer(wait).await;
                let _ = this.update(cx, |view, cx| {
                    view.company.fades = false;
                    cx.notify();
                });
            })
            .detach();
        }
    }

    /// The people in the notebook, once there is someone else in it.
    pub(super) fn render_people(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let people: Vec<&Person> = self.company.people.iter().collect();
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
                .child(Avatar::new(presence::name(me)).color(color).size(18.0))
        };
        let more = people.len().saturating_sub(SHOWN);
        let others = people.iter().take(SHOWN).map(|person| -> Stateful<Div> {
            let (does, busy) = match person.doing {
                Doing::Typing { .. } => ("editing", true),
                Doing::Dragging { .. } => ("moving blocks", true),
                Doing::Reading(_) | Doing::Away => ("viewing", false),
            };
            let me = person.me;
            let tip = format!("{}, {does}", presence::name(me));
            let mark = mark(me, person.color, busy, tip);
            mark.when(person.doing.cell().is_some(), |mark| {
                mark.cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| view.find(me, window, cx)))
            })
        });
        let others: Vec<_> = others.collect();
        let me = self.company.me;
        let own = format!("{} (you)", presence::name(me));
        let own = mark(me, self.company.color.unwrap_or(0), false, own);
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
        let person = self.company.people.iter().find(|person| person.me == me);
        let Some(cell) = person.and_then(|person| person.doing.cell()) else {
            return;
        };
        let editor = self.cells.get(&cell).and_then(|c| c.editor.as_ref());
        let name = presence::name(me);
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
