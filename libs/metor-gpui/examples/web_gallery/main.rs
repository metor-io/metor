//! A gallery of metor-gpui elements that runs in the browser: a sidebar of side tabs, a table,
//! a kanban board with clamped titles and edge scrolling,
//! a graph, a Gantt chart, a planning Gantt, pickers, a
//! command palette, a banner and a modal.
//!
//! Build it for the web with `just gpui-gallery` and serve `target/web_gallery`, or run it
//! natively with `cargo run -p metor-gpui --example web_gallery`.

#![cfg_attr(target_family = "wasm", no_main)]

mod board;
mod plan;
mod review;

use gpui::{
    AnyElement, App, Bounds, Context, Entity, Focusable, SharedString, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};
use metor_gpui::gantt::{Gantt, GanttBar, GanttLane, GanttModel};
use metor_gpui::graph::{EdgeStyle, GraphEdge, GraphGroup, GraphModel, GraphNode, GraphView};
use metor_gpui::inspector::rows::{HeaderRow, InspectorRow};
use metor_gpui::{
    Avatar, Banner, Column, ColumnSort, CommandRow, DateEnd, DatePicker, DatePreset, DateSpan,
    Icon, IconAssets, Inspector, InspectorMode, Leading, List, ListDelegate, ListRow, Modal,
    StateTone, Tab, Table, TableDelegate, Tabs, Toasts, font_family, side_tab, side_tabs, theme,
};
use smallvec::smallvec;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Jobs,
    List,
    Board,
    Text,
    EdgeScroll,
    Graph,
    Timeline,
    Planning,
    Pickers,
    Review,
}

const JOBS: [(&str, StateTone, &str); 6] = [
    ("deploy-site", StateTone::Active, "1m 12s"),
    ("build-firmware", StateTone::Success, "4m 03s"),
    ("hil-tests", StateTone::Failure, "12m 40s"),
    ("lint", StateTone::Success, "0m 21s"),
    ("nightly-sim", StateTone::Queued, ""),
    ("docs", StateTone::Cancelled, "0m 05s"),
];

struct Jobs;

impl TableDelegate for Jobs {
    fn columns(&self) -> Vec<Column> {
        vec![
            Column::new("State", 110.0),
            Column::new("Name", 200.0).sortable().flex(),
            Column::new("Duration", 120.0),
        ]
    }

    fn rows_count(&self) -> usize {
        JOBS.len()
    }

    fn row_height(&self) -> gpui::Pixels {
        px(30.0)
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let theme = theme(cx);
        let (name, tone, duration) = JOBS[row_ix];
        let cell = div()
            .px(px(12.0))
            .h_full()
            .flex()
            .items_center()
            .gap(px(6.0));
        match col_ix {
            0 => cell
                .child(
                    div()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(theme.state_color(tone)),
                )
                .child(format!("{tone:?}")),
            1 => cell.text_color(theme.text_primary).child(name),
            _ => cell.child(duration),
        }
        .into_any_element()
    }

    fn sort_column(&mut self, _col_ix: usize, _sort: ColumnSort, _cx: &mut Context<Table<Self>>) {}
}

fn graph_model() -> GraphModel {
    let tasks = [
        "checkout", "deps", "build", "unit", "lint", "package", "hil", "deploy",
    ];
    let edges = [
        (0, 1),
        (1, 2),
        (1, 4),
        (2, 3),
        (2, 5),
        (3, 6),
        (5, 6),
        (6, 7),
        (4, 7),
    ];
    let tones = [
        StateTone::Success,
        StateTone::Success,
        StateTone::Success,
        StateTone::Success,
        StateTone::Success,
        StateTone::Active,
        StateTone::Queued,
        StateTone::Idle,
    ];
    // The tasks inside a job's box, and two more jobs: one depending on it, one its child.
    let build = GraphGroup {
        state: Some(StateTone::Active),
        badge: Some(format!("3/{}", tasks.len()).into()),
        detail: Some("1m 12s".into()),
        nodes: tasks
            .iter()
            .enumerate()
            .map(|(id, name)| GraphNode {
                state: Some(tones[id]),
                detail: Some(format!("{}s", 10 + id * 7).into()),
                ..GraphNode::new(id as u64, *name)
            })
            .collect(),
        edges: edges
            .iter()
            .map(|&(from, to)| GraphEdge {
                from,
                to,
                style: EdgeStyle::Solid,
            })
            .collect(),
        ..GraphGroup::new(100, "#42 build")
    };
    let deploy = GraphGroup {
        state: Some(StateTone::Idle),
        badge: Some("0/2".into()),
        collapsed: true,
        ..GraphGroup::new(101, "#43 deploy")
    };
    let docs = GraphGroup {
        state: Some(StateTone::Success),
        badge: Some("1/1".into()),
        collapsed: true,
        ..GraphGroup::new(102, "#44 docs")
    };
    GraphModel {
        groups: vec![build, deploy, docs],
        edges: vec![
            GraphEdge {
                from: 100,
                to: 101,
                style: EdgeStyle::Solid,
            },
            GraphEdge {
                from: 100,
                to: 102,
                style: EdgeStyle::Dashed,
            },
        ],
        ..Default::default()
    }
}

fn gantt_model() -> GanttModel {
    let now = web_time::SystemTime::now()
        .duration_since(web_time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as i64);
    let second = 1_000_000;
    let lane = |id: u64, label: &str, queued: i64, start: i64, end: Option<i64>, tone| GanttLane {
        id,
        label: SharedString::from(label.to_string()),
        bars: smallvec![
            GanttBar {
                start: now - queued * second,
                end: Some(now - start * second),
                tone: StateTone::Queued,
                faint: true,
            },
            GanttBar {
                start: now - start * second,
                end: end.map(|end: i64| now - end * second),
                tone,
                faint: false,
            },
        ],
    };
    GanttModel {
        lanes: vec![
            lane(0, "checkout", 300, 295, Some(280), StateTone::Success),
            lane(1, "deps", 300, 280, Some(220), StateTone::Success),
            lane(2, "build", 300, 220, Some(120), StateTone::Success),
            lane(3, "unit", 300, 120, Some(60), StateTone::Failure),
            lane(4, "package", 300, 120, None, StateTone::Active),
        ],
        links: vec![(0, 1), (1, 2), (2, 3), (2, 4)],
    }
}

/// The jobs as row cards, with the failed one expandable.
struct JobList {
    open: Option<usize>,
}

impl ListDelegate for JobList {
    fn rows_count(&self) -> usize {
        JOBS.len()
    }

    fn row(&self, ix: usize, _cx: &gpui::App) -> ListRow {
        let (name, tone, duration) = JOBS[ix];
        ListRow {
            state: Some(tone),
            badge: (ix == 0).then(|| "release #3".into()),
            args: if ix == 0 {
                vec![
                    ("ref".into(), "main".into()),
                    ("env".into(), "staging".into()),
                ]
            } else {
                Vec::new()
            },
            subtitle: Some(format!("job #{} · 3 tasks", 40 + ix).into()),
            meta: vec![
                "local-1".into(),
                duration.into(),
                format!("{}m", ix * 4 + 1).into(),
            ],
            expanded: (tone == StateTone::Failure).then_some(self.open == Some(ix)),
            section: match ix {
                0 => Some("Now".into()),
                1 => Some("Recently finished".into()),
                _ => None,
            },
            ..ListRow::new(name)
        }
    }

    fn detail(
        &mut self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<List<Self>>,
    ) -> Option<gpui::AnyElement> {
        Some(
            div()
                .child("checkout 2s · test 12m 31s · upload skipped")
                .into_any_element(),
        )
    }

    fn open(&mut self, _ix: usize, _window: &mut Window, _cx: &mut Context<List<Self>>) {}

    fn toggle(&mut self, ix: usize, _cx: &mut Context<List<Self>>) {
        self.open = if self.open == Some(ix) {
            None
        } else {
            Some(ix)
        };
    }
}

struct Gallery {
    page: Page,
    jobs: Entity<Table<Jobs>>,
    list: Entity<List<JobList>>,
    board: Entity<board::BoardPage>,
    edge: Entity<board::EdgePage>,
    graph: Entity<GraphView>,
    gantt: Entity<Gantt>,
    plan: Entity<plan::PlanPage>,
    review: Entity<review::ReviewPage>,
    labels: Entity<Inspector>,
    due: Entity<DatePicker>,
    palette: Option<Entity<Inspector>>,
    tab: usize,
    confirming: bool,
}

impl Gallery {
    fn close_confirm(&mut self, _: &gpui::ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.confirming = false;
        cx.notify();
    }

    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            page: Page::Jobs,
            jobs: cx.new(|_| Table::new(Jobs)),
            list: cx.new(|cx| List::new(JobList { open: None }, cx)),
            board: cx.new(board::BoardPage::new),
            edge: cx.new(|_| board::EdgePage::new()),
            graph: cx.new(|cx| GraphView::new(graph_model(), cx)),
            gantt: cx.new(|cx| Gantt::new(gantt_model(), cx)),
            plan: cx.new(plan::PlanPage::new),
            review: cx.new(review::ReviewPage::new),
            labels: cx.new(|cx| Inspector::new(label_rows(), InspectorMode::Inline, cx)),
            due: cx.new(|cx| {
                let day = |d| jiff::civil::date(2026, 12, d);
                let span = DateSpan {
                    start: Some(day(21)),
                    end: Some(day(30)),
                };
                DatePicker::with_today(span, DateEnd::End, day(21), cx).with_presets(vec![
                    DatePreset {
                        label: "Tomorrow".into(),
                        date: day(22),
                    },
                    DatePreset {
                        label: "End of week".into(),
                        date: day(25),
                    },
                ])
            }),
            palette: None,
            tab: 0,
            confirming: false,
        }
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let palette = cx.new(|cx| Inspector::new(commands(), InspectorMode::Centered, cx));
        cx.subscribe(&palette, |this, _, _: &metor_gpui::motion::Closed, cx| {
            this.palette = None;
            cx.notify();
        })
        .detach();
        palette.focus_handle(cx).focus(window, cx);
        self.palette = Some(palette);
        cx.notify();
    }

    fn pickers(&self, cx: &mut Context<Self>) -> AnyElement {
        let avatars = ["sphw", "Ada Lovelace", "dependabot[bot]", "grace", "linus"]
            .map(|n| Avatar::new(n).size(24.0));
        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .p(px(16.0))
            .child(
                Tabs::new(
                    "gallery-tabs",
                    vec![
                        Tab::new("Active").count(12),
                        Tab::new("Backlog").count(40),
                        Tab::new("All"),
                    ],
                    self.tab,
                )
                .on_select({
                    let select = cx.listener(|this, ix: &usize, _, cx| {
                        this.tab = *ix;
                        cx.notify();
                    });
                    move |ix, window, cx| select(&ix, window, cx)
                }),
            )
            .child(div().flex().flex_row().gap(px(8.0)).children(avatars))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(16.0))
                    .child(self.labels.clone())
                    .child(self.due.clone()),
            )
            .into_any_element()
    }

    fn tab(
        &self,
        page: Page,
        label: &'static str,
        icon: Icon,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        side_tab(label, label)
            .icon(icon)
            .active(self.page == page)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.page = page;
                cx.notify();
            }))
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let page: AnyElement = match self.page {
            Page::Jobs => self.jobs.clone().into_any_element(),
            Page::List => self.list.clone().into_any_element(),
            Page::Board => self.board.clone().into_any_element(),
            Page::Text => board::clamped_text_page(cx),
            Page::EdgeScroll => self.edge.clone().into_any_element(),
            Page::Graph => self.graph.clone().into_any_element(),
            Page::Timeline => self.gantt.clone().into_any_element(),
            Page::Planning => self.plan.clone().into_any_element(),
            Page::Pickers => self.pickers(cx),
            Page::Review => self.review.clone().into_any_element(),
        };
        let sidebar = side_tabs(cx)
            .w(px(200.0))
            .h_full()
            .child(self.tab(Page::Jobs, "Jobs", Icon::Job, cx))
            .child(self.tab(Page::List, "List", Icon::Queue, cx))
            .child(self.tab(Page::Board, "Board", Icon::Dashboard, cx))
            .child(self.tab(Page::Text, "Clamped text", Icon::Label, cx))
            .child(self.tab(Page::EdgeScroll, "Edge scroll", Icon::VerticalChevrons, cx))
            .child(self.tab(Page::Graph, "Graph", Icon::Dag, cx))
            .child(self.tab(Page::Timeline, "Timeline", Icon::Gantt, cx))
            .child(self.tab(Page::Planning, "Planning", Icon::Gantt, cx))
            .child(self.tab(Page::Pickers, "Pickers", Icon::Search, cx))
            .child(self.tab(Page::Review, "Review", Icon::PullRequest, cx))
            .child(
                side_tab("Palette", "Command palette…")
                    .icon(Icon::Search)
                    .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx))),
            )
            .child(
                side_tab("Webhooks", "Webhooks")
                    .icon(Icon::Webhook)
                    .disabled(true),
            )
            .child(
                side_tab("Cancel", "Cancel job…")
                    .icon(Icon::Cancel)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.confirming = true;
                        cx.notify();
                    })),
            );
        div()
            .relative()
            .size_full()
            .flex()
            .flex_row()
            .font_family(font_family(cx))
            .bg(theme.bg_primary)
            .text_color(theme.text_secondary)
            .text_size(px(12.0))
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(Banner::new(
                        StateTone::Queued,
                        "Reconnecting to the server…",
                    ))
                    .child(div().flex_1().min_h_0().child(page)),
            )
            .when(self.confirming, |root| {
                root.child(Modal::confirm(
                    "Cancel job #42?",
                    "Running tasks are stopped and the job ends as cancelled.",
                    "Cancel job",
                    StateTone::Failure,
                    cx.listener(Self::close_confirm),
                    cx.listener(Self::close_confirm),
                ))
            })
            .children(self.palette.clone())
            .children(Toasts::render(window, cx))
    }
}

fn label_rows() -> Vec<Box<dyn InspectorRow>> {
    let theme = metor_gpui::DARK.clone();
    [
        ("bug", 0),
        ("docs", 1),
        ("enhancement", 2),
        ("good first issue", 3),
        ("wontfix", 4),
    ]
    .into_iter()
    .map(|(name, c)| {
        let row = CommandRow::toggle(name, false, Arc::new(|_, _, _| {}))
            .with_leading(Leading::Swatch(theme.line_colors[c]));
        Box::new(row) as Box<dyn InspectorRow>
    })
    .collect()
}

fn commands() -> Vec<Box<dyn InspectorRow>> {
    let run = |label: &'static str| {
        let row = CommandRow::new(
            label,
            Arc::new(move |_, cx| {
                Toasts::push(StateTone::Success, format!("ran {label}"), cx);
            }),
        );
        Box::new(row) as Box<dyn InspectorRow>
    };
    vec![
        Box::new(HeaderRow::new("Issue")),
        run("Change status…"),
        run("Assign to…"),
        run("Change labels…"),
        run("Set due date…"),
        Box::new(HeaderRow::new("Navigate")),
        run("Go to issues"),
        run("Go to settings"),
        Box::new(HeaderRow::new("People")),
        Box::new(
            CommandRow::new("sphw", Arc::new(|_, _| {}))
                .with_leading(Leading::Avatar(Avatar::new("sphw"))),
        ),
    ]
}

fn run() {
    gpui_platform::application()
        .with_assets(IconAssets)
        .run(|cx: &mut App| {
            metor_gpui::init(cx);
            let bounds = Bounds::centered(None, size(px(1100.), px(700.)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| cx.new(Gallery::new),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    run();
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    run();
}
