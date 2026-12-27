# `metor-sdr-uhd`

> **License: GPL-3.0-or-later** (UHD is GPL-3.0). An automated test in [`tests/license.rs`](tests/license.rs) verifies that no Apache-2.0 crate in the workspace depends on `metor-sdr-uhd` or `metor-sdr-pack`.

A Rust driver exposing an **Ettus USRP B200** (or B200mini / B210) through `metor-sdr`'s `Transmitter`, `Monitor`, and `Receiver` traits by dynamically loading `libuhd.so` at runtime via UHD's C API.

Because `libuhd.so` is loaded via `libloading` when a radio is opened rather than linked at build time, the entire workspace compiles even on machines without UHD installed.

For the full simulator stack, see [`../../metor-gps-sim/docs/ARCHITECTURE.md`](../../metor-gps-sim/docs/ARCHITECTURE.md). For driver design choices and RF/clock math, see [`DESIGN.md`](DESIGN.md).

---

## Public API

| Item | Description |
|---|---|
| `Options` | `library: PathBuf` (`METOR_UHD_LIB` or `libuhd.so`), `serial: Option<String>`, `frequency: f64` (Hz) |
| `open(&Options)` | Opens a B200 silently (`gain = 0 dB`) and returns `(B200, B200Monitor)` |
| `open_loopback(&Options, rx_gain_db)` | Opens a B200 configured for simultaneous TX (`TX/RX`) and RX (`RX2`) and returns `(B200, B200Monitor, B200Receiver)` |
| `B200` | Implements `metor_sdr::radio::Transmitter` (drops gain to `0 dB` and sends end-of-burst on `Drop`) |
| `B200Monitor` | Implements `metor_sdr::radio::Monitor` (reads hardware clock and drains async TX events) |
| `B200Receiver` | Implements `metor_sdr::radio::Receiver` (streams `sc16` samples from `RX2`, stops on `Drop`) |
| `UhdError` | Error enum for library load failure, C API error codes + `uhd_get_last_error`, and read-back verification mismatches |

---

## Hardware Configuration Defaults

When opened, `metor-sdr-uhd` configures the B200 with:
- **Device args:** `type=b200,master_clock_rate=32e6,num_send_frames=128` (plus `serial=...` if set)
- **Sample rate:** `4 Msps` (`32 MHz / 8`, exact integer decimation/interpolation)
- **Wire / CPU format:** `sc16` (16-bit signed interleaved I/Q)
- **Analog bandwidth:** `20 MHz`
- **LO offset:** `+5 MHz` (RF LO parked $5\text{ MHz}$ above target frequency; FPGA CORDIC shifts baseband back to exact target)
- **TX start lead:** `100 ms` ahead of current USRP hardware time
- **Initial TX gain:** `0.0 dB` (never raised until `Sender` arms)

---

## Testing

```bash
# Hardware-free unit tests & GPL dependency-boundary check:
cargo test -p metor-sdr-uhd

# Hardware tests (requires a connected USRP B200):
just gps-b200                 # 1-minute silent streaming check (0 dB gain, zeros)
just gps-loopback-silent      # Simultaneous TX + RX check (0 dB gain, zeros)
just gps-loopback 30          # LIVE RF loopback over >= 30 dB attenuator into RX2, decoded by GNSS-SDR
```
