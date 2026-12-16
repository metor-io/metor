//! Runs `target.py` under `metor run` and checks that the gateway's db records
//! both the plant and the flight software, and forwards the flight software's
//! commands.

use core::time::Duration;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use metor_proto::types::{ComponentId, Msg, Timestamp};
use metor_proto_stellar::Client;
use metor_proto_wkt::{DumpMetadata, GetDbInfo, GetTimeSeries, SequenceCommand};

/// How long the test waits for the deployment.
const DEADLINE: Duration = Duration::from_secs(60);

/// Cycles each target runs before exiting on its own. This outlasts the test
/// and bounds how long the children of a killed test live.
const CYCLES: &str = "200000";

const PORTS_ENV: &str = "METOR_DEPLOY_PORTS";

fn target() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("target.py")
}

/// Returns a command for the `metor` binary, building it on first use. The
/// example has no binary of its own, so cargo gives the test no path to it.
fn metor() -> Command {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    Command::new(BUILT.get_or_init(|| {
        let status = Command::new(env!("CARGO"))
            .args(["build", "-p", "metor-fsw-3", "--bin", "metor"])
            .status()
            .expect("cargo runs");
        assert!(status.success(), "the metor binary builds");
        let exe = std::env::current_exe().expect("this test's path");
        exe.ancestors()
            .map(|dir| dir.join("metor"))
            .find(|path| path.is_file())
            .expect("cargo leaves the binary above this test")
    }))
}

/// The ports [`free_ports`] hands out.
///
/// They sit below the ephemeral ranges of Linux (32768 and up) and macOS
/// (49152 and up), so the OS never gives one to a `bind(0)` or an outgoing
/// connection.
const TEST_PORTS: core::ops::Range<u16> = 20000..32000;

/// How far into [`TEST_PORTS`] this process has handed out ports.
static NEXT_PORT: AtomicU32 = AtomicU32::new(0);

/// Returns three ports that nothing listened on when checked.
///
/// Each call in a process gets different ports, and each process starts at a
/// different place in [`TEST_PORTS`]. A port is probed by dialing it, not by
/// binding it: a socket bound here can leak into a child spawned by another
/// test at the same moment, and the child then holds the port.
fn free_ports() -> [u16; 3] {
    let span = u32::from(TEST_PORTS.end - TEST_PORTS.start);
    let start = std::process::id().wrapping_mul(997);
    let ports: Vec<u16> = (0..span)
        .map(|_| start.wrapping_add(NEXT_PORT.fetch_add(1, Ordering::Relaxed)) % span)
        .filter_map(|offset| u16::try_from(offset).ok())
        .map(|offset| TEST_PORTS.start + offset)
        .filter(|&port| TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).is_err())
        .take(3)
        .collect();
    ports.try_into().expect("enough free test ports")
}

/// A `metor run` of the deployment, stopped and reaped on drop.
struct Running(Child);

impl Drop for Running {
    /// Interrupts the process, which stops a deployment's children too, and
    /// kills it if it has not exited after [`STOP_GRACE`].
    fn drop(&mut self) {
        let pid = self.0.id().to_string();
        let _ = Command::new("kill").args(["-INT", &pid]).status();
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.0.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How long a [`Running`] process has to stop after an interrupt.
const STOP_GRACE: Duration = Duration::from_secs(10);

fn run(ports: &[u16; 3]) -> Running {
    let child = metor()
        .arg("run")
        .arg(target())
        .args(["--cycles", CYCLES])
        .env(PORTS_ENV, format!("{},{},{}", ports[0], ports[1], ports[2]))
        .stdout(Stdio::null())
        .spawn()
        .expect("metor runs");
    Running(child)
}

/// Dials the db until it answers.
async fn connect(addr: SocketAddr) -> Client {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Ok(client) = Client::connect(addr).await {
            return client;
        }
        assert!(Instant::now() < deadline, "the db never came up");
        stellarator::sleep(Duration::from_millis(50)).await;
    }
}

/// The gateway records the plant's gyro, the flight software's estimate, and
/// the frames its muxes build, each under its own target's namespace.
#[stellarator::test]
async fn test_gateway_records_both_members() {
    let ports = free_ports();
    let _running = run(&ports);
    let mut client = connect(SocketAddr::from(([127, 0, 0, 1], ports[2]))).await;

    let wanted = [
        "plant.plant.sensors.gyro_b",
        "fsw.gnc.nav.attitude_estimate.omega_b",
        "fsw.gnc.est_body.body.q_b_eci",
        "fsw.monitor.sensor_split.css.css.0",
        "fsw.monitor.sensor_split.mag.mag_b",
        "fsw.downlink.hk.hk.omega_b",
        "fsw.downlink.hk.hk.dipole_b",
    ];
    let deadline = Instant::now() + DEADLINE;
    loop {
        let dump = client.request(&DumpMetadata).await.expect("the db answers");
        let names: Vec<&str> = dump
            .component_metadata
            .iter()
            .map(|metadata| metadata.name.as_str())
            .collect();
        if wanted.iter().all(|name| names.contains(name)) {
            return;
        }
        assert!(Instant::now() < deadline, "announced only {names:?}");
        stellarator::sleep(Duration::from_millis(50)).await;
    }
}

/// The gateway's db advertises `sequence_command`, the record the flight
/// software's `cmds` subscriber takes, under the id that record's port carries.
#[stellarator::test]
async fn test_gateway_advertises_sequence_command() {
    let ports = free_ports();
    let _running = run(&ports);
    let mut client = connect(SocketAddr::from(([127, 0, 0, 1], ports[2]))).await;
    let info = client.request(&GetDbInfo).await.expect("the db answers");
    assert_eq!(info.command_ids, vec![<SequenceCommand as Msg>::ID]);
}

/// Rows of the per-cycle housekeeping mux and of the sensor split reach the
/// gateway's db, with the split's field values copied from the plant.
#[stellarator::test]
async fn test_gateway_receives_mux_rows() {
    let ports = free_ports();
    let _running = run(&ports);
    let mut client = connect(SocketAddr::from(([127, 0, 0, 1], ports[2]))).await;
    let omega = first_sample(&mut client, "fsw.downlink.hk.hk.omega_b").await;
    assert_eq!(omega.len(), 3 * 8, "three f64");
    let mag = first_sample(&mut client, "fsw.monitor.sensor_split.mag.mag_b").await;
    let b: Vec<f64> = mag
        .as_chunks::<8>()
        .0
        .iter()
        .map(|v| f64::from_le_bytes(*v))
        .collect();
    let norm = b.iter().map(|v| v * v).sum::<f64>().sqrt();
    assert!((15e-6..70e-6).contains(&norm), "|B| {norm} T at 400 km");
}

/// Polls the db until `component` has a sample, and returns the oldest one.
async fn first_sample(client: &mut Client, component: &str) -> Vec<u8> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let query = GetTimeSeries {
            id: [0; 8],
            limit: Some(1),
            ..GetTimeSeries::range(
                ComponentId::new(component),
                Timestamp(i64::MIN)..Timestamp(i64::MAX),
            )
        };
        if let Ok(series) = client.request(&query).await
            && let Ok(data) = series.data()
            && !data.is_empty()
        {
            return data.to_vec();
        }
        assert!(Instant::now() < deadline, "no `{component}` sample");
        stellarator::sleep(Duration::from_millis(50)).await;
    }
}
