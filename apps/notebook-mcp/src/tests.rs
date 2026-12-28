use metor_notebook_core::document::{Cell, Edit};
use metor_notebook_core::presence;
use metor_notebook_core::testing::{database, serve};
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use stellarator::struc_con::{Joinable, Thread};

use super::*;

const LONG: Duration = Duration::from_secs(20);

/// An agent's program, talking to the server as it would over stdin and stdout.
struct Client {
    service: RunningService<RoleClient, ClientConfig>,
    notebooks: Notebooks,
}

impl Client {
    async fn new(addr: SocketAddr) -> Self {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let notebooks = Notebooks::new(addr);
        let server = notebooks.clone();
        tokio::spawn(async move {
            let service = server.serve(theirs).await.unwrap();
            service.waiting().await.unwrap();
        });
        let program = Implementation::new("claude-code", "2.1");
        let config = ClientConfig::new(ClientCapabilities::default(), program);
        let service = config.serve(ours).await.unwrap();
        Self { service, notebooks }
    }

    async fn call(&self, tool: &'static str, arguments: Value) -> Result<String, String> {
        let arguments = arguments.as_object().unwrap().clone();
        let params = CallToolRequestParams::new(tool).with_arguments(arguments);
        let result = self.service.call_tool(params).await.unwrap();
        let content = result.content.iter();
        let text = content.map(|content| content.as_text().unwrap().text.clone());
        let text = text.collect::<String>();
        match result.is_error {
            Some(true) => Err(text),
            _ => Ok(text),
        }
    }

    #[track_caller]
    fn ok(&self, tool: &'static str, arguments: Value) -> String {
        let said = block(self.call(tool, arguments));
        said.unwrap_or_else(|why| panic!("{tool}: {why}"))
    }

    #[track_caller]
    fn fails(&self, tool: &'static str, arguments: Value) -> String {
        block(self.call(tool, arguments)).unwrap_err()
    }
}

fn block<R>(future: impl Future<Output = R>) -> R {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(future))
}

#[track_caller]
fn has(text: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "{part:?} isn't in:\n{text}");
    }
}

/// A person in a new notebook called `test`, with an agent beside them who isn't in it yet.
async fn begin(cells: Vec<Content>) -> (tempfile::TempDir, Thread<Option<()>>, Guest, Client) {
    let (dir, db) = database(100);
    let (addr, server) = serve(db);
    let mut document = Document::default();
    for content in cells {
        let after = document.cells().last().map(|cell| cell.id);
        let cell = Cell::new(content);
        document.apply(Edit::Insert { after, cell });
    }
    let who = Visitor {
        me: presence::visitor(),
        name: None,
    };
    let person = Guest::create(addr, "test", who, document).await.unwrap();
    assert!(person.settle(LONG).await.unwrap());
    (dir, server, person, Client::new(addr).await)
}

fn sql(name: &str, text: &str) -> Content {
    Content::Sql {
        name: name.into(),
        text: text.into(),
        refresh: None,
    }
}

fn markdown(text: &str) -> Content {
    Content::Markdown { text: text.into() }
}

#[track_caller]
fn until(person: &Guest, mut look: impl FnMut(&mut Desk) -> bool + Send + 'static) {
    let found = block(person.until(LONG, move |desk| look(desk).then_some(())));
    found.unwrap().expect("it never came");
}

fn names(desk: &Desk) -> Vec<String> {
    let people = desk.peer().company.people().iter();
    people
        .map(|person| desk.peer().name_of(person.me))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_works_beside_a_person() {
    let cells = vec![
        markdown("# Rates"),
        sql(
            "rates",
            "select time, value[1] as x from adcs.rate order by time",
        ),
        sql("many", "select count(*) as n from rates"),
    ];
    let (_dir, server, person, client) = begin(cells).await;
    assert_eq!(client.ok("list_notebooks", json!({})), "test");
    has(
        &client.ok("list_tables", json!({"filter": "RATE"})),
        &["adcs.rate: time Timestamp"],
    );
    // Looking around shows it to nobody.
    assert!(block(person.with(|desk| names(desk))).unwrap().is_empty());

    let read = client.ok("read_notebook", json!({"notebook": "test"}));
    has(
        &read,
        &[
            "Time range: ",
            "markdown\n# Rates\n",
            "sql rates [100 rows, run by ",
            " is here.",
        ],
    );
    until(&person, |desk| names(desk) == ["Claude Code (agent)"]);

    let edit = json!({
        "notebook": "test", "cell": "rates",
        "old_text": "order by time", "new_text": "order by time desc limit 3",
    });
    let said = client.ok("edit_cell", edit.clone());
    has(
        &said,
        &["3 rows, run by you", "time,x\n1970-01-01T00:01:39,99.0\n"],
    );
    assert!(!said.contains("Changed by others"), "{said}");
    // Where it typed stays in sight after the run.
    until(&person, |desk| {
        let mut people = desk.peer().company.people().iter();
        people.any(|person| matches!(person.doing, presence::Doing::Typing { .. }))
    });
    has(
        &client.ok("read_result", json!({"notebook": "test", "cell": "many"})),
        &["n\n3\n"],
    );
    until(&person, |desk| {
        let range = desk.range();
        let many = desk.program(&range).named("many").unwrap();
        desk.status(many) == Status::Rows(1, false) && !desk.is_outdated(many)
    });

    // The same edit again has nothing to replace. What is there comes back.
    let edit = json!({
        "notebook": "test", "cell": "rates", "old_text": "limit 4", "new_text": "limit 5",
    });
    has(
        &client.fails("edit_cell", edit),
        &["Nothing was changed", "desc limit 3"],
    );

    // What the person does meanwhile is said once.
    let typed = person.with(|desk| {
        let id = desk.document().cells()[0].id;
        desk.replace(id, "Rates", "Tumbling").unwrap();
    });
    typed.await.unwrap();
    assert!(person.settle(LONG).await.unwrap());
    let result = json!({"notebook": "test", "cell": "rates", "offset": 2});
    let mut said = client.ok("read_result", result.clone());
    for _ in 0..50 {
        if said.contains("Changed by others") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        said = client.ok("read_result", result.clone());
    }
    has(&said, &["3 rows, 2 to 2 shown", "markdown was edited"]);
    assert!(
        !client
            .ok("read_result", result)
            .contains("Changed by others")
    );

    // Its session ends, and it is gone.
    client.notebooks.close().await;
    until(&person, |desk| names(desk).is_empty());
    server.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_builds_a_notebook() {
    let (_dir, server, _person, client) = begin(Vec::new()).await;
    has(
        &client.ok("create_notebook", json!({"notebook": "mine"})),
        &["Made"],
    );
    has(
        &client.fails("create_notebook", json!({"notebook": "mine"})),
        &["already"],
    );
    has(
        &client.fails("read_notebook", json!({"notebook": "other"})),
        &["There are: mine, test."],
    );
    has(
        &client.ok("read_notebook", json!({"notebook": "mine"})),
        &["no cells yet"],
    );
    let add = |mut cell: Value| {
        cell["notebook"] = "mine".into();
        client.ok("add_cell", cell)
    };
    let query = "select time, value[1] as x from adcs.rate order by time";
    let said = add(json!({"kind": "sql", "name": "rates", "text": query}));
    has(&said, &["Added ", "sql rates [100 rows", "0 to 9 shown"]);
    add(json!({"kind": "graph", "result": "rates"}));
    let code = "plot(rates.time, rates.x, label=\"x\")\nlog.info(\"rows\", n=len(rates.x))\n";
    let said = add(json!({"kind": "python", "text": code}));
    has(
        &said,
        &[
            "1 plot, run by you",
            "100 points",
            "from 0 to 99",
            "Info: rows n=100",
        ],
    );
    add(json!({"kind": "markdown", "text": "# Mine", "after": "start"}));

    // Errors come back with where they are, and so do those they cause elsewhere.
    let said = add(json!({"kind": "python", "text": "y = rates.nope\n"}));
    has(&said, &["it doesn't compile", "1:", "nope"]);
    let edit = json!({
        "notebook": "mine", "cell": "rates", "old_text": "select time", "new_text": "select tyme",
    });
    let said = client.ok("edit_cell", edit);
    has(&said, &["ERROR", "tyme"]);
    has(
        &client.ok("undo", json!({"notebook": "mine"})),
        &["rates. It wasn't run again"],
    );
    let said = client.ok("run_cells", json!({"notebook": "mine", "cells": ["rates"]}));
    has(&said, &["100 rows"]);

    // Cells are moved and deleted by their ids, and come back.
    let kinds = || {
        let read = client.ok("read_notebook", json!({"notebook": "mine"}));
        let heads = read.lines().filter_map(|line| line.strip_prefix("=== "));
        let heads = heads.map(|head| {
            let (id, rest) = head.split_once(' ').unwrap();
            (id.to_string(), rest.split(' ').next().unwrap().to_string())
        });
        heads.collect::<Vec<_>>()
    };
    let order = || {
        kinds()
            .into_iter()
            .map(|(_, kind)| kind)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(), ["markdown", "sql", "graph", "python", "python"]);
    let ids: Vec<String> = kinds().into_iter().map(|(id, _)| id).collect();
    client.ok(
        "move_cells",
        json!({"notebook": "mine", "cells": [ids[2]], "before": ids[0]}),
    );
    assert_eq!(order(), ["graph", "markdown", "sql", "python", "python"]);
    client.ok(
        "move_cells",
        json!({"notebook": "mine", "cells": [ids[2]], "beside": ids[1]}),
    );
    has(
        &client.ok("read_notebook", json!({"notebook": "mine"})),
        &["graph of rates (beside the one before)"],
    );
    client.ok(
        "delete_cells",
        json!({"notebook": "mine", "cells": [ids[0], ids[4]]}),
    );
    assert_eq!(order(), ["sql", "graph", "python"]);
    client.ok("undo", json!({"notebook": "mine"}));
    assert_eq!(order(), ["markdown", "sql", "graph", "python", "python"]);
    has(
        &client.fails(
            "delete_cells",
            json!({"notebook": "mine", "cells": ["ffff"]}),
        ),
        &["no cell ffff"],
    );
    client.notebooks.close().await;
    server.cancel().await.unwrap();
}

#[test]
fn a_program_is_called_by_its_title() {
    let mut program = Implementation::new("claude-code", "1");
    assert_eq!(called(&program).as_deref(), Some("Claude Code"));
    program.title = Some("  My \n Agent ".into());
    assert_eq!(called(&program).as_deref(), Some("My  Agent"));
    assert_eq!(called(&Implementation::new("", "1")), None);
}
