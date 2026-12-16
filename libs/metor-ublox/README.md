# `metor-ublox`

The fsw3 pack (`ublox`) providing a native Rust UBX serial driver for **9th-generation u-blox GNSS receivers** (such as the SparkFun NEO-M9N), emitting standard [`metor-gnss-contracts`](../metor-gnss-contracts/README.md) `GnssFix` and `GnssSky` frames.

For the full GPS simulator stack, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md). For protocol framing, configuration keys, and binary decoding details, see [`DESIGN.md`](DESIGN.md).

---

## Sequence Interface (`ublox`)

```
                    ┌───────────┐ ──▶ GnssFix  (from UBX-NAV-PVT)
UART (Cap<Uart>) ◀─▶│   ublox   │
  (UBX binary)      │ (sequence)│ ──▶ GnssSky  (from UBX-NAV-SAT)
                    └───────────┘
```

### Resources & Ports

| Name | Kind | Type | Description |
|---|---|---|---|
| `uart` | Capability | `Cap<Uart>` | Serial port (e.g., `/dev/ttyACM0` at `115_200` baud) |
| `gnss_fix` | Output | `GnssFix` | Emitted on every valid `UBX-NAV-PVT` message once setup completes |
| `gnss_sky` | Output | `GnssSky` | Emitted on every valid `UBX-NAV-SAT` message once setup completes |

---

## Parameters (`UbloxParams`)

| Field | Type | Default | Description |
|---|---|---|---|
| `period_ms` | `u16` | `1000` | Navigation measurement period in ms (minimum `40`, i.e., up to $25\text{ Hz}$) |
| `dynamic_model` | `Option<DynamicModel>` | `None` (`portable`) | Receiver Kalman filter dynamics profile: `portable`, `stationary`, `airborne_1g`, `airborne_2g`, `airborne_4g` |
| `cold_start` | `bool` | `false` | Issue a controlled GNSS-only cold start (`CFG-RST`, mode 2) on connect — **set `true` for GPS simulation** so stale real-sky ephemeris, almanac, position, and time are cleared |
| `gps_only` | `bool` | `false` | Disable SBAS, Galileo, BeiDou, and GLONASS (keeping GPS + QZSS enabled) — **set `true` for GPS-only simulation** |

---

## Wiring Example (fsw3 Python Config)

```python
from metor_config import Tty
from ublox_pack import Ublox

uart = target.resource("receiver", Tty("/dev/ttyACM0", baud=115_200))
receiver = target.add(
    "receiver",
    Ublox(
        uart=uart,
        period_ms=1000,
        dynamic_model="stationary",
        cold_start=True,
        gps_only=True,
    ),
)
```

---

## Module Tour

| Module | Purpose |
|---|---|
| `ubx` | UBX binary framing (`0xB5 0x62` sync), Fletcher-8 checksum, message encoder, and zero-reallocation streaming `Deframer` |
| `nav` | Binary decoders for `UBX-NAV-PVT` (92 bytes) and `UBX-NAV-SAT` ($8 + 12N$ bytes) |
| `settings` | `UbloxParams`, `DynamicModel`, and `UBX-CFG-VALSET` (RAM layer) + `UBX-CFG-RST` message builders |
| `driver` | Async fsw3 `ublox` sequence managing UART connection, exponential backoff, concurrent read/setup, quiet-port watchdog, and clean reconnect |
| `frames` | Conversion from `nav::Pvt` / `nav::Satellite` into `metor_gnss_contracts::{GnssFix, GnssSatellite}` |

---

## Testing

```bash
# Hardware-free unit and integration tests (uses a pseudo-terminal / mock receiver):
cargo test -p metor-ublox
```
