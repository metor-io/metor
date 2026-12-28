//! Lets an agent take part in metor notebooks, over MCP.
//!
//! The agent is a [`Guest`] in each notebook it uses, from the first time it does until its
//! session ends. The tools say what it would see if it had a window, in few words.

mod show;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use metor_notebook_core::document::{CellId, Content, Document, Landing};
use metor_notebook_core::guest::{self, Answer, Desk, Guest, Miss, Status, Undone, Visitor};
use metor_notebook_core::sql::{Rows, Source};
use metor_notebook_core::{log, program};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::schemars::{self, JsonSchema};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;

/// How many rows a tool shows of what it ran.
const PREVIEW: usize = 10;
/// How many rows are read at once if nothing else is asked for, and at most.
const ROWS: (usize, usize) = (50, 500);
/// How many seconds to wait for what runs if nothing else is asked for, and at most.
const WAIT: (u64, u64) = (60, 600);
/// How long stored rows may take to come.
const LOADING: Duration = Duration::from_secs(15);
/// How long to wait for the others to say who they are.
const GREETING: Duration = Duration::from_millis(400);
/// How long a goodbye takes to be sent.
const GOODBYE: Duration = Duration::from_millis(100);
/// The most tables shown with their columns.
const TABLES: usize = 40;

const COLUMNS: &str = "select table_name, column_name, data_type from information_schema.columns \
                       where table_schema = 'public' order by table_name, ordinal_position";

/// The notebooks of one server, as one agent uses them.
#[derive(Clone)]
pub struct Notebooks {
    addr: SocketAddr,
    /// Who the agent is in all of them.
    me: u64,
    open: Arc<tokio::sync::Mutex<Vec<Arc<Session>>>>,
}

/// One notebook the agent is in.
struct Session {
    guest: Guest,
    /// The cells' texts as the agent last heard of them.
    seen: Arc<Mutex<Option<HashMap<CellId, String>>>>,
}

type Said = Result<String, String>;

fn texts(desk: &Desk) -> HashMap<CellId, String> {
    let cells = desk.document().cells().iter();
    let texts = cells.map(|cell| (cell.id, cell.content.text().unwrap_or_default().to_string()));
    texts.collect()
}

/// What others changed since `seen`.
fn changes(desk: &Desk, seen: &HashMap<CellId, String>) -> String {
    let now = texts(desk);
    let mut said = Vec::new();
    for cell in desk.document().cells() {
        match seen.get(&cell.id) {
            None => said.push(format!("{} is new", show::label(desk, cell.id))),
            Some(text) if *text != now[&cell.id] => {
                said.push(format!("{} was edited", show::label(desk, cell.id)));
            }
            _ => {}
        }
    }
    let gone = seen.keys().filter(|id| !now.contains_key(id)).count();
    if gone > 0 {
        said.push(format!("{} deleted", show::some(gone, "cell")));
    }
    if said.is_empty() {
        return String::new();
    }
    let said = said.join("; ");
    format!(
        "\nChanged by others since you last looked: {said}. Read them before you rely on them.\n"
    )
}

impl Session {
    /// Does something in the notebook, and adds what others changed before that.
    async fn act(&self, act: impl FnOnce(&mut Desk) -> Said + Send + 'static) -> Said {
        let seen = self.seen.clone();
        let acted = self.guest.with(move |desk| {
            if let Some(why) = desk.ended() {
                return Err(why.to_string());
            }
            let mut seen = seen.lock().expect("nothing panics with it");
            let changed = seen.as_ref().map(|seen| changes(desk, seen));
            let said = act(desk);
            *seen = Some(texts(desk));
            let mut changed = changed.unwrap_or_default();
            if desk.peer().is_offline() {
                changed.push_str(
                    "\nThe server can't be reached now. Your changes are sent once it is back.\n",
                );
            }
            match said {
                Ok(said) => Ok(said + &changed),
                Err(said) => Err(said + &changed),
            }
        });
        acted.await.map_err(|gone| gone.to_string())?
    }

    /// Waits for all that runs, and says what `cells` show then.
    async fn report(&self, cells: Vec<CellId>, seconds: Option<u64>) -> Result<String, String> {
        let within = Duration::from_secs(seconds.unwrap_or(WAIT.0).min(WAIT.1));
        let settled = self
            .guest
            .settle(within)
            .await
            .map_err(|gone| gone.to_string())?;
        for cell in cells.clone() {
            self.load(cell).await?;
        }
        let said = self.guest.with(move |desk| {
            let mut said = String::new();
            if !settled {
                said.push_str("Not all of it has ended yet. Read the results later.\n");
            }
            for cell in &cells {
                if desk.document().cell(*cell).is_some() {
                    said.push_str(&show::answer(desk, *cell, PREVIEW));
                }
            }
            let others = desk.document().cells().iter().map(|cell| cell.id);
            let failed = others.filter(|id| !cells.contains(id)).filter_map(|id| {
                let wrong = match desk.status(id) {
                    Status::Failed(_) => true,
                    Status::Python(_, wrong) => !wrong.is_empty(),
                    _ => false,
                };
                let checked = desk
                    .checked(id)
                    .is_some_and(|checked| !checked.errors.is_empty());
                let status = show::status(desk, id).filter(|_| wrong || checked)?;
                Some(format!("{} [{status}]", show::label(desk, id)))
            });
            let failed: Vec<String> = failed.collect();
            if !failed.is_empty() {
                said.push_str(&format!("Other cells with errors: {}\n", failed.join("; ")));
            }
            said
        });
        said.await.map_err(|gone| gone.to_string())
    }

    /// Waits for what a cell shows to be here.
    async fn load(&self, cell: CellId) -> Result<(), String> {
        let loaded = self.guest.until(LOADING, move |desk| {
            (!matches!(desk.answer(cell), Answer::Waiting)).then_some(())
        });
        loaded.await.map(drop).map_err(|gone| gone.to_string())
    }

    async fn find(&self, name: String) -> Result<CellId, String> {
        let found = self.guest.with(move |desk| show::find(desk, &name));
        found.await.map_err(|gone| gone.to_string())?
    }
}

#[derive(Deserialize, JsonSchema)]
struct Notebook {
    /// The notebook's name.
    notebook: String,
}

#[derive(Deserialize, JsonSchema)]
struct Read {
    /// The notebook's name.
    notebook: String,
    /// Only these cells, by id or query name. All if left out.
    #[serde(default)]
    cells: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
struct ReadResult {
    /// The notebook's name.
    notebook: String,
    /// The cell, by id or query name, or the name that a replay gives its result.
    cell: String,
    /// The first row to show, counted from 0.
    #[serde(default)]
    offset: usize,
    /// How many rows to show: 50 if left out, and at most 500.
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
struct EditCell {
    /// The notebook's name.
    notebook: String,
    /// The cell, by id or query name.
    cell: String,
    /// The text to replace. The cell has to have it exactly once. Empty only for a cell that is empty.
    old_text: String,
    /// The text to put there.
    new_text: String,
    /// Whether to run the cell then, with those that use it. True if left out; false when more
    /// edits are to come first.
    run: Option<bool>,
}

#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum CellKind {
    Sql,
    Python,
    Markdown,
    Graph,
}

#[derive(Deserialize, JsonSchema)]
struct AddCell {
    /// The notebook's name.
    notebook: String,
    kind: CellKind,
    /// The query, code or Markdown. Not for a graph.
    #[serde(default)]
    text: String,
    /// What a query's result is called: a word such as `rates`. Not for others.
    name: Option<String>,
    /// The result that a graph shows, by the name of its query or replay. Only for a graph.
    result: Option<String>,
    /// The cell to add it after, by id or query name, or `start`. At the end if left out.
    after: Option<String>,
    /// Whether to put it to the right of that cell and not below.
    #[serde(default)]
    beside: bool,
}

#[derive(Deserialize, JsonSchema)]
struct DeleteCells {
    /// The notebook's name.
    notebook: String,
    /// The cells, by id or query name.
    cells: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
struct MoveCells {
    /// The notebook's name.
    notebook: String,
    /// The cells to move, by id or query name, in the order they are to have.
    cells: Vec<String>,
    /// Puts them above the row that has this cell. At the end if this and `beside` are left out.
    before: Option<String>,
    /// Puts them to the right of this cell.
    beside: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct Run {
    /// The notebook's name.
    notebook: String,
    /// The cells to run, by id or query name. All if left out.
    #[serde(default)]
    cells: Vec<String>,
    /// How long to wait for them: 60 if left out, and at most 600. They go on running after that.
    wait_seconds: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
struct ListTables {
    /// Only tables or columns whose name has this in it.
    #[serde(default)]
    filter: String,
}

/// Joins what tools say with a report.
fn joined(said: String, report: String) -> Said {
    Ok(format!("{said}{report}"))
}

fn result(rows: &Rows, offset: usize, limit: Option<usize>) -> String {
    show::rows(rows, offset, limit.unwrap_or(ROWS.0).min(ROWS.1))
}

#[tool_router]
impl Notebooks {
    /// The names of the notebooks there are.
    #[tool(annotations(read_only_hint = true))]
    async fn list_notebooks(&self) -> Said {
        let names = guest::names(self.addr).await?;
        Ok(match names.is_empty() {
            true => "There are no notebooks yet.".into(),
            false => names.join("\n"),
        })
    }

    /// Reads a notebook: its cells with their ids, texts and how their last run went, its time range,
    /// and who else is there. It shows no results.
    #[tool(annotations(read_only_hint = true))]
    async fn read_notebook(
        &self,
        Parameters(Read { notebook, cells }): Parameters<Read>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&notebook, &context).await?;
        let seen = session.seen.clone();
        let read = session.guest.with(move |desk| {
            if let Some(why) = desk.ended() {
                return Err(why.to_string());
            }
            let found = cells.iter().map(|name| show::find(desk, name));
            let found: Vec<CellId> = found.collect::<Result<_, _>>()?;
            let mut said = show::notebook(desk, &found);
            let mut seen = seen.lock().expect("nothing panics with it");
            match &mut *seen {
                Some(seen) if !found.is_empty() => {
                    let now = texts(desk);
                    for id in &found {
                        seen.insert(*id, now[id].clone());
                    }
                    said.push_str(&changes(desk, seen));
                    *seen = now;
                }
                seen => *seen = Some(texts(desk)),
            }
            Ok(said)
        });
        read.await.map_err(|gone| gone.to_string())?
    }

    /// Reads what a cell shows: a query's rows as CSV, or the plots (as ranges), printed lines and
    /// errors of a Python cell. It doesn't run the cell.
    #[tool(annotations(read_only_hint = true))]
    async fn read_result(
        &self,
        Parameters(read): Parameters<ReadResult>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let ReadResult {
            notebook,
            cell,
            offset,
            limit,
        } = read;
        let session = self.enter(&notebook, &context).await?;
        let name = cell.clone();
        let found = session.guest.with(move |desk| {
            let range = desk.range();
            match desk.program(&range).replays().get(&name) {
                Some(id) => Ok((*id, true)),
                None => show::find(desk, &name).map(|id| (id, false)),
            }
        });
        let (id, replayed) = found.await.map_err(|gone| gone.to_string())??;
        session.load(id).await?;
        let read = session.act(move |desk| {
            desk.look_at(id);
            Ok(match desk.answer(id) {
                Answer::Rows(rows) => {
                    let status = show::status(desk, id).unwrap_or_default();
                    let label = show::label(desk, id);
                    format!("=== {label} [{status}]\n{}", result(&rows, offset, limit))
                }
                Answer::Python(outcome) if replayed => {
                    let mut replays = outcome.replays.iter();
                    match replays.find(|(name, _)| *name == cell) {
                        Some((_, done)) => match &done.rows {
                            Ok(rows) => result(rows, offset, limit),
                            Err(why) => format!("ERROR: {why}\n"),
                        },
                        None => show::answer(desk, id, 0),
                    }
                }
                _ => show::answer(desk, id, 0),
            })
        });
        read.await
    }

    /// Replaces a piece of a cell's text, and runs the cell. It fails, and changes nothing, if the
    /// cell doesn't have the old text exactly once.
    #[tool(annotations(destructive_hint = false))]
    async fn edit_cell(
        &self,
        Parameters(edit): Parameters<EditCell>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&edit.notebook, &context).await?;
        let id = session.find(edit.cell).await?;
        let run = edit.run.unwrap_or(true);
        let (old, new) = (edit.old_text, edit.new_text);
        let edited = session.act(move |desk| {
            let missed = |miss| match miss {
                Miss::NoCell => "That cell has no text to edit.".to_string(),
                Miss::Absent(text) => {
                    format!("The cell doesn't have that text. Nothing was changed. It has:\n{text}\n")
                }
                Miss::Several(times) => format!(
                    "The cell has that text {times} times. Nothing was changed: give more of what is \
                     around it."
                ),
            };
            desk.replace(id, &old, &new).map_err(missed)?;
            let runs = run && desk.run(id);
            Ok(match runs {
                true => "Edited and run.\n".into(),
                false => "Edited.\n".into(),
            })
        });
        let said = edited.await?;
        match run {
            true => joined(said, session.report_if_runs(id).await?),
            false => Ok(said),
        }
    }

    /// Adds a cell, and runs it.
    #[tool(annotations(destructive_hint = false))]
    async fn add_cell(
        &self,
        Parameters(add): Parameters<AddCell>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&add.notebook, &context).await?;
        let (tell, told) = tokio::sync::oneshot::channel();
        let added = session.act(move |desk| {
            let after = match add.after.as_deref() {
                Some("start") => None,
                Some(name) => Some(show::find(desk, name)?),
                None => desk.document().cells().last().map(|cell| cell.id),
            };
            let text = add.text;
            let content = match add.kind {
                CellKind::Markdown => Content::Markdown { text },
                CellKind::Python => Content::Python { text },
                CellKind::Sql => Content::Sql {
                    name: add
                        .name
                        .unwrap_or_else(|| program::unused_name(desk.document())),
                    text,
                    refresh: None,
                },
                CellKind::Graph => {
                    let result = add.result.ok_or("A graph needs the `result` it shows.")?;
                    let range = desk.range();
                    let program = desk.program(&range);
                    if program.named(&result).is_none() && !program.replays().contains_key(&result)
                    {
                        return Err(format!("There is no result called {result}."));
                    }
                    Content::Panel {
                        widget: "plot".into(),
                        config: String::new(),
                        source: Some(result),
                    }
                }
            };
            let id = desk.add(after, add.beside, content)?;
            let _ = tell.send(id);
            Ok(format!("Added {}.\n", show::label(desk, id)))
        });
        let said = added.await?;
        let id = told.await.map_err(|_| "It wasn't added.")?;
        joined(said, session.report_if_runs(id).await?)
    }

    /// Deletes cells. Undo brings them back.
    #[tool(annotations(destructive_hint = true))]
    async fn delete_cells(
        &self,
        Parameters(DeleteCells { notebook, cells }): Parameters<DeleteCells>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&notebook, &context).await?;
        let deleted = session.act(move |desk| {
            let found = cells.iter().map(|name| show::find(desk, name));
            let found: Vec<CellId> = found.collect::<Result<_, _>>()?;
            desk.remove(&found);
            Ok(format!("Deleted {}.\n", show::some(found.len(), "cell")))
        });
        joined(deleted.await?, session.report(Vec::new(), None).await?)
    }

    /// Moves cells above another, beside another, or to the end.
    #[tool(annotations(destructive_hint = false))]
    async fn move_cells(
        &self,
        Parameters(moved): Parameters<MoveCells>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&moved.notebook, &context).await?;
        let moved = session.act(move |desk| {
            let found = moved.cells.iter().map(|name| show::find(desk, name));
            let found: Vec<CellId> = found.collect::<Result<_, _>>()?;
            let row = |name: &str| {
                let id = show::find(desk, name)?;
                if found.contains(&id) {
                    return Err(format!("{name} is one of the cells to move."));
                }
                let rows = desk.document().layout().into_iter();
                // The row as it is once they are gone from it.
                let mut rows = rows.map(|mut row| {
                    row.retain(|cell| !found.contains(cell));
                    row
                });
                let row = rows.find(|row| row.contains(&id)).unwrap_or_default();
                Ok((id, row))
            };
            let to = match (moved.before.as_deref(), moved.beside.as_deref()) {
                (Some(_), Some(_)) => return Err("Give `before` or `beside`, and not both.".into()),
                (Some(before), None) => Landing::Row(row(before)?.1.first().copied()),
                (None, Some(beside)) => {
                    let (id, row) = row(beside)?;
                    let mut after = row.iter().skip_while(|cell| **cell != id).skip(1);
                    Landing::Beside {
                        row: row[0],
                        before: after.next().copied(),
                    }
                }
                (None, None) => Landing::Row(None),
            };
            Ok(match desk.move_to(&found, to) {
                true => "Moved.\n".into(),
                false => "They are there already.\n".into(),
            })
        });
        moved.await
    }

    /// Runs cells with their texts as they are now, and those that use them, and shows what they
    /// leave.
    #[tool(annotations(destructive_hint = false))]
    async fn run_cells(
        &self,
        Parameters(run): Parameters<Run>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&run.notebook, &context).await?;
        let (tell, told) = tokio::sync::oneshot::channel();
        let names = run.cells;
        let ran = session.act(move |desk| {
            let found = names.iter().map(|name| show::find(desk, name));
            let mut found: Vec<CellId> = found.collect::<Result<_, _>>()?;
            if found.is_empty() {
                desk.run_all();
                let cells = desk.document().cells().iter().map(|cell| cell.id);
                found = cells
                    .filter(|id| show::status(desk, *id).is_some())
                    .collect();
            } else {
                let still = found.iter().find(|id| show::status(desk, **id).is_none());
                if let Some(id) = still {
                    return Err(format!(
                        "{} is not a cell that runs.",
                        show::label(desk, *id)
                    ));
                }
                for id in &found {
                    desk.run(*id);
                }
            }
            let _ = tell.send(found);
            Ok(String::new())
        });
        let changed = ran.await?;
        let cells = told.await.map_err(|_| "Nothing was run.")?;
        joined(session.report(cells, run.wait_seconds).await?, changed)
    }

    /// The tables that queries can select from, with their columns. Each has a `time` column.
    #[tool(annotations(read_only_hint = true))]
    async fn list_tables(&self, Parameters(ListTables { filter }): Parameters<ListTables>) -> Said {
        let rows = Source::Remote(self.addr).run(COLUMNS.into()).await?;
        let mut tables: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for row in 0..rows.count {
            let columns = tables.entry(rows.text(row, 0)).or_default();
            columns.push((rows.text(row, 1), rows.text(row, 2)));
        }
        let filter = filter.to_lowercase();
        let has = |name: &str| name.to_lowercase().contains(&filter);
        tables.retain(|name, columns| has(name) || columns.iter().any(|(name, _)| has(name)));
        if tables.is_empty() {
            return Ok("There are none.".into());
        }
        let count = tables.len();
        let wide = count > TABLES;
        let lines = tables.into_iter().map(|(name, columns)| {
            let columns = columns.iter().map(|(name, ty)| format!("{name} {ty}"));
            match wide {
                true => name,
                false => format!("{name}: {}", columns.collect::<Vec<_>>().join(", ")),
            }
        });
        // Even of names alone there can be too many.
        let lines: Vec<String> = lines.take(TABLES * 20).collect();
        let hint = match wide {
            true => format!("{count} tables. Give a `filter` to see their columns.\n"),
            false => String::new(),
        };
        Ok(format!("{hint}{}", lines.join("\n")))
    }

    /// Takes back your last edit, addition, deletion or move, but nothing that others did.
    #[tool(annotations(destructive_hint = false))]
    async fn undo(
        &self,
        Parameters(Notebook { notebook }): Parameters<Notebook>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        let session = self.enter(&notebook, &context).await?;
        let undone = session.act(|desk| {
            Ok(match desk.undo() {
                Some(Undone::Text(id)) => format!(
                    "Took back your last edit of {}. It wasn't run again.\n",
                    show::label(desk, id)
                ),
                Some(Undone::Blocks) => "Took back your last change of cells.\n".into(),
                None => "There is nothing of yours to take back.\n".into(),
            })
        });
        joined(undone.await?, session.report(Vec::new(), None).await?)
    }

    /// Makes a new notebook without any cells.
    #[tool(annotations(destructive_hint = false))]
    async fn create_notebook(
        &self,
        Parameters(Notebook { notebook }): Parameters<Notebook>,
        context: RequestContext<RoleServer>,
    ) -> Said {
        if !log::is_name(&notebook) {
            return Err("A name is up to 100 letters on one line.".into());
        }
        let mut open = self.open.lock().await;
        let who = self.visitor(&context);
        let guest = Guest::create(self.addr, &notebook, who, Document::default()).await?;
        open.push(Arc::new(Session::new(guest)));
        Ok(format!("Made the notebook {notebook:?}."))
    }
}

impl Session {
    fn new(guest: Guest) -> Self {
        Self {
            guest,
            seen: Arc::default(),
        }
    }

    /// What a cell shows once it ran, if it does run.
    async fn report_if_runs(&self, id: CellId) -> Result<String, String> {
        let runs = self
            .guest
            .with(move |desk| show::status(desk, id).is_some());
        match runs.await.map_err(|gone| gone.to_string())? {
            true => self.report(vec![id], None).await,
            false => Ok(String::new()),
        }
    }
}

impl Notebooks {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            me: Visitor::agent(None).me,
            open: Arc::default(),
        }
    }

    fn visitor(&self, context: &RequestContext<RoleServer>) -> Visitor {
        Visitor {
            me: self.me,
            name: context.client_info().and_then(|client| called(&client)),
        }
    }

    /// The notebook called `name`, which the agent goes into if it isn't there.
    async fn enter(
        &self,
        name: &str,
        context: &RequestContext<RoleServer>,
    ) -> Result<Arc<Session>, String> {
        let mut open = self.open.lock().await;
        let mut at = 0;
        while let Some(session) = open.get(at) {
            // Others may have given it another name, or deleted it.
            let now = session.guest.with(|desk| {
                let ended = desk.ended().is_some();
                (!ended).then(|| desk.name().to_string())
            });
            match now.await {
                Ok(Some(now)) if now == name => return Ok(session.clone()),
                Ok(Some(_)) => at += 1,
                _ => drop(open.remove(at)),
            }
        }
        let guest = Guest::open(self.addr, name, self.visitor(context)).await?;
        let session = Arc::new(Session::new(guest));
        let greeted = session.guest.until(GREETING, |desk| {
            let mut people = desk.peer().company.people().iter();
            people.next().map(drop)
        });
        let _ = greeted.await;
        open.push(session.clone());
        Ok(session)
    }

    /// Leaves all notebooks, once what was changed in them is stored.
    pub async fn close(&self) {
        let open = std::mem::take(&mut *self.open.lock().await);
        if open.is_empty() {
            return;
        }
        let mut leaving = tokio::task::JoinSet::new();
        for session in open {
            leaving.spawn(async move { session.guest.leave().await });
        }
        while leaving.join_next().await.is_some() {}
        // The goodbye is on its way still, and the process may end after this.
        tokio::time::sleep(GOODBYE).await;
    }
}

/// What the others see an agent as, by what its program says it is: `claude-code` is Claude Code.
fn called(client: &Implementation) -> Option<String> {
    const MOST: usize = 40;
    let named = client
        .title
        .clone()
        .filter(|title| !title.trim().is_empty());
    let name = named.unwrap_or_else(|| {
        let words = client
            .name
            .split(['-', '_', ' '])
            .filter(|word| !word.is_empty());
        let words = words.map(|word| {
            let mut letters = word.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            first.chain(letters).collect::<String>()
        });
        words.collect::<Vec<_>>().join(" ")
    });
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MOST)
        .collect();
    let name = name.trim().to_string();
    log::is_name(&name).then_some(name)
}

#[tool_handler]
impl ServerHandler for Notebooks {
    fn get_info(&self) -> ServerConfig {
        let version = env!("CARGO_PKG_VERSION");
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("metor-notebook", version))
            .with_instructions(include_str!("instructions.md"))
    }
}
