//! Serves a synthetic db for profiling a panel: many components, most of them
//! slow, at rates that don't depend on the machine.
//!
//! `cargo run --release -p metor-db --example load_server -- [ADDR] [COMPONENTS] [HOT]`
//!
//! Components are `f64`s named `load.t<table>.f<field>`, sixteen to a table.
//! The first `HOT` components tick at 100 Hz and the rest at 1 Hz, a slice of
//! them each cycle so the load is even.

use std::time::{Duration, Instant};

use metor_db::Server;
use metor_proto::{
    types::{PrimType, Timestamp},
    vtable::builder::{component, raw_field, raw_table, schema, timestamp, vtable},
};
use metor_proto_wkt::VTableMsg;

const FIELDS: usize = 16;
const RATE_HZ: usize = 100;

fn table_id(table: usize) -> [u8; 8] {
    (0x1000 + table as u64).to_le_bytes()
}

#[stellarator::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:2251".into());
    let components: usize = args.next().map_or(27_000, |a| a.parse().expect("a count"));
    let hot: usize = args.next().map_or(800, |a| a.parse().expect("a count"));

    let dir = tempfile::tempdir().expect("a temporary directory");
    let server = Server::new(
        dir.path().join("db"),
        addr.parse::<std::net::SocketAddr>().expect("an address"),
    )
    .expect("a server");
    let db = server.db.clone();
    let tables = components.div_ceil(FIELDS);
    let hot = hot.div_ceil(FIELDS);
    for table in 0..tables {
        let fields = (0..FIELDS).map(|field| {
            raw_field(
                8 + 8 * field as u32,
                8,
                timestamp(
                    raw_table(0, 8),
                    schema(
                        PrimType::F64,
                        &[],
                        component(format!("load.t{table}.f{field}").as_str()),
                    ),
                ),
            )
        });
        db.insert_vtable(VTableMsg {
            id: table_id(table),
            vtable: vtable(fields),
        })
        .expect("a valid vtable");
    }
    eprintln!("serving {} components on {addr}", tables * FIELDS);

    stellarator::spawn(async move {
        let period = Duration::from_micros(1_000_000 / RATE_HZ as u64);
        let mut next = Instant::now();
        let mut buf = vec![0; 8 + 8 * FIELDS];
        let mut cycle = 0usize;
        loop {
            let now = Timestamp::now();
            let cold = (hot..tables).skip(cycle % RATE_HZ).step_by(RATE_HZ);
            for table in (0..hot).chain(cold) {
                buf[..8].copy_from_slice(&now.0.to_le_bytes());
                for field in 0..FIELDS {
                    let phase = cycle as f64 / RATE_HZ as f64 + (table * FIELDS + field) as f64;
                    buf[8 + 8 * field..][..8].copy_from_slice(&phase.sin().to_le_bytes());
                }
                db.ingest_table(table_id(table), &buf)
                    .expect("a known table");
            }
            cycle += 1;
            next += period;
            stellarator::sleep(next.saturating_duration_since(Instant::now())).await;
        }
    });
    server.run().await.expect("the server runs");
}
