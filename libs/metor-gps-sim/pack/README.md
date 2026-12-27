# `metor-gps-sim-pack`

The fsw3 system pack (`gps_sim`) that wraps [`metor-gps-sim`](../README.md) as a cyclic flight-software system. It consumes vehicle truth (`GpsTruth`) and radio timing feedback (`RadioState`), and produces 1 ms GPS L1 C/A sample blocks (`IqBlock`) 80 ms ahead of transmission.

This crate is **Apache-2.0** and links no radio hardware or GPL libraries. For the full simulator stack, see [`../docs/ARCHITECTURE.md`](../docs/ARCHITECTURE.md). For design choices and lead-time math, see [`DESIGN.md`](DESIGN.md).

---

## System Interface (`gps_sim`)

```
GpsTruth   ──▶ ┌─────────┐ ──▶ IqBlock       (1 ms blocks, 80 ms ahead)
               │ gps_sim │ ──▶ GpsSimStatus  (10 Hz)
RadioState ──▶ └─────────┘ ──▶ GpsSky        (10 Hz)
(1 cycle late)     │
                   └── Alarms: no_truth (warning), engine_failed (critical)
```

### Ports

| Port | Direction | Frame | Description |
|---|---|---|---|
| `truth` | Input | `GpsTruth` | Latest vehicle ECEF state and rates (drained every cycle; only fresh updates count) |
| `radio_state` | Input | `RadioState` | Latest stream run ID and sample-to-wall-time `Mark` from `radio` (typically wired through `bench.loop(RadioState)`) |
| `blocks` | Output | `IqBlock` | 1 ms baseband IQ blocks ($4000$ `Iq16` samples = $16\,000$ bytes each) with `valid` freshness flag |
| `sim_status` | Output | `GpsSimStatus` | Published at 10 Hz (`made`, `stale`, `satellites`) |
| `sky` | Output | `GpsSky` | Published at 10 Hz (simulated azimuth, elevation, $C/N_0$, range per PRN) |

### Alarms

| Alarm | Severity | Raised When |
|---|---|---|
| `no_truth` | Warning | The radio has an active stream (`run != 0`) and `GpsTruth` is missing or older than $50\text{ ms}$ |
| `engine_failed` | Critical | `Engine::new` or `Engine::step` returned an error (e.g., no satellites in view at start) |

---

## Parameters (`GpsSimParams`)

| Field | Type | Default | Description |
|---|---|---|---|
| `start` | `String` | *(required)* | Start epoch on a whole millisecond (e.g. `"2026-12-10T12:00:00 GPST"`; defaults to UTC if scale omitted) |
| `cn0` | `f64` | `45.0` | Nominal $C/N_0$ at $0\text{ dBi}$ (dB-Hz, must be in $[-100, 100]$) |
| `elevation_mask_deg` | `f64` | `5.0` | Elevation mask above Earth's edge (degrees, in $[0, 90)$) |
| `seed` | `u64` | `0` | Deterministic PRNG seed for complex AWGN |
| `antenna` | `Option<Antenna>` | `None` (isotropic) | Body-frame `lever_arm` (m), `boresight`, and `gain` table `[[deg, dBi], ...]` |
| `rinex` | `Option<String>` | `None` (synthetic) | Path to a RINEX 2 or 3 GPS navigation file covering `start` |
| `ionosphere` | `Option<Ionosphere>` | `None` (zero) | Klobuchar `alpha` and `beta` arrays for synthetic orbits (cannot be combined with `rinex`) |

---

## Wiring Example (fsw3 Python Config)

```python
from gps_sim_pack import GpsSim
from radio_pack import Radio, RadioState, RfArm

radio_state = target.loop(RadioState)
sim = target.add(
    "sim",
    GpsSim(
        truth=site.truth,
        radio_state=radio_state,
        start="2026-12-10T12:00:00 GPST",
    ),
)
radio = target.add(
    "radio",
    Radio(
        blocks=sim.blocks,
        rf_enable=arm.rf_enable,
        frequency_hz=1575.42e6,
        attenuation_db=30.0,
        signal_dbfs=-21.3,
    ),
)
radio_state.connect(radio.state)
```

---

## Building & Testing

The crate builds as both an `rlib` and a `cdylib` pack (`export` feature enabled by default; disable with `--no-default-features` when linking into Rust tests):

```bash
cargo test -p metor-gps-sim-pack
```
