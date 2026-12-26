use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, Context, Entity, IntoElement, Modifiers, MouseButton, Pixels, Point, Render,
    VisualTestContext, Window, div, hsla, point, prelude::*, px, size,
};
use jiff::civil::date;

use super::*;

/// Row 0 runs Dec 1–5, row 1 Dec 10–12, row 2 is undated and row 3 is a summary over both.
/// Row 0 finishes before row 1 starts.
struct Rows {
    rows: Vec<PlanRow<u32>>,
    links: Vec<PlanLink<u32>>,
    /// A target the delegate refuses.
    refuse: Option<RowTarget<u32>>,
}

impl Rows {
    fn new() -> Self {
        let row = |id, span| PlanRow {
            id,
            depth: 0,
            span,
            color: hsla(0.6, 0.5, 0.5, 1.0),
            faint: false,
            fixed: false,
        };
        Self {
            rows: vec![
                row(
                    0,
                    Span::Bar {
                        start: date(2026, 12, 1),
                        end: date(2026, 12, 5),
                    },
                ),
                row(
                    1,
                    Span::Bar {
                        start: date(2026, 12, 10),
                        end: date(2026, 12, 12),
                    },
                ),
                row(2, Span::Undated),
                row(
                    3,
                    Span::Summary {
                        start: date(2026, 12, 1),
                        end: date(2026, 12, 12),
                    },
                ),
            ],
            links: vec![PlanLink {
                id: 7,
                from: 0,
                to: 1,
                kind: LinkKind::Fs,
                lag_days: 0,
                state: LinkState::Met,
            }],
            refuse: None,
        }
    }
}

impl PlanDelegate for Rows {
    type Row = u32;

    fn rows(&self) -> &[PlanRow<u32>] {
        &self.rows
    }

    fn links(&self) -> &[PlanLink<u32>] {
        &self.links
    }

    fn render_label(
        &mut self,
        row: &PlanRow<u32>,
        _: bool,
        _: &mut Window,
        _: &mut Context<Plan<Self>>,
    ) -> AnyElement {
        div().child(format!("row {}", row.id)).into_any_element()
    }

    fn can_reorder(&self, _: &[u32], target: &RowTarget<u32>) -> bool {
        self.refuse.as_ref() != Some(target)
    }
}

struct Host {
    plan: Entity<Plan<Rows>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.plan.clone())
    }
}

struct Harness<'a> {
    cx: &'a mut VisualTestContext,
    plan: Entity<Plan<Rows>>,
    events: Rc<RefCell<Vec<PlanEvent<u32>>>>,
}

fn harness(cx: &mut gpui::TestAppContext, rows: Rows) -> Harness<'_> {
    let events = Rc::new(RefCell::new(Vec::new()));
    let (host, cx) = cx.add_window_view(|_, cx| {
        crate::set_theme(cx, Arc::new(crate::DARK.clone()));
        let plan = cx.new(|cx| {
            let mut plan = Plan::new(rows, cx);
            plan.today = date(2026, 12, 12);
            plan
        });
        let sink = events.clone();
        cx.subscribe(&plan, move |_, _, event: &PlanEvent<u32>, _| {
            sink.borrow_mut().push(event.clone());
        })
        .detach();
        Host { plan }
    });
    cx.simulate_resize(size(px(1000.0), px(600.0)));
    cx.refresh().unwrap();
    cx.refresh().unwrap();
    let plan = cx.update(|_, cx| host.read(cx).plan.clone());
    Harness { cx, plan, events }
}

impl Harness<'_> {
    fn read<R>(&mut self, f: impl FnOnce(&Plan<Rows>) -> R) -> R {
        let plan = self.plan.clone();
        self.cx.update(|_, cx| f(plan.read(cx)))
    }

    /// The window point `along` day `d` (0 its left edge, 1 its right), in row `row`'s middle.
    fn at(&mut self, d: Date, along: f32, row: usize) -> Point<Pixels> {
        self.read(|p| {
            let plot = p.plot.expect("painted");
            let x = p.x_of(day(d)) + along * p.day_width();
            let y = row as f32 * p.row_height() - p.top + p.row_height() / 2.0;
            plot.origin + point(px(x), px(y))
        })
    }

    /// The window point in row `row`'s label.
    fn label(&mut self, row: usize) -> Point<Pixels> {
        self.read(|p| {
            let plot = p.plot.expect("painted");
            let y = row as f32 * p.row_height() + p.row_height() / 2.0;
            plot.origin + point(px(-100.0), px(y))
        })
    }

    /// Presses at `from`, moves to `to` in `steps`, and lets go unless `hold`.
    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>, steps: usize, hold: bool) {
        let none = Modifiers::default();
        self.cx.simulate_mouse_down(from, MouseButton::Left, none);
        self.cx.refresh().unwrap();
        for i in 1..=steps {
            let t = i as f32 / steps as f32;
            let p = point(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            self.cx.simulate_mouse_move(p, MouseButton::Left, none);
            self.cx.refresh().unwrap();
        }
        if !hold {
            self.cx.simulate_mouse_up(to, MouseButton::Left, none);
            self.cx.refresh().unwrap();
        }
    }

    fn events(&self) -> Vec<PlanEvent<u32>> {
        self.events.borrow().clone()
    }

    fn moving(&self) -> usize {
        self.events()
            .iter()
            .filter(|e| matches!(e, PlanEvent::Moving { .. }))
            .count()
    }
}

#[gpui::test]
fn a_move_snaps_to_days_and_reports_each_one(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let from = h.at(date(2026, 12, 3), 0.5, 0);
    let to = h.at(date(2026, 12, 6), 0.5, 0);
    h.drag(from, to, 12, false);
    // Once as the drag starts, then once per day crossed.
    assert_eq!(h.moving(), 4);
    assert_eq!(
        h.events().last(),
        Some(&PlanEvent::Moved {
            row: 0,
            start: date(2026, 12, 4),
            end: date(2026, 12, 8)
        })
    );
    assert!(!h.read(|p| p.dragging()));
}

#[gpui::test]
fn a_resize_moves_one_end(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let from = h.at(date(2026, 12, 5), 0.9, 0);
    let to = h.at(date(2026, 12, 7), 0.9, 0);
    h.drag(from, to, 6, false);
    assert_eq!(
        h.events().last(),
        Some(&PlanEvent::Moved {
            row: 0,
            start: date(2026, 12, 1),
            end: date(2026, 12, 7)
        })
    );
}

#[gpui::test]
fn escape_cancels_and_restores_the_bar(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let from = h.at(date(2026, 12, 3), 0.5, 0);
    let to = h.at(date(2026, 12, 8), 0.5, 0);
    h.drag(from, to, 6, true);
    assert!(h.read(|p| p.dragging()));
    h.cx.simulate_keystrokes("escape");
    assert_eq!(h.events().last(), Some(&PlanEvent::Canceled));
    assert!(!h.read(|p| p.dragging()));
    let days = h.read(|p| p.days_of(&p.delegate.rows[0]));
    assert_eq!(days, Some((day(date(2026, 12, 1)), day(date(2026, 12, 5)))));
}

#[gpui::test]
fn a_bar_is_drawn_across_an_undated_row(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let from = h.at(date(2026, 12, 2), 0.5, 2);
    let to = h.at(date(2026, 12, 4), 0.5, 2);
    h.drag(from, to, 6, false);
    assert_eq!(
        h.events().last(),
        Some(&PlanEvent::Drawn {
            row: 2,
            start: date(2026, 12, 2),
            end: date(2026, 12, 4)
        })
    );
}

#[gpui::test]
fn a_link_drawn_from_a_finish_to_a_start_is_fs(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    // The handle sits just past row 0's finish.
    let handle = h.at(date(2026, 12, 6), 0.0, 0) + point(px(8.0), px(0.0));
    let target = h.at(date(2026, 12, 10), 0.2, 1);
    h.drag(handle, target, 6, false);
    let events = h.events();
    assert!(events.contains(&PlanEvent::Linking {
        from: 0,
        from_end: End::Finish,
        to: Some((1, End::Start))
    }));
    assert_eq!(
        events.last(),
        Some(&PlanEvent::Linked {
            from: 0,
            from_end: End::Finish,
            to: 1,
            to_end: End::Start
        })
    );
    assert_eq!(LinkKind::of(End::Finish, End::Start), LinkKind::Fs);
}

#[gpui::test]
fn labels_reorder_into_a_row(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let (from, to) = (h.label(0), h.label(1));
    h.drag(from, to, 4, false);
    assert_eq!(
        h.events().last(),
        Some(&PlanEvent::Reordered {
            rows: vec![0],
            target: RowTarget::Into(1)
        })
    );
}

#[gpui::test]
fn a_refused_reorder_drops_nothing(cx: &mut gpui::TestAppContext) {
    let mut rows = Rows::new();
    rows.refuse = Some(RowTarget::Into(1));
    let mut h = harness(cx, rows);
    let (from, to) = (h.label(0), h.label(1));
    h.drag(from, to, 4, false);
    assert!(
        !h.events()
            .iter()
            .any(|e| matches!(e, PlanEvent::Reordered { .. }))
    );
}

#[gpui::test]
fn ghosts_outlive_the_gesture_until_cleared(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let plan = h.plan.clone();
    h.cx.update(|_, cx| {
        plan.update(cx, |p, cx| {
            let ghost = Ghost {
                row: 1,
                start: date(2026, 12, 12),
                end: date(2026, 12, 14),
            };
            p.set_ghosts(vec![ghost], Some("1 more".into()), cx);
        })
    });
    let from = h.at(date(2026, 12, 3), 0.5, 0);
    let to = h.at(date(2026, 12, 5), 0.5, 0);
    h.drag(from, to, 4, false);
    assert_eq!(h.read(|p| p.ghosts().len()), 1);
    h.cx.update(|_, cx| plan.update(cx, |p, cx| p.clear_ghosts(cx)));
    assert!(h.read(|p| p.ghosts().is_empty()));
}

#[gpui::test]
fn a_click_selects_and_a_nudge_moves(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let at = h.at(date(2026, 12, 11), 0.5, 1);
    h.cx.simulate_click(at, Modifiers::default());
    h.cx.refresh().unwrap();
    assert_eq!(h.read(|p| p.selected().copied()), Some(1));
    assert!(h.events().contains(&PlanEvent::Click {
        row: 1,
        modifiers: Modifiers::default()
    }));
    let plan = h.plan.clone();
    h.cx.update(|_, cx| plan.update(cx, |p, cx| p.nudge(&1, 1, 1, cx)));
    assert_eq!(
        h.events().last(),
        Some(&PlanEvent::Moved {
            row: 1,
            start: date(2026, 12, 11),
            end: date(2026, 12, 13)
        })
    );
}

#[gpui::test]
fn a_right_click_on_a_link_names_it(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    // A point halfway along the route's longest segment.
    let (x, y) = h.read(|p| {
        let route = &p.routes()[0].1;
        let (a, b) = route
            .windows(2)
            .map(|w| (w[0], w[1]))
            .max_by(|a, b| {
                let len = |(p, q): &((f32, f32), (f32, f32))| (q.0 - p.0).hypot(q.1 - p.1);
                len(a).total_cmp(&len(b))
            })
            .expect("a segment");
        ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
    });
    let origin = h.read(|p| p.plot.expect("painted").origin);
    let at = origin + point(px(x), px(y));
    h.cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
    h.cx.refresh().unwrap();
    assert!(matches!(
        h.events().last(),
        Some(PlanEvent::ContextMenu {
            target: MenuTarget::Link(7),
            ..
        })
    ));
}

#[gpui::test]
fn a_bar_whose_dates_change_glides_there(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let plan = h.plan.clone();
    let before = h.read(|p| p.edges(&p.delegate.rows()[1]).unwrap());
    h.cx.update(|_, cx| {
        plan.update(cx, |p, cx| {
            p.delegate_mut().rows[1].span = Span::Bar {
                start: date(2026, 12, 20),
                end: date(2026, 12, 22),
            };
            cx.notify();
        })
    });
    h.cx.refresh().unwrap();
    let (now, target) = h.read(|p| {
        let row = &p.delegate.rows()[1];
        (p.edges(row).unwrap().0, p.x_of(day(date(2026, 12, 20))))
    });
    assert!(now < target, "the bar jumped to {target} from {}", before.0);
}

#[gpui::test]
fn reordered_rows_slide_from_their_old_places(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let plan = h.plan.clone();
    h.cx.update(|_, cx| {
        plan.update(cx, |p, cx| {
            let before: Vec<u32> = p.delegate.rows().iter().map(|r| r.id).collect();
            p.delegate_mut().rows.swap(0, 1);
            p.slide_from(&before);
            cx.notify();
        })
    });
    h.cx.refresh().unwrap();
    let top = h.read(|p| p.row_top(0, p.delegate.rows()));
    assert!(top > 0.0, "row 1 jumped to the top");
}

#[gpui::test]
fn a_lifted_row_opens_a_gap_where_it_would_land(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let row = h.read(|p| p.row_height());
    // Into the bottom quarter of row 2, drawn a row lower while row 0 is lifted out above it.
    let from = h.label(0);
    let to = h.label(2) + point(px(0.0), px(0.4 * row));
    h.drag(from, to, 8, true);
    let (slot, lifted) = h.read(|p| match &p.gesture {
        Some(Gesture::Reorder { slot, lifted, .. }) => (*slot, *lifted),
        _ => (usize::MAX, false),
    });
    assert_eq!((slot, lifted), (2, true));
    // Row 1, passed, is drawn moving up into the place row 0 left.
    let (top, rest) = h.read(|p| (p.row_top(1, p.delegate.rows()), row - p.top));
    assert!(top < rest - 1.0, "row 1 stayed at {top}");
    h.cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    h.cx.refresh().unwrap();
    assert_eq!(
        h.events().last(),
        Some(&PlanEvent::Reordered {
            rows: vec![0],
            target: RowTarget::Before(3)
        })
    );
}

#[gpui::test]
fn a_row_dropped_where_it_was_lifted_from_stays(cx: &mut gpui::TestAppContext) {
    let mut h = harness(cx, Rows::new());
    let from = h.label(1);
    let to = from + point(px(0.0), px(8.0));
    h.drag(from, to, 4, false);
    assert!(
        !h.events()
            .iter()
            .any(|e| matches!(e, PlanEvent::Reordered { .. }))
    );
}

#[test]
fn a_zoom_holds_its_day_in_place_throughout() {
    let from = View {
        left: 100.0,
        top: 0.0,
        day_width: 16.0,
    };
    // Zoomed out around the day at x 320, day 120.
    let to = View {
        left: 120.0 - 320.0 / 2.0,
        top: 0.0,
        day_width: 2.0,
    };
    let travel = Travel {
        from,
        to,
        started: Instant::now(),
    };
    assert_eq!(travel.at(0.0), from);
    for t in [0.25, 0.5, 0.75, 1.0] {
        let view = travel.at(t);
        let day = view.left + 320.0 / view.day_width;
        assert!((day - 120.0).abs() < 0.01, "{t}: {day}");
    }
}
