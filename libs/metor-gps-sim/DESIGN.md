# GPS simulator: high-level design

Status: milestones 1 and 2, the engine, are implemented.

The GPS simulator lets a real GPS receiver take part in an fsw3 simulation.
It takes the vehicle's true position, velocity, attitude, and body rate each
cycle, computes what its antenna would receive from the GPS constellation,
and transmits that signal over a cable through an SDR.

```
 plant, fsw                    gps (own process, GPL)
┌────────────────┐            ┌────────────────────────┐
│ plant ─► pub ──┼── body ───►│ gps_sim ──► radio     ─┼─USB─► B200
│   ▲            │   (TCP)    └────────────────────────┘         │
│ ctrl ◄─ nav    │                                          attenuators
│          ▲     │                                               │
│      gps_driver│◄──────────────── UART ────────────────── receiver
└────────────────┘
```

## Goals

- A receiver cabled to the SDR gets a fix that matches the simulated vehicle,
  including in LEO and while tumbling. The first receiver limits cabled tests
  to ordinary speeds; LEO is tested on IQ files until a space-capable one is
  available.
- The loop closes in real time: flight software steers on the receiver's fix.
- The signal chain is tested without an SDR.

Not goals for the first version: radiating from an antenna, signals other
than L1 C/A, several receive antennas, multipath, encrypted signals, and a
custom panel view.

## Decisions

| Topic | Decision |
|---|---|
| Placement | An fsw3 pack in a target of its own, operated from metor-panel |
| License | The target's crates that use UHD are GPL-3.0; the rest of Metor is unchanged |
| First receiver | Adafruit Ultimate GPS, at ordinary speeds |
| Motion | Closed loop, in real time |
| SDR | USRP B200 first, behind a trait that RFNM can implement |
| Signal | GPS L1 C/A with LNAV at 4 Msps, structured so signals can be added |
| Engine | New Rust, written from IS-GPS-200 |
| Compute | CPU only |
| Latency | Extrapolate the vehicle's state to each sample's air time |
| Clock | Two modes: the SDR follows the sim clock, or both follow PPS |
| Ephemeris | RINEX files or synthetic orbits, behind one interface |
| GPS time | Each scenario sets its start time |
| Antenna | Lever arm, boresight, gain pattern, and Earth blockage |
| Test vehicle | A simple aircraft, in a new example |
| Errors | C/N0 and noise, ionosphere scaled by altitude, troposphere, commanded faults |
| RF path | Cabled, armed by the operator, with a power cap |
| Validation | GNSS-SDR on IQ files, then live on the B200's own signal, then a real receiver |
| Panel | Existing widgets and a preset |

## Prior art

| Project | What we take | Why we do not use it |
|---|---|---|
| [gps-sdr-sim](https://github.com/osqzss/gps-sdr-sim) (MIT, C) | A cross-check for LNAV and ranges | Offline and archived; loads a 10 Hz motion file up front; no attitude |
| [multi-sdr-gps-sim](https://github.com/Mictronics/multi-sdr-gps-sim) (MIT) | Its C/N0 control | No documented live motion input; no USRP |
| [galileo-sdr-sim](https://github.com/harshadms/galileo-sdr-sim) | An example of UHD output | Galileo E1 only; no documented live API |
| [SignalSim](https://github.com/iGNSS/SignalSim) | Its stages: trajectory, observation, baseband | Little documentation of real-time use |
| [Skydel](https://safran-navigation-timing.com/product/skydel-simulation-engine/) | Timestamped motion, extrapolation, a shared clock | Commercial and closed |

Skydel is the closest. Its
[HIL FAQ](https://safran-navigation-timing.com/document/advanced-hardware-in-the-loop-hil-faq/)
claims 10 ms of latency, extrapolates by a configured offset, and
synchronizes both machines with PPS and 10 MHz.

gps-sdr-sim steps its ranges every 0.1 s. Line-of-sight acceleration in LEO
is about 10 m/s², so a linear step of that length is wrong by about 5 cm, a
quarter of the 19 cm L1 wavelength. This design steps every 1 ms.

## Structure

| Crate | Holds | License |
|---|---|---|
| `metor-gps-sim` | The engine: ephemeris, observables, LNAV, IQ, file output | Apache-2.0 |
| `metor-gps-sim-contracts` | The frames shared with other targets | Apache-2.0 |
| `metor-gps-sim-pack` | The fsw3 systems and the panel preset | Apache-2.0 |
| `metor-sdr` | Sends samples to a radio, and keeps the RF safe | Apache-2.0 |
| `metor-sdr-contracts` | The frames a radio shares with other systems | Apache-2.0 |
| `metor-sdr-uhd` | The B200 radio, over UHD's C API | GPL-3.0-or-later |
| `metor-sdr-pack` | The `radio` system, and `rf_arm` | GPL-3.0-or-later |
| `metor-gnss-contracts` | The frames any GNSS receiver writes | Apache-2.0 |
| `metor-gnss-sdr` | The `gnss_sdr` system, which runs GNSS-SDR as a receiver | Apache-2.0 |

[The split plan](docs/plans/radio-split.md) moved the radio out of `gps_sim`
and added GNSS-SDR as a receiver. GNSS-SDR is GPL-3.0 too, but it runs as a
program of its own, fed through a FIFO and heard over UDP, so
`metor-gnss-sdr` links none of it.

The [`uhd`](https://docs.rs/uhd) crate's own docs say sending samples is not
implemented, so `metor-sdr-uhd` carries its own bindings.

### The GPL boundary

UHD is GPL-3.0. Only the `gps` target's process loads the pack that links it.
Other targets exchange frames with it over metor-proto, and depend only on
the contracts crate. No crate outside the GPL ones may depend on them,
and a test enforces that. The GPL crates carry their own license file.

The simulator is optional: a build without it needs no UHD.

### Systems

The `gps` target runs at 500 Hz. It subscribes to the plant's `body`, and to
the gateway's db for commands.

- **`gps_sim`** is a cyclic system. It reads `Body`, and the radio's state a
  cycle late, and makes the blocks of samples the radio will send next, 80 ms
  ahead, so that the B200 can queue 64 ms.
- **`radio`**, from `metor-sdr-pack`, sends those blocks from the B200 on its
  RF thread, while `RfEnable` says to and nothing is wrong.
- **`rf_arm`** is a sequence on a channel. While it runs it writes `RfEnable`
  every cycle. Start arms the RF, and abort or stop mutes it.

Both are cyclic rather than async because an async system cannot be behind a
channel or raise alarms, and its adapter adds up to a cycle of delay. Only the
RF thread can block, so a slow SDR never delays a cycle.

With `receive`, `radio` also hears its own `RX2` port and writes what it
hears to `received`. **`gnss_sdr`** feeds that to GNSS-SDR, and writes the
same `GnssFix` and `GnssSky` as the u-blox driver, so a bench can check
either. GNSS-SDR does not give azimuth or elevation, so those are NaN.

## Signal path

For each 1 ms block, `gps_sim`:

1. **Predicts the vehicle** at the epoch's air time from the newest states:
   position from the velocity and the acceleration between the last two
   states, attitude from the body rate. The antenna's position and velocity
   follow from its lever arm.
2. **Computes observables** for each satellite: range from the satellite's
   position at transmission time with Earth rotation, its clock with the
   relativistic term and TGD, then the atmosphere and any faults.
3. **Sets power** from the antenna gain along the line of sight and the C/N0
   setting. A satellite behind the Earth gets none.
4. **Makes IQ**: the C/A code, the LNAV bit, and the carrier for each
   satellite, with code and carrier phase continuous across epochs. Sums
   them, adds noise, and converts to 16 bits.

In LEO, satellites below the local horizontal are visible, so the elevation
mask is measured from the Earth's edge.

### Ephemeris

Both sources produce the same broadcast ephemeris records, and the engine
computes satellite positions and the LNAV message from those records. The
receiver therefore solves with exactly the orbits the signal was made from.

- **RINEX** reads a navigation file for the scenario's date.
- **Synthetic** generates a nominal constellation for any date.

Real ephemerides change every two hours, with a jump of up to meters between
them. The engine blends from one to the next over several seconds so the
carrier stays continuous.

### Atmosphere

The troposphere is the Saastamoinen model, which is zero above the atmosphere.

The ionosphere starts from the Klobuchar model, whose terms the message
broadcasts. Klobuchar gives the delay through the whole ionosphere, and a
receiver at altitude sees only the part above it. The engine scales it by
that fraction, after
[Montenbruck and Gill](https://www.dlr.de/de/rb/medien/publikationen/publikationen/gsoc-dokumente/jnav_02293.pdf/@@download/file/JNav_02293.pdf),
who fit a Chapman profile of electron density:

```
F(h) = exp(1 - exp(-(h - h0) / H))        h0 = 420 km, H = 100 km
fraction above h = (e - F(h)) / (e - F(0))
```

| Altitude (km) | 0–100 | 200 | 300 | 400 | 500 | 600 | 800 |
|---|---|---|---|---|---|---|---|
| Fraction of delay | 1.00 | 1.00 | 0.96 | 0.71 | 0.36 | 0.15 | 0.02 |

- **Near the ground** the fraction is 1 and the delay is plain Klobuchar, so
  a receiver that applies the broadcast correction removes it exactly.
- **In orbit**, above 200 km, the engine integrates the same profile along
  the ray to each satellite, so the delay changes smoothly as a satellite
  crosses the horizontal. The two methods blend between 100 and 200 km.

The values of `h0` and `H` fit one profile near the 2000 solar
maximum, and the real fraction changes with the sun and time of day; the
paper's authors found a predicted fraction unsatisfactory for one satellite.
The result is the right size, not a forecast. A receiver that applies the
full ground correction in orbit will overcorrect, as it would in flight.

### CPU cost

A prototype of step 4 ran on one core of a Ryzen AI Max+ 395. Its speed was
measured; its output was not checked. Time spent in UHD is not included.

| Rate | Satellites | Share of one core | Time per 1 ms epoch |
|---|---|---|---|
| 2.6 Msps | 12 | 1.7% | 17 µs |
| 10 Msps | 12 | 6.4% | 63 µs |
| 25 Msps | 12 | 16% | 158 µs |

## Time

Three clocks matter: the fsw3 cycle clock, which is the host's wall clock;
the SDR's sample clock; and simulated GPS time.

**GPS time.** It is the scenario's start plus the cycle time elapsed since
the first state. The start must be the epoch the plant uses for Earth's
rotation, or the ground track will be wrong. The ADCS example fixes its epoch
at 2024-01-01 in `contracts/src/environment.rs`, and the plant, nav, and GPS
systems share it. It becomes a param.

**Latency.** The prediction covers three delays:

| Delay | About |
|---|---|
| Age of the last state, at 120 Hz | up to 8 ms |
| The link from the plant, with the `gps` target at 500 Hz | 5 ms, to be measured |
| Samples queued in the SDR | 15 ms |

That is about 30 ms. Uncorrected, it would be 230 m in LEO, or 9 m at
300 m/s. The prediction uses the measured change in velocity rather than
gravity alone, so it also holds for a vehicle held up by lift or the ground.
A sudden 10 m/s² change in acceleration is wrong by about 5 mm until the next
state, and is blended in, never stepped. If no state arrives for 50 ms the RF
is muted.

The plant and the `gps` target run on one host, so they share a clock.

**Rate.** The speed of simulated time against the sample clock appears to the
receiver as an error in its own oscillator: 1 ppm is 1.6 kHz on every
satellite. A steady offset is harmless, but a sudden change breaks lock.

| Mode | How it works | Needs |
|---|---|---|
| `sim` (default) | Compares the SDR's clock with the host's and steers the rate through a slow, slew-limited filter. | nothing more |
| `pps` | The SDR takes 10 MHz and PPS, and the host disciplines its clock to the same source. The rate is fixed, and an offset over a limit raises an alarm. | a reference with both outputs, and the host disciplined to it by chrony or PTP |

In `sim` mode a 100 µs error in comparing the clocks is 0.8 m along track. A
step in the host's clock, as from NTP, raises an alarm and mutes the RF
rather than being followed.

The SDR needs a wall clock. Under a simulated clock the pack writes IQ to a
file instead, which makes test runs repeatable.

## Radio

```rust
trait Radio {
    fn start(&mut self, at: RadioTime) -> Result<(), RadioError>;
    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError>;
    fn now(&mut self) -> Result<RadioTime, RadioError>;
    fn set_gain(&mut self, db: f64) -> Result<(), RadioError>;
    fn events(&mut self) -> RadioEvents;
}
```

The file writer and the B200 are its first two implementations. For RFNM,
[librfnm](https://github.com/rfnm/librfnm) has sample-exact transmit and
would need a C++ shim. It must be the
[Lime](https://rfnm.com/docs/hardware/lime) board: the
[Granita](https://rfnm.com/docs/hardware/granita) cannot tune 1500–1610 MHz.

The B200 is tuned away from L1 and the engine shifts the signal back, so that
LO leakage does not land on the signal as a tone.

### RF safety

Radiating on L1 can disrupt nearby receivers and is illegal in most places
without authorization.

- **Cabled only.** SDR, fixed attenuators, DC block, receiver. The DC block
  keeps the receiver's antenna supply out of the SDR. See
  [the first receiver](#the-first-receiver) for a load it also needs.
- **Power cap.** The config states the attenuation fitted. The target refuses
  to build without it, and the gain is capped so the receiver sees a
  realistic level.
- **Armed by the operator.** The RF is muted unless `RfEnable` arrived within
  the last few cycles and `Body` is fresh, so a stopped sequence or a stalled
  target mutes it.
- **Mutes on a fault**: an underrun, a clock step, or a lost SDR.

A muted B200 still leaks, so the attenuators are required for safety and are
not a convenience.

## Operating it

The preset uses existing widgets:

| Widget | Shows |
|---|---|
| Sequence control | Arm and mute, on `rf_arm`'s channel |
| Traffic lights | RF state, clock lock, stream health |
| Pivot table | Azimuth, elevation, C/N0, range, and Doppler per satellite |
| Plots | Fix error against truth, clock offset, queue depth |

Faults are a frame command, `GpsSimFault`, sent from the palette. It can
drop satellites, change their C/N0, ramp a range or clock error, or mute
everything.

## The first receiver

The Adafruit Ultimate GPS ([product 746](https://www.adafruit.com/product/746)),
from its module's datasheet:

| | |
|---|---|
| Speed, altitude, acceleration | at most 515 m/s, 18 km, 4 g |
| Output | NMEA at 9600 baud and 1 Hz by default, up to 10 Hz |
| Antenna input | u.FL, expecting an active antenna of 15 dB or more |

- **It needs an antenna load.** It uses the u.FL input only when that draws
  4 mA or more, and otherwise stays on its built-in patch antenna, which
  hears the real sky. A DC block draws nothing. A bias tee on the receiver's
  side of the block with a 330 Ω load draws about 10 mA. The antenna report
  (`$PCD,11,3`) confirms the switch, and the driver faults without it.
- **The board must have u.FL.** The Mini GPS (PA1010D) has none.
- **A new driver** reads NMEA and fills the example's `Gps` frame. It sends
  a cold start (`$PMTK103`) at each scenario start, since time jumps.
- **NMEA has no vertical velocity**, so the driver differences altitude.

The ADCS example flies at orbital speed, so it cannot close the loop on this
receiver. A test vehicle stands in.

### The test vehicle

A new example, `examples/gps-aircraft`, flies a point-mass aircraft around a
circuit of waypoints at about 60 m/s. It banks to turn, which tilts the
antenna and so changes which satellites it sees. Guidance steers on the
receiver's fix alone, and the plant's true state is recorded to compare.

## Validation

1. **Unit tests** against IS-GPS-200 values: code, parity, message, orbits.
2. **Cross-check** of ranges and LNAV against gps-sdr-sim on the same RINEX.
3. **GNSS-SDR**, through `just gps-check`: decode an IQ file and compare the fix with truth.
   GNSS-SDR reads 16-bit IQ. Its Doppler search defaults to ±5 kHz and must
   be widened to about ±50 kHz for LEO. This is the only LEO test for now.
4. **The Adafruit**, cabled: static, then moving, then closed loop.

## Milestones

Targets are proposals.

| | Delivers | Done when |
|---|---|---|
| 1 | Engine, RINEX, atmosphere, file output ([plan](docs/plans/01-engine.md)) | GNSS-SDR fixes a static site within 5 m |
| 2 | Motion, attitude, errors, synthetic orbits ([plan](docs/plans/02-motion.md)) | 90% of GNSS-SDR's fixes of a LEO file are within 10 m, and C/N0 follows the attitude |
| 3 | `gps` target, B200, arming, power cap | The Adafruit holds a static fix for an hour with no underrun |
| 4 | NMEA driver, aircraft example, preset | The aircraft flies its circuit on the Adafruit's fix |
| 5 | PPS mode, once there is a reference | Receiver PPS stays within 1 µs of the reference |

Closing the loop in orbit waits for a space-capable receiver.
