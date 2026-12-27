use proptest::prelude::*;

use super::*;
use crate::document::Landing;
use crate::log::{Entry, Log, Said};

fn cell(text: &str) -> Cell {
    Cell::new(Content::Markdown { text: text.into() })
}

fn sql(name: &str, text: &str) -> Cell {
    Cell::new(Content::Sql {
        name: name.into(),
        text: text.into(),
        refresh: None,
    })
}

fn document(cells: impl IntoIterator<Item = Cell>) -> Document {
    let mut document = Document::default();
    for cell in cells {
        let after = document.cells().last().map(|cell| cell.id);
        document.apply(Edit::Insert { after, cell });
    }
    document
}

/// The log, and someone who only reads it.
struct Host {
    log: Log,
    start: Document,
    batches: Vec<Batch>,
    reader: Live,
    people: u64,
}

impl Host {
    fn new(start: Document) -> Self {
        let mut log = Log::default();
        log.read(0, Entry::Start(start.clone()));
        Self {
            log,
            reader: Live::open(u16::MAX, start.clone(), []),
            start,
            batches: Vec::new(),
            people: 0,
        }
    }

    fn join(&mut self) -> Option<u16> {
        self.people += 1;
        let person = self.people;
        match self.log.read(person, Entry::Join { person })? {
            Said::Joined { replica, .. } => Some(replica),
            _ => None,
        }
    }

    /// Adds a batch from the connection of `replica`. Returns whether it counts.
    fn receive(&mut self, replica: u16, batch: Batch) -> bool {
        let writer = u64::from(replica - metor_text::FIRST_USER) + 1;
        let Some(Said::Batch(batch)) = self.log.read(writer, Entry::Batch(batch)) else {
            return false;
        };
        self.reader.receive(&batch);
        self.batches.push(batch);
        true
    }
}

/// People, and the network between each of them and the host.
struct Room {
    host: Host,
    people: Vec<Person>,
}

struct Person {
    live: Live,
    /// The last of its batches given to the network.
    sent: u32,
    up: VecDeque<Batch>,
    down: VecDeque<Batch>,
}

impl Room {
    fn new(start: Document, people: usize) -> Self {
        let mut room = Self {
            host: Host::new(start),
            people: Vec::new(),
        };
        (0..people).for_each(|_| room.join());
        room
    }

    fn join(&mut self) {
        let replica = self.host.join().unwrap();
        let log = self.host.batches.clone();
        self.people.push(Person {
            live: Live::open(replica, self.host.start.clone(), log),
            sent: 0,
            up: VecDeque::new(),
            down: VecDeque::new(),
        });
    }

    /// Gives what a person did to the network.
    fn send(&mut self, who: usize) {
        let person = &mut self.people[who];
        for batch in person.live.pending() {
            if batch.number > person.sent {
                person.sent = batch.number;
                // As it is on the wire.
                let bytes = postcard::to_allocvec(batch).unwrap();
                person.up.push_back(postcard::from_bytes(&bytes).unwrap());
            }
        }
    }

    /// The host takes a person's next batch.
    fn up(&mut self, who: usize) {
        self.send(who);
        let Some(batch) = self.people[who].up.pop_front() else {
            return;
        };
        let replica = self.people[who].live.replica();
        if self.host.receive(replica, batch.clone()) {
            for person in &mut self.people {
                person.down.push_back(batch.clone());
            }
        }
    }

    /// A person takes the host's next batch.
    fn down(&mut self, who: usize) -> News {
        let person = &mut self.people[who];
        let Some(batch) = person.down.pop_front() else {
            return News::default();
        };
        let before = person.live.document().clone();
        let mut shown: HashMap<CellId, String> = HashMap::new();
        for cell in before.cells().iter().chain(before.gone()) {
            shown.extend(cell.content.text().map(|text| (cell.id, text.to_string())));
        }
        let news = person.live.receive(&batch);
        if news == News::default() {
            assert_eq!(
                &before,
                person.live.document(),
                "a change nobody was told of"
            );
        }
        // The changes take an editor from the old text to the new one.
        for (id, changes) in &news.texts {
            let Some(text) = shown.get_mut(id) else {
                continue;
            };
            for change in changes {
                text.replace_range(change.range.clone(), &change.text);
            }
            assert_eq!(Some(&**text), person.live.text(*id).map(Doc::text));
        }
        news
    }

    /// A person's connection drops with all that was on its way, and comes back.
    fn reconnect(&mut self, who: usize) {
        let person = &mut self.people[who];
        person.up.clear();
        person.down = self.host.batches[person.live.seen()..]
            .iter()
            .cloned()
            .collect();
        person.sent = 0;
    }

    fn settle(&mut self) {
        for who in 0..self.people.len() {
            self.send(who);
            while !self.people[who].up.is_empty() {
                self.up(who);
            }
        }
        for who in 0..self.people.len() {
            while !self.people[who].down.is_empty() {
                self.down(who);
            }
        }
    }

    fn live(&mut self, who: usize) -> &mut Live {
        &mut self.people[who].live
    }

    fn texts(&self, who: usize) -> Vec<String> {
        let cells = self.people[who].live.document().cells().iter();
        cells
            .filter_map(|cell| cell.content.text().map(str::to_string))
            .collect()
    }

    /// Everyone has the same as the host.
    fn assert_same(&self) {
        let host = self.host.reader.document().clone();
        for person in &self.people {
            let live = &person.live;
            assert_eq!(live.document(), &host);
            assert_eq!(live.document().gone(), host.gone());
            assert_eq!(live.shown.commits, self.host.reader.shown.commits);
            assert_eq!(live.shown.movers, self.host.reader.shown.movers);
            assert_eq!(live.pending().count(), 0);
        }
        // Someone who comes now sees it too.
        let new = Live::open(u16::MAX, self.host.start.clone(), self.host.batches.clone());
        assert_eq!(new.document(), &host);
        for cell in host.cells() {
            for person in &self.people {
                assert_eq!(person.live.committed(cell.id), new.committed(cell.id));
            }
        }
    }
}

#[test]
fn a_block_can_move_while_someone_types_in_it() {
    let (a, b) = (cell("one"), cell("two"));
    let (first, second) = (a.id, b.id);
    let mut room = Room::new(document([a, b]), 2);
    room.live(0).edit([Edit::Move {
        id: first,
        after: Some(second),
    }]);
    room.live(1).type_in(first, &[(3..3, " more")], 0);
    room.settle();
    room.assert_same();
    assert_eq!(room.texts(0), ["two", "one more"]);
}

#[test]
fn a_removed_block_comes_back_with_what_was_typed_meanwhile() {
    let a = cell("one");
    let id = a.id;
    let mut room = Room::new(document([a.clone()]), 2);
    room.live(0).edit([Edit::Remove { id }]);
    room.live(1).type_in(id, &[(3..3, "!")], 0);
    room.settle();
    assert_eq!(room.texts(1), [""; 0]);
    // The one who was typing restores it.
    room.live(1).edit([Edit::Insert {
        after: None,
        cell: a,
    }]);
    room.settle();
    room.assert_same();
    assert_eq!(room.texts(0), ["one!"]);
}

#[test]
fn undo_leaves_what_others_did() {
    let cells = ["a", "b", "c", "d"].map(cell);
    let [a, b, c, d] = [0, 1, 2, 3].map(|ix: usize| cells[ix].id);
    let mut room = Room::new(document(cells), 2);
    // One moves two blocks, and someone else moves one of them on.
    let rows = room.live(0).document().moved(&[a, b], Landing::Row(None));
    let edits = room.live(0).document().arrange(&rows, &[]);
    room.live(0).edit(edits);
    room.settle();
    assert_eq!(room.texts(1), ["c", "d", "a", "b"]);
    room.live(1).edit([Edit::Move { id: a, after: None }]);
    room.live(1).edit([Edit::Remove { id: c }]);
    room.settle();
    assert_eq!(room.texts(0), ["a", "d", "b"]);
    assert!(room.live(1).undo());
    room.settle();
    assert_eq!(room.texts(0), ["a", "c", "d", "b"]);
    assert!(room.live(1).undo());
    assert!(!room.live(1).undo());
    assert!(room.live(1).redo());
    room.settle();
    room.assert_same();
    let _ = d;
}

#[test]
fn undoing_a_new_block_keeps_it_once_others_typed_in_it() {
    let new = cell("");
    let id = new.id;
    let mut room = Room::new(Document::default(), 2);
    room.live(0).edit([Edit::Insert {
        after: None,
        cell: new,
    }]);
    room.settle();
    room.live(1).type_in(id, &[(0..0, "mine")], 0);
    room.settle();
    assert!(!room.live(0).undo());
    assert_eq!(room.texts(0), ["mine"]);
}

#[test]
fn everyone_runs_the_text_that_was_committed() {
    let query = sql("a", "select 1");
    let id = query.id;
    let mut room = Room::new(document([query]), 2);
    room.live(0).type_in(id, &[(7..8, "2")], 0);
    room.live(0).commit(id);
    room.live(0).type_in(id, &[(8..8, " from")], 1000);
    room.send(0);
    while !room.people[0].up.is_empty() {
        room.up(0);
    }
    assert_eq!(room.down(1).committed, []);
    assert_eq!(room.down(1).committed, [id]);
    room.down(1);
    assert_eq!(room.texts(1), ["select 2 from"]);
    assert_eq!(room.live(1).committed(id).as_deref(), Some("select 2"));
}

#[test]
fn a_batch_is_taken_once_and_only_from_its_author() {
    let a = cell("one");
    let id = a.id;
    let mut room = Room::new(document([a]), 2);
    room.live(0).type_in(id, &[(0..0, "x")], 0);
    let batch = room.live(0).pending().next().unwrap().clone();
    let author = batch.replica;
    assert!(!room.host.receive(author + 1, batch.clone()));
    let mut forged = batch.clone();
    forged.replica += 1;
    assert!(!room.host.receive(author + 1, forged));
    assert!(room.host.receive(author, batch.clone()));
    assert!(!room.host.receive(author, batch));
}

#[test]
fn unsent_changes_go_on_in_a_new_session() {
    let cells = [cell("intro"), sql("rates", "select a"), cell("end")];
    let [intro, rates, end] = [0, 1, 2].map(|ix: usize| cells[ix].id);
    let mut room = Room::new(document(cells), 1);
    room.live(0).type_in(intro, &[(5..5, "!")], 0);
    room.settle();
    // These never reach the host.
    let new = cell("");
    let added = new.id;
    let live = room.live(0);
    live.type_in(intro, &[(0..0, "my ")], 0);
    live.type_in(rates, &[(8..8, ", b")], 0);
    live.commit(rates);
    live.edit([Edit::Insert {
        after: Some(intro),
        cell: new,
    }]);
    live.type_in(added, &[(0..0, "added")], 0);
    live.edit([Edit::Remove { id: end }]);
    let old = room.people.remove(0).live;

    // Meanwhile someone changed the query, in the file as it was read again.
    let again = document([cell("intro!"), sql("rates", "select a from t"), cell("end")]);
    let query = again.cells()[1].id;
    let mut room = Room::new(again.clone(), 2);
    room.live(0).carry(&old, 0);
    room.settle();
    room.assert_same();
    assert_eq!(room.texts(1), ["my intro!", "added", "select a from t, b"]);
    assert_eq!(
        room.live(1).committed(query).as_deref(),
        Some("select a from t, b")
    );

    // A block that changed meanwhile isn't removed.
    let changed = document([cell("intro!"), sql("rates", "select a"), cell("the end")]);
    let mut room = Room::new(changed, 1);
    room.live(0).carry(&old, 0);
    assert_eq!(
        room.texts(0),
        ["my intro!", "added", "select a, b", "the end"]
    );
}

#[test]
fn what_the_host_took_before_the_connection_dropped_is_not_made_twice() {
    let a = cell("one");
    let id = a.id;
    let mut room = Room::new(document([a]), 1);
    let live = room.live(0);
    live.type_in(id, &[(3..3, " two")], 0);
    live.edit([Edit::Insert {
        after: Some(id),
        cell: cell("new"),
    }]);
    room.send(0);
    room.up(0);
    room.up(0);
    // The answers are lost, and there is more typing.
    room.live(0).type_in(id, &[(7..7, " three")], 1000);
    let old = room.people.remove(0).live;
    let read = document([cell("one two"), cell("new")]);
    let mut room = Room::new(read, 1);
    room.live(0).carry(&old, 0);
    assert_eq!(room.texts(0), ["one two three", "new"]);
}

#[derive(Clone, Debug)]
enum Step {
    Insert {
        at: f64,
        text: String,
    },
    Remove {
        at: f64,
    },
    /// Moves up to three blocks, as a drag does.
    Drag {
        from: f64,
        count: usize,
        to: f64,
        beside: bool,
    },
    Name {
        at: f64,
        name: String,
    },
    Type {
        at: f64,
        from: f64,
        len: usize,
        text: String,
    },
    /// Types in two blocks as one change.
    Both {
        text: String,
    },
    Commit {
        at: f64,
    },
    Undo,
    Redo,
    UndoTyping {
        at: f64,
    },
    RedoTyping {
        at: f64,
    },
    Up,
    Down,
    Reconnect,
    Join,
}

fn step() -> impl Strategy<Value = Step> {
    let at = || 0.0..1.0f64;
    let text = || "[a-c é]{0,3}";
    prop_oneof![
        2 => (at(), text()).prop_map(|(at, text)| Step::Insert { at, text }),
        2 => at().prop_map(|at| Step::Remove { at }),
        3 => (at(), 1..4usize, at(), any::<bool>())
            .prop_map(|(from, count, to, beside)| Step::Drag { from, count, to, beside }),
        1 => (at(), "[a-c]").prop_map(|(at, name)| Step::Name { at, name }),
        6 => (at(), at(), 0..3usize, text())
            .prop_map(|(at, from, len, text)| Step::Type { at, from, len, text }),
        1 => text().prop_map(|text| Step::Both { text }),
        2 => at().prop_map(|at| Step::Commit { at }),
        2 => Just(Step::Undo),
        1 => Just(Step::Redo),
        1 => at().prop_map(|at| Step::UndoTyping { at }),
        1 => at().prop_map(|at| Step::RedoTyping { at }),
        8 => Just(Step::Up),
        8 => Just(Step::Down),
        1 => Just(Step::Reconnect),
        1 => Just(Step::Join),
    ]
}

fn pick<T: Copy>(all: &[T], at: f64) -> Option<T> {
    all.get((at * all.len() as f64) as usize).copied()
}

fn boundary(text: &str, at: usize) -> usize {
    (0..=at.min(text.len()))
        .rev()
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(0)
}

impl Room {
    fn step(&mut self, who: usize, step: Step, now: u64) {
        let live = &mut self.people[who].live;
        let ids: Vec<CellId> = live.document().cells().iter().map(|cell| cell.id).collect();
        match step {
            Step::Insert { at, text } => live.edit([Edit::Insert {
                after: pick(&ids, at),
                cell: sql("q", &text),
            }]),
            Step::Remove { at } => live.edit(pick(&ids, at).map(|id| Edit::Remove { id })),
            Step::Drag {
                from,
                count,
                to,
                beside,
            } => {
                let first = (from * ids.len() as f64) as usize;
                let moved: Vec<_> = ids.iter().copied().skip(first).take(count).collect();
                let rows = live.document().layout();
                let row = (to * rows.len() as f64) as usize;
                let row = rows.get(row).map(|row| row[0]);
                let to = match row {
                    Some(row) if beside => Landing::Beside { row, before: None },
                    row => Landing::Row(row),
                };
                let rows = live.document().moved(&moved, to);
                let edits = live.document().arrange(&rows, &[]);
                live.edit(edits);
            }
            Step::Name { at, name } => {
                live.edit(pick(&ids, at).map(|id| Edit::SetName { id, name }));
            }
            Step::Type {
                at,
                from,
                len,
                text,
            } => {
                let Some(id) = pick(&ids, at) else { return };
                let old = live.text(id).unwrap().text().to_string();
                let start = boundary(&old, (from * (old.len() + 1) as f64) as usize);
                let end = boundary(&old, start + len).max(start);
                live.type_in(id, &[(start..end, &text)], now);
            }
            Step::Both { text } => live.together(|live| {
                for id in ids.iter().take(2) {
                    live.type_in(*id, &[(0..0, &text)], now);
                }
            }),
            Step::Commit { at } => {
                if let Some(id) = pick(&ids, at) {
                    live.commit(id);
                }
            }
            Step::Undo => drop(live.undo()),
            Step::Redo => drop(live.redo()),
            Step::UndoTyping { at } => {
                if let Some(id) = pick(&ids, at) {
                    live.undo_typing(id);
                }
            }
            Step::RedoTyping { at } => {
                if let Some(id) = pick(&ids, at) {
                    live.redo_typing(id);
                }
            }
            Step::Up => self.up(who),
            Step::Down => drop(self.down(who)),
            Step::Reconnect => self.reconnect(who),
            Step::Join if self.people.len() < 5 => self.join(),
            Step::Join => {}
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3_000))]

    /// Whatever several people do, and however slowly and often their connections carry it,
    /// they end up with the same notebook.
    #[test]
    fn everyone_ends_up_with_the_same(
        people in 2..4usize,
        cells in 0..4usize,
        steps in prop::collection::vec((0..5usize, step(), 0..500u64), 0..60),
    ) {
        let start = document((0..cells).map(|ix| sql(&format!("q{ix}"), "ab")));
        let mut room = Room::new(start, people);
        let mut now = 0;
        for (who, step, wait) in steps {
            now += wait;
            let who = who % room.people.len();
            room.step(who, step, now);
        }
        room.settle();
        room.assert_same();
    }

    /// Going on in a new session that nobody else changed gives just what was on screen.
    #[test]
    fn a_new_session_shows_what_was_on_screen(
        steps in prop::collection::vec((step(), 0..500u64), 0..25),
    ) {
        let start = document([sql("a", "one"), sql("b", "two"), sql("c", "three")]);
        let mut room = Room::new(start, 1);
        for (step, wait) in steps {
            if !matches!(step, Step::Join | Step::Reconnect) {
                room.step(0, step, wait);
            }
        }
        let old = room.people.remove(0).live;
        // The host may have more than was heard of, so it stops where this person is.
        let mut host = Host::new(room.host.start.clone());
        (0..room.host.people).for_each(|_| assert!(host.join().is_some()));
        for batch in &room.host.batches[..old.seen()] {
            prop_assert!(host.receive(batch.replica, batch.clone()));
        }
        let read = crate::file::read(&crate::file::write(host.reader.document())).unwrap();
        let unchanged = read == with_new_ids(host.reader.document(), &read);
        prop_assume!(unchanged);
        let mut room = Room::new(read, 1);
        room.live(0).carry(&old, 0);
        let shown = |live: &Live| {
            let cells = live.document().cells().iter();
            cells.map(|cell| (cell.beside, cell.content.clone())).collect::<Vec<_>>()
        };
        prop_assert_eq!(shown(room.live(0)), shown(&old));
    }
}

/// `document` with the ids `of` has.
fn with_new_ids(document: &Document, of: &Document) -> Document {
    let ids = of.cells().iter().map(|cell| cell.id);
    let cells = document.cells().iter().cloned();
    self::document(cells.zip(ids).map(|(cell, id)| Cell { id, ..cell }))
}
