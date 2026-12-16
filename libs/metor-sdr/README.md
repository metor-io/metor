# `metor-sdr`

A signal-agnostic, Apache-2.0 library for streaming complex baseband IQ samples to and from a software-defined radio **safely and in real time**.

Nothing in `metor-sdr` knows about GPS. It owns the hardware-independent abstractions — sample types, RF power budgeting, clock linking, block scheduling, operator arming, fault latching, and real-time worker threads — so any signal generator (GPS L1, L2/L5, Galileo, or IQ playback) inherits the same RF safety guarantees.

For how `metor-sdr` fits into the full GPS simulator stack, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md). For design decisions and mathematical details, see [`DESIGN.md`](DESIGN.md).

---

## Key Constants

| Constant | Value | Meaning |
|---|---|---|
| `SAMPLE_RATE` | `4_000_000` | Sample rate (4 Msps) |
| `BLOCK_SAMPLES` | `4_000` | Samples per 1 ms block |
| `BLOCK_NANOS` | `1_000_000` | Duration of one block (1 ms in ns) |

---

## Module Tour

| Module | What It Provides |
|---|---|
| `iq` | `Iq16` (`#[repr(C)]` interleaved `i16` I/Q sample) and `write_iq` for raw `sc16` file output |
| `radio` | Hardware traits: `Transmitter`, `Monitor`, `Receiver`, plus `RadioError`, `RadioEvent`, `Heard` |
| `power` | `PowerPlan`, `PowerError`, `dbfs` — computes safe TX gain from attenuators, target dBm, and signal dBFS |
| `timebase` | `RadioTime`, `WallTime`, `HostTime`, `Reading`, `Timebase`, `ClockStep` — maps SDR clock to host wall clock and detects NTP/wall steps |
| `ahead` | `Mark`, `Ahead` — tells a signal producer which 1 ms blocks to synthesize to stay a fixed lead ahead of air time |
| `sender` | `Sender<T>`, `Session`, `Input`, `Fault`, `Muted`, `Next`, `Block`, `Status` — the RF safety state machine |
| `rf_thread` | `RfThread`, `Queued`, `Report`, `Worker`, `watch` — dedicated TX & monitor threads with buffer recycling |
| `rx_thread` | `RxThread`, `HeardBlock`, `RxCounts` — dedicated RX thread re-framing samples into 1 ms blocks numbered by hardware timestamp |
| `realtime` | Linux `SCHED_FIFO` (`raise`, `raise_alone`) and `mlockall` (`lock_memory`) helpers |
| `fake` | (`feature = "fake"` or `cfg(test)`) Paced `Fake` transmitter/monitor and `Script` receiver for deterministic hardware-free tests |

---

## Quick Example: Safe Power Plan & Sender

```rust
use metor_sdr::power::PowerPlan;

// 30 dB fixed attenuator, -85 dBm at receiver input, -21.3 dBFS GPS noise floor
let plan = PowerPlan {
    attenuation: 30.0,
    level: -85.0,
    signal: -21.3,
};

let tx_gain_db = plan.gain()?;   // 36.05 dB
let max_block_dbfs = plan.loudest(); // -18.3 dBFS (signal + 3 dB headroom)
# Ok::<(), metor_sdr::power::PowerError>(())
```

---

## Testing

```bash
cargo test -p metor-sdr
```
