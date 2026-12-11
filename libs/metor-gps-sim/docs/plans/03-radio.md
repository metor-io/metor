# 3. B200, the `gps` target, and the receiver: implementation plan

Status: in progress. Implements milestone 3 of
[the design](../../DESIGN.md), on the engine from
[milestone 1](01-engine.md) and [milestone 2](02-motion.md).

The engine's signal goes out of a B200, over a cable, into a NEO-M9N. An
operator arms it from metor-panel. The vehicle stands still; a moving one is
milestone 4.

## Decisions

| Topic | Decision |
|---|---|
| Hardware | The B200 is in hand, so steps are tried on it as they land |
| Receiver | SparkFun NEO-M9N with SMA and USB-C, in place of the Adafruit |
| Receiver driver | Moves here from milestone 4, and speaks UBX |
| Clock drift | GPS time follows the B200's clock. The signal is never steered |
| Signal strength | The engine's noise, sent well above the receiver's own, sets C/N0 |

These smaller choices are this plan's, and open to change:

| Choice | Why |
|---|---|
| UHD is loaded when the target starts, not linked | Metor then builds everywhere without UHD. The crates stay GPL. |
| The streaming code lives in `metor-gps-sim`, over the `Radio` trait | It is tested with a stand-in radio, and no UHD. |
| A fault mutes until the operator arms again | A restarted signal jumps in time, so a receiver loses lock anyway. |
| The receiver sees at most -80 dBm, and 30 dB of attenuation is the least accepted | See [power](#power). |
| The driver is a pack of its own, `metor-ublox` | It is flight code, and must not touch the GPL. |
| Prediction here is a straight line at constant velocity | A still vehicle needs no more. Milestone 4 adds acceleration and blending. |

## Facts the plan relies on

- **UHD 4.7.0**, the flake's, loads at run time from a C program here, and
  reports no device. It has every function used below. `uhd_usrp_set_tx_power_reference`
  was not found, so output power has to be bounded from gain.
- **The B200 queues about 8 ms** at 4 Msps: 16 USB frames by default, at
  about 2,000 samples each. Asking for 32 gives about 16 ms.
- **UHD tunes off L1 by itself**: a manual RF frequency leaves the rest to the
  FPGA, so the engine need not shift the signal as the design says.
- **The engine's noise** is 21 dB below full scale, so peaks are not clipped.
- **The NEO-M9N** is limited to 500 m/s, 80 km, and 4 g. It takes 0 dBm in
  band at most. GPS, Galileo, GLONASS, BeiDou, QZSS, and SBAS are all on by
  default. It reads dates as after August 2020 unless told otherwise.

### Before the hardware steps

This computer runs NixOS. When this was written:

| Needs | State |
|---|---|
| The B200 plugged into USB 3 | Attached |
| UHD's udev rule, so that it opens without root | Installed |
| The `dialout` group, for `/dev/ttyACM0` | Not a member |
| Real-time priority, against underruns | Not allowed; try without first |

## The model

### Time

```
GPS time = start + samples sent / 4e6
air time = the host's clock when a sample leaves the B200
```

The stream starts with the target and runs until it stops, sending zeros
while muted, so GPS time is one line. Once a second the radio's clock is read between
two readings of the host's, and the reading with the shortest round trip in
the last ten ties the two together.

Each millisecond, the vehicle's newest state is carried forward to the air
time of its end: position by velocity, and attitude by body rate.

GPS time slips from the host's by the B200's clock error, about 10 ms an
hour. An Earth-fixed vehicle does not notice. In orbit it would be about 75 m
an hour, so the design's steering comes back with a space-capable receiver.

### Arming

The RF is on only while all of these hold:

- `RfEnable` arrived within 100 ms.
- The newest vehicle state is within 50 ms of now.
- The radio is streaming, and its clock has been read.
- Nothing has faulted since it was armed.

Muting sends zeros and sets the gain to zero. What already queued still goes
out, for up to 16 ms.

These are faults: an underrun or late packet, an error from UHD, a lost B200,
and a step in the host's clock of over 1 ms. A fault raises an alarm and
clears when the operator starts `gps_arm` again. Each run of `gps_arm` stamps
its `RfEnable`s with a session, so a stalled target that resumes does not count
as arming again. An underrun or an error also restarts the stream, at most once
a second.

### Power

The B200 is taken to give +20 dBm at full scale and its full gain of 89.75 dB,
which is the most its manual allows. The truth is likely lower. The sent noise
is 21 dB below full scale:

```
at the receiver = 20 - 21 - (89.75 - gain) - attenuation        dBm
```

The config gives the attenuation fitted and the level wanted. The target
refuses to build over -80 dBm, under 30 dB of attenuation, or without either.

The receiver's own noise is about -108 dBm in 4 MHz, before its noise figure.
The default of -85 dBm is over 20 dB above it, so C/N0 falls by under 0.1 dB.
With 30 dB fitted, that needs a gain of about 36 dB. If the
B200 gives 10 dB less than assumed, C/N0 falls by under 1 dB.

## Crates

| Crate | Holds | License |
|---|---|---|
| `metor-gps-sim` | Adds `radio.rs`, `stream.rs`, `rf_thread.rs`, `power.rs`, `timebase.rs` | Apache-2.0 |
| `metor-gps-sim/contracts` | `GpsTruth`, `RfEnable`, `GpsSimStatus`, `GpsSky` | Apache-2.0 |
| `metor-gps-sim/uhd` | The B200, over UHD's C API | GPL-3.0-or-later |
| `metor-gps-sim/pack` | `gps_sim` and `gps_arm` | GPL-3.0-or-later |
| `metor-ublox` | The receiver driver | Apache-2.0 |
| `examples/gps-bench` | The still site, the check, and the target file | Apache-2.0 |

## Types

```rust
/// The half of a radio that sends.
pub trait Transmitter: Send {
    /// Queues samples, waiting while the queue is full.
    fn send(&mut self, iq: &[Iq16]) -> Result<(), RadioError>;
    fn set_gain(&mut self, db: f64) -> Result<(), RadioError>;
    /// Begins a stream, ending any before it.
    fn start(&mut self) -> Result<RadioTime, RadioError>;
}

/// The half that watches, which another thread may hold.
pub trait Monitor: Send {
    fn now(&mut self) -> Result<RadioTime, RadioError>;
    /// The next underrun or late packet, waiting up to `timeout`.
    fn event(&mut self, timeout: Duration) -> Result<Option<RadioEvent>, RadioError>;
}

/// What the RF must not exceed.
pub struct PowerPlan {
    /// The attenuators fitted (dB).
    pub attenuation: f64,
    /// Wanted at the receiver (dBm).
    pub level: f64,
}

/// The vehicle's true state, Earth-fixed.
#[frame(name = "gps_truth")]
pub struct GpsTruth {
    pub timestamp: Timestamp,
    pub pos_ecef: V3,
    pub vel_ecef: V3,
    /// ECEF from body.
    pub q_ecef_b: Quat,
    /// Body rate (rad/s).
    pub omega_b: V3,
}
```

The design's `Radio` becomes two traits because reading the clock and waiting
for events must not hold up sending.

## Steps

Each is one reviewable change that leaves the tests passing. **RF** marks a
step that sends a signal; each waits for a yes that the cable, attenuators,
and DC block are fitted.

### 1. Timebase and prediction

Add `timebase.rs` for the two clocks, and carry the vehicle forward in
`vehicle.rs`.

- Clocks 2 ppm apart stay tied to 100 µs through a simulated hour, with
  round trips that vary.
- A 1 ms step in the host's clock is reported, and drift is not.
- A state carried 30 ms matches the exact motion, straight and turning.

### 2. The stream

Add `radio.rs`, `stream.rs`, `rf_thread.rs`, and `power.rs`.

- With a stand-in radio: muted until armed, and muted again within 100 ms of
  the last `RfEnable` and 50 ms of the last state.
- Each fault mutes, and stays muted until armed again.
- Muting does not change GPS time, and the message carries on.
- Power plans past either limit are refused, as are those that are not finite.
- After its start, the RF thread does not allocate.

### 3. The B200

Add `metor-gps-sim-uhd`. Unsafe code stays in one file.

- A missing library, and a missing device, are errors that say so.
- Only the two GPL crates depend on it, by a test that reads
  `cargo metadata`.
- On the B200, by `just gps-b200`: a minute of zeros at zero gain with no underrun, and the clock
  read without disturbing the stream. This is not an RF step, but a muted B200
  leaks, so its port is capped or cabled through the attenuators.

Measured, over two runs of a minute each on USB 3 without real-time priority:

| | |
|---|---|
| Underruns | none, and a deliberate pause of 100 ms is reported as one |
| Reading the clock | 85 to 323 µs, so the two clocks are tied to within about 0.1 ms |
| The B200's clock | 2.6 to 2.8 ppm fast |

### 4. The pack

Add the contracts, `gps_sim`, and `gps_arm`, with alarms and status.

- Through the coordinator, with the stand-in: starting `gps_arm` arms it, and
  abort, stop, and a panic mute it.
- A bad config fails the build with the reason.
- A channel starts with its target unless its config says otherwise, so
  `gps_sim` refuses any session that starts in its first second.
- `sim_status` holds the RF state, gain, and underruns, and `sky` each
  satellite's azimuth, elevation, range, and C/N0 by PRN.

### 5. The receiver driver

Add `metor-ublox`. On connecting it leaves only GPS and QZSS on, asks for
`NAV-PVT` and `NAV-SAT` each second, and sends a cold start, which keeps those
settings. Only then does it pass fixes on. A setting the receiver refuses is a
fault.

On Linux an idle port and an unplugged one both read as empty, so the driver
connects again once the receiver is quiet for 3 s, or three fixes' time if that
is longer.

- UBX split at any byte is reassembled; bad checksums and lengths are skipped.
- `NAV-PVT` bytes built from the datasheet decode to the right fix.
- Over a simulated UART: it configures, reads, and reconnects when unplugged.

### 6. The bench

Add `examples/gps-bench`: a fixed site, the driver, a check, and a db for the
panel. The check compares each fix with the truth, and writes the error and
running totals.

`metor run` builds packs unoptimized, in which the engine takes 125% of a core.
The workspace has `metor-gps-sim` optimized regardless, and it takes 8%. The
db listens to the whole network, which is a trusted one: its clients can turn
the RF on.

- With a model receiver, it passes a good run and fails one that is 20 m off,
  one with gaps, and one with an underrun.

### 7. First signal — RF

Before the M9N arrives, the B200 hears itself, and GNSS-SDR decodes what it
heard:

```
B200 TX/RX ── 30 dB attenuator ── B200 RX2
just gps-loopback 30
```

Both ports share a clock, so this says nothing of the B200's clock error, nor
of what the M9N makes of the signal.

- 90% of fixes are within 10 m, and each C/N0 is within 3 dB of what was sent.
- The signal is heard only while armed, with no underrun and no sample lost.

Then the M9N. Arm for a minute, then for ten.

- The M9N fixes within two minutes of arming.
- It reports only satellites the engine sent.
- Its C/N0 is within 3 dB of what was sent, and the same with 6 dB more gain
  or less, within the cap. Otherwise the noise is not setting it.
- Aborting loses the fix.

### 8. One hour — RF

Run the bench for an hour, with the B200, the M9N, and the panel. Record the
results here.

## Risks

| Risk | How it shows | Response |
|---|---|---|
| Underruns without real-time priority | Step 3's minute | Allow it in the NixOS config |
| The B200's output is far below +20 dBm | C/N0 low in step 7 | Raise the level, or remove an attenuator within the cap |
| Its carrier leak lands in band | C/N0 low with only some gains | Tune further off L1 |
| UHD's C API is not safe across two threads | It is not: every call writes to its handle | The sending thread alone has the stream, and a lock guards the controls |
| The M9N doubts the signal's date or power | No fix with good C/N0 | Read its monitor messages; start from a recent date |
| The cable picks up the real sky | Extra satellites in step 7 | Check the connectors. The simulated noise should bury it |

## Done when

- For one hour, the M9N gives a 3D fix every second after its first, with 95%
  within 5 m and none past 10 m, and the B200 has no underrun.
- `cargo build --workspace` and the tests pass with no UHD.
- `cargo clippy --no-deps` is clean on every new crate.
