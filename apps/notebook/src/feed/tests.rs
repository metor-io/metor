use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use futures_lite::future::block_on;
use metor_db::{AtomicTimestampExt, DB};
use stellarator::struc_con::Joinable;

use super::*;
use crate::sql::tests::{database, serve};

const LOG: PacketId = [7; 8];

struct Reader {
    feed: Feed,
    heard: Receiver<Heard>,
    records: Vec<Vec<u8>>,
    gone: usize,
    caught: usize,
    lost: usize,
}

impl Reader {
    fn new(addr: SocketAddr, hello: &str) -> Self {
        let (feed, heard) = Feed::new(addr);
        feed.follow(LOG, vec![hello.into()]);
        Self::of(feed, heard)
    }

    fn listening(addr: SocketAddr) -> Self {
        let (feed, heard) = Feed::new(addr);
        feed.listen(LOG);
        Self::of(feed, heard)
    }

    fn of(feed: Feed, heard: Receiver<Heard>) -> Self {
        Self {
            feed,
            heard,
            records: Vec::new(),
            gone: 0,
            caught: 0,
            lost: 0,
        }
    }

    fn next(&self) -> Heard {
        let late = async {
            stellarator_free_timer(Duration::from_secs(8)).await;
            panic!("nothing was heard; had {} records", self.records.len())
        };
        block_on(or(async { self.heard.recv().await.unwrap() }, late))
    }

    fn hear(&mut self) {
        match self.next() {
            Heard::Gone(_) => {
                self.gone += 1;
                self.records.clear();
            }
            Heard::Caught(_, records) => {
                self.caught += 1;
                self.records.extend(records.into_iter().map(|r| r.body));
            }
            Heard::New(_, record) => self.records.push(record.body),
            Heard::Connected | Heard::Piece(..) | Heard::Fetched { .. } => {}
            Heard::Lost(err) => {
                println!("lost: {err}");
                self.lost += 1;
            }
        }
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        let began = Instant::now();
        while !done(self) {
            assert!(began.elapsed() < Duration::from_secs(20), "it never came");
            self.hear();
        }
    }
}

/// A timer that needs no executor.
async fn stellarator_free_timer(after: Duration) {
    let (tell, told) = async_channel::bounded::<()>(1);
    std::thread::spawn(move || {
        std::thread::sleep(after);
        drop(tell);
    });
    let _ = told.recv().await;
}

fn newest(db: &Arc<DB>) -> i64 {
    db.last_updated.latest().0
}

#[test]
fn everyone_hears_the_same_in_the_same_order() {
    let (_dir, db) = database(10);
    db.last_updated.update_max(Timestamp(9_000_000));
    let before = newest(&db);
    let (addr, server) = serve(db.clone());
    let writers = 6;
    let each = 200;
    let handles: Vec<_> = (0..writers)
        .map(|who| {
            std::thread::spawn(move || {
                // They come at different times, while others write.
                std::thread::sleep(Duration::from_millis(who * 15));
                let mut reader = Reader::new(addr, &format!("{who} hello"));
                reader.until(|reader| reader.caught == 1);
                for n in 0..each {
                    reader.feed.push(LOG, format!("{who} {n}").into_bytes());
                    if n % 20 == 0 {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                let all = writers as usize * (each + 1);
                reader.until(|reader| reader.records.len() == all);
                reader.records
            })
        })
        .collect();
    let all: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(all.iter().all(|records| records == &all[0]));
    for who in 0..writers {
        let prefix = format!("{who} ");
        let own = all[0].iter().map(|r| String::from_utf8_lossy(r));
        let own: Vec<_> = own.filter(|r| r.starts_with(&prefix)).collect();
        let sent = std::iter::once("hello".to_string()).chain((0..each).map(|n| n.to_string()));
        assert!(own.iter().map(|r| r[2..].to_string()).eq(sent));
    }
    assert_eq!(newest(&db), before, "the database's time moved");
    block_on(server.cancel()).unwrap();
}

#[test]
fn an_entry_can_be_larger_than_a_message() {
    let (_dir, db) = database(1);
    let (addr, server) = serve(db);
    let mut a = Reader::new(addr, "a");
    let mut b = Reader::new(addr, "b");
    a.until(|a| a.caught == 1);
    b.until(|b| b.caught == 1);
    let large: Vec<u8> = (0..5 << 20).map(|n: u32| (n / 7) as u8).collect();
    a.feed.push(LOG, large.clone());
    b.feed.push(LOG, b"between".to_vec());
    a.feed.push(LOG, b"end".to_vec());
    for reader in [&mut a, &mut b] {
        reader.until(|r| r.records.len() == 5);
        assert!(reader.records.contains(&large));
    }
    assert_eq!(a.records, b.records);
    let mut late = Reader::new(addr, "late");
    late.until(|r| r.records.len() == 6);
    assert_eq!(late.records[..5], a.records);
    block_on(server.cancel()).unwrap();
}

/// Passes connections on to a server, until they are cut.
struct Proxy {
    addr: SocketAddr,
    to: Arc<Mutex<SocketAddr>>,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Proxy {
    fn new(to: SocketAddr) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = Self {
            addr: listener.local_addr().unwrap(),
            to: Arc::new(Mutex::new(to)),
            open: Arc::default(),
        };
        let (to, open) = (proxy.to.clone(), proxy.open.clone());
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let server = TcpStream::connect(*to.lock().unwrap()).unwrap();
                for (from, into) in [(&client, &server), (&server, &client)] {
                    let mut from = from.try_clone().unwrap();
                    let mut into = into.try_clone().unwrap();
                    std::thread::spawn(move || std::io::copy(&mut from, &mut into));
                }
                open.lock().unwrap().extend([client, server]);
            }
        });
        proxy
    }

    fn cut(&self, to: SocketAddr) {
        *self.to.lock().unwrap() = to;
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[test]
fn a_log_goes_on_when_the_connection_comes_back() {
    let (_dir, db) = database(1);
    let (addr, server) = serve(db);
    let proxy = Proxy::new(addr);
    let mut a = Reader::new(proxy.addr, "a");
    let mut b = Reader::new(addr, "b");
    a.until(|r| r.records.len() == 2);
    b.until(|r| r.records.len() == 2);
    for times in 1..4 {
        proxy.cut(addr);
        b.feed.push(LOG, b"meanwhile".to_vec());
        a.until(|r| r.caught == times + 1);
        a.feed.push(LOG, b"more".to_vec());
        for reader in [&mut a, &mut b] {
            // With another hello.
            reader.until(|r| r.records.len() == 2 + 3 * times);
        }
        assert_eq!(a.records, b.records);
    }
    assert_eq!(a.gone, 0);

    // Another database at the same address has none of it.
    let (_dir, db) = database(1);
    let (other, other_server) = serve(db);
    proxy.cut(other);
    a.until(|r| r.gone == 1 && r.caught == 5);
    assert_eq!(a.records, [b"a"]);
    block_on(server.cancel()).unwrap();
    block_on(other_server.cancel()).unwrap();
}

#[test]
fn a_log_can_be_left_and_followed_again() {
    let (_dir, db) = database(1);
    let (addr, server) = serve(db);
    let mut a = Reader::new(addr, "a");
    a.until(|r| r.caught == 1);
    let other = [9; 8];
    a.feed.leave(LOG);
    a.feed.follow(LOG, vec![b"again".to_vec()]);
    a.feed
        .follow(other, vec![b"start".to_vec(), b"join".to_vec()]);
    a.records.clear();
    let mut whole = (Vec::new(), Vec::new());
    while whole.0.len() < 2 || whole.1.len() < 2 {
        let (log, records) = match a.next() {
            Heard::Caught(log, records) => (log, records),
            Heard::New(log, record) => (log, vec![record]),
            _ => continue,
        };
        let to = if log == LOG {
            &mut whole.0
        } else {
            &mut whole.1
        };
        to.extend(records.into_iter().map(|r| r.body));
    }
    assert_eq!(whole.0, [b"a".to_vec(), b"again".to_vec()]);
    assert_eq!(whole.1, [b"start".to_vec(), b"join".to_vec()]);
    block_on(server.cancel()).unwrap();
}

#[test]
fn a_listener_hears_only_what_is_new() {
    let (_dir, db) = database(10);
    let (addr, _server) = serve(db.clone());
    let mut old = Reader::listening(addr);
    old.feed.push(LOG, b"old".to_vec());
    old.until(|reader| reader.caught == 1);
    old.feed.push(LOG, b"older".to_vec());
    old.until(|reader| reader.records.len() == 1);

    let mut new = Reader::listening(addr);
    new.feed.push(LOG, b"hello".to_vec());
    new.until(|reader| reader.caught == 1);
    old.until(|reader| reader.records.len() == 2);
    old.feed.push(LOG, b"answer".to_vec());
    new.until(|reader| reader.records.len() == 1);
    assert_eq!(new.records, [b"answer"]);
}

#[test]
fn what_a_listened_log_refuses_stops_nothing_else() {
    let (_dir, db) = database(10);
    let (addr, _server) = serve(db.clone());
    let live: PacketId = [8; 8];
    let mut reader = Reader::new(addr, "hello");
    reader.until(|reader| reader.caught == 1);
    reader.feed.listen(live);
    reader.feed.push(live, vec![0]);
    reader.until(|reader| reader.caught == 2);

    // It asks for everything and reads none of it.
    let mut hangs = TcpStream::connect(addr).unwrap();
    std::io::Write::write_all(
        &mut hangs,
        &(&SyncMsgs::default()).with_request_id(SYNC).inner,
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let pushed = 200;
    for _ in 0..pushed {
        reader.feed.push(live, vec![1; PART / 2]);
    }
    for number in 0..5 {
        reader.feed.push(LOG, vec![2, number]);
    }
    reader.until(|reader| reader.records.contains(&vec![2, 4]));
    let heard = reader.records.iter().filter(|r| r[0] == 1).count();
    assert!(heard < pushed, "nothing was refused");
    assert_eq!(reader.lost, 0);
}

#[test]
fn a_piece_is_found_by_its_time() {
    const PIECES: PacketId = [6; 8];
    const EACH: usize = 40;
    let (_dir, db) = database(10);
    let (addr, _server) = serve(db);
    let mut people: Vec<Reader> = (0..2).map(|n| Reader::new(addr, &n.to_string())).collect();
    for reader in &mut people {
        reader.until(|reader| reader.caught == 1);
        reader.feed.gather(PIECES);
    }
    // Both write at once, some of it large.
    let body = |who: usize, n: usize| {
        let mut body = vec![who as u8; if n.is_multiple_of(5) { PART } else { 10 }];
        body[1] = n as u8;
        body
    };
    for n in 0..EACH {
        for (who, reader) in people.iter().enumerate() {
            reader.feed.put(PIECES, i64::MIN, body(who, n));
        }
    }
    let mut at = HashMap::new();
    // Each hears its own, though not all of the other's: a log is heard from its last message.
    for (who, reader) in people.iter().enumerate() {
        while at
            .keys()
            .filter(|body: &&Vec<u8>| body[0] == who as u8)
            .count()
            < EACH
        {
            if let Heard::Piece(PIECES, Some(time), body) = reader.next() {
                at.insert(body, time);
            }
        }
    }

    // Someone who comes later reads just those they need.
    let mut late = Reader::new(addr, "late");
    late.until(|reader| reader.caught == 1);
    late.feed.gather(PIECES);
    let fetch = |log, at, around| {
        late.feed.fetch(log, at, around);
        loop {
            if let Heard::Fetched { pieces, .. } = late.next() {
                return pieces;
            }
        }
    };
    for (body, time) in &at {
        let has = |around| {
            fetch(PIECES, *time, around)
                .iter()
                .any(|(_, piece)| piece == body)
        };
        assert!(AROUND.into_iter().any(has), "it isn't near its time");
    }
    assert!(fetch(PIECES, 5, 0).is_empty());
    assert!(fetch([5; 8], 5, 0).is_empty(), "there is no such log");
}
