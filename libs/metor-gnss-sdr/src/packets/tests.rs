use super::*;

/// From GNSS-SDR 0.0.21, of the signal at 35° N, 106° W, and 1,600 m.
const FIX: &[u8] = include_bytes!("../../tests/data/fix.bin");
/// Its word on PRN 17, tracked and used.
const SKY: &[u8] = include_bytes!("../../tests/data/sky.bin");

const NOW: Timestamp = Timestamp(5_000_000);

fn synchro(system: &str, prn: u32, tracked: bool) -> Vec<u8> {
    let synchro = GnssSynchro {
        system: system.into(),
        prn,
        cn0_db_hz: 40.0,
        flag_valid_symbol_output: tracked,
        flag_valid_pseudorange: false,
    };
    let observables = Observables {
        observable: vec![synchro],
    };
    observables.encode_to_vec()
}

#[test]
fn test_a_captured_packet_gives_the_fix() {
    let fix = fix(FIX, NOW).unwrap();
    assert_eq!(fix.timestamp, NOW);
    assert_eq!(fix.valid, 1);
    assert_eq!(fix.satellites, 10);
    assert!((fix.tow - 522_107.62).abs() < 1e-9, "{}", fix.tow);
    assert!((fix.latitude - 35.0).abs() < 1e-5);
    assert!((fix.longitude + 106.0).abs() < 1e-5);
    assert!((fix.height - 1_600.0).abs() < 1.0);
    assert!((fix.pdop - 1.44).abs() < 0.01);
}

#[test]
fn test_velocity_is_north_east_down() {
    let fix = fix(FIX, NOW).unwrap();
    let [north, east, down] = fix.vel_ned;
    assert!((north - 0.1305).abs() < 1e-3, "{north}");
    assert!((east + 0.0526).abs() < 1e-3, "{east}");
    assert!((down - 0.1915).abs() < 1e-3, "{down}");
    assert!(fix.speed_error.is_nan());
}

#[test]
fn test_errors_come_from_the_covariance() {
    let fix = fix(FIX, NOW).unwrap();
    // The trace is kept: 3.79 + 12.10 + 8.95 m².
    let trace = fix.horizontal_error.powi(2) + fix.vertical_error.powi(2);
    assert!((trace - 24.83).abs() < 0.01, "{trace}");
    assert!(fix.vertical_error > fix.horizontal_error);
}

#[test]
fn test_a_packet_cut_short_or_unknown_is_dropped() {
    assert!(fix(&[], NOW).is_none());
    assert!(fix(&FIX[..FIX.len() - 3], NOW).is_none());
    assert!(fix(&[0xff; 40], NOW).is_none());
    assert!(fix(SKY, NOW).is_none());
    assert!(!Sky::default().hear(&[], NOW));
    assert!(!Sky::default().hear(&SKY[..SKY.len() - 3], NOW));
    assert!(!Sky::default().hear(FIX, NOW));
}

#[test]
fn test_no_solution_is_not_valid() {
    let pvt = MonitorPvt {
        valid_sats: 3,
        solution_status: 5,
        ..MonitorPvt::default()
    };
    assert_eq!(fix(&pvt.encode_to_vec(), NOW).unwrap().valid, 0);
    let pvt = MonitorPvt {
        valid_sats: 8,
        ..MonitorPvt::default()
    };
    assert_eq!(fix(&pvt.encode_to_vec(), NOW).unwrap().valid, 0);
}

#[test]
fn test_a_captured_packet_gives_a_satellite() {
    let mut sky = Sky::default();
    assert!(sky.hear(SKY, NOW));
    let heard: Vec<_> = sky.gps().collect();
    let [(17, satellite)] = heard[..] else {
        panic!("{heard:?}");
    };
    assert!((satellite.cn0 - 52.2).abs() < 0.01);
    assert_eq!(satellite.used, 1);
    assert!(satellite.azimuth.is_nan() && satellite.elevation.is_nan());
}

#[test]
fn test_only_tracked_satellites_are_heard() {
    let mut sky = Sky::default();
    assert!(sky.hear(&synchro("G", 3, false), NOW));
    assert!(sky.hear(&synchro("E", 3, true), NOW));
    assert_eq!(sky.gps().len(), 0);
    assert_eq!(sky.others(), 1);
}

#[test]
fn test_satellites_not_heard_are_forgotten_with_jitter_margin() {
    let mut sky = Sky::default();
    sky.hear(&synchro("G", 3, true), NOW);
    sky.hear(&synchro("G", 9, true), Timestamp(NOW.0 + 500_000));
    sky.forget(Timestamp(NOW.0 + FORGET));
    assert_eq!(sky.gps().len(), 2);
    sky.forget(Timestamp(NOW.0 + FORGET + 1));
    let left: Vec<_> = sky.gps().map(|(prn, _)| prn).collect();
    assert_eq!(left, [9]);
}

#[test]
fn test_negative_rounding_variance_clamps_to_zero() {
    let pvt = MonitorPvt {
        cov_xx: -1e-18,
        cov_yy: -1e-18,
        cov_zz: -1e-18,
        valid_sats: 4,
        solution_status: 5,
        ..MonitorPvt::default()
    };
    let decoded = fix(&pvt.encode_to_vec(), NOW).unwrap();
    assert_eq!(decoded.horizontal_error, 0.0);
    assert_eq!(decoded.vertical_error, 0.0);
}
