# `metor-gnss-sdr`

The fsw3 pack (`gnss_sdr`) that supervises an external **[GNSS-SDR](https://gnss-sdr.org/)** process as a live software GPS receiver, feeding it `IqBlock`s from a radio (such as `radio`'s `RX2` loopback) and publishing standard [`metor-gnss-contracts`](../metor-gnss-contracts/README.md) `GnssFix` and `GnssSky` frames.

Because GNSS-SDR runs as a **separate OS process** over a POSIX FIFO and localhost UDP sockets, this crate is **Apache-2.0** (no GPL code is linked) and a GNSS-SDR crash cannot bring down the flight-software target.

For the full simulator stack, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md). For supervision, sample-ordering, and covariance-projection math, see [`DESIGN.md`](DESIGN.md).

---

## System Interface (`gnss_sdr`)

```
IqBlock (received) ──▶ ┌──────────┐ ──▶ GnssFix        (10 Hz from MonitorPvt UDP)
                       │ gnss_sdr │ ──▶ GnssSky        (on fix + 10 Hz from Observables UDP)
                       └──────────┘ ──▶ GnssSdrStatus  (10 Hz)
                            │
                            ├── FIFO (samples) ──▶ [gnss-sdr child process]
                            ├── UDP (fix/sky)  ◀── [gnss-sdr child process]
                            └── Alarm: receiver_down (warning)
```

### Ports

| Port | Direction | Frame | Description |
|---|---|---|---|
| `received` | Input | `IqBlock` | 1 ms baseband IQ blocks at 4 Msps (`sc16`) |
| `gnss_fix` | Output | `GnssFix` | 3D fixes decoded from GNSS-SDR's `MonitorPvt` protobuf UDP packets |
| `gnss_sky` | Output | `GnssSky` | Tracked satellites and $C/N_0$ decoded from `Observables` protobuf UDP packets (`azimuth`/`elevation` are `NaN`) |
| `receiver_status` | Output | `GnssSdrStatus` | 10 Hz health telemetry (`running`, `fed` s, `zeros` s, `dropped`, `restarts`, `bad_packets`) |

### Alarm

- `receiver_down` (Warning): Raised if GNSS-SDR fails to launch, exits, stops reading its FIFO, or falls $> 1\text{ s}$ behind (cleared once it restarts and opens the FIFO).

---

## Parameters (`GnssSdrParams`)

| Field | Type | Default | Description |
|---|---|---|---|
| `program` | `String` | `"gnss-sdr"` | Path to the `gnss-sdr` binary (or command name on `PATH`); tested with **GNSS-SDR 0.0.21** |
| `doppler_max_hz` | `f64` | `5000.0` | Acquisition Doppler search bound in Hz ($500 \dots 50\,000$; use `5000` on the ground, `50000` for LEO) |

---

## GNSS-SDR Configuration Highlights (`src/gnss-sdr.conf`)

At launch, `gnss_sdr` instantiates its embedded config in an isolated temporary directory (`gnss-sdr-*`) with ephemeral localhost UDP ports:
- `Fifo_Signal_Source` reading `ishort` (`sc16`) at `4 Msps`
- 12 GPS L1 C/A channels (`1C`), PCPS acquisition (`doppler_step = 250 Hz`, `pfa = 0.001`, `max_dwells = 4`)
- DLL/PLL tracking (`pll_bw_hz = 35`, `dll_bw_hz = 2`)
- `RTKLIB_PVT` single-point positioning at `10 Hz` (`output_rate_ms = 100`) with broadcast Klobuchar ionosphere and Saastamoinen troposphere
- Protobuf UDP monitors on `127.0.0.1` (`Monitor.decimation_factor = 1000` $\Rightarrow$ 1 Hz sky monitor)

---

## Testing

```bash
# Fast unit tests (sample ordering, UDP protobuf decoding, process runner with mock script):
cargo test -p metor-gnss-sdr

# Live integration test feeding real simulated GPS signals into GNSS-SDR 0.0.21 (~2.5 min):
just gps-gnss-sdr
```
