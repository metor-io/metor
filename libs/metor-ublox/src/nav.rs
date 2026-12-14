//! What the receiver says of its position, and of the sky.

/// A `NAV-PVT` payload's length.
const PVT: usize = 92;
/// The lengths of a `NAV-SAT` payload's start, and of each satellite in it.
const SAT_START: usize = 8;
const SAT: usize = 12;

/// A `NAV-PVT`: position, velocity, and time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pvt {
    /// It is a fix in three dimensions.
    pub valid: bool,
    /// GPS time of week (s).
    pub tow: f64,
    /// Degrees.
    pub latitude: f64,
    /// Degrees.
    pub longitude: f64,
    /// Meters above the ellipsoid.
    pub height: f64,
    /// North, east, and down (m/s).
    pub vel_ned: [f64; 3],
    /// Estimates of error (m, m, m/s).
    pub horizontal_error: f64,
    pub vertical_error: f64,
    pub speed_error: f64,
    pub pdop: f64,
    /// Satellites used.
    pub satellites: u8,
}

impl Pvt {
    /// Decodes a payload, or none if it is the wrong length.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let payload: &[u8; PVT] = payload.try_into().ok()?;
        let u16_at = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
        let bytes = |at: usize| [0, 1, 2, 3].map(|n| payload[at + n]);
        let unsigned = |at| f64::from(u32::from_le_bytes(bytes(at)));
        let signed = |at| f64::from(i32::from_le_bytes(bytes(at)));
        // UBX-NAV-PVT offsets: fixType (20), flags (21, bit 0 = gnssFixOK),
        // flags3 (78, bit 0 = invalidLlh).
        let (kind, flags, flags3) = (payload[20], payload[21], payload[78]);
        let three_dimensions = kind == 3 || kind == 4;
        Some(Self {
            valid: three_dimensions && flags & 1 != 0 && flags3 & 1 == 0,
            tow: unsigned(0) * 1e-3,
            satellites: payload[23],
            longitude: signed(24) * 1e-7,
            latitude: signed(28) * 1e-7,
            height: signed(32) * 1e-3,
            horizontal_error: unsigned(40) * 1e-3,
            vertical_error: unsigned(44) * 1e-3,
            vel_ned: [48, 52, 56].map(|at| signed(at) * 1e-3),
            speed_error: unsigned(68) * 1e-3,
            pdop: f64::from(u16_at(76)) * 0.01,
        })
    }
}

/// A satellite the receiver hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Satellite {
    pub gps: bool,
    /// Its PRN, if it is GPS.
    pub id: u8,
    /// dB-Hz.
    pub cn0: u8,
    /// Degrees.
    pub elevation: i8,
    /// Degrees.
    pub azimuth: i16,
    /// It is used in the fix.
    pub used: bool,
}

/// The satellites in a `NAV-SAT` payload that are heard at all, or none if the
/// header version or length is invalid.
pub fn satellites(payload: &[u8]) -> Option<impl Iterator<Item = Satellite> + Clone> {
    let header = payload.get(..SAT_START)?;
    let (version, count) = (header[4], usize::from(header[5]));
    if version != 1 || payload.len() != SAT_START + count * SAT {
        return None;
    }
    let entries = &payload[SAT_START..];
    Some(
        entries
            .as_chunks::<SAT>()
            .0
            .iter()
            .map(|entry| Satellite {
                // gnssId 0 = GPS; flags (byte 8) bit 3 = svUsed.
                gps: entry[0] == 0,
                id: entry[1],
                cn0: entry[2],
                elevation: entry[3] as i8,
                azimuth: i16::from_le_bytes([entry[4], entry[5]]),
                used: entry[8] & 0b1000 != 0,
            })
            .filter(|satellite| satellite.cn0 > 0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A payload laid out by the datasheet's table.
    fn pvt() -> [u8; PVT] {
        let mut payload = [0; PVT];
        let mut put = |at: usize, value: i32| {
            payload[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        put(0, 345_678_250);
        put(24, 1_396_917_000);
        put(28, -356_895_000);
        put(32, -12_345);
        put(40, 1_500);
        put(44, 2_500);
        put(48, 1_000);
        put(52, -2_000);
        put(56, 3_000);
        put(68, 250);
        payload[20] = 3;
        payload[21] = 1;
        payload[23] = 9;
        payload[76..78].copy_from_slice(&156u16.to_le_bytes());
        payload
    }

    #[test]
    fn test_a_fix_decodes() {
        let Pvt {
            valid,
            tow,
            latitude,
            longitude,
            height,
            vel_ned,
            horizontal_error,
            vertical_error,
            speed_error,
            pdop,
            satellites,
        } = Pvt::decode(&pvt()).unwrap();
        assert!(valid);
        assert_eq!(satellites, 9);
        for (got, wanted) in [
            (tow, 345_678.25),
            (longitude, 139.6917),
            (latitude, -35.6895),
            (height, -12.345),
            (vel_ned[0], 1.0),
            (vel_ned[1], -2.0),
            (vel_ned[2], 3.0),
            (horizontal_error, 1.5),
            (vertical_error, 2.5),
            (speed_error, 0.25),
            (pdop, 1.56),
        ] {
            assert!((got - wanted).abs() < 1e-9, "{got} is not {wanted}");
        }
    }

    #[test]
    fn test_only_good_fixes_in_three_dimensions_are_valid() {
        // The kind of fix, its flags, and the flag that its place is wrong.
        for (kind, flags, wrong) in [(0, 1, 0), (2, 1, 0), (5, 1, 0), (3, 0, 0), (3, 1, 1)] {
            let mut payload = pvt();
            (payload[20], payload[21], payload[78]) = (kind, flags, wrong);
            assert!(!Pvt::decode(&payload).unwrap().valid);
        }
    }

    #[test]
    fn test_the_wrong_length_does_not_decode() {
        let payload = pvt();
        assert_eq!(Pvt::decode(&payload[1..]), None);
        assert_eq!(Pvt::decode(&[]), None);
    }

    #[test]
    fn test_satellites_decode() {
        let mut payload = vec![0, 0, 0, 0, 1, 3, 0, 0];
        payload.extend([0, 24, 45, 60, 0x2c, 0x01, 0, 0, 0b1000, 0, 0, 0]);
        payload.extend([2, 7, 30, 0xfb, 0x0a, 0x00, 0, 0, 0, 0, 0, 0]);
        payload.extend([0, 9, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0]);
        let seen: Vec<_> = satellites(&payload).unwrap().collect();
        let gps = Satellite {
            gps: true,
            id: 24,
            cn0: 45,
            elevation: 60,
            azimuth: 300,
            used: true,
        };
        let other = Satellite {
            gps: false,
            id: 7,
            cn0: 30,
            elevation: -5,
            azimuth: 10,
            used: false,
        };
        assert_eq!(seen, [gps, other]);
    }

    #[test]
    fn test_malformed_satellites_do_not_decode() {
        for len in 0..SAT_START + SAT {
            assert!(satellites(&vec![1; len]).is_none());
        }
        // Wrong version.
        assert!(satellites(&[0, 0, 0, 0, 2, 0, 0, 0]).is_none());
        // Valid empty list.
        assert_eq!(satellites(&[0, 0, 0, 0, 1, 0, 0, 0]).unwrap().count(), 0);
    }
}
