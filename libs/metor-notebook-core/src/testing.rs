//! A database to try things on.

use std::net::SocketAddr;
use std::sync::Arc;

use metor_db::manifest::SpanSource;
use metor_db::{ComponentSchema, DB};
use metor_proto::types::{ComponentId, PrimType, Timestamp};
use metor_proto_wkt::ComponentMetadata;
use stellarator::struc_con;

/// A database holding `adcs.rate`, `count` samples of `[i, -i]`, one a second.
pub fn database(count: i64) -> (tempfile::TempDir, Arc<DB>) {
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
pub fn serve(db: Arc<DB>) -> (SocketAddr, struc_con::Thread<Option<()>>) {
    let any = "127.0.0.1:0".parse::<SocketAddr>().unwrap();
    let listener = stellarator::net::TcpListener::bind(any).unwrap();
    let addr = listener.local_addr().unwrap();
    let server = metor_db::Server { listener, db };
    let run = move || async move {
        let _ = server.run().await;
    };
    (addr, struc_con::stellar(run))
}
