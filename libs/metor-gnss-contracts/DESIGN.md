# `metor-gnss-contracts` Design & Math

For the full simulator stack context, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md).

---

## Design Decisions in Brief

1. **One common contract for hardware and software receivers.** Separating `GnssFix` and `GnssSky` out of `metor-ublox` into their own Apache-2.0 crate allows `metor-ublox`, `metor-gnss-sdr`, flight navigation systems, and `examples/gps-bench` to share one interface without pulling in serial-port or protobuf dependencies.
2. **Ellipsoidal height (`height`), never MSL.** Different receivers bundle different geoid undulation tables (EGM96, EGM2008, or none). Standardizing on WGS84 ellipsoidal height guarantees exact agreement with `metor-gps-sim`'s `Geodetic::to_ecef()` / `from_ecef()` without geoid offsets (which can exceed $30\text{–}100\text{ m}$).
3. **`NaN` for receiver-unsupported observables.** Rather than inventing sentinel numbers (`-1`, `0.0`) or optional wrapper structs, fields that a particular receiver cannot report (`speed_error`, `azimuth`, and `elevation` from GNSS-SDR) are explicitly `f64::NAN`.
4. **Separate `others` counter for RF-leakage auditing.** When running a cabled GPS-only test bench, hearing *any* GLONASS, Galileo, or BeiDou satellite (`others > 0`) immediately proves that real sky signals are leaking into the receiver's antenna or chassis.
5. **Zero-copy `#[repr(C)]` layout.** Matches `metor-gps-sim-contracts` and `metor-sdr-contracts` (`zerocopy` traits + `FrameMap` capped at `4 KiB`).

---

## Coordinate & Accuracy Definitions

- **Geodetic position $(\phi, \lambda, h)$:** Latitude and longitude in degrees, height $h$ in meters above the WGS84 reference ellipsoid ($a = 6\,378\,137\text{ m}$, $e^2 = 6.694\,379\,990\,141\,316 \times 10^{-3}$).
- **Local velocity (`vel_ned`):** Local tangent-plane velocity in **North–East–Down (NED)** order:
  $$\mathbf{v}_{\text{NED}} = \begin{bmatrix} v_N \\ v_E \\ v_D \end{bmatrix} = \begin{bmatrix} v_N \\ v_E \\ -v_U \end{bmatrix}$$
  (Notice the sign flip when converting from GNSS-SDR's ENU velocity `[vel_e, vel_n, vel_u]` to `[vel_n, vel_e, -vel_u]`.)
- **Position uncertainty (`horizontal_error`, `vertical_error`):** Given a local ENU position covariance matrix with diagonal variances $(\sigma_E^2, \sigma_N^2, \sigma_U^2)$:
  $$\sigma_H = \sqrt{\sigma_E^2 + \sigma_N^2} \quad (\text{2D DRMS}), \qquad \sigma_V = \sqrt{\sigma_U^2} \quad (1\sigma\text{ vertical})$$
- **PDOP (Position Dilution of Precision):** From the geometry matrix $\mathbf{H}$ of unit line-of-sight vectors (plus a column of ones for receiver clock bias), $(\mathbf{H}^T \mathbf{H})^{-1}$ has spatial diagonal entries $(q_{xx}, q_{yy}, q_{zz})$, and:
  $$\text{PDOP} = \sqrt{q_{xx} + q_{yy} + q_{zz}}$$
  A lower PDOP ($\approx 1.5\text{–}2.5$) indicates well-spread satellites across the sky; high PDOP ($> 6$) indicates poor geometry that amplifies pseudorange noise into position error.
