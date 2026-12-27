//! Decoders for `UBX-NAV-PVT` and `UBX-NAV-SAT` payloads.

use std::iter::FusedIterator;

use metor_fsw_3::Timestamp;
use metor_gnss_contracts::{GnssFix, GnssSatellite};

/// Fixed length of a `UBX-NAV-PVT` payload in bytes.
const NAV_PVT_LEN: usize = 92;
/// `UBX-NAV-PVT` field offsets (u-blox 9 interface description).
const PVT_ITOW_OFFSET: usize = 0;
const PVT_FIX_TYPE_OFFSET: usize = 20;
const PVT_FLAGS_OFFSET: usize = 21;
const PVT_NUM_SV_OFFSET: usize = 23;
const PVT_LON_OFFSET: usize = 24;
const PVT_LAT_OFFSET: usize = 28;
const PVT_HEIGHT_OFFSET: usize = 32;
const PVT_HACC_OFFSET: usize = 40;
const PVT_VACC_OFFSET: usize = 44;
const PVT_VEL_N_OFFSET: usize = 48;
const PVT_VEL_E_OFFSET: usize = 52;
const PVT_VEL_D_OFFSET: usize = 56;
const PVT_SACC_OFFSET: usize = 68;
const PVT_PDOP_OFFSET: usize = 76;
const PVT_FLAGS3_OFFSET: usize = 78;

const FIX_TYPE_3D: u8 = 3;
const FIX_TYPE_GNSS_DEAD_RECKONING: u8 = 4;
const FLAG_GNSS_FIX_OK: u8 = 1 << 0;
const FLAG3_INVALID_LLH: u8 = 1 << 0;

/// Header length and per-satellite record length for `UBX-NAV-SAT` payloads.
const NAV_SAT_HEADER_LEN: usize = 8;
const NAV_SAT_ENTRY_LEN: usize = 12;
const NAV_SAT_VERSION: u8 = 1;
const SAT_FLAG_SV_USED: u8 = 1 << 3;

/// Error returned when decoding a `UBX-NAV-PVT` or `UBX-NAV-SAT` payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DecodeError {
    /// `NAV-PVT` payload length did not match the 92-byte specification.
    #[error("invalid NAV-PVT payload length: expected {expected} bytes, got {got}")]
    InvalidPvtLength {
        /// Actual payload length in bytes.
        got: usize,
        /// Required payload length in bytes.
        expected: usize,
    },
    /// `NAV-SAT` payload was shorter than its 8-byte header.
    #[error("NAV-SAT payload shorter than {NAV_SAT_HEADER_LEN}-byte header")]
    InvalidSatHeader,
    /// `NAV-SAT` payload had an unsupported message version byte.
    #[error("unsupported NAV-SAT version {0} (expected {NAV_SAT_VERSION})")]
    UnsupportedSatVersion(u8),
    /// `NAV-SAT` payload length did not match the header's satellite count.
    #[error("invalid NAV-SAT payload length: expected {expected} bytes, got {got}")]
    InvalidSatLength {
        /// Actual payload length in bytes.
        got: usize,
        /// Required payload length in bytes based on `numSvs`.
        expected: usize,
    },
}

/// Decoded `UBX-NAV-PVT` position, velocity, and time solution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pvt {
    /// `true` if this represents a valid 3D navigation fix.
    pub valid: bool,
    /// GPS time of week in seconds.
    pub tow: f64,
    /// Geodetic latitude in degrees north of the equator.
    pub latitude: f64,
    /// Geodetic longitude in degrees east of the prime meridian.
    pub longitude: f64,
    /// Height above the WGS84 ellipsoid in meters.
    pub height: f64,
    /// Velocity in the local North-East-Down frame in meters per second.
    pub vel_ned: [f64; 3],
    /// Horizontal accuracy estimate in meters.
    pub horizontal_error: f64,
    /// Vertical accuracy estimate in meters.
    pub vertical_error: f64,
    /// Speed accuracy estimate in meters per second.
    pub speed_error: f64,
    /// Position dilution of precision (dimensionless).
    pub pdop: f64,
    /// Number of satellites used in the navigation solution.
    pub satellites: u8,
}

impl Pvt {
    /// Decodes a 92-byte `UBX-NAV-PVT` payload.
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError::InvalidPvtLength`] if `payload.len() != 92`.
    pub fn decode(payload: &[u8]) -> Result<Self, DecodeError> {
        let payload: &[u8; NAV_PVT_LEN] =
            payload
                .try_into()
                .map_err(|_| DecodeError::InvalidPvtLength {
                    got: payload.len(),
                    expected: NAV_PVT_LEN,
                })?;
        let read_u16 = |at: usize| u16::from_le_bytes([payload[at], payload[at + 1]]);
        let read_u32 = |at: usize| {
            u32::from_le_bytes([
                payload[at],
                payload[at + 1],
                payload[at + 2],
                payload[at + 3],
            ])
        };
        let read_i32 = |at: usize| {
            i32::from_le_bytes([
                payload[at],
                payload[at + 1],
                payload[at + 2],
                payload[at + 3],
            ])
        };

        let fix_type = payload[PVT_FIX_TYPE_OFFSET];
        let flags = payload[PVT_FLAGS_OFFSET];
        let flags3 = payload[PVT_FLAGS3_OFFSET];
        let is_3d = matches!(fix_type, FIX_TYPE_3D | FIX_TYPE_GNSS_DEAD_RECKONING);
        let valid = is_3d && (flags & FLAG_GNSS_FIX_OK != 0) && (flags3 & FLAG3_INVALID_LLH == 0);

        // Divide by exact powers of 10 (`1_000.0`, `1e7`, `100.0`) rather than
        // multiplying by their inexact reciprocals (`1e-3`, `1e-7`, `0.01`) to
        // avoid double rounding on GPS TOW and geodetic coordinates.
        Ok(Self {
            valid,
            tow: f64::from(read_u32(PVT_ITOW_OFFSET)) / 1_000.0,
            satellites: payload[PVT_NUM_SV_OFFSET],
            longitude: f64::from(read_i32(PVT_LON_OFFSET)) / 1e7,
            latitude: f64::from(read_i32(PVT_LAT_OFFSET)) / 1e7,
            height: f64::from(read_i32(PVT_HEIGHT_OFFSET)) / 1_000.0,
            horizontal_error: f64::from(read_u32(PVT_HACC_OFFSET)) / 1_000.0,
            vertical_error: f64::from(read_u32(PVT_VACC_OFFSET)) / 1_000.0,
            vel_ned: [PVT_VEL_N_OFFSET, PVT_VEL_E_OFFSET, PVT_VEL_D_OFFSET]
                .map(|at| f64::from(read_i32(at)) / 1_000.0),
            speed_error: f64::from(read_u32(PVT_SACC_OFFSET)) / 1_000.0,
            pdop: f64::from(read_u16(PVT_PDOP_OFFSET)) / 100.0,
        })
    }

    /// Converts this navigation solution into a [`GnssFix`] frame stamped with
    /// `timestamp`.
    #[must_use]
    pub fn to_gnss_fix(&self, timestamp: Timestamp) -> GnssFix {
        GnssFix {
            timestamp,
            valid: u64::from(self.valid),
            tow: self.tow,
            latitude: self.latitude,
            longitude: self.longitude,
            height: self.height,
            vel_ned: self.vel_ned,
            horizontal_error: self.horizontal_error,
            vertical_error: self.vertical_error,
            speed_error: self.speed_error,
            pdop: self.pdop,
            satellites: u64::from(self.satellites),
        }
    }
}

impl TryFrom<&[u8]> for Pvt {
    type Error = DecodeError;

    fn try_from(payload: &[u8]) -> Result<Self, Self::Error> {
        Self::decode(payload)
    }
}

/// GNSS constellation identifier reported in `UBX-NAV-SAT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Constellation {
    /// GPS (`gnssId = 0`).
    Gps,
    /// SBAS (`gnssId = 1`).
    Sbas,
    /// Galileo (`gnssId = 2`).
    Galileo,
    /// BeiDou (`gnssId = 3`).
    BeiDou,
    /// IMES (`gnssId = 4`).
    Imes,
    /// QZSS (`gnssId = 5`).
    Qzss,
    /// GLONASS (`gnssId = 6`).
    Glonass,
    /// NavIC / IRNSS (`gnssId = 7`).
    NavIc,
    /// Unrecognized `gnssId` value.
    Unknown(u8),
}

impl Constellation {
    /// Converts a UBX `gnssId` byte to a [`Constellation`].
    #[must_use]
    pub const fn from_ubx_id(id: u8) -> Self {
        match id {
            0 => Self::Gps,
            1 => Self::Sbas,
            2 => Self::Galileo,
            3 => Self::BeiDou,
            4 => Self::Imes,
            5 => Self::Qzss,
            6 => Self::Glonass,
            7 => Self::NavIc,
            other => Self::Unknown(other),
        }
    }

    /// Returns `true` if this constellation is GPS.
    #[must_use]
    pub const fn is_gps(self) -> bool {
        matches!(self, Self::Gps)
    }
}

/// Single satellite entry decoded from `UBX-NAV-SAT`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Satellite {
    /// Satellite constellation.
    pub constellation: Constellation,
    /// Satellite identifier (PRN for GPS).
    pub sv_id: u8,
    /// Carrier-to-noise density ratio in dB-Hz (`0` when not tracked).
    pub cn0_db_hz: u8,
    /// Elevation above the horizon in degrees.
    pub elevation_deg: i8,
    /// Azimuth clockwise from north in degrees.
    pub azimuth_deg: i16,
    /// `true` if this satellite is used in the navigation solution.
    pub used: bool,
}

impl Satellite {
    /// Returns `true` if this satellite belongs to the GPS constellation.
    #[must_use]
    pub const fn is_gps(&self) -> bool {
        self.constellation.is_gps()
    }
}

impl From<Satellite> for GnssSatellite {
    fn from(satellite: Satellite) -> Self {
        Self {
            cn0: f64::from(satellite.cn0_db_hz),
            azimuth: f64::from(satellite.azimuth_deg),
            elevation: f64::from(satellite.elevation_deg),
            used: u64::from(satellite.used),
        }
    }
}

/// Zero-copy iterator over all [`Satellite`] records in a validated
/// `UBX-NAV-SAT` payload.
#[derive(Clone, Debug)]
pub struct NavSat<'a> {
    entries: std::slice::Iter<'a, [u8; NAV_SAT_ENTRY_LEN]>,
}

impl<'a> NavSat<'a> {
    /// Validates a `UBX-NAV-SAT` payload header and returns an iterator over
    /// all satellite records in the message (including untracked entries with
    /// `cn0_db_hz == 0`).
    ///
    /// # Errors
    ///
    /// Returns [`DecodeError`] if the payload is too short, uses an
    /// unsupported version, or does not match the header's `numSvs` count.
    pub fn decode(payload: &'a [u8]) -> Result<Self, DecodeError> {
        let header = payload
            .get(..NAV_SAT_HEADER_LEN)
            .ok_or(DecodeError::InvalidSatHeader)?;
        let version = header[4];
        if version != NAV_SAT_VERSION {
            return Err(DecodeError::UnsupportedSatVersion(version));
        }
        let count = usize::from(header[5]);
        let expected = NAV_SAT_HEADER_LEN + count * NAV_SAT_ENTRY_LEN;
        if payload.len() != expected {
            return Err(DecodeError::InvalidSatLength {
                got: payload.len(),
                expected,
            });
        }
        let (chunks, _) = payload[NAV_SAT_HEADER_LEN..].as_chunks::<NAV_SAT_ENTRY_LEN>();
        Ok(Self {
            entries: chunks.iter(),
        })
    }
}

impl Iterator for NavSat<'_> {
    type Item = Satellite;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = self.entries.next()?;
        Some(Satellite {
            constellation: Constellation::from_ubx_id(entry[0]),
            sv_id: entry[1],
            cn0_db_hz: entry[2],
            elevation_deg: i8::from_le_bytes([entry[3]]),
            azimuth_deg: i16::from_le_bytes([entry[4], entry[5]]),
            used: entry[8] & SAT_FLAG_SV_USED != 0,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

impl ExactSizeIterator for NavSat<'_> {}
impl FusedIterator for NavSat<'_> {}

#[cfg(test)]
mod tests {
    use super::*;

    /// A payload laid out by the datasheet's table.
    fn pvt() -> [u8; NAV_PVT_LEN] {
        let mut payload = [0; NAV_PVT_LEN];
        let mut put = |at: usize, value: i32| {
            payload[at..at + 4].copy_from_slice(&value.to_le_bytes());
        };
        put(PVT_ITOW_OFFSET, 345_678_250);
        put(PVT_LON_OFFSET, 1_396_917_000);
        put(PVT_LAT_OFFSET, -356_895_000);
        put(PVT_HEIGHT_OFFSET, -12_345);
        put(PVT_HACC_OFFSET, 1_500);
        put(PVT_VACC_OFFSET, 2_500);
        put(PVT_VEL_N_OFFSET, 1_000);
        put(PVT_VEL_E_OFFSET, -2_000);
        put(PVT_VEL_D_OFFSET, 3_000);
        put(PVT_SACC_OFFSET, 250);
        payload[PVT_FIX_TYPE_OFFSET] = FIX_TYPE_3D;
        payload[PVT_FLAGS_OFFSET] = FLAG_GNSS_FIX_OK;
        payload[PVT_NUM_SV_OFFSET] = 9;
        payload[PVT_PDOP_OFFSET..PVT_PDOP_OFFSET + 2].copy_from_slice(&156u16.to_le_bytes());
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
        } = Pvt::try_from(pvt().as_slice()).unwrap();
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
            assert!((got - wanted).abs() < 1e-12, "{got} is not {wanted}");
        }
    }

    #[test]
    fn test_only_good_fixes_in_three_dimensions_are_valid() {
        for (fix_type, flags, flags3) in [(0, 1, 0), (2, 1, 0), (5, 1, 0), (3, 0, 0), (3, 1, 1)] {
            let mut payload = pvt();
            (
                payload[PVT_FIX_TYPE_OFFSET],
                payload[PVT_FLAGS_OFFSET],
                payload[PVT_FLAGS3_OFFSET],
            ) = (fix_type, flags, flags3);
            assert!(!Pvt::decode(&payload).unwrap().valid);
        }
    }

    #[test]
    fn test_the_wrong_length_does_not_decode() {
        let payload = pvt();
        assert_eq!(
            Pvt::decode(&payload[1..]),
            Err(DecodeError::InvalidPvtLength {
                got: NAV_PVT_LEN - 1,
                expected: NAV_PVT_LEN,
            })
        );
        assert_eq!(
            Pvt::decode(&[]),
            Err(DecodeError::InvalidPvtLength {
                got: 0,
                expected: NAV_PVT_LEN,
            })
        );
    }

    #[test]
    fn test_satellites_decode() {
        let mut payload = vec![0, 0, 0, 0, 1, 3, 0, 0];
        payload.extend([0, 24, 45, 60, 0x2c, 0x01, 0, 0, 0b1000, 0, 0, 0]);
        payload.extend([2, 7, 30, 0xfb, 0x0a, 0x00, 0, 0, 0, 0, 0, 0]);
        payload.extend([0, 9, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0]);
        let sat_iter = NavSat::decode(&payload).unwrap();
        assert_eq!(sat_iter.len(), 3);
        let seen: Vec<_> = sat_iter.collect();
        let gps = Satellite {
            constellation: Constellation::Gps,
            sv_id: 24,
            cn0_db_hz: 45,
            elevation_deg: 60,
            azimuth_deg: 300,
            used: true,
        };
        let other = Satellite {
            constellation: Constellation::Galileo,
            sv_id: 7,
            cn0_db_hz: 30,
            elevation_deg: -5,
            azimuth_deg: 10,
            used: false,
        };
        let untracked = Satellite {
            constellation: Constellation::Gps,
            sv_id: 9,
            cn0_db_hz: 0,
            elevation_deg: 10,
            azimuth_deg: 0,
            used: false,
        };
        assert_eq!(seen, [gps, other, untracked]);
    }

    #[test]
    fn test_malformed_satellites_do_not_decode() {
        for len in 0..NAV_SAT_HEADER_LEN + NAV_SAT_ENTRY_LEN {
            assert!(NavSat::decode(&vec![1; len]).is_err());
        }
        assert_eq!(
            NavSat::decode(&[0, 0, 0, 0, 2, 0, 0, 0]).unwrap_err(),
            DecodeError::UnsupportedSatVersion(2)
        );
        assert_eq!(NavSat::decode(&[0, 0, 0, 0, 1, 0, 0, 0]).unwrap().len(), 0);
    }
}
