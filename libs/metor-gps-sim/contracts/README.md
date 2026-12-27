# `metor-gps-sim-contracts`

The zero-copy fsw3 frame definitions shared between [`metor-gps-sim-pack`](../pack/README.md) and other flight-software systems (such as a vehicle plant, a test site, a bench scorer, or telemetry panels).

For the overall simulator stack architecture, see [`../docs/ARCHITECTURE.md`](../docs/ARCHITECTURE.md). For design details, see [`DESIGN.md`](DESIGN.md).

---

## Frames

| Frame | Wire Name | Direction | Description |
|---|---|---|---|
| `GpsTruth` | `gps_truth` | Plant $\to$ `gps_sim` | Vehicle true ECEF position, ECEF velocity, attitude quaternion ($\text{ECEF} \leftarrow \text{body}$), and body-frame angular rate |
| `GpsSimStatus` | `gps_sim_status` | `gps_sim` $\to$ Telemetry | Cumulative seconds of signal synthesized (`made`), seconds synthesized with stale truth (`stale`), and active satellite count |
| `GpsSky` | `gps_sky` | `gps_sim` $\to$ Telemetry / Check | Variable-length `FrameMap<u8, Satellite>` (up to 4 KiB) keyed by PRN (`1..=32`) with azimuth, elevation, $C/N_0$, and geometric range |

> **Where are the IQ samples?** Raw IQ sample blocks (`IqBlock`), radio state (`RadioState`), and RF arming (`RfEnable`) are signal-agnostic and live in [`metor-sdr-contracts`](../../metor-sdr/contracts/README.md). Receiver fixes (`GnssFix`, `GnssSky`) live in [`metor-gnss-contracts`](../../metor-gnss-contracts/README.md).

---

## Frame Reference

### `GpsTruth`

| Field | Type | Units / Convention |
|---|---|---|
| `timestamp` | `Timestamp` | Host wall time (µs since Unix epoch) |
| `pos_ecef` | `V3` (`[f64; 3]`) | WGS84 ECEF position (m) |
| `vel_ecef` | `V3` (`[f64; 3]`) | WGS84 ECEF velocity (m/s) |
| `q_ecef_b` | `Quat` (`nox::Quaternion`) | Rotation from body frame to ECEF ($\mathbf{v}_{\text{ECEF}} = \mathbf{q}_{\text{ECEF}\leftarrow b}\,\mathbf{v}_b$) |
| `omega_b` | `V3` (`[f64; 3]`) | Angular velocity of body relative to ECEF, expressed in body axes (rad/s) |

### `GpsSimStatus`

| Field | Type | Units |
|---|---|---|
| `timestamp` | `Timestamp` | µs |
| `made` | `f64` | s (total signal synthesized) |
| `stale` | `f64` | s (blocks made while `GpsTruth` was $> 50\text{ ms}$ old) |
| `satellites` | `u64` | Number of satellites currently synthesized |

### `GpsSky` & `Satellite`

`GpsSky` carries `satellites: FrameMap<u8, Satellite>` keyed by GPS PRN (`1..=32`):

| Field | Type | Units |
|---|---|---|
| `azimuth` | `f64` | deg (clockwise from North, $[0, 360)$) |
| `elevation` | `f64` | deg (above local horizontal; negative is valid in LEO) |
| `cn0` | `f64` | dB-Hz (effective $C/N_0$ including antenna gain) |
| `range` | `f64` | m (geometric light-time distance $c \cdot \tau_{\text{travel}}$) |
