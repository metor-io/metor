# `metor-sdr-uhd` Design & Math

For the full simulator stack context, see [`../../metor-gps-sim/docs/ARCHITECTURE.md`](../../metor-gps-sim/docs/ARCHITECTURE.md).

---

## 1. Design Decisions in Brief

1. **Minimal hand-written C FFI + `libloading`.** Existing Rust `uhd` crates did not implement TX streaming and required `libuhd` at compile time. `ffi.rs` isolates all `unsafe` code behind a compact `api!` macro that loads ~35 `uhd_*` C symbols at runtime via `libloading` and deliberately forgets the `Library` handle on success (UHD spawns internal threads that remain live for the process lifetime).
2. **Thread-safety via `Arc<Mutex<Usrp>>` + independent streamers.** UHD mutates per-handle error state on every call, so a `Usrp` handle cannot be called concurrently from two threads. `B200` and `B200Monitor` share `Controls = Arc<Mutex<Usrp>>` (using poison-recovering `lock()` so a panic elsewhere can never prevent `Drop` from cutting TX gain to `0 dB`), while `Streamer` and `RxStreamer` are owned exclusively by their respective TX and RX threads.
3. **Strict drop order.** Both `B200` and `B200Receiver` declare their `streamer` field *before* `controls` (`Arc<Mutex<Usrp>>`), guaranteeing Rust drops the UHD streamer handles before the parent `Usrp` handle is freed.
4. **Pre-allocated UHD metadata handles.** `Streamer` allocates its `middle`, `end`, and `event` metadata handles once at creation (and `RxStreamer` reuses one `about` handle), avoiding per-block heap allocations inside `libuhd` during 1000 block/s streaming. Only the single `Part::First(time)` packet at the start of a run allocates a temporary `tx_metadata` handle.
5. **Explicit end-of-burst & event draining.** `B200::stop()` sends an empty packet with `end_of_burst = true` (`Part::End`), and `B200::start()` drains any queued async events (`forget()`) before scheduling the next run. Without this, an aborted stream drains dry in the FPGA and reports a stale underrun into the next run.
6. **Read-back verification on open.** `set_rate`, `tune`, `set_up_rx`, and `tune_rx` immediately read back the actual hardware settings from UHD and fail with `UhdError::Setting` if the rate differs by $> 10^{-3}\text{ Hz}$, the target frequency by $> 1\text{ Hz}$, or the RF LO by $> 1\text{ kHz}$.

---

## 2. RF Tuning, Clocking, and Queue Math

### Two-Stage LO-Offset Tuning

Direct-conversion transceivers (such as the B200's AD9361) exhibit carrier feedthrough (DC offset / LO leakage) right at the analog local oscillator frequency $f_{\text{RF}}$. If $f_{\text{RF}} = f_{L1}$, that continuous-wave tone lands in the center of the GPS C/A spectrum and degrades correlation.

`TuneRequest::new(hz, CARRIER_OFFSET)` configures UHD's two-stage tune policy with `CARRIER_OFFSET = 5 MHz`:
- **Manual RF stage:** $f_{\text{RF}} = f_{\text{target}} + 5\text{ MHz}$ (for GPS L1: $1580.42\text{ MHz}$, well outside the $\pm 1.023\text{ MHz}$ C/A mainlobe).
- **Auto DSP stage:** UHD automatically configures the FPGA CORDIC mixer to $f_{\text{DSP}} \approx -5\text{ MHz}$ so that:
  $$f_{\text{RF}} + f_{\text{DSP}} = f_{\text{target}}$$
- **Analog filter bandwidth:** `BANDWIDTH = 20 MHz` ($\pm 10\text{ MHz}$ around $f_{\text{RF}}$), comfortably passing the signal sitting $5\text{ MHz}$ below the LO ($-5 \pm 2\text{ MHz} \subset [-10, +10]\text{ MHz}$) with flat passband gain.

The exact same $+5\text{ MHz}$ offset is applied to `RX2` in `open_loopback`, keeping RX DC leakage out of band as well.

### Master Clock Rate & USB Queue Depth

- **Master clock:** `master_clock_rate = 32e6` ($32\text{ MHz}$). At `SAMPLE_RATE = 4e6` ($4\text{ Msps}$), the FPGA uses an exact integer decimation/interpolation factor of $32 / 4 = 8$, giving clean half-band filtering and exact $250\text{ ns}$ sample ticks.
- **USB send buffer:** `num_send_frames = 128`. On USB 3.0, each UHD B200 transport frame carries $\approx 2040$ `sc16` samples ($\approx 0.51\text{ ms}$ at $4\text{ Msps}$), so 128 frames buffer:
  $$128 \times 0.5\text{ ms} \approx 64\text{ ms}$$
  of signal in flight ahead of the DAC — matching `metor-gps-sim-pack`'s $80\text{ ms}$ production lead.
- **Start lead & send timeout:** `LEAD = 100 ms` schedules sample 0 at $t_{\text{start}} = t_{\text{now}} + 0.1\text{ s}$ so the initial burst fills the queue before transmission begins, and `SEND_WAIT = 0.2 s` exceeds `LEAD` so the first blocking `send` never spuriously times out.

### Hardware Time Conversion (`Time` $\leftrightarrow$ `RadioTime`)

UHD represents hardware time as `(seconds: i64, fraction: f64)` with `fraction` $\in [0, 1)$, whereas `metor-sdr` uses integer nanoseconds `RadioTime(i64)`:

$$\text{nanos}(s, f) = s \cdot 10^9 + \operatorname{round}(f \cdot 10^9)$$
$$s = \left\lfloor \frac{t_{\text{ns}}}{10^9} \right\rfloor, \qquad f = \frac{t_{\text{ns}} \bmod 10^9}{10^9}$$

Using Euclidean division/remainder (`div_euclid` / `rem_euclid`) ensures $f \in [0, 1)$ and exact nanosecond round-trip fidelity across the full `i64` range.
