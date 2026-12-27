# `metor-sdr-pack` Design & Math

For the full simulator stack context, see [`../../metor-gps-sim/docs/ARCHITECTURE.md`](../../metor-gps-sim/docs/ARCHITECTURE.md). For the underlying safety state machine, power budget, and clock filter math, see [`../DESIGN.md`](../DESIGN.md).

---

## Design Decisions in Brief

1. **Deferred hardware open (first cycle, not `Radio::new`).** fsw3 invokes system constructors during graph build/validation (`metor build`). Opening a B200 takes seconds and fails on build machines without hardware, so `Radio::new` validates `RadioParams` into a `PowerPlan` and stores a deferred `Rf::Ready(Start)` closure that spawns `RfThread` only on the first execution cycle.
2. **Boot-arm rejection (`BOOT = 1_000_000` µs).** `rf_arm` is intended to run on a channel that starts stopped. If someone misconfigures the channel to auto-start with the target, its `session` timestamp will be within $1\text{ s}$ of `radio`'s first cycle (`boot`), and `radio` permanently refuses that session and logs `armed_at_boot`.
3. **Three-tier Linux real-time priority hierarchy.** Heavy CPU/memory/disk contention can stall normal Linux threads past the 64 ms USB buffer. `radio` configures:
   - `mlockall(MCL_CURRENT | MCL_FUTURE)` (when memory-lock limit is unlimited) to prevent page faults.
   - `RF_PRIORITY = 60` (`SCHED_FIFO`, inherited by `rf-watch`): highest priority so DAC streaming and clock/event polling never starve.
   - `RX_PRIORITY = 50` (`SCHED_FIFO`): drains `RX2` continuously in loopback mode without preempting TX.
   - `CYCLE_PRIORITY = 40` (`SCHED_FIFO | SCHED_RESET_ON_FORK`): keeps the fsw3 cycle thread (which runs `gps_sim` and `radio`) deterministic while preventing child processes like `gnss-sdr` from inheriting real-time priority.
4. **Handoff of `B200Receiver` from the RF thread.** In loopback mode (`receive = true`), `open_loopback` creates both TX and RX handles from a single `Usrp` instance on the RF thread, then sends the `Raised<R>` receiver across a 1-slot channel to `radio`, which spawns `RxThread` once the B200 finishes opening.
5. **Drain `rf_enable`, never `latest`.** `radio` drains `rf_enable` each cycle and only forwards freshly written heartbeats to `RfThread`, ensuring a stopped or crashed `rf_arm` channel trips `Muted::NotArmed` within `100 ms`.
6. **Testable via `pack_with`.** `pack()` wires `open_b200`, while `pack_with(open)` injects any `(Transmitter, Monitor, Option<Receiver>)` (such as `metor_sdr::fake::Fake`) so all pack tests run without a USRP.

---

## Timing & Gain Math

### Timestamp Unit Conversion

fsw3 `Timestamp` is in integer microseconds (`i64`), while `metor-sdr` operates in nanoseconds (`WallTime(i64)`). In `describe()`:
- `leaves` is converted via `mark.leaves.0.div_euclid(1_000)` (µs).
- `waiting` (queue lead ahead of current wall time) is converted via `ns as f64 * 1e-6` (ms).
- `sent` and `received` are block counts multiplied by `1e-3` (s, since each block is exactly $1\text{ ms}$).

### Loopback Receive Level Math

With `default_receive_gain = 60.0 dB` on a B200, an incoming $-85\text{ dBm}$ loopback signal lands around $-35\text{ dBFS}$: roughly $17\text{ dB}$ above the B200's $-52.3\text{ dBFS}$ RX noise floor while leaving $\sim 35\text{ dB}$ of headroom against ADC saturation.

### Power Plan Validation

`RadioParams::plan()` enforces hardware and safety bounds before any thread is spawned:
- `frequency_hz` $\in [70\text{ MHz},\; 6\text{ GHz}]$ (AD9361 tunable range).
- `receive_gain_db` $\in [0.0,\; 76.0]\text{ dB}$ (AD9361 RX gain range).
- Delegates TX gain validation to `metor_sdr::power::PowerPlan::gain()` ($L_{\text{atten}} \ge 30\text{ dB}$, $P_{\text{target}} \le -80\text{ dBm}$, $P_{\text{sig}} < -3\text{ dBFS}$, $G_{\text{tx}} \in [0, 89.75]\text{ dB}$).
