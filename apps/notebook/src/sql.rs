//! Runs SQL on a metor-db.
//!
//! A query goes to the server when there is one. The copy a session mirrors holds only what
//! was streamed or looked at, so the same query on it could silently miss rows.

use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
use arrow::ipc::reader::StreamReader;
use arrow::util::display::{ArrayFormatter, FormatOptions};
use metor_db::DB;
use metor_proto_stellar::Client;
use metor_proto_wkt::SQLQuery;
use stellarator::struc_con::{self, Joinable};

/// The most rows a result keeps.
pub const MAX_ROWS: usize = 200_000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a query has no rows.
#[derive(Debug)]
pub enum Failure {
    /// The database refused it, and would again.
    Refused(String),
    /// The database couldn't be asked, which says nothing of the query.
    Unreached(String),
}

impl From<Failure> for String {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Refused(why) | Failure::Unreached(why) => why,
        }
    }
}

impl From<metor_proto_stellar::Error> for Failure {
    fn from(err: metor_proto_stellar::Error) -> Self {
        match err {
            metor_proto_stellar::Error::Response(err) => Self::Refused(err.to_string()),
            err => Self::Unreached(err.to_string()),
        }
    }
}

/// The database a notebook's queries run on.
#[derive(Clone)]
pub enum Source {
    /// A metor-db server.
    Remote(SocketAddr),
    /// A database in this process.
    Local(Arc<DB>),
}

/// What a query returned.
#[derive(Clone, Debug, Default)]
pub struct Rows {
    pub batches: Vec<RecordBatch>,
    pub count: usize,
    /// Whether there were more than [`MAX_ROWS`].
    pub truncated: bool,
}

impl Rows {
    /// The columns, or `None` for an empty result: the server sends its schema with its rows.
    pub fn schema(&self) -> Option<SchemaRef> {
        self.batches.first().map(RecordBatch::schema)
    }

    /// Adds `batch`. Returns whether there is room for more.
    fn push(&mut self, batch: RecordBatch) -> bool {
        let room = MAX_ROWS - self.count;
        self.truncated |= batch.num_rows() > room;
        let batch = batch.slice(0, batch.num_rows().min(room));
        self.count += batch.num_rows();
        if batch.num_rows() > 0 {
            self.batches.push(batch);
        }
        !self.truncated
    }

    /// The text of one cell.
    pub fn text(&self, mut row: usize, column: usize) -> String {
        for batch in &self.batches {
            if row < batch.num_rows() {
                let options = FormatOptions::default().with_null("null");
                return match ArrayFormatter::try_new(batch.column(column), &options) {
                    Ok(formatter) => formatter.value(row).to_string(),
                    Err(err) => err.to_string(),
                };
            }
            row -= batch.num_rows();
        }
        String::new()
    }
}

impl Source {
    /// Runs `query` on a thread of its own. Dropping the future stops waiting for it.
    pub async fn run(self, query: String) -> Result<Rows, Failure> {
        let stopped = |why: String| Failure::Unreached(why);
        match self {
            Self::Remote(addr) => struc_con::stellar(move || remote(addr, query))
                .join()
                .await
                .map_err(|err| stopped(err.to_string()))?
                .unwrap_or_else(|| Err(stopped("the query was cancelled".into()))),
            #[cfg(target_family = "wasm")]
            Self::Local(_) => Err(stopped("There is no server to run queries on.".into())),
            #[cfg(not(target_family = "wasm"))]
            Self::Local(db) => struc_con::tokio(move |_| local(db, query))
                .join()
                .await
                .map_err(|err| stopped(err.to_string()))?
                .map_err(Failure::Refused),
        }
    }
}

async fn remote(addr: SocketAddr, query: String) -> Result<Rows, Failure> {
    let connect = async { Client::connect(addr).await.map_err(|err| err.to_string()) };
    let timeout = async {
        stellarator::sleep(CONNECT_TIMEOUT).await;
        Err("no answer".to_string())
    };
    let mut client = futures_lite::future::or(connect, timeout)
        .await
        .map_err(|err| Failure::Unreached(format!("connecting to {addr}: {err}")))?;
    let unread = |err: arrow::error::ArrowError| Failure::Refused(err.to_string());
    let mut stream = client.stream(&SQLQuery(query)).await?;
    let mut rows = Rows::default();
    while let Some(bytes) = stream.next().await?.batch {
        let reader = StreamReader::try_new(Cursor::new(&bytes[..]), None).map_err(unread)?;
        for batch in reader {
            if !rows.push(batch.map_err(unread)?) {
                return Ok(rows);
            }
        }
    }
    Ok(rows)
}

#[cfg(not(target_family = "wasm"))]
async fn local(db: Arc<DB>, query: String) -> Result<Rows, String> {
    let run = async {
        // One more than is kept, to know whether there were more.
        let frame = db.sql(&query).await?.limit(0, Some(MAX_ROWS + 1))?;
        frame.collect().await
    };
    let mut rows = Rows::default();
    for batch in run.await.map_err(|err| err.to_string())? {
        if !rows.push(batch) {
            break;
        }
    }
    Ok(rows)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use metor_db::ComponentSchema;
    use metor_db::manifest::SpanSource;
    use metor_proto::types::{ComponentId, PrimType, Timestamp};
    use metor_proto_wkt::ComponentMetadata;

    /// A database holding `adcs.rate`, `count` samples of `[i, -i]`, one a second.
    pub(crate) fn database(count: i64) -> (tempfile::TempDir, Arc<DB>) {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(DB::create(dir.path().join("db")).unwrap());
        let id = ComponentId::new("adcs.rate");
        db.insert_component(id, ComponentSchema::new(PrimType::F64, &[2usize][..]))
            .unwrap();
        db.set_component_metadata(ComponentMetadata {
            component_id: id,
            name: "adcs.rate".into(),
            metadata: Default::default(),
        })
        .unwrap();
        let samples: Vec<(Timestamp, Vec<u8>)> = (0..count)
            .map(|i| {
                let value = [i as f64, -(i as f64)];
                let bytes = value.iter().flat_map(|v| v.to_le_bytes()).collect();
                (Timestamp(i * 1_000_000), bytes)
            })
            .collect();
        let component = db.with_state(|s| s.get_component(id).cloned()).unwrap();
        component
            .time_series
            .install_samples(
                16,
                samples.iter().map(|(t, b)| (*t, &b[..])),
                SpanSource::LocalIngest,
            )
            .unwrap();
        (dir, db)
    }

    /// Serves `db` until the returned thread is cancelled.
    pub(crate) fn serve(db: Arc<DB>) -> (SocketAddr, struc_con::Thread<Option<()>>) {
        let any = "127.0.0.1:0".parse::<SocketAddr>().unwrap();
        let listener = stellarator::net::TcpListener::bind(any).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = metor_db::Server { listener, db };
        let run = move || async move {
            let _ = server.run().await;
        };
        (addr, struc_con::stellar(run))
    }

    #[test]
    fn a_local_query_returns_its_rows() {
        let (_dir, db) = database(10);
        let query = "select time, value from adcs.rate order by time desc limit 3";
        let rows = futures_lite::future::block_on(Source::Local(db).run(query.into())).unwrap();
        assert_eq!(rows.count, 3);
        assert_eq!(rows.text(0, 1), "[9.0, -9.0]");
        assert_eq!(rows.text(2, 1), "[7.0, -7.0]");
    }

    #[test]
    fn a_remote_query_matches_a_local_one() {
        let (_dir, db) = database(10);
        let (addr, server) = serve(db.clone());
        let query = "select * from adcs.rate order by time";
        let run = |source: Source, query: &str| {
            futures_lite::future::block_on(source.run(query.to_string()))
        };
        let there = run(Source::Remote(addr), query).unwrap();
        let here = run(Source::Local(db), query).unwrap();
        assert_eq!(there.count, 10);
        assert_eq!(there.batches, here.batches);

        let error = run(Source::Remote(addr), "select nope").unwrap_err();
        assert!(
            matches!(&error, Failure::Refused(why) if why.contains("nope")),
            "{error:?}"
        );
        assert_eq!(
            run(Source::Remote(addr), "select 1 where false")
                .unwrap()
                .count,
            0
        );
        futures_lite::future::block_on(server.cancel()).unwrap();
    }

    #[test]
    fn a_long_result_is_cut() {
        let (_dir, db) = database(1);
        let query = format!("select * from generate_series(1, {})", MAX_ROWS + 5);
        let rows = futures_lite::future::block_on(Source::Local(db).run(query)).unwrap();
        assert!(rows.truncated);
        assert_eq!(rows.count, MAX_ROWS);
    }

    #[test]
    fn a_server_that_is_not_there_says_nothing_of_the_query() {
        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = nobody.local_addr().unwrap();
        drop(nobody);
        let run = Source::Remote(addr).run("select 1".into());
        let error = futures_lite::future::block_on(run).unwrap_err();
        assert!(matches!(error, Failure::Unreached(_)), "{error:?}");
    }
}
