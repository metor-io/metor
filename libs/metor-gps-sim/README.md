# `metor-gps-sim`

A pure-Rust **GPS L1 C/A baseband signal simulator**, built from IS-GPS-200 for real-time closed-loop flight simulation (from ground vehicles to tumbling spacecraft in LEO).

For the big-picture architecture of the entire ten-crate simulator stack, see [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md). For this crate's design choices and complete mathematical derivations, see [`DESIGN.md`](DESIGN.md).

---

## What It Does

Given a constellation broadcast (from a real RINEX 2/3 navigation file or a synthetic nominal GPS constellation) and a vehicle's ECEF pose at each millisecond, `metor-gps-sim` produces 4 Msps interleaved 16-bit complex baseband samples (`Iq16`) centered on L1 ($1575.42\text{ MHz}$):

- **1 ms step size** ($4000$ samples/step) with continuous code and carrier phase across steps — accurate even under orbital ($10\text{ m/s}^2$) line-of-sight accelerations.
- **Full LNAV navigation message** (50 bps, subframes 1–5, $(32,26)$ parity, configurable ionosphere/UTC page cadence) built from the exact same `Ephemeris` records that drive the geometry.
- **Physical propagation effects**: light-time iteration, Earth rotation (Sagnac), relativistic satellite clock correction, L1 group delay ($T_{GD}$), Saastamoinen troposphere, Klobuchar + Chapman altitude-aware ionosphere, and Earth-limb visibility masking.
- **Vehicle & antenna modeling**: body-frame lever arm, boresight vector, piecewise-linear gain pattern $G(\theta)$, calibrated complex AWGN ($-21.3\text{ dBFS}$ noise floor) for exact $C/N_0$, and per-satellite or global fault injection.
- **Real-time ready**: zero heap allocations per `Engine::step` (verified in [`tests/no_alloc.rs`](tests/no_alloc.rs)), Apache-2.0 licensed, CPU-only ($\sim 10\%$ of one core for 10 satellites with noise).

---

## Quick Start

### Synthesizing IQ in Rust

```rust
use std::str::FromStr;
use metor_gps_sim::broadcast::Klobuchar;
use metor_gps_sim::engine::STEP_SAMPLES;
use metor_gps_sim::geodesy::Geodetic;
use metor_gps_sim::{
    Broadcast, Engine, EngineConfig, Epoch, Faults, Iq16, VehicleState,
};
use hifitime::TimeUnits;

// 1. Choose a start epoch on a whole millisecond of GPS time.
let start = Epoch::from_str("2026-12-10T12:00:00 GPST")?;

// 2. Build a synthetic 24-satellite constellation (or load a RINEX file via Broadcast::from_rinex).
let klobuchar = Klobuchar { alpha: [0.0; 4], beta: [0.0; 4] };
let broadcast = Broadcast::synthetic(start..start + 1.hours(), klobuchar);

// 3. Place the receiver on the WGS84 ellipsoid.
let site = Geodetic::from_degrees(35.0844, -106.6504, 1600.0);
let state = VehicleState {
    pos_ecef: site.to_ecef(),
    body_to_ecef: site.enu_to_ecef(),
};

// 4. Configure and step the engine 1 ms (4,000 IQ samples) at a time.
let config = EngineConfig {
    cn0: 45.0,       // dB-Hz at 0 dBi
    noise: Some(1),  // deterministic PRNG seed
    ..Default::default()
};
let mut engine = Engine::new(&config, &broadcast, start, &state)?;
let mut iq = vec![Iq16::default(); STEP_SAMPLES];

for _ in 0..1_000 {
    engine.step(&state, &Faults::default(), &mut iq)?;
    // `iq` now holds 1 ms of 4 Msps sc16 baseband samples.
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

### Generating an IQ File from the CLI

An included example generates a raw interleaved `i16` IQ file (`sc16`) for a fixed site from a RINEX navigation file:

```bash
cargo run --release -p metor-gps-sim --example static_site -- \
    libs/metor-gps-sim/tests/data/brdc0010.22n \
    "2022-01-01T00:30:00 GPST" \
    35.681298 139.766247 10.0 \
    75 \
    /tmp/tokyo.bin
```

---

## Module Tour

| Module | Purpose |
|---|---|
| `engine` | Top-level `Engine`, `EngineConfig`, `EngineError`; orchestrates all 32 PRN channels, background AWGN, and `i16` quantization (`SAMPLE_RATE = 4_000_000`, `SIGNAL_DBFS = -21.3`) |
| `signal` | `Signal` wrapper coupling `Engine` to live timestamped `Motion` extrapolation and freshness gating (`STATE_AGE_NANOS = 50 ms`) for `metor-sdr` |
| `vehicle` | `VehicleState` (ECEF position + attitude) and `Motion` (constant-velocity / constant-body-rate extrapolation) |
| `antenna` | `Antenna` (lever arm, boresight) and `GainPattern` (piecewise-linear dBi vs. off-boresight angle) |
| `ephemeris` | IS-GPS-200 broadcast orbit & relativistic clock evaluation (`Ephemeris::at`) |
| `observe` | Light-time + Sagnac fixed-point solver (`observe`) and `Delays` (separate `code()` and `carrier()` delays) |
| `atmosphere` | Saastamoinen troposphere and Klobuchar + Chapman LEO ray-integrated ionosphere |
| `geodesy` | WGS84 `Geodetic` $\leftrightarrow$ ECEF, `enu_to_ecef`, `earths_edge`, and `LookAngles` (azimuth/elevation) |
| `ca_code` | 10-bit LFSR Gold-code generator (`ca_code`, 1023 chips) for PRNs 1–32 |
| `lnav` | 50 bps LNAV subframe encoder (`NavMessage`, subframes 1–5, $(32,26)$ parity, `IonoPageInterval`) |
| `channel` | Per-satellite `Channel`: smooth 10 s ephemeris handover, 16-lane vectorized NCO, branchless `sin_cos` |
| `broadcast` | `Broadcast` container (`Klobuchar`, `UtcParams`, `Ephemeris` selection within $\pm 2\text{ h}$) |
| `rinex` | RINEX 2 and RINEX 3 GPS navigation file parser (`Broadcast::from_rinex`) |
| `synthetic` | Nominal 24-slot GPS constellation generator (`Broadcast::synthetic`) |
| `faults` | `Faults` and `SatelliteFault` (global mute/clock ramp, per-SV silence, $C/N_0$ delta, range ramp) |
| `noise` | Deterministic Gaussian AWGN generator (`DEVIATION = 2000.0`) |
| `consts` | Exact IS-GPS-200 and WGS84 physical constants |
| `prn` | Type-safe `Prn(1..=32)` identifier |

---

## Testing

```bash
# Fast unit tests, IS-GPS-200 checks, gps-sdr-sim cross-checks, and zero-allocation check:
cargo test -p metor-gps-sim

# Full software-receiver validation via GNSS-SDR (static sites, banking aircraft, LEO orbit, synthetic orbits):
just gps-check
```
