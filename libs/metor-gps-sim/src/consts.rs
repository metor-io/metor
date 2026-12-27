//! Physical and WGS84 constants from IS-GPS-200.

/// Speed of light in vacuum (m/s).
pub const SPEED_OF_LIGHT_MPS: f64 = 299_792_458.0;
/// GPS L1 carrier frequency (Hz).
pub const L1_HZ: f64 = 1_575.42e6;
/// C/A code chipping rate (chips/s).
pub const CHIP_HZ: f64 = 1.023e6;
/// WGS84 Earth gravitational parameter (m³/s²), as specified in IS-GPS-200.
pub const EARTH_MU: f64 = 3.986005e14;
/// WGS84 Earth rotation rate (rad/s), as specified in IS-GPS-200.
pub const EARTH_ROTATION_RATE_RAD_S: f64 = 7.292_115_146_7e-5;
/// Value of π defined by IS-GPS-200 for broadcast navigation computations.
#[expect(
    clippy::approx_constant,
    reason = "IS-GPS-200 specifies this truncated value"
)]
pub const GPS_PI: f64 = 3.141_592_653_589_8;
/// Relativistic clock correction constant $F = -2\sqrt{\mu}/c^2$ (s/√m).
pub const RELATIVISTIC_CLOCK_FACTOR: f64 = -4.442807633e-10;
/// WGS84 ellipsoid semi-major axis (m).
pub const WGS84_SEMI_MAJOR_AXIS_M: f64 = 6_378_137.0;
/// WGS84 ellipsoid first eccentricity squared (dimensionless).
pub const WGS84_ECCENTRICITY_SQ: f64 = 6.694_379_990_141_316e-3;
