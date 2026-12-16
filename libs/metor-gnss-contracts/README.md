# `metor-gnss-contracts`

Receiver-agnostic fsw3 frames (`GnssFix` and `GnssSky`) written by every GNSS receiver driver in Metor — whether hardware ([`metor-ublox`](../metor-ublox/README.md)) or software ([`metor-gnss-sdr`](../metor-gnss-sdr/README.md)).

Because both drivers emit these exact same frames, downstream navigation filters, telemetry panels, and test benches (`examples/gps-bench`) can switch between a real u-blox receiver and a live GNSS-SDR loopback with zero code changes.

For the full GPS simulator stack, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md). For design choices and coordinate/error definitions, see [`DESIGN.md`](DESIGN.md).

---

## Frames

| Frame | Wire Name | Description |
|---|---|---|
| `GnssFix` | `gnss_fix` | Receiver navigation solution: 3D validity, GPS time of week, WGS84 geodetic position, NED velocity, uncertainty estimates, PDOP, and satellite count |
| `GnssSky` | `gnss_sky` | Tracked sky snapshot (up to 4 KiB): count of non-GPS satellites (`others`) and a `FrameMap<u8, GnssSatellite>` of GPS PRNs (`1..=32`) |

---

## Frame Reference

### `GnssFix`

| Field | Type | Units / Meaning |
|---|---|---|
| `timestamp` | `Timestamp` | Host wall time (µs) when received |
| `valid` | `u64` | `1` for a valid 3D fix; `0` otherwise |
| `tow` | `f64` | s (GPS Time of Week) |
| `latitude` | `f64` | deg (WGS84 geodetic latitude) |
| `longitude` | `f64` | deg (WGS84 geodetic longitude) |
| `height` | `f64` | m (height above WGS84 ellipsoid — **not** MSL/geoid) |
| `vel_ned` | `[f64; 3]` | m/s (`[North, East, Down]`) |
| `horizontal_error` | `f64` | m (estimated 1-sigma / 2D DRMS horizontal position error) |
| `vertical_error` | `f64` | m (estimated 1-sigma vertical position error) |
| `speed_error` | `f64` | m/s (estimated speed error, or `NaN` if unsupported by receiver) |
| `pdop` | `f64` | Position Dilution of Precision (dimensionless) |
| `satellites` | `u64` | Number of satellites used in the fix |

### `GnssSky` & `GnssSatellite`

`GnssSky` carries `others: u64` (non-GPS satellites heard — useful for detecting real-sky RF leakage during GPS-only bench tests) and `gps: FrameMap<u8, GnssSatellite>` keyed by GPS PRN:

| Field | Type | Units / Meaning |
|---|---|---|
| `cn0` | `f64` | dB-Hz |
| `azimuth` | `f64` | deg clockwise from North (`NaN` if the receiver does not report look angles, e.g., GNSS-SDR) |
| `elevation` | `f64` | deg above horizon (`NaN` if unreported) |
| `used` | `u64` | `1` if used in the PVT fix; `0` if tracked only |
