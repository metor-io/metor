//! Runs the Python cells and draws what they leave.

use std::sync::atomic::{AtomicBool, Ordering};

use metor_proto_wkt::LogLevel;

use super::*;
use crate::cells::{self, Kind};
use crate::python::{Chart, Outcome, Ran, Replayed, Results};

/// A run shorter than this isn't mentioned.
const SLOW: Duration = Duration::from_millis(300);

/// Runs the committed Python cells, one run at a time.
pub(super) struct Runner {
    /// Away while it runs.
    python: Option<Python>,
    /// Whether something changed since the last run began.
    stale: bool,
    /// Whether others get what the next run leaves.
    store: bool,
    /// Whether it runs once the rows it needs are here.
    waits: bool,
    /// Ends the current run early.
    stop: Arc<AtomicBool>,
    began: Instant,
}

impl Default for Runner {
    fn default() -> Self {
        Self {
            python: Some(Python::default()),
            stale: false,
            store: false,
            waits: false,
            stop: Arc::default(),
            began: Instant::now(),
        }
    }
}

impl Runner {
    pub fn waits(&self) -> bool {
        self.waits
    }
}

/// What a Python cell left, as it is drawn.
#[derive(Default)]
pub(super) struct Drawn {
    /// Whether it ran.
    known: bool,
    replays: Vec<Replay>,
    ran: Option<Arc<Ran>>,
    figures: Vec<(String, Result<WidgetLive, SharedString>)>,
}

impl Drawn {
    /// What it was drawn from. `None` for a cell that never ran.
    pub fn outcome(&self) -> Option<Outcome> {
        let replays = self.replays.iter();
        self.known.then(|| Outcome {
            replays: replays.map(|r| (r.name.clone(), r.done.clone())).collect(),
            ran: self.ran.clone(),
        })
    }
}

struct Replay {
    name: String,
    done: Arc<Replayed>,
    answer: Option<Answer>,
}

impl NotebookView {
    fn python_cells(&self) -> impl Iterator<Item = (CellId, &CellView)> {
        let cells = self.live.document().cells().iter();
        cells
            .filter(|cell| matches!(cell.content, Content::Python { .. }))
            .filter_map(|cell| Some((cell.id, self.cells.get(&cell.id)?)))
    }

    /// The queries' results, for Python.
    pub(super) fn results(&self) -> Results {
        let mut results = Results::new();
        for cell in self.live.document().cells() {
            if let Content::Sql { name, .. } = &cell.content
                && let Some(live) = self.cells.get(&cell.id)
            {
                let result = || match &live.output.result {
                    Some(Ok(answer)) => Ok(answer.rows.clone()),
                    Some(Err(_)) => Err(format!("{name} has an error.")),
                    None => Err(format!("Waiting for {name}.")),
                };
                results.entry(name.clone()).or_insert_with(result);
            }
        }
        results
    }

    /// Every name a replay gives its result, with its cell.
    pub(super) fn replays(&self) -> HashMap<String, CellId> {
        let mut names = HashMap::new();
        for (id, live) in self.python_cells() {
            let Ok(cell) = cells::Cell::parse(&live.committed) else {
                continue;
            };
            for item in cell.items {
                if let Kind::Replay(call) = item.kind {
                    names.entry(call.name).or_insert(id);
                }
            }
        }
        names
    }

    /// The result of the replay called `name`. `None` while it has none.
    pub(super) fn replay_answer(
        &mut self,
        name: &str,
    ) -> Option<Result<&mut Answer, SharedString>> {
        let cells = self.cells.values_mut();
        let mut replays = cells.flat_map(|cell| &mut cell.drawn.replays);
        let replay = replays.find(|replay| replay.name == name)?;
        match &mut replay.answer {
            Some(answer) => Some(Ok(answer)),
            None => Some(Err(format!("{name} has an error.").into())),
        }
    }

    /// Runs what changed in the Python cells. `edited` ends a run of the old code; new data
    /// waits for it, or a query that repeats could keep it from ever ending. `store` tells
    /// whether others get what it leaves.
    pub(super) fn run_python(&mut self, edited: bool, store: bool, cx: &mut Context<Self>) {
        if !self.opened || self.python_cells().next().is_none() {
            return;
        }
        self.runner.store |= store;
        self.runner.waits = !self.load_for_python(cx);
        if self.runner.waits {
            return;
        }
        let unreached = self.cells.values().any(|cell| cell.unreached);
        let runner = &mut self.runner;
        runner.stale = true;
        let Some(mut python) = runner.python.take() else {
            if edited {
                runner.stop.store(true, Ordering::Relaxed);
            }
            return;
        };
        runner.stale = false;
        // It runs again once the queries that failed did.
        let store = std::mem::take(&mut runner.store) && !unreached;
        runner.began = Instant::now();
        let began = runner.began;
        runner.stop = Arc::default();
        let stop = runner.stop.clone();
        let texts = self.python_cells();
        let texts: Vec<(CellId, String)> = texts
            .map(|(id, live)| (id, live.committed.clone()))
            .collect();
        let results = self.results();
        let recipe = self.python_recipe();
        // A browser has one thread, which has to draw between turns.
        #[cfg(target_family = "wasm")]
        let work = {
            let executor = cx.background_executor().clone();
            async move {
                let cells: Vec<_> = texts.iter().map(|(id, text)| (*id, &text[..])).collect();
                let turn = || executor.timer(Duration::from_millis(1));
                let outcomes = python.run(&cells, &results, &stop, turn).await;
                (python, outcomes)
            }
        };
        #[cfg(not(target_family = "wasm"))]
        let work = cx.background_spawn(async move {
            let cells: Vec<_> = texts.iter().map(|(id, text)| (*id, &text[..])).collect();
            let turn = || std::future::ready(());
            let run = python.run(&cells, &results, &stop, turn);
            let outcomes = futures_lite::future::block_on(run);
            (python, outcomes)
        });
        cx.spawn(async move |this, cx| {
            let (python, outcomes) = work.await;
            let _ = this.update(cx, |view, cx| {
                view.runner.python = Some(python);
                // One that was stopped is made up for by the next.
                view.runner.store |= store && outcomes.is_none() && view.runner.stale;
                for (id, outcome) in outcomes.into_iter().flatten() {
                    view.show(id, outcome, cx);
                    view.ran(id, recipe, None, began.elapsed(), store);
                }
                view.store_results();
                if view.runner.stale {
                    view.run_python(false, false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
        cx.notify();
    }

    pub(super) fn python_is_slow(&self) -> bool {
        self.runner.python.is_none() && self.runner.began.elapsed() >= SLOW
    }

    /// Takes what a cell left, and draws the parts that are new.
    pub(super) fn show(&mut self, id: CellId, outcome: Outcome, cx: &mut Context<Self>) {
        let Some(cell) = self.cells.get_mut(&id) else {
            return;
        };
        let mut old = std::mem::take(&mut cell.drawn);
        let mut changed: Vec<String> = Vec::new();
        let mut replays = Vec::new();
        for (name, done) in outcome.replays {
            let same = |replay: &Replay| replay.name == name && Arc::ptr_eq(&replay.done, &done);
            if let Some(ix) = old.replays.iter().position(same) {
                replays.push(old.replays.swap_remove(ix));
                continue;
            }
            let rows = done.rows.as_ref().ok();
            let answer = rows.map(|rows| Answer::new(rows.clone(), rows.count, None, cx));
            changed.push(name.clone());
            replays.push(Replay { name, done, answer });
        }
        // The plots of one that went say so.
        changed.extend(old.replays.into_iter().map(|replay| replay.name));
        let same = match (&old.ran, &outcome.ran) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        };
        let figures = match (&outcome.ran, same) {
            (_, true) => old.figures,
            (None, false) => Vec::new(),
            (Some(ran), false) => {
                let charts = ran.charts.iter();
                charts
                    .map(|chart| (chart.name.clone(), self.figure(chart, cx)))
                    .collect()
            }
        };
        if let Some(cell) = self.cells.get_mut(&id) {
            cell.drawn = Drawn {
                known: true,
                replays,
                ran: outcome.ran,
                figures,
            };
        }
        for name in changed {
            self.bind_all(Some(&name), cx);
        }
    }

    fn figure(&self, chart: &Chart, cx: &mut App) -> Result<WidgetLive, SharedString> {
        let config = chart::figure(&chart.plots, self.session.db(), &theme(cx))?;
        self.build("plot", &config, cx)
    }

    /// Everything under a Python cell's code.
    pub(super) fn render_python(
        &self,
        id: CellId,
        live: &CellView,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checked = &live.checked;
        let failure = |text: String| message(text.into(), StateTone::Failure, theme);
        let errors = checked.errors.iter().map(|error| {
            failure(format!(
                "{}:{}  {}",
                error.line, error.column, error.message
            ))
        });
        let systems = checked.systems.iter().map(|system| {
            let text = format!("Compiled {system}");
            message(text.into(), StateTone::Success, theme)
        });
        let waiting = checked.waiting.iter();
        let waiting = waiting.map(|why| message(why.clone().into(), StateTone::Idle, theme));
        let drawn = &live.drawn;
        let replays: Vec<AnyElement> = drawn
            .replays
            .iter()
            .enumerate()
            .map(|(ix, replay)| self.render_replay(id, ix, replay, theme, cx))
            .collect();
        let figures: Vec<AnyElement> = drawn
            .figures
            .iter()
            .enumerate()
            .map(|(ix, (name, figure))| {
                let figure = match figure {
                    Ok(figure) => {
                        let key = ("figure", id.as_u64() ^ (ix as u64).rotate_right(8));
                        self.widget_frame(key.into(), figure, cx).into_any_element()
                    }
                    Err(err) => failure(err.to_string()),
                };
                let title = (!name.is_empty())
                    .then(|| message(name.clone().into(), StateTone::Idle, theme));
                div()
                    .border_t_1()
                    .border_color(theme.border_primary)
                    .children(title)
                    .child(figure)
                    .into_any_element()
            })
            .collect();
        let ran = drawn.ran.iter();
        let lines = ran.clone().flat_map(|ran| &ran.lines);
        let lines: Vec<_> = lines.map(|line| render_line(line, theme)).collect();
        let stopped = ran.flat_map(|ran| &ran.errors).cloned().map(failure);
        div()
            .flex()
            .flex_col()
            .children(errors)
            .children(systems)
            .children(waiting)
            .children(replays)
            .children(figures)
            .children(lines)
            .children(stopped)
            .into_any_element()
    }

    fn render_replay(
        &self,
        id: CellId,
        ix: usize,
        replay: &Replay,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = replay.name.clone();
        let graph = pressable(
            icon_button(
                ("graph-replay", id.as_u64() ^ (ix as u64).rotate_right(8)),
                Icon::Chart,
                theme.text_secondary,
                gpui::transparent_black(),
                "Add a graph of the result",
                22.0,
            ),
            theme,
        );
        let graph = graph.on_click(cx.listener({
            let name = name.clone();
            move |view, _, _, cx| view.add_graph(id, name.clone(), cx)
        }));
        let head = div()
            .flex()
            .items_center()
            .h(px(HEADER_HEIGHT))
            .pl(px(CELL_PAD_X))
            .pr(px(6.0))
            .text_size(px(TEXT))
            .text_color(theme.text_primary)
            .child(name)
            .child(div().flex_1())
            .children(replay.answer.is_some().then_some(graph));
        let failure = |text: &String| message(text.clone().into(), StateTone::Failure, theme);
        let lines = replay.done.lines.iter();
        div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme.border_primary)
            .child(head)
            .children(replay.done.rows.as_ref().err().map(failure))
            .children(
                replay
                    .answer
                    .as_ref()
                    .map(|answer| render_answer(answer, false, theme)),
            )
            .children(lines.map(|line| render_line(line, theme)))
            .children(replay.done.stopped.as_ref().map(failure))
            .into_any_element()
    }
}

fn render_line(line: &crate::python::Line, theme: &Theme) -> AnyElement {
    let (level, color) = match line.level {
        LogLevel::Error => ("error", theme.state_color(StateTone::Failure)),
        LogLevel::Warn => ("warn", theme.alarm_color(1)),
        LogLevel::Info => ("info", theme.text_secondary),
        LogLevel::Debug => ("debug", theme.text_tertiary),
        LogLevel::Trace => ("trace", theme.text_tertiary),
    };
    div()
        .flex()
        .gap(px(8.0))
        .px(px(CELL_PAD_X))
        .py(px(3.0))
        .text_size(px(SMALL))
        .child(div().w(px(36.0)).flex_none().text_color(color).child(level))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_color(theme.text_primary)
                .child(line.text.clone()),
        )
        .into_any_element()
}
