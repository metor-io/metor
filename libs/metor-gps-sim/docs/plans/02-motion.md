# 2. Motion, antenna, errors, and synthetic orbits: implementation plan

Status: done. Implements milestone 2 of
[the design](../../DESIGN.md), on the engine from
[milestone 1](01-engine.md).

The engine learns to simulate a moving, turning vehicle, with realistic signal
strength, commanded faults, and orbits for any date. It still writes files.
The B200 and the fsw3 pack are milestone 3.

## Decisions

| Topic | Decision |
|---|---|
| Scope | All of the design's milestone 2, before any hardware |
| Vehicle state | Earth-fixed: ECEF position, and attitude from body to ECEF |
| Antenna | Gain by angle off boresight. Past the table's last angle there is no signal |
| Signal strength | A target C/N0 at 0 dBi, which gain raises or lowers |
| Noise | Added by the engine, and can be turned off |
| Synthetic orbits | The standard 24-slot layout, with perfect clocks |
| Decode tests | A 60 m/s banked circle, and a 400 km orbit |

A hemispherical antenna is a table that stops at 90°.

These smaller choices are this plan's, and open to change:

| Choice | Why |
|---|---|
| In orbit, the ionosphere is integrated along every ray | The design changes method at the horizontal, which would step the carrier as a satellite crosses it. |
| The elevation mask is kept, at 5° above the Earth's edge | The troposphere model breaks down at the horizon. From orbit the Earth's edge is below the horizontal, so the mask moves down with it. |
| All 32 satellites have a channel, silent when out of view | Satellites rise and set without allocating. |
| Faults are values at the end of each step | The engine keeps no ramps. Milestone 3's pack makes them from the command. |
| Carrier phase wind-up is left out | A turning vehicle gains one cycle per turn about the line of sight. It is 19 cm, and does not affect a code-based fix. |

## Facts the plan relies on

Measured with GNSS-SDR 0.0.19.1, adding Gaussian noise to milestone 1's
signal. Each run is 75 s and gives 32 fixes, unless it fails:

| Trajectory | C/N0 (dB-Hz) | Mean error | Worst error |
|---|---|---|---|
| Aircraft | 45 | 1.8 m | 4.5 m |
| Aircraft | 40 | 3.4 m | 10.0 m |
| Aircraft | 38 | 6.4 m | 29.9 m |
| Aircraft | 35 | no fix | |
| Orbit | 45 | 1.8 m | 5.3 m |
| Orbit | 40 | 3.0 m | 6.5 m |

- Below 45 dB-Hz, milestone 1's GNSS-SDR settings find no satellite at all.
  Every run at 40 or less above used `max_dwells` of 4 or 8 and a `pfa` of
  0.001 instead.
- GNSS-SDR writes each satellite's C/N0 to a RINEX observation file. At 45
  and 40 dB-Hz every satellite read within 0.8 dB of what was sent.
- The orbit runs used the ground ionosphere and a 5° mask, so they test
  Doppler and noise but not this milestone's models.

From the sources:

- The 24 slots are Table 3.2-1 of the
  [2020 SPS performance standard](https://www.gps.gov/sites/default/files/2025-07/2020-SPS-performance-standard.pdf),
  at the start of GPS week 1930. Earlier editions use a different epoch and
  angles.
- The `brdc0010.22n` that the test data was trimmed from has records every
  two hours, so it can supply a changeover.

## The model

### Vehicle and antenna

The caller gives the vehicle's state at the end of each millisecond:

```
antenna = position + attitude · lever_arm
```

Everything milestone 1 computed for the receiver is computed for the antenna.
Gain is interpolated in dB at the angle between `attitude · boresight` and the
line to the satellite. Steps are short enough that gain is held through each.

### Strength and noise

Noise is Gaussian, 2000 in 16-bit units on each of I and Q, from a seeded
generator so that runs repeat. With `C` the target C/N0 as a ratio, the
amplitude of a satellite at 0 dBi is:

```
amplitude = 2000 · sqrt(2 C / 4e6)        251 at 45 dB-Hz
```

Turning noise off changes nothing else. The sum saturates rather than wraps.

### Visibility

A satellite is heard when it clears the Earth's edge by the mask:

```
elevation > mask - acos(R / (R + altitude))
```

`R` is the Earth's mean radius, and altitude is taken as at least zero. The
troposphere holds elevation at 3° or more, so it stays finite where the edge
dips. It is already negligible by the altitudes where the dip passes 5°.

A channel's phase depends only on the delays, so one can fall silent and
resume. It holds the phase at the end of the last step, or none if it was
silent, and then spends one step finding it.

### Ionosphere by altitude

Below 100 km it is Klobuchar, as now. Above 200 km it is the design's Chapman
profile, integrated from the antenna toward the satellite, up to 2000 km:

```
density(h) ∝ exp(1 - z - exp(-z))        z = (h - 420 km) / 100 km
```

The profile is scaled so that straight up from the ground it gives
Klobuchar's vertical delay at the point below the vehicle. Between 100 and
200 km the two blend.

### Ephemeris changeover

At the start of each 30 s frame, a satellite takes the record nearest in time.
Its message changes at once, and its delays move from the old record's to the
new one's over 10 s, along a curve with no sudden start or stop. A receiver
keeps using the old record until it has decoded the new, as with real GPS.

### Synthetic orbits

Each slot is a circle of 26,559.7 km radius at 55° inclination. PRNs 1–24 take
the slots in the table's order. A record every two hours is carried forward
from week 1930 with the broadcast model's own equations, with clock terms,
TGD, and harmonic corrections zero. The caller supplies the ionosphere terms.

## Types

```rust
/// The vehicle at one time.
pub struct VehicleState {
    /// Earth-fixed position (m).
    pub pos_ecef: V3,
    pub body_to_ecef: Quat,
}

/// In the vehicle's body frame.
pub struct Antenna {
    /// From the vehicle's origin (m).
    pub lever_arm: V3,
    pub boresight: V3,
    pub gain: GainPattern,
}

/// Gain (dBi) at increasing angles (rad) off boresight, starting at zero.
pub struct GainPattern(Vec<(f64, f64)>);

pub struct EngineConfig {
    pub iono_page: IonoPageInterval,
    /// How far above the Earth's edge (rad) a satellite must be.
    pub elevation_mask: f64,
    pub antenna: Antenna,
    /// A satellite's C/N0 at 0 dBi (dB-Hz).
    pub cn0: f64,
    /// The noise's seed, or none for no noise.
    pub noise: Option<u64>,
}

/// What is wrong with the signal at one time.
pub struct Faults {
    /// Every range is long by this (m), as from the receiver's clock.
    pub clock: f64,
    pub satellites: [SatelliteFault; 32],
    pub mute: bool,
}

pub struct SatelliteFault {
    pub silent: bool,
    /// Added to C/N0 (dB).
    pub cn0: f64,
    /// Added to the range (m).
    pub range: f64,
}

impl Broadcast {
    /// The standard 24-slot constellation, for this span of time.
    pub fn synthetic(span: Range<Epoch>, klobuchar: Klobuchar) -> Self;
}

impl Engine {
    pub fn step(
        &mut self,
        end: &VehicleState,
        faults: &Faults,
        iq: &mut [Iq16],
    ) -> Result<(), EngineError>;

    /// The satellites heard in the last step: PRN, direction, range, C/N0.
    pub fn sky(&self) -> impl Iterator<Item = SatelliteView>;
}
```

`VehicleState` replaces `ReceiverState`. `sky` replaces `satellites`, and is
what the panel's table will show.

## Steps

Each is one reviewable change that leaves the tests passing.

### 1. Vehicle and antenna

Add `vehicle.rs` and `antenna.rs`: the lever arm and gain. Amplitude follows
gain.

- A lever arm moves the antenna correctly through a 90° turn on each axis.
- Gain matches the table at and between its points.
- A hemisphere's table gives no signal at 91° off boresight, and some at 89°.
- Turning the vehicle over silences what was overhead.
- An empty table, one out of order, and a zero boresight are refused.

### 2. Strength and noise

Add `noise.rs`.

- Despreading one satellite measures a C/N0 within 0.5 dB of the target, at
  35, 45, and 55 dB-Hz.
- Noise has the right mean and deviation, and no correlation between samples.
- One seed repeats exactly, and two differ.
- Every satellite at 55 dB-Hz saturates rather than wraps.

### 3. Rising and setting

Give every PRN a channel, and add the Earth's edge and `sky`.

- On the ground the same satellites are heard as in milestone 1.
- At 400 km, satellites below the horizontal are heard, and none whose path
  crosses the Earth.
- A satellite that sets and rises resumes on the phase its delay gives.
- `step` does not allocate.

### 4. Ionosphere by altitude

- Straight up, the integral matches the design's table of fractions to 1%.
- Delay is continuous through 100 km, 200 km, and the horizontal.
- Below the horizontal it exceeds the delay straight up.
- At 2000 km it is none.

### 5. Ephemeris changeover

Trim the test file again to keep three sets of records.

- Across a changeover, code and carrier delay never jump, and reach the new
  record's within 10 s.
- The message's IODE changes at a frame's start, in subframes 1–3 together.
- A satellite with no record near enough falls silent.

### 6. Synthetic orbits

Add `synthetic.rs`.

- Slots match the table's ground longitudes at its epoch, to 0.1°.
- Records two hours apart give the same position midway, to 1 m.
- From a grid of ground sites through a day, at least four are in view.
- Dates before 2017 and after 2030 work.

### 7. Faults

- A silent satellite is gone, and the rest are unchanged.
- A range error moves one satellite's code and carrier together, and a clock
  error moves all.
- A ramp in either is smooth across steps.
- Muting gives zeros, noise included.

### 8. Decode tests

Extend `tests/gnss_sdr.rs`, with the acquisition settings above.

| Test | Passes when there are 15 fixes or more, within |
|---|---|
| Milestone 1's three sites, without noise | 5 m |
| Aircraft: 60 m/s around a 600 m circle, banked 31° | 10 m |
| Orbit: 400 km, satellites from the RINEX file | 10 m |
| Synthetic orbits, at a fixed site, without noise | 5 m |

- The aircraft and the orbit have noise, with 45 dB-Hz at 0 dBi. The
  synthetic sky at the site has only seven satellites, so noise would hide
  the orbits' own error.
- With noise, 90% of fixes must be that close, and otherwise all. GNSS-SDR's
  results vary from run to run, and it can lose a satellite for a moment.
- Each fix is compared with the antenna's position at that moment.
- In the aircraft test, each satellite's C/N0 in GNSS-SDR's observation file
  is within 2 dB of `sky`'s.
- The orbit test uses weak ionosphere terms. The receiver applies the full
  ground correction, so with strong ones it would be wrong by design.

Report the speed, against a target of 15% of one core for 16 satellites with
noise. It measures 11.7% for 13.

## Risks

| Risk | How it shows | Response |
|---|---|---|
| Low gain drops satellites below what GNSS-SDR can acquire | Too few fixes in the bank | Keep the test's table above −5 dB at 60° |
| Noise costs too much | Over the 15% target | Generate it in vector lanes |
| Antenna rotation has its sign wrong | C/N0 rises where it should fall | Step 1 tests each axis, and step 8 compares with GNSS-SDR |
| The trials were easier than the real models | The orbit test fails | Remove the new models one at a time to find the cause |

## Done when

- `cargo test -p metor-gps-sim` passes with no network and no nix.
- `just gps-check` passes all six decode tests.
- C/N0 follows the aircraft's attitude, as GNSS-SDR measures it.
- `cargo clippy -p metor-gps-sim --no-deps` is clean.
