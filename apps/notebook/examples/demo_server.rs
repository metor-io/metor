//! A metor-db with a made-up satellite in it, to try the notebook on.
//!
//! `cargo run -p metor-notebook --example demo_server [ADDR [DIR]]` serves ten minutes of history
//! and then streams: `adcs.sensors` with `gyro_b` and `temp`, and `power.bus.voltage`. It also
//! keeps a notebook called `example`. With `DIR` the database stays there, and goes on from what
//! it has the next time.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use metor_db::manifest::SpanSource;
use metor_db::{ComponentSchema, DB, Server};
use metor_notebook::{file, store};
use metor_proto::types::{ComponentId, PrimType, Timestamp};
use metor_proto_wkt::ComponentMetadata;

const PERIOD: Duration = Duration::from_millis(50);
const HISTORY: i64 = 10 * 60 * 20;

/// A component's name, its shape, and its value at a number of seconds.
type Channel = (&'static str, &'static [usize], fn(f64) -> Vec<f64>);

const CHANNELS: [Channel; 3] = [
    ("adcs.sensors.gyro_b", &[3], |t| {
        let decay = (-t.rem_euclid(300.0) / 120.0).exp();
        [0.7, 1.1, 1.7]
            .map(|rate: f64| decay * (rate * t).sin())
            .to_vec()
    }),
    ("adcs.sensors.temp", &[], |t| {
        vec![20.0 + 5.0 * (t / 60.0).sin()]
    }),
    ("power.bus.voltage", &[], |t| {
        vec![28.0 + 0.5 * (t / 7.0).cos()]
    }),
];

fn bytes(value: Vec<f64>) -> Vec<u8> {
    value.iter().flat_map(|v| v.to_le_bytes()).collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::args().nth(1);
    let addr: SocketAddr = addr.as_deref().unwrap_or("127.0.0.1:2250").parse()?;
    let temp = tempfile::tempdir()?;
    let dir = std::env::args().nth(2).map(PathBuf::from);
    let dir = dir.unwrap_or_else(|| temp.path().join("db"));
    let is_new = !dir.exists();
    let db = Arc::new(match is_new {
        true => DB::create(dir)?,
        false => DB::open(dir)?,
    });
    let period = PERIOD.as_micros() as i64;
    let start = Timestamp::now().0 - HISTORY * period;
    let seconds = move |time: i64| (time - start) as f64 / 1e6;
    let mut live = Vec::new();
    for (name, shape, value) in CHANNELS {
        let id = ComponentId::new(name);
        if is_new {
            db.insert_component(id, ComponentSchema::new(PrimType::F64, shape))?;
            db.set_component_metadata(ComponentMetadata {
                component_id: id,
                name: name.into(),
                metadata: Default::default(),
            })?;
        }
        let component = db
            .with_state(|state| state.get_component(id).cloned())
            .ok_or("the database has no such component")?;
        live.push((component.clone(), value));
        if !is_new {
            continue;
        }
        let history: Vec<(Timestamp, Vec<u8>)> = (0..HISTORY)
            .map(|i| start + i * period)
            .map(|time| (Timestamp(time), bytes(value(seconds(time)))))
            .collect();
        component.time_series.install_samples(
            history[0].1.len(),
            history.iter().map(|(time, bytes)| (*time, &bytes[..])),
            SpanSource::LocalIngest,
        )?;
    }
    let example = file::read(include_str!("example.py"))?;
    println!("serving on {addr}");
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(PERIOD);
            let now = Timestamp::now();
            for (component, value) in &live {
                if let Err(err) = component.push_buf(now, &bytes(value(seconds(now.0)))) {
                    eprintln!("a sample was refused: {err}");
                }
            }
        }
    });
    let publish = move || {
        // Until the server listens.
        std::thread::sleep(Duration::from_millis(300));
        let put = store::publish(addr, "example", example);
        if let Err(err) = futures_lite::future::block_on(put) {
            eprintln!("the example notebook was not made: {err}");
        }
    };
    if is_new {
        std::thread::spawn(publish);
    }
    stellarator::run(|| async move {
        let listener = stellarator::net::TcpListener::bind(addr)?;
        Server { listener, db }.run().await
    })?;
    Ok(())
}
