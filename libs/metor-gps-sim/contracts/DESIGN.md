# `metor-gps-sim-contracts` Design & Math

For the full stack context, see [`../docs/ARCHITECTURE.md`](../docs/ARCHITECTURE.md).

---

## Design Decisions in Brief

1. **Contracts-only dependency boundary.** Flight-software plants, guidance/navigation systems, and test benches depend only on this lightweight Apache-2.0 crate — never on the simulator engine, packs, or any GPL radio crate.
2. **Zero-copy `#[repr(C)]` layout.** Every frame derives `zerocopy::{FromBytes, IntoBytes, Immutable, KnownLayout}` and `metor_fsw_3::Frame`, allowing lock-free ring transport inside a target and direct serialization over `metor-proto` across targets without allocations or custom codecs.
3. **Human-facing units in telemetry, SI radians in kinematics.** `GpsTruth` uses SI meters, m/s, and rad/s for direct mathematical use by the engine, while `GpsSky` stores azimuth and elevation in degrees (matching `metor-gnss-contracts::GnssSky` and panel plots).
4. **Bounded variable-length sky map.** `GpsSky` uses `FrameMap<u8, Satellite>` capped at `max_len = 4096` bytes. With at most 32 GPS PRNs and 32 bytes per `Satellite` entry, the worst-case payload fits comfortably within 4 KiB while leaving unused slots unallocated on the wire.
5. **No radio frames here.** Splitting `IqBlock`, `RadioState`, and `RfEnable` into `metor-sdr-contracts` lets `gps_sim` stay purely a signal producer while `radio` stays reusable for any RF waveform.

---

## Kinematics & Frame Conventions

`GpsTruth` defines the exact rigid-body state expected by `metor-gps-sim::vehicle::Motion`:

- **Position & velocity ($\mathbf{r}_{\text{ECEF}}, \mathbf{v}_{\text{ECEF}}$):** Expressed in the rotating WGS84 Earth-Centered Earth-Fixed frame. Note that $\mathbf{v}_{\text{ECEF}} = \left.\frac{d\mathbf{r}}{dt}\right|_{\text{ECEF}}$ is the **Earth-relative** velocity (zero for a static site on the ground), not inertial velocity.
- **Attitude ($\mathbf{q}_{\text{ECEF}\leftarrow b}$):** Active rotation mapping a vector in vehicle body coordinates to ECEF:
  $$\mathbf{v}_{\text{ECEF}} = \mathbf{q}_{\text{ECEF}\leftarrow b}\,\mathbf{v}_b\,\mathbf{q}_{\text{ECEF}\leftarrow b}^*$$
- **Body angular rate ($\boldsymbol{\omega}_b$):** The angular velocity of the body frame **relative to ECEF**, resolved in body axes:
  $$\dot{\mathbf{q}}_{\text{ECEF}\leftarrow b} = \frac{1}{2}\,\mathbf{q}_{\text{ECEF}\leftarrow b} \otimes \begin{bmatrix} 0 \\ \boldsymbol{\omega}_b \end{bmatrix}$$
  If your dynamics model integrates angular rate relative to ECI ($\boldsymbol{\omega}_{b/\text{ECI}}^b$), subtract Earth's rotation rate rotated into body coordinates before filling `GpsTruth`:
  $$\boldsymbol{\omega}_b = \boldsymbol{\omega}_{b/\text{ECI}}^b - \mathbf{q}_{\text{ECEF}\leftarrow b}^* \, \begin{bmatrix} 0 \\ 0 \\ \dot{\Omega}_e \end{bmatrix}$$
  For a stationary Earth-fixed site (like `gps-bench`'s `site` system), $\mathbf{v}_{\text{ECEF}} = \mathbf{0}$ and $\boldsymbol{\omega}_b = \mathbf{0}$.
- **Timestamp alignment:** `GpsTruth::timestamp` is in host wall-clock microseconds (`Timestamp`), converted to nanoseconds (`* 1_000`) by `gps_sim` so `Motion::at` can extrapolate cleanly to the radio's `WallTime` air-time prediction.
