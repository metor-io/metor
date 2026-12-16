# `metor-sdr-pack`

> **License: GPL-3.0-or-later** (because it links [`metor-sdr-uhd`](../uhd/README.md) / UHD). No Apache-2.0 crate may depend on this crate.

The fsw3 pack providing the **`radio`** cyclic system (driving a USRP B200 over UHD with real-time threads and full RF safety) and the **`rf_arm`** deadman sequence.

For the overall simulator stack architecture, see [`../../metor-gps-sim/docs/ARCHITECTURE.md`](../../metor-gps-sim/docs/ARCHITECTURE.md). For design decisions, priorities, and arming logic, see [`DESIGN.md`](DESIGN.md).

---

## Systems & Sequences

```
IqBlock (TX)  ──▶ ┌───────┐ ──▶ RadioState   (run, mark, leaves, waiting, rf_on, gain, ...)
                  │ radio │ ──▶ IqBlock (RX) (when receive = true, from B200 RX2)
RfEnable      ──▶ └───────┘
   ▲                  │
   │                  └── Alarms: radio_lost, rf_fault (critical); no_signal, receive_lost (warning)
┌────────┐
│ rf_arm │  (sequence on a stopped channel; writes RfEnable every cycle while running)
└────────┘
```

### `radio` Ports

| Port | Direction | Frame | Description |
|---|---|---|---|
| `blocks` | Input | `IqBlock` | 1 ms baseband blocks to transmit |
| `rf_enable` | Input | `RfEnable` | Operator arming heartbeats from `rf_arm` |
| `state` | Output | `RadioState` | Stream timing mark, queue depth, RF status, and counters |
| `received` | Output | `IqBlock` | 1 ms blocks heard on B200 `RX2` (only written when `receive = true`) |

### `radio` Alarms

| Alarm | Severity | Raised When |
|---|---|---|
| `radio_lost` | Critical | The B200 could not be opened or the RF thread exited/panicked |
| `rf_fault` | Critical | A safety fault (`Underrun`, `Late`, `Starved`, `OutOfStep`, `Loud`, `Radio`, `ClockStep`) latched for the active arming session |
| `no_signal` | Warning | Armed, but the producer's latest block had `valid == 0` |
| `receive_lost` | Warning | `receive = true`, and the RX thread stopped or errored |

---

## Parameters (`RadioParams`)

| Field | Type | Default | Description |
|---|---|---|---|
| `frequency_hz` | `f64` | *(required)* | RF center frequency in Hz (B200 range: $70\text{ MHz} \dots 6\text{ GHz}$; GPS L1 is `1575.42e6`) |
| `attenuation_db` | `f64` | *(required)* | Fixed inline attenuation fitted between B200 and receiver (dB; must be $\ge 30.0$) |
| `signal_dbfs` | `f64` | *(required)* | Nominal digital baseband power of incoming `IqBlock`s (dBFS; `-21.3` for `metor-gps-sim`; blocks $> \text{signal\_dbfs} + 3\text{ dB}$ trip `Fault::Loud`) |
| `level_dbm` | `f64` | `-85.0` | Target power delivered to the receiver input (dBm; must be $\le -80.0$) |
| `serial` | `Option<String>` | `None` | Specific B200 serial number, or `None` for any attached device |
| `uhd_library` | `Option<String>` | `None` | Path to `libuhd.so`, or `None` to use `METOR_UHD_LIB` / system default |
| `receive` | `bool` | `false` | Also capture `RX2` continuously and emit blocks on `received` (for RF loopback) |
| `receive_gain_db` | `f64` | `60.0` | `RX2` gain in dB ($0.0 \dots 76.0$; `60.0` puts $-85\text{ dBm}$ at $\approx -35\text{ dBFS}$) |

---

## Operational Safety Notes

1. **Always place `rf_arm` on a channel with `start="stopped"`.** As a backup guard, `radio` refuses any `RfEnable` session whose timestamp is within $1\text{ s}$ of target boot (`armed_at_boot`).
2. **Real-time privileges (optional, recommended for zero underruns).** On startup, `radio` attempts `mlockall` and `SCHED_FIFO` priorities (`60` for RF, `50` for RX, `40` for the cycle thread). If running without root or `rtprio`/`memlock` limits, it logs a warning and continues at normal priority.
3. **Recovery after a fault.** Stop the `rf_arm` channel, reset/resolve the cause, and start `rf_arm` again to open a new arming `session`.

---

## Testing

```bash
# Hardware-free unit and integration tests using metor-sdr's fake radio:
cargo test -p metor-sdr-pack
```
