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
    let fix = MonitorPvt::decode_fix(FIX, NOW).unwrap();
    assert_eq!(fix.timestamp, NOW);
    assert!(fix.is_valid());
    assert_eq!(fix.satellites, 10);
    assert!((fix.tow - 522_107.62).abs() < 1e-9, "{}", fix.tow);
    assert!((fix.latitude - 35.0).abs() < 1e-5);
    assert!((fix.longitude + 106.0).abs() < 1e-5);
    assert!((fix.height - 1_600.0).abs() < 1.0);
    assert!((fix.pdop - 1.44).abs() < 0.01);
}

#[test]
fn test_velocity_is_north_east_down() {
    let fix = MonitorPvt::decode_fix(FIX, NOW).unwrap();
    let [north, east, down] = fix.vel_ned;
    assert!((north - 0.1305).abs() < 1e-3, "{north}");
    assert!((east + 0.0526).abs() < 1e-3, "{east}");
    assert!((down - 0.1915).abs() < 1e-3, "{down}");
    assert_eq!(fix.speed_error_mps(), None);
}

#[test]
fn test_errors_come_from_the_covariance() {
    let fix = MonitorPvt::decode_fix(FIX, NOW).unwrap();
    // The trace is kept: 3.79 + 12.10 + 8.95 m².
    let trace = fix.horizontal_error.powi(2) + fix.vertical_error.powi(2);
    assert!((trace - 24.83).abs() < 0.01, "{trace}");
    assert!(fix.vertical_error > fix.horizontal_error);
}

#[test]
fn test_a_packet_cut_short_or_unknown_is_dropped() {
    assert_eq!(
        MonitorPvt::decode_fix(&[], NOW),
        Err(PacketDecodeError::Empty)
    );
    assert!(matches!(
        MonitorPvt::decode_fix(&FIX[..FIX.len() - 3], NOW),
        Err(PacketDecodeError::Protobuf(_))
    ));
    assert!(matches!(
        MonitorPvt::decode_fix(&[0xff; 40], NOW),
        Err(PacketDecodeError::Protobuf(_))
    ));
    assert!(matches!(
        MonitorPvt::decode_fix(SKY, NOW),
        Err(PacketDecodeError::Protobuf(_))
    ));
    assert_eq!(Sky::new().ingest(&[], NOW), Err(PacketDecodeError::Empty));
    assert!(matches!(
        Sky::new().ingest(&SKY[..SKY.len() - 3], NOW),
        Err(PacketDecodeError::Protobuf(_))
    ));
    assert!(matches!(
        Sky::new().ingest(FIX, NOW),
        Err(PacketDecodeError::Protobuf(_))
    ));
}

#[test]
fn test_no_solution_is_not_valid() {
    let pvt = MonitorPvt {
        valid_sats: 3,
        solution_status: 5,
        ..MonitorPvt::default()
    };
    assert!(
        !MonitorPvt::decode_fix(&pvt.encode_to_vec(), NOW)
            .unwrap()
            .is_valid()
    );
    let pvt = MonitorPvt {
        valid_sats: 8,
        ..MonitorPvt::default()
    };
    assert!(
        !MonitorPvt::decode_fix(&pvt.encode_to_vec(), NOW)
            .unwrap()
            .is_valid()
    );
}

#[test]
fn test_a_captured_packet_gives_a_satellite() {
    let mut sky = Sky::new();
    assert!(sky.ingest(SKY, NOW).is_ok());
    let heard: Vec<_> = sky.gps_satellites().collect();
    let [(17, satellite)] = heard[..] else {
        panic!("{heard:?}");
    };
    assert!((satellite.cn0 - 52.2).abs() < 0.01);
    assert!(satellite.is_used());
    assert_eq!(satellite.azimuth_deg(), None);
    assert_eq!(satellite.elevation_deg(), None);
}

#[test]
fn test_only_tracked_satellites_are_heard() {
    let mut sky = Sky::new();
    assert!(sky.ingest(&synchro("G", 3, false), NOW).is_ok());
    assert!(sky.ingest(&synchro("E", 3, true), NOW).is_ok());
    assert_eq!(sky.gps_satellites().len(), 0);
    assert_eq!(sky.other_constellation_count(), 1);
    assert!(!sky.is_empty());
}

#[test]
fn test_satellites_not_heard_are_forgotten_with_jitter_margin() {
    let mut sky = Sky::new();
    sky.ingest(&synchro("G", 3, true), NOW).unwrap();
    sky.ingest(&synchro("G", 9, true), Timestamp(NOW.0 + 500_000))
        .unwrap();
    sky.prune_stale(Timestamp(NOW.0 + SATELLITE_TTL_US));
    assert_eq!(sky.gps_satellites().len(), 2);
    sky.prune_stale(Timestamp(NOW.0 + SATELLITE_TTL_US + 1));
    let left: Vec<_> = sky.gps_satellites().map(|(prn, _)| prn).collect();
    assert_eq!(left, [9]);
}

#[test]
fn test_clock_rollback_prunes_future_entries() {
    let mut sky = Sky::new();
    sky.ingest(&synchro("G", 7, true), NOW).unwrap();
    sky.prune_stale(Timestamp(NOW.0 - 1));
    assert!(sky.is_empty());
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
    let decoded = MonitorPvt::decode_fix(&pvt.encode_to_vec(), NOW).unwrap();
    assert_eq!(decoded.horizontal_error, 0.0);
    assert_eq!(decoded.vertical_error, 0.0);
}
