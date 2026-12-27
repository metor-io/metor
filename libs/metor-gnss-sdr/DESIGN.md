# `metor-gnss-sdr` Design & Math

For the full simulator stack context, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md).

---

## 1. Design Decisions in Brief

1. **Out-of-process supervision over FIFO + UDP.** Spawning `gnss-sdr` as a child process in its own `TempDir` and process group keeps GPL-3.0 out of the fsw3 pack, isolates crashes, and avoids cluttering the working directory with glog files (`clean_logs` prunes old logs on every restart). On Linux, `PR_SET_PDEATHSIG(SIGKILL)` (`set_parent_process_death_signal`) guarantees no orphan `gnss-sdr` survives if the target is killed.
2. **Non-blocking cyclic path + dedicated FIFO feeder thread.** Writing to a POSIX FIFO blocks when GNSS-SDR is busy acquiring satellites. `Runner` owns a bounded 1,000-block ($1\text{ s}$) queue and a 128-buffer recycling pool (`POOL = 128`) so `gnss_sdr` never blocks or allocates steadily on the cyclic thread. If the queue fills (GNSS-SDR fell $> 1\text{ s}$ behind), `Runner::feed` triggers a non-blocking `SIGKILL` to the child process group (`signal_kill` via `try_lock`) and lets the supervisor thread reap, back off $1\text{ s}$, drain stale blocks, and restart cleanly.
3. **Zero-padding to preserve sample time (`order.rs`).** GNSS-SDR derives receiver time solely by counting samples read from the FIFO. If a few blocks are lost (e.g., an RX overflow), simply skipping them would jump receiver time backwards and break tracking. `Order` pads gaps up to $1\text{ s}$ (`MOST_ZEROS = 4_000_000` samples) with zero IQ bytes, drops duplicate/late blocks (`first < next`), and triggers a clean restart on gaps $> 1\text{ s}$ or a new radio `run`.
4. **Hand-coded minimal `prost` structs (`packets.rs`).** Instead of pulling GNSS-SDR's full `.proto` build pipeline, `MonitorPvt` and `Observables`/`GnssSynchro` declare only the protobuf field tags needed; unknown fields are skipped cleanly by `prost`, and malformed/empty packets are dropped and counted in `bad_packets`.
5. **Bounded UDP drains & sky holdover.** Each cycle drains at most `MOST_PACKETS = 1_000` packets per socket so a packet flood cannot stall a cycle. Tracked satellites expire after `FORGET = 2.5 s` — comfortably longer than the $1\text{ s}$ (`decimation_factor = 1000`) monitor cadence so scheduling jitter never causes satellites to blink in and out of `GnssSky`.
6. **Pinned GNSS-SDR 0.0.21.** GNSS-SDR 0.0.19 stops reading a FIFO ~39 s into a stream; `justfile` pins 0.0.21 from nixpkgs.

---

## 2. Math in `metor-gnss-sdr`

### ECEF Covariance $\to$ Local ENU Standard Deviations (`packets.rs`)

GNSS-SDR's `MonitorPvt` reports the $3 \times 3$ symmetric position covariance matrix $\mathbf{P}_{\text{ECEF}}$ in meters squared:

$$\mathbf{P}_{\text{ECEF}} = \begin{bmatrix} \sigma_{xx} & \sigma_{xy} & \sigma_{zx} \\ \sigma_{xy} & \sigma_{yy} & \sigma_{yz} \\ \sigma_{zx} & \sigma_{yz} & \sigma_{zz} \end{bmatrix}$$

To populate `GnssFix::{horizontal_error, vertical_error}` in the local tangent plane at geodetic $(\phi, \lambda)$, `enu_variances` forms the three unit basis vectors of the local East–North–Up frame expressed in ECEF:

$$\hat{\mathbf{e}} = \begin{bmatrix} -\sin\lambda \\ \cos\lambda \\ 0 \end{bmatrix}, \qquad \hat{\mathbf{n}} = \begin{bmatrix} -\sin\phi\cos\lambda \\ -\sin\phi\sin\lambda \\ \cos\phi \end{bmatrix}, \qquad \hat{\mathbf{u}} = \begin{bmatrix} \cos\phi\cos\lambda \\ \cos\phi\sin\lambda \\ \sin\phi \end{bmatrix}$$

Each local-axis variance is the quadratic form $\sigma_a^2 = \hat{\mathbf{a}}^T \mathbf{P}_{\text{ECEF}} \hat{\mathbf{a}}$:

$$\sigma_E^2 = \hat{\mathbf{e}}^T \mathbf{P}_{\text{ECEF}} \hat{\mathbf{e}}, \qquad \sigma_N^2 = \hat{\mathbf{n}}^T \mathbf{P}_{\text{ECEF}} \hat{\mathbf{n}}, \qquad \sigma_U^2 = \hat{\mathbf{u}}^T \mathbf{P}_{\text{ECEF}} \hat{\mathbf{u}}$$

Finally, clamping against tiny negative numerical round-off:

$$\text{horizontal\_error} = \sqrt{\max(\sigma_E^2 + \sigma_N^2,\; 0)}, \qquad \text{vertical\_error} = \sqrt{\max(\sigma_U^2,\; 0)}$$

### Velocity Frame Conversion

GNSS-SDR reports ENU velocity `(vel_e, vel_n, vel_u)`. Converting to `GnssFix`'s NED frame is:

$$\mathbf{v}_{\text{NED}} = \begin{bmatrix} v_N \\ v_E \\ -v_U \end{bmatrix}$$

### Fix Validity & Time Conversion

- `tow` (seconds) $= \text{tow\_at\_current\_symbol\_ms} \times 10^{-3}$.
- `valid = 1` iff `solution_status != 0` (RTKLIB solved) **and** `valid_sats >= 4` (at least 4 satellites are required for a 3D fix + clock bias).
- Sample accounting in `GnssSdrStatus`: `fed` and `zeros` in seconds are $\text{samples} / f_s$ with $f_s = 4\times 10^6\text{ Hz}$.
