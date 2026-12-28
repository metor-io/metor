use std::net::SocketAddr;

use futures_lite::future::block_on;
use stellarator::struc_con::Joinable;

use super::*;
use crate::document::{Cell, CellId, Content, Landing};
use crate::presence::{self, Doing};
use crate::testing::{database, serve};

const LONG: Duration = Duration::from_secs(20);

fn sql(name: &str, text: &str) -> Content {
    Content::Sql {
        name: name.into(),
        text: text.into(),
        refresh: None,
    }
}

fn python(text: &str) -> Content {
    Content::Python { text: text.into() }
}

fn markdown(text: &str) -> Content {
    Content::Markdown { text: text.into() }
}

fn notebook(contents: impl IntoIterator<Item = Content>) -> (Document, Vec<CellId>) {
    let mut document = Document::default();
    let mut ids: Vec<CellId> = Vec::new();
    for content in contents {
        let cell = Cell::new(content);
        let (after, id) = (ids.last().copied(), cell.id);
        document.apply(crate::document::Edit::Insert { after, cell });
        ids.push(id);
    }
    (document, ids)
}

fn create(addr: SocketAddr, document: Document) -> Guest {
    let guest = Guest::create(
        addr,
        "test",
        Visitor {
            me: presence::visitor(),
            name: None,
        },
        document,
    );
    let guest = block_on(guest).unwrap();
    settle(&guest);
    guest
}

fn open(addr: SocketAddr) -> Guest {
    block_on(Guest::open(addr, "test", Visitor::agent(None))).unwrap()
}

fn settle(guest: &Guest) {
    assert!(block_on(guest.settle(LONG)).unwrap(), "it never settled");
}

fn with<R: Send + 'static>(guest: &Guest, act: impl FnOnce(&mut Desk) -> R + Send + 'static) -> R {
    block_on(guest.with(act)).unwrap()
}

#[track_caller]
fn until<R: Send + 'static>(
    guest: &Guest,
    look: impl FnMut(&mut Desk) -> Option<R> + Send + 'static,
) -> R {
    let found = block_on(guest.until(LONG, look)).unwrap();
    found.expect("it never came")
}

/// The first column of a cell's rows, once `done` with them.
#[track_caller]
fn column(
    guest: &Guest,
    id: CellId,
    done: impl Fn(&[String]) -> bool + Send + 'static,
) -> Vec<String> {
    until(guest, move |desk| match desk.answer(id) {
        Answer::Rows(rows) => {
            let texts: Vec<_> = (0..rows.count).map(|row| rows.text(row, 0)).collect();
            done(&texts).then_some(texts)
        }
        _ => None,
    })
}

#[track_caller]
fn sees(guest: &Guest, id: CellId, text: &'static str) {
    until(guest, move |desk| {
        let cell = desk.document().cell(id)?;
        (cell.content.text() == Some(text)).then_some(())
    });
}

#[test]
fn a_guest_edits_and_runs_beside_someone() {
    let (_dir, db) = database(10);
    let (addr, server) = serve(db);
    let (document, ids) = notebook([
        sql("rates", "select time from adcs.rate limit 3"),
        sql("counted", "select count(*) from rates"),
    ]);
    let [rates, counted] = ids[..] else { panic!() };
    let host = create(addr, document);
    let guest = open(addr);
    // It reads what the other one ran.
    assert_eq!(column(&guest, counted, |_| true), ["3"]);

    // What it types shows at once, and runs only when it says so.
    with(&guest, move |desk| {
        desk.replace(rates, "limit 3", "limit 5")
    })
    .unwrap();
    sees(&host, rates, "select time from adcs.rate limit 5");
    assert!(with(&host, move |desk| desk.is_edited(rates)));
    let caret = until(&host, |desk| {
        let mut people = desk.peer().company.people().iter();
        let person = people.next()?;
        matches!(person.doing, Doing::Typing { .. }).then(|| (person.me, person.doing.cell()))
    });
    assert!(presence::is_agent(caret.0));
    assert_eq!(caret.1, Some(rates));

    // Running it runs what uses it, and the other one has both results.
    assert!(with(&guest, move |desk| desk.run(rates)));
    settle(&guest);
    assert_eq!(column(&host, counted, |rows| rows == ["5"]), ["5"]);
    assert_eq!(column(&host, rates, |rows| rows.len() == 5).len(), 5);
    let by = with(&host, move |desk| {
        desk.peer().shelf.latest(counted).unwrap().by
    });
    assert_eq!(by, caret.0);

    // Whoever leaves is gone at once.
    assert!(block_on(guest.leave()));
    until(&host, |desk| {
        let mut people = desk.peer().company.people().iter();
        people.next().is_none().then_some(())
    });
    block_on(server.cancel()).unwrap();
}

#[test]
fn a_replacement_needs_its_text_once() {
    let (_dir, db) = database(1);
    let (addr, server) = serve(db);
    let (document, ids) = notebook([markdown("one two one"), markdown("")]);
    let [text, empty] = ids[..] else { panic!() };
    let guest = create(addr, document);
    let replace = |id, old: &'static str, new: &'static str| {
        with(&guest, move |desk| desk.replace(id, old, new))
    };
    assert_eq!(replace(text, "one", "1"), Err(Miss::Several(2)));
    let is = || Miss::Absent("one two one".into());
    assert_eq!(replace(text, "three", "3"), Err(is()));
    assert_eq!(replace(text, "", "3"), Err(is()));
    assert_eq!(replace(CellId::random(), "", "3"), Err(Miss::NoCell));
    replace(text, "two ", "zwei drei ").unwrap();
    sees(&guest, text, "one zwei drei one");
    replace(empty, "", "né").unwrap();
    replace(empty, "né", "nè").unwrap();
    sees(&guest, empty, "nè");
    block_on(server.cancel()).unwrap();
}

#[test]
fn a_guest_takes_back_only_its_own() {
    let (_dir, db) = database(1);
    let (addr, server) = serve(db);
    let (document, ids) = notebook([markdown("one"), markdown("two")]);
    let [one, two] = ids[..] else { panic!() };
    let host = create(addr, document);
    let guest = open(addr);
    with(&guest, move |desk| desk.replace(one, "one", "one!")).unwrap();
    sees(&host, one, "one!");
    with(&host, move |desk| desk.replace(one, "one", "ONE")).unwrap();
    sees(&guest, one, "ONE!");
    let order = |desk: &mut Desk| -> Vec<CellId> {
        desk.document().cells().iter().map(|cell| cell.id).collect()
    };
    assert!(with(&guest, move |desk| desk
        .move_to(&[two], Landing::Row(Some(one)))));
    assert!(with(&guest, move |desk| desk.remove(&[one])));
    until(&host, move |desk| (order(desk) == [two]).then_some(()));

    let undo = || with(&guest, |desk| desk.undo());
    assert_eq!(undo(), Some(Undone::Blocks));
    until(&host, move |desk| (order(desk) == [two, one]).then_some(()));
    assert_eq!(undo(), Some(Undone::Blocks));
    until(&host, move |desk| (order(desk) == [one, two]).then_some(()));
    assert_eq!(undo(), Some(Undone::Text(one)));
    sees(&host, one, "ONE");
    assert_eq!(undo(), None);
    block_on(server.cancel()).unwrap();
}

#[test]
fn python_runs_on_what_queries_left() {
    let (_dir, db) = database(10);
    let (addr, server) = serve(db);
    let (document, ids) = notebook([
        sql(
            "rates",
            "select time, value[1] as x from adcs.rate order by time",
        ),
        python("plot(rates.time, rates.x)\n"),
    ]);
    let [rates, plot] = ids[..] else { panic!() };
    let host = create(addr, document);
    let guest = open(addr);
    let drawn = |guest: &Guest, count: usize| {
        until(guest, move |desk| match desk.answer(plot) {
            Answer::Python(outcome) => {
                let ran = outcome.ran?;
                assert_eq!(ran.errors, [""; 0]);
                (ran.charts[0].plots[0].count == count).then_some(())
            }
            _ => None,
        });
    };
    drawn(&guest, 10);
    // The guest never had the rows: it reads them for the Python cell to run on.
    with(&guest, move |desk| {
        desk.replace(plot, "plot(", "x: i32 = 1\nplot(").unwrap();
        desk.run(plot);
    });
    settle(&guest);
    drawn(&guest, 10);
    assert!(!with(&guest, move |desk| desk.is_outdated(plot)));
    // A query's new rows go through Python too.
    with(&guest, move |desk| {
        desk.replace(rates, "order by time", "order by time limit 4")
            .unwrap();
        desk.run(rates);
    });
    settle(&guest);
    drawn(&guest, 4);
    drawn(&host, 4);

    // What the compiler says is there for whoever wrote it.
    with(&guest, move |desk| {
        desk.replace(plot, "rates.x", "rates.nope").unwrap();
        desk.run(plot);
    });
    settle(&guest);
    let errors = with(&guest, move |desk| {
        desk.checked(plot).unwrap().errors.clone()
    });
    assert!(errors[0].message.contains("nope"), "{errors:?}");
    assert_eq!(errors[0].line, 2);
    let ran = with(&guest, move |desk| match desk.answer(plot) {
        Answer::Python(outcome) => outcome.ran.is_some(),
        _ => true,
    });
    assert!(!ran, "the old plot is not what this leaves");
    // With an error in what it defines nothing runs, and what is there is of the old code.
    with(&guest, move |desk| {
        desk.replace(plot, "x: i32 = 1", "x = 1").unwrap();
        desk.run(plot);
    });
    settle(&guest);
    assert!(with(&guest, move |desk| desk.is_outdated(plot)));
    block_on(server.cancel()).unwrap();
}

#[test]
fn a_new_query_runs_in_the_time_range_of_the_telemetry() {
    let (_dir, db) = database(100);
    let (addr, server) = serve(db);
    let (mut document, _) = notebook([markdown("hello")]);
    let range = Some("last 10s".to_string());
    document.apply(crate::document::Edit::SetRange { range });
    let host = create(addr, document);
    let guest = open(addr);
    let add = |name: &'static str| {
        let text = "select count(*) from adcs.rate where time between $start and $end";
        with(&guest, move |desk| desk.add(None, false, sql(name, text)))
    };
    let id = add("recent").unwrap();
    settle(&guest);
    // The telemetry ended long before the notebook's own messages were written.
    assert_eq!(column(&host, id, |_| true), ["11"]);
    assert!(add("recent").unwrap_err().contains("already"));
    assert!(add("not a name").is_err());

    let wrong = with(&guest, |desk| {
        desk.add(None, false, sql("wrong", "select nope"))
    });
    let wrong = wrong.unwrap();
    let why = until(&host, move |desk| match desk.answer(wrong) {
        Answer::Failed(why) => Some(why),
        _ => None,
    });
    assert!(why.contains("nope"), "{why}");
    block_on(server.cancel()).unwrap();
}

#[test]
fn a_notebook_that_is_not_there_is_not_opened() {
    let (_dir, db) = database(1);
    let (addr, server) = serve(db);
    let missing = |name| match block_on(Guest::open(addr, name, Visitor::agent(None))) {
        Ok(_) => panic!("it opened"),
        Err(why) => why,
    };
    assert!(missing("other").contains("There are none"));
    let _host = create(addr, notebook([markdown("hello")]).0);
    assert!(missing("other").contains("There are: test."));
    let again = Guest::create(addr, "test", Visitor::agent(None), Document::default());
    assert!(block_on(again).is_err());
    block_on(server.cancel()).unwrap();
}

#[test]
fn an_agent_has_the_name_it_was_given() {
    let (_dir, db) = database(3);
    let (addr, server) = serve(db);
    assert_eq!(block_on(names(addr)), Ok(Vec::new()));
    let (document, ids) = notebook([sql("rates", "select time from adcs.rate")]);
    let rates = ids[0];
    let host = create(addr, document);
    assert_eq!(block_on(names(addr)), Ok(vec!["test".into()]));
    let agent = || {
        let who = Visitor::agent(Some("Claude Code".into()));
        block_on(Guest::open(addr, "test", who)).unwrap()
    };
    let called = |guest: &Guest, names: &'static [&'static str]| {
        until(guest, move |desk| {
            let people = desk.peer().company.people().iter();
            let there: Vec<_> = people.map(|p| desk.peer().name_of(p.me)).collect();
            (there == names).then_some(())
        });
    };
    let first = agent();
    called(&host, &["Claude Code (agent)"]);
    let second = agent();
    called(&host, &["Claude Code (agent)", "Claude Code 2 (agent)"]);
    let own = until(&second, |desk| {
        let name = desk.peer().name_of(desk.peer().company.me());
        name.contains('2').then_some(name)
    });
    assert_eq!(own, "Claude Code 2 (agent)");

    // What it ran still says so once it is gone.
    with(&first, move |desk| desk.run(rates));
    settle(&first);
    block_on(first.leave());
    block_on(second.leave());
    called(&host, &[]);
    let late = open(addr);
    let by = with(&late, move |desk| {
        let by = desk.peer().shelf.latest(rates).unwrap().by;
        (desk.peer().name_of(by), desk.status(rates))
    });
    assert_eq!(by, ("Claude Code (agent)".into(), Status::Rows(3, false)));
    block_on(server.cancel()).unwrap();
}
