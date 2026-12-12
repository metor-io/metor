//! The planning page: a few dozen made-up tasks on a [`Plan`], with links between them. Dragging
//! a bar shows ghosts where its successors would be pushed, and letting go applies the push.

use gpui::AnyElement;
use gpui::{Context, Entity, SharedString, Window, div, hsla, prelude::*, px};
use metor_gpui::button::header_button;
use metor_gpui::plan::{
    Ghost, LinkKind, LinkState, Plan, PlanDelegate, PlanEvent, PlanLink, PlanRow, RowTarget, Scale,
    Span, date_of, day,
};
use metor_gpui::{theme, ui_px};

/// One made-up task: its days, its parent's index, and its predecessors' indices.
struct Task {
    title: SharedString,
    parent: Option<usize>,
    days: Option<(i32, i32)>,
    after: Vec<(usize, LinkKind)>,
}

/// The page's delegate: tasks in display order, with the rows and links built from them.
pub struct Tasks {
    tasks: Vec<Task>,
    rows: Vec<PlanRow<usize>>,
    links: Vec<PlanLink<usize>>,
}

impl Tasks {
    fn new() -> Self {
        let today = day(jiff::Zoned::now().date());
        let mut tasks = Vec::new();
        for epic in 0..4 {
            let parent = tasks.len();
            tasks.push(Task {
                title: format!("Epic {}", epic + 1).into(),
                parent: None,
                days: None,
                after: Vec::new(),
            });
            let mut start = today - 10 + epic * 12;
            for step in 0..6 {
                let len = 2 + ((epic * 7 + step * 3) % 6);
                let after = if step > 0 {
                    vec![(tasks.len() - 1, LinkKind::Fs)]
                } else {
                    Vec::new()
                };
                tasks.push(Task {
                    title: format!("Task {}.{}", epic + 1, step + 1).into(),
                    parent: Some(parent),
                    days: (step != 4).then_some((start, start + len - 1)),
                    after,
                });
                start += len + 1;
            }
        }
        let mut this = Self {
            tasks,
            rows: Vec::new(),
            links: Vec::new(),
        };
        this.rebuild();
        this
    }

    /// Rebuilds rows and links from the tasks, summaries over each parent's children.
    fn rebuild(&mut self) {
        let colors = [0.58, 0.33, 0.08, 0.78];
        self.rows = (0..self.tasks.len())
            .map(|ix| {
                let task = &self.tasks[ix];
                let children: Vec<(i32, i32)> = self
                    .tasks
                    .iter()
                    .filter(|t| t.parent == Some(ix))
                    .filter_map(|t| t.days)
                    .collect();
                let span = match (task.days, children.is_empty()) {
                    (_, false) => Span::Summary {
                        start: date_of(children.iter().map(|d| d.0).min().unwrap_or_default()),
                        end: date_of(children.iter().map(|d| d.1).max().unwrap_or_default()),
                    },
                    (Some((s, e)), true) => Span::Bar {
                        start: date_of(s),
                        end: date_of(e),
                    },
                    (None, true) => Span::Undated,
                };
                let hue = colors[task.parent.unwrap_or(ix) % colors.len()];
                PlanRow {
                    id: ix,
                    depth: u8::from(task.parent.is_some()),
                    span,
                    color: hsla(hue, 0.55, 0.55, 1.0),
                    faint: false,
                    fixed: false,
                }
            })
            .collect();
        let mut id = 0;
        self.links = Vec::new();
        for (to, task) in self.tasks.iter().enumerate() {
            for &(from, kind) in &task.after {
                let state = match (self.tasks[from].days, task.days) {
                    (Some(p), Some(s)) if push(kind, p, s, 0).is_some() => LinkState::Violated,
                    (Some(_), Some(_)) => LinkState::Met,
                    _ => LinkState::Stub,
                };
                id += 1;
                self.links.push(PlanLink {
                    id,
                    from,
                    to,
                    kind,
                    lag_days: 0,
                    state,
                });
            }
        }
    }

    /// Where every task would be if `moved` were at `days`: the successors pushed forward, in
    /// task order, which follows the links here.
    fn pushed(&self, moved: usize, days: (i32, i32)) -> Vec<(usize, (i32, i32))> {
        let mut now: Vec<Option<(i32, i32)>> = self.tasks.iter().map(|t| t.days).collect();
        now[moved] = Some(days);
        let mut out = Vec::new();
        for (ix, task) in self.tasks.iter().enumerate() {
            if ix == moved {
                continue;
            }
            let Some(mut d) = now[ix] else { continue };
            for &(from, kind) in &task.after {
                if let Some(p) = now[from]
                    && let Some(shift) = push(kind, p, d, 0)
                {
                    d = (d.0 + shift, d.1 + shift);
                }
            }
            if Some(d) != now[ix] {
                now[ix] = Some(d);
                out.push((ix, d));
            }
        }
        out
    }
}

/// How many days a successor at `s` must move for a `kind` link from `p` with `lag` to hold.
fn push(kind: LinkKind, p: (i32, i32), s: (i32, i32), lag: i32) -> Option<i32> {
    let need = match kind {
        LinkKind::Fs => p.1 + 1 + lag - s.0,
        LinkKind::Ss => p.0 + lag - s.0,
        LinkKind::Ff => p.1 + lag - s.1,
        LinkKind::Sf => p.0 + lag - s.1,
    };
    (need > 0).then_some(need)
}

impl PlanDelegate for Tasks {
    type Row = usize;

    fn rows(&self) -> &[PlanRow<usize>] {
        &self.rows
    }

    fn links(&self) -> &[PlanLink<usize>] {
        &self.links
    }

    fn render_label(
        &mut self,
        row: &PlanRow<usize>,
        _: bool,
        _: &mut Window,
        cx: &mut Context<Plan<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let task = &self.tasks[row.id];
        div()
            .flex()
            .flex_row()
            .gap(ui_px(8.0))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_color(if task.parent.is_none() {
                theme.text_primary
            } else {
                theme.text_secondary
            })
            .child(task.title.clone())
            .into_any_element()
    }

    fn can_reorder(&self, rows: &[usize], target: &RowTarget<usize>) -> bool {
        // Tasks move only within their epic, and never into another task.
        let parent = |ix: usize| self.tasks[ix].parent;
        rows.iter().all(|&r| match target {
            RowTarget::Before(t) | RowTarget::After(t) => parent(*t) == parent(r),
            RowTarget::Into(_) => false,
        })
    }
}

/// The planning page: the plan and a scale switcher.
pub struct PlanPage {
    plan: Entity<Plan<Tasks>>,
}

impl PlanPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let plan = cx.new(|cx| Plan::new(Tasks::new(), cx));
        cx.subscribe(&plan, |_, plan, event: &PlanEvent<usize>, cx| {
            plan.update(cx, |plan, cx| on_event(plan, event, cx));
        })
        .detach();
        Self { plan }
    }
}

fn on_event(plan: &mut Plan<Tasks>, event: &PlanEvent<usize>, cx: &mut Context<Plan<Tasks>>) {
    match event {
        PlanEvent::Moving { row, start, end } => {
            let tasks = plan.delegate();
            let pushed = tasks.pushed(*row, (day(*start), day(*end)));
            let ghosts = pushed
                .into_iter()
                .map(|(ix, (s, e))| Ghost {
                    row: ix,
                    start: date_of(s),
                    end: date_of(e),
                })
                .collect();
            plan.set_ghosts(ghosts, None, cx);
        }
        PlanEvent::Moved { row, start, end } | PlanEvent::Drawn { row, start, end } => {
            let days = (day(*start), day(*end));
            let pushed = plan.delegate().pushed(*row, days);
            let tasks = plan.delegate_mut();
            tasks.tasks[*row].days = Some(days);
            for (ix, d) in pushed {
                tasks.tasks[ix].days = Some(d);
            }
            tasks.rebuild();
            plan.clear_ghosts(cx);
        }
        PlanEvent::Canceled => plan.clear_ghosts(cx),
        PlanEvent::Linked {
            from,
            from_end,
            to,
            to_end,
        } => {
            let kind = LinkKind::of(*from_end, *to_end);
            let tasks = plan.delegate_mut();
            tasks.tasks[*to].after.retain(|(p, _)| p != from);
            tasks.tasks[*to].after.push((*from, kind));
            tasks.rebuild();
            cx.notify();
        }
        PlanEvent::Reordered { rows, target } => {
            let tasks = plan.delegate_mut();
            let (anchor, after) = match target {
                RowTarget::Before(t) => (*t, false),
                RowTarget::After(t) => (*t, true),
                RowTarget::Into(_) => return,
            };
            // Indices are ids here, so a reorder renumbers: map old to new for links.
            let order: Vec<usize> = {
                let mut rest: Vec<usize> = (0..tasks.tasks.len())
                    .filter(|i| !rows.contains(i))
                    .collect();
                let at = rest.iter().position(|&i| i == anchor).unwrap_or(0) + usize::from(after);
                rest.splice(at..at, rows.iter().copied());
                rest
            };
            let mut new_of = vec![0; order.len()];
            for (new, &old) in order.iter().enumerate() {
                new_of[old] = new;
            }
            let mut old: Vec<Option<Task>> = tasks.tasks.drain(..).map(Some).collect();
            tasks.tasks = order
                .iter()
                .map(|&o| {
                    let mut t = old[o].take().expect("each task once");
                    t.parent = t.parent.map(|p| new_of[p]);
                    t.after = t.after.iter().map(|&(p, k)| (new_of[p], k)).collect();
                    t
                })
                .collect();
            tasks.rebuild();
            cx.notify();
        }
        PlanEvent::Click { .. }
        | PlanEvent::DoubleClick { .. }
        | PlanEvent::Linking { .. }
        | PlanEvent::ContextMenu { .. } => {}
    }
}

impl Render for PlanPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let current = self.plan.read(cx).scale();
        let buttons = Scale::ALL.into_iter().map(|scale| {
            let plan = self.plan.clone();
            header_button(scale.label(), &theme)
                .id(SharedString::from(format!("scale-{}", scale.label())))
                .cursor_pointer()
                .when(scale == current, |b| b.bg(theme.control_active))
                .on_click(move |_, _, cx| plan.update(cx, |p, cx| p.set_scale(scale, cx)))
        });
        let plan = self.plan.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(4.0))
                    .p(px(8.0))
                    .children(buttons)
                    .child(
                        header_button("Today", &theme)
                            .id("today")
                            .cursor_pointer()
                            .on_click(move |_, _, cx| plan.update(cx, |p, cx| p.show_today(cx))),
                    ),
            )
            .child(div().flex_1().min_h_0().child(self.plan.clone()))
    }
}
