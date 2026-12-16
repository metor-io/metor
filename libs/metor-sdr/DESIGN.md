# `metor-sdr` Design & Math

For the full simulator stack architecture, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md).

---

## 1. Design Decisions in Brief

| Decision | Choice | Why |
|---|---|---|
| **Split `Transmitter` / `Monitor` / `Receiver` traits** | Three independent `Send` traits | TX (`send`) blocks on USB backpressure, monitoring (`now`/`event`) polls periodically, and RX (`read`) drains continuously; splitting them lets each run on its own thread without holding a mutex around blocking I/O. |
| **Fail-safe-by-default `Sender`** | Mute (`gain = 0 dB` + zeros) unless 4 preconditions all hold | RF turns on *only* when: (1) armed within `100 ms` with no latched fault for this session, (2) a stream run is active, (3) radio clock has been read, and (4) the current block is `valid`, in step, and within power limits. |
| **Session-latched faults** | Any fault stays latched until a new `Session` ID arrives | Prevents transient underruns or loud blocks from flapping RF on and off automatically; requires explicit operator stop + re-arm. |
| **Clean stream abort on hardware fault** | `Sender::stop` calls `radio.stop()` immediately | A B200 stream left open after a fault runs dry ~1 s later, emitting delayed async underrun events that would fault the *next* run. Ending the burst immediately keeps recovery clean. |
| **Continuous zero-fill while muted** | `RfThread` keeps the stream alive with zeros when unarmed/muted | Keeps the SDR's DAC clock and `Timebase` running smoothly so arming transitions cleanly without waiting for USB stream startup (`RESTART_GAP = 1 s`). |
| **Buffer recycling pools** | Bounded `sync_channel` free-lists in `RfThread` and `RxThread` | Eliminates steady-state heap allocations for $16\text{ KB}$ blocks on the cyclic and RT threads (`1000` blocks/s each way). |
| **Real-time scheduling without inheriting to children** | `raise` (`SCHED_FIFO`) for radio threads; `raise_alone` (`SCHED_FIFO \| SCHED_RESET_ON_FORK`) for the cycle thread | Keeps USB TX/RX and block generation ahead of OS background load, while ensuring spawned child processes (such as `gnss-sdr`) run at normal priority. |
| **Safe `mlockall` gating** | Only call `mlockall(MCL_CURRENT \| MCL_FUTURE)` if root or `RLIMIT_MEMLOCK == RLIM_INFINITY` | Calling `mlockall` under a small `memlock` ulimit would cause later allocations or shared-library mappings to fail with `ENOMEM`. |

---

## 2. RF Power Budget & Per-Block Power Guard (`power.rs`)

### Link Budget Equation

The radio's transmit path is modeled against a USRP B200 envelope:
- Maximum full-scale RF output at maximum gain: $P_{\text{FS}} = +20.0\text{ dBm}$ (`FULL_SCALE`)
- Maximum TX gain setting: $G_{\max} = 89.75\text{ dB}$ (`FULL_GAIN`)
- Mandatory minimum fixed attenuation: $L_{\min} = 30.0\text{ dB}$ (`LEAST_ATTENUATION`)
- Maximum permitted power at receiver input: $P_{\max} = -80.0\text{ dBm}$ (`GREATEST_LEVEL`)
- Per-block crest/signal headroom: $H = 3.0\text{ dB}$ (`HEADROOM`)

Given physical attenuator loss $L_{\text{atten}} \ge 30\text{ dB}$, desired receiver input level $P_{\text{target}} \le -80\text{ dBm}$, and nominal digital baseband power $P_{\text{sig}} < -3\text{ dBFS}$, the RF output at the TX port for a given gain $G_{\text{tx}}$ is:

$$P_{\text{tx}} = P_{\text{FS}} - (G_{\max} - G_{\text{tx}}) + P_{\text{sig}}$$

Subtracting the inline attenuator gives $P_{\text{rx}} = P_{\text{tx}} - L_{\text{atten}}$. Solving $P_{\text{rx}} = P_{\text{target}}$ for $G_{\text{tx}}$:

$$G_{\text{tx}} = P_{\text{target}} + L_{\text{atten}} + G_{\max} - P_{\text{FS}} - P_{\text{sig}}$$

`PowerPlan::gain()` rejects any configuration whose $G_{\text{tx}} \notin [0, 89.75]\text{ dB}$.

**Concrete GPS example:** With $P_{\text{target}} = -85\text{ dBm}$, $L_{\text{atten}} = 30\text{ dB}$, and $P_{\text{sig}} = -21.3\text{ dBFS}$:

$$G_{\text{tx}} = -85 + 30 + 89.75 - 20 - (-21.3) = 36.05\text{ dB}$$

### Block RMS Power (`dbfs`)

Before every `radio.send()`, `Sender::verify` measures the mean power of the block against 16-bit full scale ($A_{\text{FS}} = 2^{15} = 32\,768$):

$$P_{\text{block,dBFS}} = 10\log_{10}\!\left(\frac{\frac{1}{N}\sum_{k=0}^{N-1}\left(I_k^2 + Q_k^2\right)}{32\,768^2}\right)$$

If $P_{\text{block,dBFS}} > P_{\text{sig}} + 3.0\text{ dB}$ (or is `NaN`), `Sender` trips `Fault::Loud`, sets gain to $0\text{ dB}$, and substitutes zeros.

---

## 3. Clock Linking & Step Detection (`timebase.rs`)

The host wall clock (`SystemTime`) and the SDR hardware clock (`RadioTime`) are driven by independent crystals that drift apart by a few parts per million ($\sim 2\text{ ppm} \approx 2\text{ µs/s}$) and are read across a jittery USB bus.

Once per second, `rf-watch` brackets a hardware clock query `radio.now()` with two `HostTime` snapshots containing both `wall` (`SystemTime`) and monotonic `steady` (`Instant`):

$$\text{Reading} = \bigl(\text{before},\; t_{\text{radio}},\; \text{after}\bigr)$$

From each reading, `Timebase` computes:
1. **Round-trip time** (on the monotonic clock so wall adjustments cannot corrupt it):
   $$\text{RTT} = t_{\text{after}}^{\text{steady}} - t_{\text{before}}^{\text{steady}}$$
2. **Estimated wall time at the midpoint** (anchored to `after.wall` so a step *during* the read reflects the post-step clock):
   $$t_{\text{mid}}^{\text{wall}} = t_{\text{after}}^{\text{wall}} - \frac{\text{RTT}}{2}$$
3. **Wall-to-steady offset** (detects wall clock steps):
   $$\Delta_{\text{ws}} = t_{\text{after}}^{\text{wall}} - t_{\text{after}}^{\text{steady}}$$

### Minimum-RTT Filter

USB transfers are occasionally delayed by hundreds of microseconds or milliseconds, but delays are strictly **one-sided** (positive). `Timebase` keeps a 10-entry ring buffer (`READINGS = 10`, spanning 10 s) and selects the reading $r^*$ with the **minimum `RTT`**. Translating any radio timestamp $t_r$ to host wall time is then:

$$t_{\text{wall}}(t_r) = t_{\text{mid}}^{\text{wall}}(r^*) + \bigl(t_r - t_{\text{radio}}(r^*)\bigr)$$

Because $r^*$ is at most $10\text{ s}$ old, a $2\text{ ppm}$ crystal drift introduces at most $20\text{ µs}$ of translation drift before $r^*$ ages out — keeping total wall-time accuracy well under $100\text{ µs}$ even under heavy USB jitter.

### Step Detection

On every new reading, `Timebase::add` checks the change in wall-to-steady lead:

$$\delta = \Delta_{\text{ws}}^{\text{new}} - \Delta_{\text{ws}}^{\text{prev}}$$

- Normal NTP slewing adjusts frequency smoothly ($\ll 1\text{ ms/s}$), so $|\delta| \le 1\text{ ms}$ passes silently.
- A sudden clock jump ($|\delta| > 1\text{ ms}$, `STEP = 1_000_000` ns) resets the ring buffer to the new reading and returns `Err(ClockStep { by: delta })`, which `Sender` treats as a latched fault (`Fault::Clock`) to mute RF.

---

## 4. Lead-Time Scheduling & Sample Framing (`ahead.rs`, `rx_thread.rs`)

### Transmit Scheduling (`ahead.rs`)

With sample period $T_s = 10^9 / f_s = 250\text{ ns}$ and block duration $T_b = 4000 \cdot 250\text{ ns} = 1\text{ ms}$, a `Mark { run, sample, leaves }` defines the affine map from sample index $s$ to air time:

$$t_{\text{leaves}}(s) = t_{\text{leaves}}(s_{\text{mark}}) + (s - s_{\text{mark}})\,T_s$$

When `Ahead::next(&mark, now)` is called:
1. If the next owed sample $s_{\text{owed}}$ would leave at or before `now` ($\text{late} = t_{\text{now}} - t_{\text{leaves}}(s_{\text{owed}}) \ge 0$), `first_after` jumps forward by $\lfloor \text{late} / T_b \rfloor + 1$ whole blocks so late blocks are never synthesized pointlessly.
2. If $t_{\text{leaves}}(s_{\text{first}}) \ge t_{\text{now}} + \text{lead}$, no more blocks are due this cycle.
3. Otherwise it hands out `Next { run, first, leaves }` and advances `owed` by `BLOCK_SAMPLES`.

Meanwhile, on the RF thread, if the due block has not arrived yet, `RfThread` sleeps in $500\text{ µs}$ polls (`POLL`) **until** the hardware queue drains down to `MUST_SEND = 8 ms` (the safety floor before a USB underrun), at which point it hands `None` to `Sender::send` (which trips `Fault::Starved` if armed and feeds zeros so the hardware DAC never runs dry).

### Receive Timestamp Framing (`rx_thread.rs`)

UHD receive reads can return arbitrary sample counts or drop bursts on overflow (`Heard::Lost`). `Blocks` anchors sample index `0` to the first received hardware timestamp $t_0$ (`zero`) and converts each subsequent read's timestamp $t$ to an integer sample index via nearest-sample rounding:

$$s_{\text{first}} = \left\lfloor \frac{\max(t - t_0, 0) + T_s / 2}{T_s} \right\rfloor$$

If $s_{\text{first}} \ne s_{\text{expected}}$, any partially filled block is discarded (avoiding silent sample splices across an overflow), and the next complete 4000-sample `HeardBlock` carries its true sample index `first` so downstream consumers like `metor-gnss-sdr` can pad the exact gap with zeros.
