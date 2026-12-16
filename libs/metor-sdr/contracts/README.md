# `metor-sdr-contracts`

The zero-copy fsw3 frame definitions shared between a radio pack ([`metor-sdr-pack`](../pack/README.md)) and any signal producer ([`metor-gps-sim-pack`](../../metor-gps-sim/pack/README.md)) or software receiver ([`metor-gnss-sdr`](../../metor-gnss-sdr/README.md)).

This crate is **Apache-2.0** and depends on no SDR driver or GPL library. For the full simulator stack, see [`../../metor-gps-sim/docs/ARCHITECTURE.md`](../../metor-gps-sim/docs/ARCHITECTURE.md). For design details, see [`DESIGN.md`](DESIGN.md).

---

## Constants

| Constant | Value | Meaning |
|---|---|---|
| `BLOCK_BYTES` | `16_000` | Bytes per 1 ms block ($4000\text{ samples} \times 2\text{ axes} \times 2\text{ bytes/i16}$) |

---

## Frames

| Frame | Wire Name | Ring Depth | Direction | Description |
|---|---|---|---|---|
| `IqBlock` | `iq_block` | `8` ($\times 8 = 64$ slots) | Producer $\to$ `radio` $\to$ Receiver | 1 ms of interleaved `i16` I/Q samples tagged with stream `run`, `first` sample index, and `valid` flag |
| `RadioState` | `radio_state` | default | `radio` $\to$ Producer & Telemetry | Active `run`, timing `mark`/`leaves`, queue depth (`waiting`), RF state (`rf_on`, `muted`, `gain`), and TX/RX counters |
| `RfEnable` | `rf_enable` | default | `rf_arm` $\to$ `radio` | Operator deadman heartbeat carrying arming `session` timestamp (µs) |

---

## Frame Details

### `IqBlock`

| Field | Type | Description |
|---|---|---|
| `timestamp` | `Timestamp` | Host wall time (µs) when produced/received |
| `run` | `u64` | Radio stream run ID (counted from `1`) |
| `first` | `u64` | Sample index of the first sample in this block within `run` |
| `valid` | `u64` | `1` if the signal producer allows transmission; `0` requests mute |
| `samples` | `FrameBytes<16_000>` | Interleaved `i16` I, Q samples in host byte order |

### `RadioState`

| Field | Type | Units / Meaning |
|---|---|---|
| `timestamp` | `Timestamp` | µs |
| `run` | `u64` | Active TX stream run (`0` if not streaming or clock unread) |
| `mark` | `u64` | Sample index in `run` that leaves at `leaves` |
| `leaves` | `Timestamp` | Host wall time (µs) when sample `mark` leaves the antenna |
| `waiting` | `f64` | ms of signal queued ahead of current wall time (`NaN` if unknown) |
| `rf_on` | `u64` | `1` while RF is transmitting at planned gain |
| `muted` | `u64` | `0` = on, `1` = not armed, `2` = invalid signal, `3` = no radio clock, `4` = no stream, `5` = fault |
| `gain` | `f64` | dB (current TX gain; `0.0` when muted) |
| `underruns` | `u64` | Cumulative hardware TX underruns |
| `starved` | `u64` | Cumulative missing blocks while armed |
| `sent` | `f64` | s of signal queued to the radio |
| `received` | `f64` | s of signal heard on `RX2` (when `receive = true`) |
| `unheard` | `u64` | Cumulative RX overflows + dropped blocks |

### `RfEnable`

| Field | Type | Description |
|---|---|---|
| `timestamp` | `Timestamp` | µs |
| `session` | `i64` | Timestamp (µs) when `rf_arm` was started; identifies one arming session |
