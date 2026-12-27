# Splitting the radio, and a software receiver: implementation plan

Status: proposed. Goes between milestones 3 and 4 of
[the design](../../DESIGN.md), once [milestone 3](03-radio.md)'s signal has
been decoded over a cable.

`gps_sim` makes the signal and drives the B200. This splits it in two systems
of one target, `gps_sim` and `radio`, with the samples in frames between them.
What is sent must not change.

It then adds GNSS-SDR as a receiver, so that one bench runs three ways:

| Bench | Path |
|---|---|
| `software` | `gps_sim` → `sim_radio` → `gnss_sdr` |
| `loopback` | `gps_sim` → `radio` → cable → `radio` → `gnss_sdr` |
| `hardware` | `gps_sim` → `radio` → cable → NEO-M9N → `ublox` |

It buys:

- **A radio for any signal.** L2, L5, and recordings need no second copy of the
  code that keeps the RF safe.
- **Less under the GPL.** The GPS pack becomes Apache-2.0.
- **The whole path with no hardware.** The `software` bench needs neither a
  radio nor a receiver.

## Decisions

These are this plan's, and open to change:

| Choice | Why |
|---|---|
| One target, not two | Between targets the samples go over TCP, where a hiccup is a gap in the RF |
| Frames, not messages | Samples have a fixed size, and no encoding is needed |
| Both systems are cyclic, and `radio` keeps its RF thread | See [the facts](#facts-the-plan-relies-on): an async system moves data no faster, and may not have alarms |
| The radio alone decides whether the RF is on | What protects the receiver sits next to the hardware, and holds for any signal |
| The engine is 80 ms ahead | The B200 queues 64 ms, and a cycle may be 60 ms late. It was 40 ms, until a stall of the RF thread longer than the 16 ms then queued underran the B200 |
| The radio code becomes `libs/metor-sdr` | Nothing in it is about GPS |
| GNSS-SDR is the software receiver | It is proven on our signal, and not ours, so it does not share our mistakes |
| GNSS-SDR runs as a program of its own | Its GPL stays out of our packs, and a crash is not the target's |
| Both receivers write the same frames | What reads a fix need not know where it came from |

## Facts the plan relies on

From reading fsw3:

- **A threaded system gets its data once a cycle.** The coordinator copies
  records to and from it, so at 100 Hz samples cross 10 ms at a time whether or
  not a system has a thread.
- **A threaded system that falls behind loses records**, and only it does. A
  cyclic reader that does makes the write fail, which is logged.
- **An async system takes no `Alarms`**, and `gps_sim` has three.
- **A ring holds 8 records** times what its record asks for, up to 8 MiB.
- `all=True` on a `Publish` takes every port, with no way to leave one out.

Measured:

- Ten satellites with noise take 97 µs a millisecond, so about 1 ms of each
  10 ms cycle.
- The bench's longest cycle was 1.75 ms, with the engine on its own thread.
- The samples are 16 MB/s. The ADCS example's star images are 21 MB/s.
- The B200 queued 16 ms, and now 64 ms.

Of GNSS-SDR 0.0.21, given 90 s of ten satellites through a FIFO. The signal
had no noise:

- It kept up with samples sent in real time, on under two cores. Sent as fast
  as it could take them, they took 5 s.
- The first fix came at 49 s. Fixes came within 0.4 s of their samples.
- It sends each fix over UDP at 10 Hz, as protobuf, with position, velocity,
  their variances, PDOP, and time of week. Another port has each satellite's
  C/N0. **Neither has azimuth or elevation.**
- It does not stop when its FIFO ends, and writes files where it is run.

Step 1 ran the engine in a cycle, at 100 Hz, and sent its blocks to the B200
as zeros with no gain, for ten minutes each way:

| | Idle | Every core busy |
|---|---|---|
| Least signal waiting | 27 ms | -7 ms |
| Longest cycle | 10.9 ms | 37 ms |
| Blocks missing when they had to be sent | 0 | 13, once |
| Underruns | 0 | 1 |

- The simulator is meant to have a computer to itself, so idle is what counts.
- The underrun under load was not the split's: 24 ms was waiting when it came.
  Today's design underran under the same load.
- The engine, unoptimized in the probe, took 1.6 ms of each 10 ms cycle.
- **An array field of 8,000 samples is too big for fsw3.** It describes each
  element, so the pack's descriptor passed fsw3's 1 MiB limit. `FrameBytes`
  carries the samples as one field.

## The model

```
 site ──truth──▶ gps_sim ──IqBlock──▶ radio ──▶ RF thread ──▶ B200
                    ▲                   │ ▲
                    └───RadioState──────┘ └──RfEnable── rf_arm
                      (a cycle late)
```

### Time

A **run** is one unbroken stream from the radio. The radio begins one by
choosing when its sample 0 leaves, 100 ms ahead. Each cycle it says which run
it is on, and when some sample of it leaves, by the host's clock.

Each cycle the engine makes blocks until the last leaves 80 ms or more from
now, and works out from the same word when each leaves. The word is a cycle
old, which at 2.6 ppm is nothing.

A new run starts the count again at 0. GPS time goes on from the engine's last
block, as it does today.

| From the vehicle's state to the air | Today | Split |
|---|---|---|
| Waiting for a cycle | 10 ms | 10 ms |
| Queued | 16 ms | 80 ms |
| Error at 10 m/s² of acceleration | 3 mm | 40 mm |

### Arming

The radio is loud only while all of these hold. The first three are today's:

- `RfEnable` arrived within 100 ms.
- Its clock has been read.
- Nothing has faulted since it was armed.
- The next block is in hand, and the engine marked it `valid`.

The engine marks a block valid while the vehicle's state is under 50 ms old.

Today's faults stay, and there are two more:

| Fault | Is | Why |
|---|---|---|
| Starved | The next block is missing when it must be sent | The radio sends zeros, so the B200 does not underrun |
| Loud | A block's power is over what the config says | The power cap assumes the signal's level, and any system may now send one |

Muting is as quick as today: the gain goes to zero, and at most 64 ms that is
already queued goes out, with no gain.

### The receiver

`radio` and `sim_radio` both take blocks and write `RadioState`, and both
write `received`, an `IqBlock` of what came back.

- **`sim_radio`** lets time pass as the B200 would, and gives back each block
  when it would have left. It has no RF, so nothing arms it.
- **`radio`** listens on `RX2` when its `receive` param is set. It does so
  armed or not, so the receiver hears only noise until the RF is on.

`gnss_sdr` starts GNSS-SDR in a directory of its own, and stops it when the
target stops. A thread feeds the FIFO, so a slow reader never holds up the
cycle.

- **Samples that went missing are sent as zeros**, which keeps GNSS-SDR's time
  right. They are counted.
- **If GNSS-SDR falls a second behind, or exits, it is started again**, which
  costs the minute a first fix takes.
- **Velocity is turned to north, east, down.** Azimuth and elevation are NaN.

Three things these benches cannot show:

- **Flight on GNSS-SDR's fix.** It may be 0.4 s old. Milestone 4 flies on the
  NEO-M9N's.
- **Clock drift.** In loopback one clock both sends and receives.
- **The same run twice.** GNSS-SDR keeps its own time, so `software` runs on
  the wall clock, and its fixes differ a little from run to run.

## Types

```rust
/// A millisecond of samples.
#[frame(name = "iq_block")]
#[fsw(depth = 8)]
pub struct IqBlock {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    pub run: u64,
    /// The first sample's number in the run.
    pub first: u64,
    /// `1` if it may be sent.
    pub valid: u64,
    /// I and Q in turn, as `i16`, in the machine's byte order.
    pub samples: FrameBytes<16_000>,
}

#[frame(name = "radio_state")]
pub struct RadioState {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    /// `0` for none.
    pub run: u64,
    /// This sample of the run leaves at this time.
    pub mark: u64,
    pub leaves: Timestamp,
    /// How much signal is waiting (ms).
    pub waiting: f64,
    // And the radio's half of today's `GpsSimStatus`: `rf_on`, `muted`,
    // `gain`, and `underruns`, with `starved` beside it.
}
```

`GpsSimStatus` keeps `sent` and `satellites`. A ring holds 64 blocks.
`GnssFix` and `GnssSky` are the u-blox driver's, unchanged.

## Crates

| Crate | Holds | License |
|---|---|---|
| `metor-sdr` | From `metor-gps-sim`: `radio`, `timebase`, `power`, `iq`, `rf_thread`, and the half of `stream` that is about safety | Apache-2.0 |
| `metor-sdr/contracts` | `IqBlock`, `RadioState`, `RfEnable` | Apache-2.0 |
| `metor-sdr/uhd` | `metor-gps-sim-uhd`, tuned to any frequency | GPL-3.0-or-later |
| `metor-sdr/pack` | `radio`, and `gps_arm` as `rf_arm` | GPL-3.0-or-later |
| `metor-gps-sim` | The engine, and the half of `stream` that follows the vehicle | Apache-2.0 |
| `metor-gps-sim/pack` | `gps_sim`, with no radio | Apache-2.0, from GPL |
| `metor-gnss-contracts` | `GnssFix` and `GnssSky`, from `metor-ublox` | Apache-2.0 |
| `metor-gnss-sdr` | `gnss_sdr` and `sim_radio` | Apache-2.0 |

Params split the same way. `radio` takes `frequency_hz`, `attenuation_db`,
`level_dbm`, `signal_dbfs`, `serial`, and `uhd_library`; `gps_sim` keeps the
rest. `radio` gains `receive` and `receive_gain_db`. `gnss_sdr` takes the path
of the program.

## Steps

Each is a commit. **Only steps 6 and 8 send RF**, and each needs the wiring
confirmed first. The hardware came first, so the loopback bench is step 8 and
the software bench step 9.

### 1. Find out whether it keeps up — done

See [the facts](#facts-the-plan-relies-on). Throwaway code: a system that makes blocks as the engine would, and one that
queues them for the B200. Ten minutes idle, then ten with every core busy.

- The radio is never starved, and never has under 10 ms waiting.

**If it fails, stop and choose**: be further ahead, at the cost of latency;
have fsw3 join two threaded systems directly; or keep today's design.

### 2. `metor-sdr` — done

Move the code, and split `stream.rs`. The radio takes blocks where it used to
call the engine.

`stream.rs` is now `metor_sdr::sender::Sender`, which keeps the RF safe, and
`metor_gps_sim::signal::Signal`, which makes blocks. Until step 4, `Stream`
runs the two on today's RF thread, which stays in `metor-gps-sim` for now. The
power plan takes the signal's level, `SIGNAL_DBFS` for the engine, and allows
a block 3 dB above it. The satellites put the engine 0.3 dB above.

- Today's arming tests pass on the new type.
- A missing block, one out of order, and one from another run are each sent as
  zeros, and mute.
- A block that is too loud mutes before it is sent.

### 3. The `radio` system — done

Its contracts and pack, with `rf_arm`. `uhd` moves here.

`metor-gps-sim-uhd` is now `metor-sdr-uhd`, and tunes to the `radio`'s
`frequency_hz`. A B200's stream now begins 100 ms after it is started, as
[Time](#time) asks, not 50. `RfEnable` moved to `metor-sdr-contracts`, and the
GPS contracts pass it on. `radio` raises `no_signal`, as `gps_sim` raises
`no_truth`.

Its RF thread waits for a missing block until less than 8 ms of signal is
waiting, and then sends zeros. Before the radio's clock is read no maker can
know which block is due, so it waits for that too. A missing block counts only
while armed, as nothing need feed an idle radio. `metor_sdr::ahead` says which
blocks a maker owes; the tests' maker uses it, and so will `gps_sim` and
`sim_radio`.

- Today's tests of the pack pass, with blocks from a test system.
- Not being fed mutes it, and it is armed again only by a new session.
- No crate under Apache-2.0 depends on one under the GPL.

### 4. `gps_sim` without a radio — done

`gps_sim` builds its engine from the first vehicle state, then makes, each
cycle, the blocks `metor_sdr::ahead` says it owes. It times them by the
cycle's clock, so a simulated clock works. `GpsSimStatus` now says how much
signal was made, and how much of it was stale. `no_truth` is raised while the
radio asks for blocks and the vehicle's state is over 50 ms old, armed or not.
Its pack is Apache-2.0, with no `gps_arm`.

The bench moved with it, as the pack it used was gone: `check` reads the radio's
state, and counts a starved block as running out of signal. `Publish` lists
its ports, which was step 5's.

A cycle 40 ms late is the whole lead, and the block that leaves then is
skipped, as it could not be sent in time. The lead covers a cycle 20 ms late.

- **The same motion gives the same samples, byte for byte, as
  `Engine::step`.**
- Under a simulated clock it stays 40 ms ahead, with no gap or repeat, through
  a late cycle and a new run.
- A stale vehicle state makes blocks that are not valid.

### 5. The bench — done

The loopback test makes blocks as `gps_sim` does and hands them to
`metor_sdr::rf_thread`, as `radio` does, and fails if one is missing while
armed. `Stream` and the old RF thread are gone.

- `just gps-check` passed, all six decodes in 28 s.
- The bench ran 605 s on the B200, never armed, with a stand-in for the
  receiver. The radio streamed one run throughout, sent 604 s of blocks with no
  underrun, and its gain stayed at zero. `gps_sim` made 604 s of signal, none
  of it stale. After the first second at least 23.4 ms was waiting to leave.
  Nothing but the missing receiver raised an alarm.
- The silent loopback heard 20.1 s of 20, with the floor at -52.4 dBFS.

Move `bench.py`, its `check`, and the loopback test. `Publish` lists its ports,
so that samples are not recorded: an hour of them is 58 GB.

- `just gps-check` and the bench's tests pass.
- The bench runs for ten minutes on the B200, silent, with no fault.

### 6. Loopback — RF — done

Confirm the wiring first. Run the loopback test as it was run before the split.

Run on 2026-12-11, `TX/RX` through 15 dB and 15 dB to `RX2`, with a gain of
36.0 dB and the receiver's at 60 dB:

| | |
|---|---|
| Heard before, armed, after | -52.3, -35.4, -52.3 dBFS |
| Fixes within 10 m | 45 of 45, the worst 5.4 m off |
| C/N0 of nine satellites, sent at 45 dB-Hz | 44.0 to 44.2 dB-Hz |
| Missing blocks or underruns while armed | None |

The test had never sent RF before the split, so there is no earlier run to
compare.

- It passes, with its fixes and C/N0 no worse than before.

### 7. The receiver system — done

`metor-gnss-contracts`, `radio`'s `receive`, and `gnss_sdr`, in
`metor-gnss-sdr`.

With `receive`, `radio` hears `RX2` on a thread of its own and writes each
millisecond to `received`, numbered by when the B200 heard it, so a gap
shows. `RadioState` says how much was heard, and how often samples were lost
on the way.

`gnss_sdr` runs GNSS-SDR 0.0.21: 0.0.19 stops reading a FIFO 39 s in. The
flake's nixpkgs, now 26.11, cannot build 0.0.21, so the justfile takes it
from a pinned nixos-unstable. The test signal had noise at 45 dB-Hz.

- The u-blox driver's tests pass, and its frames are unchanged.
- A captured UDP packet gives the right fix and velocity. A cut short or
  unknown one is dropped, and counted.
- With a script in place of GNSS-SDR: missing samples arrive as zeros, a slow
  one never holds up a cycle, and one that exits is started again.
- Stopping the target leaves no GNSS-SDR running.
- `just gps-gnss-sdr` fed it the signal live: the first fix came at 36.5 s,
  600 of 600 fixes in the next minute were within 10 m, the worst 6.1 m, and
  C/N0 was 44.0 to 44.8 dB-Hz for nine satellites.

### 8. The loopback bench — RF

`METOR_GPS_BENCH=loopback` has `radio` receive, and GNSS-SDR in place of the
NEO-M9N. First silent, then armed.

Silent, 608 s on the B200: the radio sent 608.2 s and heard 608.3 s, with
no underrun, no block starved or unheard, and its gain at zero. GNSS-SDR
was fed 608.2 s, with no zeros, drop, restart, or bad packet, and made no
fix. `gps_sim` made 608.2 s, none stale. At least 22.8 ms was waiting to
leave. No alarm was raised, and stopping left no GNSS-SDR running.

Armed, 2026-12-12, wired as in step 6 with a gain of 36.05 dB: the RF was on
for 789 s. The first fix came 36.9 s after it, and `check` passed a minute
later:

| | |
|---|---|
| Fixes in the checked minute within 10 m | All of them, the worst 7.6 m off |
| C/N0, less what was sent | -0.3 to -1.0 dB, then -0.3 to -1.1 dB |
| Satellites in the fix, and PDOP | 7 or 8, and 1.6 to 1.9 |
| Underruns, or blocks starved or unheard | None |
| GNSS-SDR's zeros, drops, restarts, or bad packets | None |

An earlier armed run, while the computer was also compiling, underran 17.7 s
in, and faulted as it should. The radio then never recovered: a stream left
open after a fault ran dry a second later, and the B200's report of that
faulted the next stream after its first block. A faulted stream is now ended
at once, and the B200 forgets old reports when it starts a stream. Silent,
under a minute's full load, the radio underran 52 times and then streamed
on, muted until armed again.

- Silent: no block is lost, the B200 never underruns, and there is no fix.
- Armed: with noise at 45 dB-Hz, the first fix comes within 90 s. Of the next
  60 s of fixes, 90% are within 10 m, and C/N0 is within 3 dB.
- After an underrun the radio streams again, and does not underrun.
- Stop loses every satellite. Not yet run: the armed run above ended with
  the RF on.

### 9. The software bench

`sim_radio`, and a third way to run `bench.py`. `just gps-software` runs it.

- `gps_sim` stays 80 ms ahead of `sim_radio`, as it does of `radio`.
- Step 8's checks of fixes and C/N0 pass.
- A fault sent to the engine, such as a lost satellite, shows in `gnss_sky`.

## Risks

| Risk | How it shows | Response |
|---|---|---|
| A late cycle starves the radio | The Starved fault | The cycle and RF threads run at real-time priority, in locked memory, which needs root or `rtprio` and `memlock` limits. Under full load on every core, memory and disk for 3 minutes, at least 67.9 ms stayed queued. Without it, 8 ms was all that was left 20 times. A fault is safe, but ends a run |
| The signal changes in the move | Step 4's bytes differ | Nothing else in steps 2 to 5 changes the engine |
| Arming is weakened in the move | A test in step 2 or 3 fails | Today's tests move before the code does |
| L5 is too much for a cycle | At 5 times the rate, 5 ms of each 10 ms | Run the engine on a thread, which costs a cycle |
| Later loud signals | The Loud fault | `signal_dbfs` is set for each signal |

| Receiving as well as sending starves the B200 | Step 8's silent run | Receive at a lower rate, which GNSS-SDR allows |
| A new GNSS-SDR changes its UDP | Step 7's tests fail | The justfile pins it, and step 7 keeps captured packets |

## Not in this plan

- A software receiver of our own.
- Other bands, and more than one radio.

## Done when

- The loopback test gives what it gave before the split.
- The engine's pack builds with nothing under the GPL in its dependencies.
- The bench runs silent for ten minutes with no fault.
- `software` and `loopback` pass the same checks. `hardware` does when the
  NEO-M9N is here, in [milestone 3](03-radio.md)'s step 8.
