# 1. The engine: implementation plan

Status: draft for review. Implements milestone 1 of
[the design](../../DESIGN.md).

A new crate, `metor-gps-sim`, turns a RINEX navigation file and a fixed
receiver position into an IQ file that GNSS-SDR decodes back to that position
within 5 m. It needs no SDR and no fsw3.

Later milestones bring motion in LEO, attitude, noise, faults, synthetic
orbits, the B200, and the fsw3 pack.

## Decisions

| Topic | Decision |
|---|---|
| Decode tests | An opt-in `just gps-check`; plain `cargo test` skips them |
| Scope | A static receiver, with troposphere and ground ionosphere |
| RINEX | Our own parser, GPS records of versions 2 and 3 |
| Cross-check | Saved values from gps-sdr-sim |
| Math and time | nox vectors and hifitime epochs |
| Engine API | The caller gives the receiver's state for each 1 ms |
| Sample rate | 4 Msps |
| Navigation message | Subframes 1–3, and the ionosphere/UTC page at a configurable interval |

These smaller choices are this plan's, and open to change:

| Choice | Why |
|---|---|
| The ionosphere page defaults to every frame | A receiver gets its terms in 30 s rather than 12.5 min. gps-sdr-sim does the same. |
| 5° elevation mask | The troposphere model breaks down at the horizon. Milestone 2 replaces it with Earth blockage. |
| Satellites and ephemerides are chosen at the start and held | Runs last about a minute. Milestone 2 adds rise, set, and blending. |
| Every satellite has equal power | Power follows the antenna, in milestone 2. |
| The tool is a Cargo example | It is for development; operators will use the panel. |

## Facts the plan relies on

Measured by running gps-sdr-sim's output through GNSS-SDR:

- A static site decodes to about 1 m at 4 Msps, 16 bits, no noise. The first
  fix comes about 37 s in with GNSS-SDR 0.0.21, and 43 s with 0.0.19.1, the
  version the flake pins.
- Decoding 75 s of signal takes about 3 s. The file is 1.2 GB.
- With a troposphere in only one of the two, height is wrong by 19 m.
- LEO decodes to 1 m on average with the Doppler search at ±50 kHz, which
  milestone 2 will use.

From the sources:

- `hifitime::Epoch` counts whole nanoseconds. `to_time_of_week` gives the week
  and nanoseconds into it, and subtracting two epochs is exact.
- `nix develop .#rust` has the pinned Rust. `gps-check` takes only GNSS-SDR
  from nix, and uses the caller's `cargo`.

## Layout

```
libs/metor-gps-sim/
  src/
    lib.rs
    consts.rs       IS-GPS-200 and WGS84 constants
    prn.rs          satellite numbers
    ca_code.rs      C/A codes
    rinex.rs        navigation files
    ephemeris.rs    satellite position and clock
    lnav.rs         subframes and parity
    geodesy.rs      ECEF, geodetic, azimuth and elevation
    atmosphere.rs   Klobuchar and Saastamoinen
    observe.rs      delays from a satellite to the receiver
    channel.rs      one satellite's samples
    engine.rs       the engine
    iq.rs           sample type and file writer
  examples/static_site.rs
  tests/gnss_sdr.rs
  tests/data/       a trimmed RINEX file, reference values, their source
```

Dependencies: `nox`, `hifitime`, `thiserror`, `zerocopy`.

## The model

### Time

One nanosecond is 1.6 carrier cycles, so a rounded nanosecond would break the
signal. Two rules follow:

1. An `Epoch` is only ever a whole millisecond of GPS time. The engine refuses
   a start that is not.
2. Anything finer is an `f64` of seconds beside it, never added into it. So
   `Ephemeris::at(t, delay)` takes the transmission time as a pair.

Steering the rate in milestone 3 keeps to this: it adds a common delay rather
than moving the epochs.

### Delay

For receive time `t`, the geometric delay `tau` is found by iterating, three
times from 75 ms, with `R(tau)` the Earth's rotation during the flight:

```
tau = | R(tau) · sat(t - tau) - receiver | / c
```

Then, with satellite clock `dt` (polynomial, relativity, minus TGD),
troposphere `T`, and ionosphere `I`, all in seconds:

```
code delay    = tau - dt + T + I
carrier delay = tau - dt + T - I
```

The ionosphere delays the code and advances the carrier.

### Phase

Everything follows from the two delays, with no accumulated state:

- The satellite's transmitted time is `t - code_delay`. Its whole milliseconds
  of the week select the data bit, and its fraction times 1023 is the chip.
- The carrier's phase is `-f_L1 * carrier_delay` cycles.

The whole milliseconds are split off the delay alone, then added to the
epoch's integer milliseconds. Subtracting from the week's seconds as one `f64`
would lose centimeters.

### One millisecond

`step` computes the phases at the end of the millisecond, and already holds
those at its start. Within it, code and carrier advance linearly from one to
the other, so both are continuous and errors do not build up. At 10 m/s² of
line-of-sight acceleration the error is about a micrometer.

A channel splits the millisecond where the code wraps, since that is the only
place a data bit can change. Code phase is a `u64` with 32 fraction bits; a
`u32` as in the benchmark would bias the range by centimeters.

Amplitude is 1800 per satellite, with at most 16 satellites, so the 16-bit sum
cannot clip.

## Types

```rust
pub struct Broadcast {
    pub klobuchar: Klobuchar,
    pub utc: UtcParams,
    pub ephemerides: Vec<Ephemeris>,
}

impl Broadcast {
    /// Reads a RINEX 2 or 3 navigation file's GPS records.
    pub fn from_rinex(text: &str) -> Result<Self, RinexError>;
    /// The healthy ephemeris nearest `t`, if one is within two hours.
    pub fn nearest(&self, prn: Prn, t: Epoch) -> Option<&Ephemeris>;
}

/// The receiver at one epoch.
pub struct ReceiverState {
    pub pos_ecef: V3,
}

pub struct EngineConfig {
    /// Frames from one ionosphere page to the next, from 1 to 25. A frame is
    /// 30 s, and real satellites send the page every 25.
    pub iono_page: IonoPageInterval,
    /// Satellites below this elevation (rad) are left out.
    pub elevation_mask: f64,
}

pub struct Engine { /* channels, epoch, broadcast */ }

impl Engine {
    pub fn new(
        config: &EngineConfig,
        broadcast: &Broadcast,
        start: Epoch,
        state: &ReceiverState,
    ) -> Result<Self, EngineError>;

    /// Fills the next millisecond, ending with the receiver at `end`.
    pub fn step(&mut self, end: &ReceiverState, iq: &mut [Iq16]) -> Result<(), EngineError>;
}
```

`Broadcast` is the one interface to ephemerides. Synthetic orbits will build
the same struct, so there is no trait. `step` does not allocate.

## Steps

Each is one reviewable change that leaves the tests passing.

### 1. Crate and C/A codes

Add the crate to the workspace, with `consts.rs` and `ca_code.rs`.

- The first 10 chips of PRN 1–32 match the octal table in IS-GPS-200.
- Each code has 1023 chips, 512 of them ones.
- Autocorrelation is 1023 at zero lag and one of −65, −1, 63 elsewhere.
- A PRN of 0 or 33 is refused.

### 2. RINEX and orbits

Add `rinex.rs` and `ephemeris.rs`. Commit a trimmed file for 2022-01-01, from
gps-sdr-sim's `brdc0010.22n`.

- A version 2 file and its version 3 equivalent parse to the same records.
- `D` exponents, two-digit years, and blank fields parse. Records of other
  constellations are skipped.
- A truncated record, a missing header, and missing ionosphere terms are each
  an error naming the line.
- Satellite radius is 26,000–27,200 km for every record, and a position and
  clock match gps-sdr-sim's to 1 mm and 0.1 ns.
- `nearest` refuses an unhealthy satellite, and one over two hours away.

### 3. Navigation message

Add `lnav.rs`: subframes 1–3, page 18 in some subframe 4s, filler elsewhere,
and parity. Filler is a dummy-satellite page of alternating bits.

With an `iono_page` interval of `n`, frame `f` of the week carries page 18 when
`f % n == 17 % n`. At 25 that is where real satellites send it, and at 1 it is
every frame.

- Every word passes an independently written parity check, including the
  solved bits in words 2 and 10.
- Encoding then decoding an ephemeris returns each field within half of its
  least significant bit.
- The time of week is the next subframe's, and wraps at the week's end.
- The week number is sent modulo 1024.
- Page 18 falls where the interval puts it, at 1, 2, and 25 frames. An
  interval of 0 or 26 is refused.
- Words match gps-sdr-sim's, apart from fields it hard-codes.

### 4. Delays and atmosphere

Add `geodesy.rs`, `atmosphere.rs`, and `observe.rs`. The troposphere uses
RTKLIB's form of Saastamoinen, with its standard atmosphere and 70% humidity,
so that it matches GNSS-SDR.

- Geodetic to ECEF and back agrees to 1 µm at the equator and poles.
- Zenith troposphere at sea level is 2.3–2.6 m, and falls with height.
- Klobuchar at night is 5 ns times the obliquity.
- Pseudorange, without troposphere, matches gps-sdr-sim's to 1 cm for every
  visible satellite.
- The ionosphere moves code and carrier by equal and opposite amounts.

### 5. Samples

Add `channel.rs`, `engine.rs`, and `iq.rs`.

- Correlating one satellite's output against its own code, at the expected
  Doppler, gives a peak at the expected chip and no other.
- Code and carrier phase are continuous across 1000 epochs, at high Doppler.
- A data bit changes only every 20 code periods, and the bits read back equal
  the subframe.
- Two runs give identical bytes.
- A wrong buffer length, a start off the millisecond, and a sky with no
  satellite are errors.
- The peak with 16 satellites stays within 16 bits.

Report the kernel's speed, against a target of 10% of one core for 12
satellites at 4 Msps. The prototype suggests about 6%.

### 6. Decode test

Add `examples/static_site.rs`, `tests/gnss_sdr.rs`, and the recipe:

```
gps-check:
  nix shell --inputs-from . nixpkgs#gnss-sdr -c \
    cargo test --release -p metor-gps-sim --test gnss_sdr -- --ignored
```

The test writes 75 s from the start of a frame into Cargo's test directory,
decodes it, and deletes it. GNSS-SDR runs with the broadcast ionosphere and
Saastamoinen troposphere.

- For each of three sites (Tokyo, the southern hemisphere, and high
  latitude): at least 15 fixes, all within 5 m in three dimensions.
- The comparison itself fails when given a site 20 m away.
- A missing GNSS-SDR fails the test with a message, rather than passing.

## Reference values

Steps 2–4 compare with saved values from gps-sdr-sim, MIT licensed, for Tokyo
at 2022-01-01 00:00:00 GPS time. `tests/data/README.md` records the commit,
the command, the patch that prints the values, and the license.

Its values are a cross-check and not the truth. Where they disagree with
IS-GPS-200, the spec wins and the README records the difference.

## Risks

| Risk | How it shows | Response |
|---|---|---|
| A sign is wrong, in Doppler, ionosphere, or clock | No fix, or one off by tens of meters | Step 4's references isolate it before any IQ exists |
| Simulator and receiver share a misreading | Passes here, fails on hardware | GNSS-SDR is independent; the Adafruit is the final check |
| nox is slow per epoch | Over the 10% target | Use plain arrays inside `observe.rs` only |
| 1.2 GB files fill a disk | The test fails | Delete after each site |

## Done when

- `cargo test -p metor-gps-sim` passes with no network and no nix.
- `just gps-check` passes: three sites, each within 5 m.
- `cargo clippy -p metor-gps-sim` is clean.
