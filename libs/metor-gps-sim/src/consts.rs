//! Constants from IS-GPS-200 and WGS84.

/// Speed of light (m/s).
pub const SPEED_OF_LIGHT: f64 = 299_792_458.0;
/// L1 carrier frequency (Hz).
pub const L1_HZ: f64 = 1_575.42e6;
/// C/A code rate (chips/s).
pub const CHIP_HZ: f64 = 1.023e6;
/// Earth's gravitational parameter (m³/s²), as receivers use it.
pub const MU: f64 = 3.986005e14;
/// Earth's rotation rate (rad/s), as receivers use it.
pub const EARTH_RATE: f64 = 7.292_115_146_7e-5;
/// The value of π the broadcast message uses.
#[expect(clippy::approx_constant, reason = "the spec rounds it")]
pub const GPS_PI: f64 = 3.141_592_653_589_8;
/// Relativistic clock correction (s/√m).
pub const RELATIVITY: f64 = -4.442807633e-10;
/// WGS84 semi-major axis (m).
pub const WGS84_A: f64 = 6_378_137.0;
/// WGS84 first eccentricity squared.
pub const WGS84_E2: f64 = 6.694_379_990_141_316e-3;
