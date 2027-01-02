//! Runs the design samples against the Rust they port.

mod common;

use std::mem::offset_of;

use adcs_contracts::{
    AttitudeEstimate, MTQ_MAX_DIPOLE, Mode, ModeCmd, MtqCmd, Sensors, V3, clamp_dipole,
    detumble_dipole,
};
use common::{Host, Running, Step, compile, sample};
use metor_lang::manifest::Class;
use nox::array;
use zerocopy::{FromBytes, FromZeros, IntoBytes};

fn load(name: &str) -> Host {
    let (contracts, source) = (sample("contracts"), sample(name));
    compile(&[("contracts", &contracts), (name, &source)], name)
}

fn offset(frame: &Class, field: &str) -> usize {
    let mut fields = frame.fields.iter();
    let field = fields.find(|f| f.name == field).expect("a field");
    field.offset as usize
}

const MODES: [Mode; 5] = [
    Mode::Idle,
    Mode::Settling,
    Mode::Pointing,
    Mode::Safe,
    Mode::Detumble,
];

#[test]
fn mode_matches_rust() {
    let mut host = load("mode");
    let mode = Running::new(&mut host, "mode");
    let idle = ModeCmd::idle().stamped(at(7));
    assert_eq!(
        mode.step(&mut host, 7, &[]),
        Step::Wrote(idle.as_bytes().to_vec())
    );
    for want in MODES {
        mode.set_param(&mut host, "mode", &[want as u8]);
        let expected = ModeCmd::new(want).stamped(at(1_000_000));
        let wrote = mode.step(&mut host, 1_000_000, &[]);
        assert_eq!(wrote, Step::Wrote(expected.as_bytes().to_vec()));
    }
}

fn at(now: i64) -> metor_fsw_3::Timestamp {
    metor_fsw_3::Timestamp(now)
}

/// The frames have the layout their Rust twins have.
#[test]
fn layouts_match_rust() {
    let host = load("detumble");
    let system = host.system("detumble");
    let [estimate, mode, sensors] = &system.inputs[..] else {
        panic!("three inputs");
    };
    assert!(estimate.required && !mode.required && !sensors.required);
    let frame = &estimate.frame;
    assert_eq!(
        offset(frame, "q_hat_b_eci"),
        offset_of!(AttitudeEstimate, q_hat_b_eci)
    );
    assert_eq!(
        offset(frame, "omega_b"),
        offset_of!(AttitudeEstimate, omega_b)
    );
    assert_eq!(
        offset(frame, "b_hat_b"),
        offset_of!(AttitudeEstimate, b_hat_b)
    );
    assert_eq!(offset(frame, "p"), offset_of!(AttitudeEstimate, p));
    assert_eq!(frame.size as usize, size_of::<AttitudeEstimate>());
    assert_eq!(mode.frame.size as usize, size_of::<ModeCmd>());
    assert_eq!(sensors.frame.size as usize, size_of::<Sensors>());
    assert_eq!(offset(&sensors.frame, "css"), offset_of!(Sensors, css));
    assert_eq!(offset(&sensors.frame, "mag_b"), offset_of!(Sensors, mag_b));
    let output = &system.outputs[0].frame;
    assert_eq!(output.size as usize, size_of::<MtqCmd>());
    assert_eq!(offset(output, "dipole_b"), offset_of!(MtqCmd, dipole_b));
}

fn estimate(omega_b: V3) -> AttitudeEstimate {
    let mut estimate = AttitudeEstimate::new_zeroed();
    estimate.omega_b = omega_b;
    estimate
}

fn sensors(mag_b: V3) -> Sensors {
    let mut sensors = Sensors::new_zeroed();
    sensors.mag_b = mag_b;
    sensors
}

/// A small deterministic source of varied inputs.
struct Noise(u64);

impl Noise {
    fn vector(&mut self, scale: f64) -> V3 {
        let mut next = || {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 as f64 / u64::MAX as f64 * 2.0 - 1.0) * scale
        };
        array![next(), next(), next()]
    }
}

/// The law in plain arithmetic, which every host must reproduce exactly.
fn plain_dipole(k: f64, x: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    let b2 = b[0] * b[0] + b[1] * b[1] + b[2] * b[2];
    let scale = k / b2;
    let cross = [
        x[1] * b[2] - x[2] * b[1],
        x[2] * b[0] - x[0] * b[2],
        x[0] * b[1] - x[1] * b[0],
    ];
    cross.map(|m| (m * scale).clamp(-MTQ_MAX_DIPOLE, MTQ_MAX_DIPOLE))
}

/// The Rust law agrees to within rounding, but not to the bit: nox's `dot` adds
/// the first and third products before the second.
#[test]
fn detumble_matches_rust() {
    let mut host = load("detumble");
    let system = Running::new(&mut host, "detumble");
    let k: f64 = 0.00005;
    let on = ModeCmd::detumble();
    let mut noise = Noise(0x9e37_79b9_7f4a_7c15);
    for i in 0..1000 {
        // Rates from gentle to fast enough that the dipole clamps.
        let omega = noise.vector(f64::from(i) * 0.01);
        let mag = noise.vector(5e-5);
        let rust = clamp_dipole(detumble_dipole(k, &omega, &mag), MTQ_MAX_DIPOLE).into_buf();
        let plain = plain_dipole(k, omega.into_buf(), mag.into_buf());
        let (estimate, sensors) = (estimate(omega), sensors(mag));
        let samples = [
            Some(estimate.as_bytes()),
            Some(on.as_bytes()),
            Some(sensors.as_bytes()),
        ];
        let Step::Wrote(bytes) = system.step(&mut host, i.into(), &samples) else {
            panic!("it writes while detumbling");
        };
        let found = MtqCmd::read_from_bytes(&bytes).expect("the right size");
        assert_eq!(found.timestamp, at(i.into()));
        let found = found.dipole_b.into_buf();
        assert_eq!(
            found.map(f64::to_bits),
            plain.map(f64::to_bits),
            "{found:?}, {plain:?}"
        );
        for (found, rust) in found.iter().zip(rust) {
            assert!(
                (found - rust).abs() <= 4.0 * f64::EPSILON * rust.abs(),
                "{found}, {rust}"
            );
        }
    }
}

#[test]
fn detumble_follows_the_mode() {
    let mut host = load("detumble");
    let system = Running::new(&mut host, "detumble");
    let estimate = estimate(array![0.1, 0.0, 0.0]);
    let sensors = sensors(array![2e-5, -1e-5, 3e-5]);
    let (on, off) = (ModeCmd::detumble(), ModeCmd::safe());
    let mut step = |estimate: Option<&[u8]>, mode: Option<&ModeCmd>, mag: Option<&Sensors>| {
        let samples = [
            estimate,
            mode.map(|m| m.as_bytes()),
            mag.map(|s| s.as_bytes()),
        ];
        system.step(&mut host, 5, &samples)
    };
    let e = Some(estimate.as_bytes());

    // It waits for an estimate, even with a command, and does not see it.
    assert_eq!(step(None, Some(&on), Some(&sensors)), Step::Waiting);
    assert_eq!(step(e, None, Some(&sensors)), Step::Silent);

    assert!(matches!(step(e, Some(&on), Some(&sensors)), Step::Wrote(_)));
    // The commanded mode outlives the sample that set it.
    assert!(matches!(step(e, None, Some(&sensors)), Step::Wrote(_)));
    // Without a field reading there is nothing to push against.
    let idle = MtqCmd {
        timestamp: at(5),
        dipole_b: V3::zeros(),
    };
    assert_eq!(step(e, None, None), Step::Wrote(idle.as_bytes().to_vec()));
    let vanished = self::sensors(V3::zeros());
    assert_eq!(
        step(e, None, Some(&vanished)),
        Step::Wrote(idle.as_bytes().to_vec())
    );

    assert_eq!(step(e, Some(&off), Some(&sensors)), Step::Silent);
    assert_eq!(step(e, None, Some(&sensors)), Step::Silent);

    // A byte that is no `Mode` never reaches the body.
    let mut bad = on;
    bad.as_mut_bytes()[8] = 9;
    assert_eq!(step(e, Some(&bad), Some(&sensors)), Step::Invalid);
}

#[test]
fn detumble_takes_its_gain_from_the_host() {
    let mut host = load("detumble");
    let system = Running::new(&mut host, "detumble");
    let k: f64 = 1e-7;
    system.set_param(&mut host, "k_detumble", &k.to_le_bytes());
    let (omega, mag) = (array![0.1, -0.2, 0.3], array![2e-5, -1e-5, 3e-5]);
    let expected = MtqCmd {
        timestamp: at(0),
        dipole_b: clamp_dipole(detumble_dipole(k, &omega, &mag), MTQ_MAX_DIPOLE),
    };
    let (estimate, sensors, on) = (estimate(omega), sensors(mag), ModeCmd::detumble());
    let samples = [
        Some(estimate.as_bytes()),
        Some(on.as_bytes()),
        Some(sensors.as_bytes()),
    ];
    assert_eq!(
        system.step(&mut host, 0, &samples),
        Step::Wrote(expected.as_bytes().to_vec())
    );
}

/// One step each 0.4 s. The rate is too high from 0.8 s on, but for 2.4 s.
#[test]
fn health_uses_the_library() {
    let mut host = load("health");
    let health = Running::new(&mut host, "health");
    let rates = [0.1, 0.1, 0.6, 0.7, 0.8, 0.9, 0.2, 0.9, 0.9, 0.9, 0.9];
    let mut found = Vec::new();
    for (i, rate) in rates.into_iter().enumerate() {
        let sensors = sensors_at([rate, 0.0, 0.0]);
        match health.step(&mut host, i as i64 * 400_000, &[Some(sensors.as_bytes())]) {
            Step::Silent => {}
            Step::Wrote(frame) => {
                let faults = u32::from_le_bytes(frame[12..16].try_into().expect("4 bytes"));
                let jump = f64::from_le_bytes(frame[16..24].try_into().expect("8 bytes"));
                found.push((i, frame[8] == 1, faults, (jump * 10.0).round()));
            }
            step => panic!("{step:?}"),
        }
    }
    let wanted = [
        (0, false, 0, 0.0),
        // Due at 1 s, so the first step after that.
        (3, false, 0, 1.0),
        // It has been too fast for 1.2 s, and 2 s are up.
        (5, true, 1, 1.0),
        (8, false, 1, 0.0),
        (10, true, 2, 0.0),
    ];
    assert_eq!(found, wanted);
}

fn sensors_at(gyro_b: [f64; 3]) -> Sensors {
    let mut sensors = Sensors::new_zeroed();
    sensors.gyro_b = array![gyro_b[0], gyro_b[1], gyro_b[2]].into_buf().into();
    sensors
}
