# `metor-gps-sim-pack` Design & Math

For the overall simulator stack design, see [`../docs/ARCHITECTURE.md`](../docs/ARCHITECTURE.md). For the underlying GPS signal math, see [`../DESIGN.md`](../DESIGN.md).

---

## Design Decisions in Brief

1. **Cyclic system, not async or threaded.** In fsw3, async systems cannot raise `Alarms`, and a separate fsw3 threaded system still exchanges records only once per cycle. Running `gps_sim` directly in the cyclic loop (at $\sim 1\text{ ms}$ of CPU work per $10\text{ ms}$ cycle for 10 satellites) minimizes latency and keeps alarms synchronous.
2. **Deferred engine construction (`Maker::Waiting`).** At pack initialization (`GpsSim::new`), all parameters and RINEX/synthetic ephemerides are validated and loaded into a `Plan`, but `Engine::new` waits until the first finite `GpsTruth` arrives. This ensures the initial satellite visibility check and channel phases start from the vehicle's real initial position without requiring a duplicate starting position in params.
3. **Drain, don't `latest`.** Both `truth` and `radio_state` are drained each cycle (`drain().flatten().last()`). Using `latest()` would replay a stale `GpsTruth` forever after a plant stalled, defeating the $50\text{ ms}$ freshness check.
4. **80 ms lead (`LEAD = 80_000_000` ns).** The B200 queues up to $64\text{ ms}$ of USB send frames. Staying $80\text{ ms}$ ahead keeps the hardware FIFO full while absorbing up to $\sim 60\text{ ms}$ of cycle jitter without starving the radio.
5. **Zero steady-state cyclic allocations.** `views: Vec<SatelliteView>` is pre-allocated to `Prn::COUNT` (32) once in `GpsSim::new`, and `Signal` reuses its internal `Vec<Iq16>` block buffer. Status and sky telemetry are throttled to $10\text{ Hz}$ (`REPORT_PERIOD = 100_000` µs) so reporting never bloats the 100 Hz cycle or database.
6. **Two-day synthetic window (`SYNTHETIC_DAYS = 2`).** When `rinex` is omitted, `GpsSimParams::plan` generates 48 hours of nominal 2-hour ephemerides starting at `start`, enough for long soak tests with negligible startup cost.
7. **Always-on AWGN.** Unlike `EngineConfig::default()` (which allows noiseless testing), the pack always enables AWGN (`noise: Some(self.seed)`). That guarantees the output power stays near `SIGNAL_DBFS = -21.3 dBFS`, matching `radio`'s `PowerPlan`.

---

## Lead-Time & Extrapolation Math

Each cycle at host wall time $t_{\text{now}}$, `gps_sim` receives the radio's latest timing mark from the previous cycle:

$$\text{Mark} = (\text{run},\; s_{\text{mark}},\; t_{\text{leaves}})$$

meaning sample $s_{\text{mark}}$ of stream `run` will leave the SDR antenna at host wall time $t_{\text{leaves}}$.

`metor_sdr::ahead::Ahead` computes the next due block starting at sample $s_{\text{first}}$, whose air time is:

$$t_{\text{block,start}} = t_{\text{leaves}} + (s_{\text{first}} - s_{\text{mark}})\cdot \frac{1}{f_s}$$

with $1/f_s = 250\text{ ns/sample}$. Blocks are generated in a loop while:

$$t_{\text{block,start}} < t_{\text{now}} + 80\text{ ms}$$

Any block whose $t_{\text{block,start}} \le t_{\text{now}}$ is already too late to transmit and is skipped by `Ahead`.

For each block generated, `Signal::make` extrapolates the vehicle's latest fresh `GpsTruth` from $t_{\text{truth}}$ to the **end** of that 1 ms block:

$$t_{\text{end}} = t_{\text{block,start}} + 1\text{ ms}, \qquad \Delta t = t_{\text{end}} - t_{\text{truth}}$$

### Linear extrapolation error budget

Because `Motion::at` uses constant ECEF velocity (no acceleration term), a vehicle accelerating at $a$ experiences a position prediction error over total lead $\Delta t$ of:

$$\epsilon_{\text{pos}} \approx \frac{1}{2}\,a\,(\Delta t)^2$$

At $100\text{ Hz}$ cycle rate with an $80\text{ ms}$ lead, typical $\Delta t \approx 80\text{–}90\text{ ms}$:
- For a static site ($a = 0$): $\epsilon_{\text{pos}} = 0$.
- For a $1g$ maneuvering aircraft or LEO spacecraft ($a \approx 10\text{ m/s}^2$): $\epsilon_{\text{pos}} \approx \frac{1}{2}(10)(0.085)^2 \approx 3.6\text{ cm}$ — well below pseudorange noise and smoothly tracked as new `GpsTruth` updates arrive every $10\text{ ms}$.

### Freshness Gate

A block is tagged `valid = 1` if and only if:

$$|t_{\text{now}} - t_{\text{truth}}| \le 50\text{ ms}$$

When truth goes stale ($> 50\text{ ms}$), `Signal` stops extrapolating (holding the last known pose so the vehicle does not fly off into space), marks `valid = 0`, increments `stale`, and `gps_sim` raises the `no_truth` warning alarm. Downstream, `radio` sees `valid = 0`, drops TX gain to $0\text{ dB}$, and sends zeros until fresh truth resumes.
