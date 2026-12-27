# The Metor GPS Simulator Stack

This guide explains how Metor's GPS simulator stack works from end to end: why it is split into ten crates, how the physics and signal math turn a vehicle trajectory into a 4 Msps RF waveform that real receivers lock onto, how the real-time pipeline avoids underruns, and how the radio layer keeps RF transmission safe.

It is written for a GNC or flight-software engineer who is comfortable with linear algebra, reference frames, DSP, and SDRs, and wants to build a clear mental model of GPS internals without having to read 250 pages of IS-GPS-200 first.

---

## 1. What the Simulator Does

In a hardware-in-the-loop (HIL) flight simulation, your plant integrates vehicle dynamics and produces a ground-truth state every cycle: position $\mathbf{r}_{\text{ECEF}}$, velocity $\mathbf{v}_{\text{ECEF}}$, attitude $\mathbf{q}_{\text{ECEF}\leftarrow\text{body}}$, and body angular rate $\boldsymbol{\omega}_b$. Instead of feeding noisy synthetic position vectors directly into your navigation filter, the GPS simulator closes the loop through **actual RF and an actual GPS receiver**:

```
                     Target (fsw3, 100 Hz cyclic + RT worker threads)
 ┌──────────────────────────────────────────────────────────────────────────────┐
 │                                                                              │
 │  plant / site ──GpsTruth──▶ gps_sim ──IqBlock──▶ radio ──▶ RF thread ──▶ B200│
 │                               ▲                    │  ▲                   │  │
 │                               └───RadioState───────┘  │              30+ dB  │
 │                                 (1 cycle late)        │            attenuator│
 │                                                       │              DC block│
 │                                            rf_arm ────┘                   │  │
 │                                           (RfEnable)                      ▼  │
 │                                                                    ┌────────┐│
 │  navigation / check ◀──GnssFix, GnssSky── ublox (UART) ◀───UBX─────┤NEO-M9N ││
 │           ▲                                                        └────────┘│
 │           │                         (or loopback via B200 RX2)               │
 │           └─────────GnssFix, GnssSky── gnss_sdr ◀──IqBlock── radio (RX)      │
 └──────────────────────────────────────────────────────────────────────────────┘
```

The same stack supports three ways to run a test:

1. **Offline IQ files** (`metor-gps-sim`): synthesize deterministic 16-bit complex baseband files directly from Rust and decode them with GNSS-SDR (including high-dynamics LEO trajectories at $\pm 50\text{ kHz}$ Doppler).
2. **RF loopback** (`METOR_GPS_BENCH=loopback`): transmit over coax from a USRP B200's `TX/RX` port through $\ge 30\text{ dB}$ of fixed attenuation into its own `RX2` port, and feed the received samples live into GNSS-SDR.
3. **Hardware-in-the-loop** (`METOR_GPS_BENCH=hardware`): cable the attenuated B200 output through a DC block into a real u-blox NEO-M9N receiver, read UBX fixes over UART, and evaluate or close the guidance loop on them.

---

## 2. Crate Map and the GPL Boundary

The stack is factored into ten crates across three concerns: **signal synthesis**, **radio transport & safety**, and **receivers**.

| Crate | Path | License | Role |
|---|---|---|---|
| [`metor-gps-sim`](../README.md) | `libs/metor-gps-sim` | Apache-2.0 | Pure-Rust GPS L1 C/A signal engine: orbits, delays, atmosphere, antenna, LNAV encoding, baseband IQ synthesis, RINEX & synthetic ephemerides |
| [`metor-gps-sim-contracts`](../contracts/README.md) | `libs/metor-gps-sim/contracts` | Apache-2.0 | Shared fsw3 frames (`GpsTruth`, `GpsSimStatus`, `GpsSky`) |
| [`metor-gps-sim-pack`](../pack/README.md) | `libs/metor-gps-sim/pack` | Apache-2.0 | fsw3 `gps_sim` cyclic system bridging `GpsTruth` + `RadioState` to `IqBlock` |
| [`metor-sdr`](../../metor-sdr/README.md) | `libs/metor-sdr` | Apache-2.0 | Signal-agnostic SDR library: `Iq16`, `Transmitter`/`Monitor`/`Receiver` traits, `PowerPlan`, `Timebase`, `Ahead`, `Sender`, `RfThread`, `RxThread`, `realtime` |
| [`metor-sdr-contracts`](../../metor-sdr/contracts/README.md) | `libs/metor-sdr/contracts` | Apache-2.0 | Shared fsw3 frames (`IqBlock`, `RadioState`, `RfEnable`) |
| [`metor-sdr-uhd`](../../metor-sdr/uhd/README.md) | `libs/metor-sdr/uhd` | GPL-3.0-or-later | USRP B200 driver dynamically loading `libuhd.so` via C FFI |
| [`metor-sdr-pack`](../../metor-sdr/pack/README.md) | `libs/metor-sdr/pack` | GPL-3.0-or-later | fsw3 `radio` cyclic system and `rf_arm` sequence |
| [`metor-gnss-contracts`](../../metor-gnss-contracts/README.md) | `libs/metor-gnss-contracts` | Apache-2.0 | Receiver-agnostic output frames (`GnssFix`, `GnssSky`) |
| [`metor-gnss-sdr`](../../metor-gnss-sdr/README.md) | `libs/metor-gnss-sdr` | Apache-2.0 | fsw3 `gnss_sdr` system supervising external `gnss-sdr` via FIFO and UDP protobuf |
| [`metor-ublox`](../../metor-ublox/README.md) | `libs/metor-ublox` | Apache-2.0 | fsw3 `ublox` async sequence driving u-blox 9th-gen receivers over UBX/UART |

### Why this exact split?

Two engineering constraints shaped this graph:

- **Signal-agnostic RF safety.** Nothing in `metor-sdr` knows what GPS is. Power capping, operator arming, clock linking, underrun handling, and real-time threading sit right next to the radio hardware. Future L2/L5 generators or IQ playback tools reuse the exact same safety barrier.
- **License isolation.** Ettus UHD (`libuhd`) is licensed under GPL-3.0-or-later. Only `metor-sdr-uhd` and `metor-sdr-pack` carry that license, and an automated Cargo metadata test in [`libs/metor-sdr/uhd/tests/license.rs`](../../metor-sdr/uhd/tests/license.rs) fails the build if any Apache-2.0 crate ever depends on them. Likewise, GNSS-SDR is GPL-3.0, so `metor-gnss-sdr` spawns it as a separate OS process over a named pipe (FIFO) and localhost UDP sockets rather than linking against it.

---

## 3. A Crash Course in GPS L1 C/A Internals

If you already know spread-spectrum DSP, GPS L1 C/A is remarkably simple once you peel back the acronyms. Every GPS satellite transmits continuously on the **exact same carrier frequency**:

$$f_{L1} = 1575.42\text{ MHz} = 154 \times 10.23\text{ MHz}$$

The wavelength is $\lambda_{L1} = c / f_{L1} \approx 19.03\text{ cm}$.

Because up to 32 satellites share that single frequency, GPS uses **Code-Division Multiple Access (CDMA)** via Direct-Sequence Spread Spectrum (DSSS) with BPSK modulation. What a single satellite $k$ radiates is a product of three signals:

$$s_k(t) = A_k \, D_k(t_{\text{tx}}) \, C_k(t_{\text{tx}}) \, \cos\!\bigl(2\pi f_{L1} t + \phi_k(t)\bigr)$$

Let's unpack each factor:

1. **The C/A (Coarse/Acquisition) Code $C_k(t) \in \{+1, -1\}$.** Each satellite (identified by its Pseudo-Random Noise number, PRN 1..32) has a unique 1023-chip **Gold code** clocked at $f_{\text{chip}} = 1.023\text{ Mchip/s}$.
   - One full code period takes exactly $1023 / 1.023\times 10^6 = 1\text{ ms}$ (about $293\text{ m}$ per chip, $300\text{ km}$ per full period).
   - Gold codes have a razor-sharp circular autocorrelation peak of $+1023$ at zero lag and tiny sidelobes of only $\{-65, -1, +63\}$ at every nonzero lag and between any two distinct PRNs. That gives a receiver $\approx 30\text{ dB}$ of processing gain to pull individual satellites out from *below* the thermal noise floor!
2. **The LNAV Navigation Message $D_k(t) \in \{+1, -1\}$.** Modulated on top of the C/A code at a glacial **$50\text{ bits/s}$** ($20\text{ ms}$ per bit, so exactly 20 repetitions of the C/A code per data bit). This bitstream tells the receiver:
   - What time it is (the Handover Word, HOW, gives the 6-second Time-of-Week count).
   - Where the satellite is (its Keplerian + harmonic ephemeris in Subframes 2 & 3).
   - How accurate its onboard atomic clock is (clock polynomial and group delay in Subframe 1).
   - Ionospheric parameters and GPS–UTC leap seconds (Subframe 4, Page 18).
3. **The Carrier $\cos(2\pi f_{L1} t + \phi_k(t))$.** At complex baseband (centered on $f_{L1}$), the $1575.42\text{ MHz}$ carrier strips away, leaving only the slowly varying baseband carrier phase $\phi_k(t) = -2\pi f_{L1} \tau_{\text{carrier},k}(t)$ whose time derivative is the **Doppler shift**:

$$f_D(t) = \frac{1}{2\pi} \frac{d\phi_k}{dt} = -f_{L1} \frac{d\tau_{\text{carrier},k}}{dt} \approx -\frac{\dot{\rho}_k}{\lambda_{L1}}$$

On the ground, satellites move radially at up to $\pm 800\text{ m/s}$, giving Doppler shifts of roughly $\pm 4.2\text{ kHz}$. In Low Earth Orbit (LEO, $400\text{ km}$ altitude, $v \approx 7.6\text{ km/s}$), line-of-sight speeds reach $\pm 8\text{ km/s}$, pushing Doppler shifts to $\pm 42\text{ kHz}$!

### How a receiver turns this into a fix (and what it demands of our simulator)

A GPS receiver correlates the incoming noisy baseband stream against local replicas of $C_k$ and $e^{-j\phi_k}$ across code delay and Doppler frequency. Once locked:
- It measures the apparent arrival time of each satellite's code transitions relative to its own local clock — the **pseudorange** $\tilde{\rho}_k = c \cdot (t_{\text{rx}}^{\text{local}} - t_{\text{tx}}^{\text{sv}})$.
- Because the receiver's quartz oscillator has an unknown bias $b_{\text{rx}}$ (often milliseconds!), every pseudorange shares the same offset $c \cdot b_{\text{rx}}$. With at least 4 satellites, the receiver solves four nonlinear equations for four unknowns $(x, y, z, b_{\text{rx}})$.
- To stay locked, the receiver's Delay-Locked Loop (DLL) and Phase-Locked Loop (PLL, typically $20\text{–}35\text{ Hz}$ bandwidth) require **phase continuity** across our simulation steps. A sudden jump of even a quarter wavelength ($\approx 5\text{ cm}$ at L1) causes a cycle slip or drops carrier lock entirely!

---

## 4. The Math of GPS Signal Simulation

Everything in `metor-gps-sim` exists to compute, for every millisecond of GPS time and every visible satellite, the exact code phase, carrier phase, navigation bit, and baseband amplitude that a real receiver would observe.

### 4.1 GPS Time (GPST)

GPS maintains a continuous atomic time scale starting at **1980-01-06 00:00:00 UTC** with **no leap seconds**. It is expressed as:
- **GPS Week** $W$ (integer weeks since the 1980 epoch; note that LNAV transmits only $W \bmod 1024$ in 10 bits).
- **Time of Week (TOW)** in seconds $t_{\text{tow}} \in [0, 604800)$.

As of 2017–2026, $\text{GPST} - \text{UTC} = 18\text{ s}$ (and $\text{TAI} - \text{GPST} = 19\text{ s}$).

**Why we step on whole milliseconds:** At $f_{L1} = 1.57542\text{ GHz}$, a single nanosecond is $1.57542$ carrier cycles ($\approx 30\text{ cm}$). Since `hifitime::Epoch` stores integer nanoseconds, we never shift `Epoch` by sub-millisecond transmission delays. Instead, the engine advances `now` strictly in whole milliseconds, and every signal delay stays in high-precision `f64` seconds — preserving picosecond (sub-millimeter) resolution.

### 4.2 Reference Frames & Geodesy

The simulator uses **WGS84 Earth-Centered, Earth-Fixed (ECEF)** coordinates for vehicle position, satellite orbits, and line-of-sight vectors:
- Semi-major axis $a = 6\,378\,137.0\text{ m}$
- First eccentricity squared $e^2 = 6.694\,379\,990\,141\,316 \times 10^{-3}$
- Mean Earth radius (for horizon and ionospheric shell geometry) $R_E = 6\,371\,000.0\text{ m}$

From geodetic $(\phi, \lambda, h)$ to ECEF:

$$N(\phi) = \frac{a}{\sqrt{1 - e^2 \sin^2\phi}}, \qquad \mathbf{r}_{\text{ECEF}} = \begin{bmatrix} (N + h)\cos\phi\cos\lambda \\ (N + h)\cos\phi\sin\lambda \\ \bigl(N(1 - e^2) + h\bigr)\sin\phi \end{bmatrix}$$

The inverse (`Geodetic::from_ecef`) uses 8 steps of Bowring/fixed-point iteration on $\phi_{k+1} = \operatorname{atan2}\!\bigl(z + e^2 N(\phi_k)\sin\phi_k,\, p\bigr)$ where $p = \sqrt{x^2 + y^2}$, converging to $< 10^{-6}\text{ m}$ everywhere from sea level to MEO ($20\,000\text{ km}$).

For an orbiting vehicle at altitude $h > 0$, satellites *below* the local horizontal plane are still visible until blocked by the Earth's limb. The elevation angle of Earth's horizon is:

$$E_{\text{edge}} = -\arccos\!\left(\frac{R_E}{R_E + \max(h, 0)}\right)$$

At $h = 400\text{ km}$ (ISS altitude), $E_{\text{edge}} \approx -19.8^\circ$. The engine's visibility threshold is measured relative to Earth's edge ($E \ge E_{\text{edge}} + E_{\text{mask}}$), not relative to $0^\circ$.

### 4.3 Broadcast Satellite Orbits & Clocks (IS-GPS-200)

We deliberately compute satellite states using the **exact same IS-GPS-200 broadcast ephemeris equations** that the receiver evaluates, using the spec's exact rounded constants:
- $\mu = 3.986005 \times 10^{14}\text{ m}^3/\text{s}^2$
- $\dot{\Omega}_e = 7.292\,115\,146\,7 \times 10^{-5}\text{ rad/s}$
- $\pi_{\text{GPS}} = 3.141\,592\,653\,589\,8$
- $F = -4.442\,807\,633 \times 10^{-10}\text{ s}/\sqrt{\text{m}}$

Why? Because any discrepancy between the truth orbit model and the broadcast model shows up directly as a position bias in the receiver's fix. By driving both the signal generator and the LNAV encoder from the same `Ephemeris` struct (loaded from RINEX 2/3 or synthesized from the 24-slot 2020 GPS SPS nominal constellation), the receiver solves with the exact orbits the signal came from.

Given time $t_k = (t - t_{oe}) - \tau$:
1. Mean motion $n = \sqrt{\mu / A^3} + \Delta n$ (with $A = (\sqrt{A})^2$), mean anomaly $M_k = M_0 + n t_k$.
2. Solve Kepler's equation $E_k - e \sin E_k = M_k$ via 5 Newton-Raphson iterations (GPS orbits have $e < 0.03$, so 5 steps hit full `f64` precision).
3. True anomaly $\nu_k = \operatorname{atan2}\!\bigl(\sqrt{1 - e^2}\sin E_k,\, \cos E_k - e\bigr)$ and argument of latitude $\Phi_k = \nu_k + \omega$.
4. Apply second-harmonic perturbations $(C_{us}, C_{uc}, C_{rs}, C_{rc}, C_{is}, C_{ic})$ in $2\Phi_k$ to get corrected argument of latitude $u_k$, radius $r_k$, and inclination $i_k$.
5. Corrected longitude of ascending node:
   $$\Omega_k = \Omega_0 + (\dot{\Omega} - \dot{\Omega}_e) t_k - \dot{\Omega}_e t_{oe,\text{tow}}$$
6. Project $(r_k\cos u_k, r_k\sin u_k)$ from the orbital plane into ECEF:
   $$\mathbf{r}_{\text{sat}} = \begin{bmatrix} x'\cos\Omega_k - y'\cos i_k \sin\Omega_k \\ x'\sin\Omega_k + y'\cos i_k \cos\Omega_k \\ y'\sin i_k \end{bmatrix}$$
7. Satellite L1 clock offset ahead of GPST (including general-relativistic eccentricity term and L1 group delay $T_{GD}$):
   $$\delta t_{\text{sv}} = a_{f0} + a_{f1}\Delta t_c + a_{f2}\Delta t_c^2 + F\, e \sqrt{A} \sin E_k - T_{GD}$$

**Smooth ephemeris handovers:** Real RINEX ephemerides update every 2 hours with meter-level jumps between fit intervals. At every 30-second frame boundary, if a newer ephemeris takes over, `Channel` blends the old and new `Delays` smoothly over $10\text{ s}$ with a cubic Hermite smoothstep $s(x) = x^2(3 - 2x)$ so the receiver's carrier PLL never sees a phase step.

### 4.4 Light-Time Iteration and the Sagnac (Earth Rotation) Effect

A GPS signal takes $\tau \approx 65\text{–}90\text{ ms}$ to cross $20\,000\text{–}26\,000\text{ km}$ from satellite to receiver. Two things happen during those $75\text{ ms}$:
1. The satellite moves roughly $250\text{–}300\text{ m}$ along its orbit, so we must evaluate the satellite at **transmission time** $t_{\text{tx}} = t_{\text{rx}} - \tau$.
2. Earth rotates underneath the photon by $\theta = \dot{\Omega}_e \tau \approx 5.5\text{ µrad}$, which at $26\,560\text{ km}$ radius shifts the ECEF axes by $\sim 145\text{ m}$!

To express the geometric vector from receiver (at arrival time $t_{\text{rx}}$) to satellite (at emission time $t_{\text{tx}}$) in the **arrival-time ECEF frame**, we rotate the emission-time satellite ECEF position forward by $\theta = \dot{\Omega}_e \tau$ around the $Z$-axis:

$$\mathbf{r}_{\text{sat}}^{\text{arr}} = \mathbf{R}_z(+\dot{\Omega}_e \tau)\,\mathbf{r}_{\text{sat}}(t_{\text{rx}} - \tau), \qquad \tau = \frac{\bigl\|\mathbf{r}_{\text{sat}}^{\text{arr}} - \mathbf{r}_{\text{rx}}(t_{\text{rx}})\bigr\|}{c}$$

Starting from $\tau_0 = 0.075\text{ s}$, each fixed-point iteration shrinks the error by $v_{\text{sat}} / c \approx 1.3 \times 10^{-5}$. Three iterations converge to full double precision ($< 10^{-6}\text{ m}$).

### 4.5 Atmospheric Delays: Troposphere & Altitude-Aware Ionosphere

Signals passing through Earth's atmosphere experience two distinct physical delays:

- **Troposphere (non-dispersive, $\sim 2.4\text{ m}$ at zenith):** Modeled with **Saastamoinen's** hydrostatic (dry) and wet zenith delays for a standard atmosphere ($1013.25\text{ hPa}$, $15^\circ\text{C}$, $70\%$ RH, tropopause at $11\text{ km}$), mapped by $1/\sin(\max(E, 3^\circ))$. It drops smoothly to $0$ in orbit. Both code and carrier are delayed identically.
- **Ionosphere (dispersive, $\sim 2\text{–}30\text{ m}$):** Free electrons in the upper atmosphere are a dispersive plasma: they **slow down** the group velocity (delaying the C/A code and data bits) by $+\tau_{\text{iono}}$ while **speeding up** the phase velocity (advancing the RF carrier) by $-\tau_{\text{iono}}$!
  - Near the ground ($h \le 100\text{ km}$), the engine uses the exact broadcast **Klobuchar** 8-parameter model from IS-GPS-200 so a receiver applying the broadcast correction cancels it accurately.
  - In orbit ($h \ge 200\text{ km}$), a spacecraft sits *inside* the ionosphere and only sees the electrons above it — or along a grazing ray dipping below its horizontal! Following Montenbruck & Gill, we integrate a Chapman electron-density profile ($h_0 = 420\text{ km}$, $H = 100\text{ km}$, top at $2000\text{ km}$) along the 3D ray with 64 midpoint steps and scale the overhead Klobuchar vertical delay by that slant fraction. Between $100\text{ km}$ and $200\text{ km}$ the two models blend smoothly with cubic smoothstep so there is never a discontinuity.

Combining all terms (plus any injected fault delay $\tau_{\text{err}} = (\Delta r_{\text{clock}} + \Delta r_{\text{sat}}) / c$):

$$\tau_{\text{code}} = \tau_{\text{travel}} - \delta t_{\text{sv}} + \tau_{\text{tropo}} + \tau_{\text{iono}} + \tau_{\text{err}}$$
$$\tau_{\text{carrier}} = \tau_{\text{travel}} - \delta t_{\text{sv}} + \tau_{\text{tropo}} - \tau_{\text{iono}} + \tau_{\text{err}}$$

Notice the sign flip on $\tau_{\text{iono}}$! This phenomenon — **code–carrier divergence** — is a real physical signature of the ionosphere that high-grade receivers explicitly observe.

### 4.6 Antenna Geometry, Link Budget, and Baseband IQ Synthesis

Each 1 ms step predicts the vehicle state at the block's **end** air time (using linear ECEF velocity and body-frame constant-rate rotation $\mathbf{q}(t+\Delta t) = \mathbf{q}(t)\,\exp(\tfrac{1}{2}\boldsymbol{\omega}_b \Delta t)$), transforms the antenna's body-frame lever arm and boresight into ECEF:

$$\mathbf{r}_{\text{ant}} = \mathbf{r}_{\text{ECEF}} + \mathbf{q}_{\text{ECEF}\leftarrow b}\,\mathbf{l}_b, \qquad \hat{\mathbf{b}}_{\text{ECEF}} = \mathbf{q}_{\text{ECEF}\leftarrow b}\,\hat{\mathbf{b}}_b$$

and evaluates the off-boresight angle $\theta = \arccos(\hat{\mathbf{b}}_{\text{ECEF}} \cdot \hat{\mathbf{u}}_{\text{los}})$ against the piecewise-linear gain pattern $G(\theta)$ (in dBi). Satellites beyond the pattern's cutoff angle or below $E_{\text{edge}} + E_{\text{mask}}$ are masked out.

For every visible satellite, the effective carrier-to-noise density ratio is:

$$(C/N_0)_{\text{dB-Hz}} = (C/N_0)_0 + G(\theta) + \Delta(C/N_0)_{\text{fault}}$$

To synthesize calibrated complex AWGN at sample rate $f_s = 4\text{ MHz}$, the engine draws independent Gaussian noise with standard deviation $\sigma = 2000$ counts on each of $I$ and $Q$. The noise power spectral density per Hz is $N_0 = 2\sigma^2 / f_s$, while a BPSK carrier of peak amplitude $A$ has average power $C = A^2$ (since $|A e^{j\phi}|^2 = A^2$). Solving $C/N_0 = A^2 f_s / (2\sigma^2)$ gives the exact baseband amplitude:

$$A = \sigma \sqrt{\frac{2 \cdot 10^{(C/N_0)/10}}{f_s}}$$

At $\sigma = 2000$ against 16-bit full scale ($32\,768$), the noise floor sits at:

$$10 \log_{10}\!\left(\frac{2 \cdot 2000^2}{32\,768^2}\right) = -21.28\text{ dBFS} \approx -21.3\text{ dBFS}$$

Ten satellites at $45\text{ dB-Hz}$ add only $\sim 0.3\text{ dB}$ to the total wideband power (because spread-spectrum GPS signals lie $\sim 18\text{ dB}$ *below* the $4\text{ MHz}$ thermal noise floor!). That fixed $-21.3\text{ dBFS}$ operating point leaves $> 20\text{ dB}$ of crest-factor headroom against `i16` clipping and gives `metor-sdr` a predictable reference for its RF power cap.

### 4.7 Why 1 ms Steps and Branchless Vectorized NCOs?

Across each 1 ms block ($N = 4000$ samples at $4\text{ Msps}$), each satellite channel linearly interpolates its code phase and carrier phase from `start` (end of the previous millisecond) to `end` (end of this millisecond).

- **Why 1 ms?** In LEO, line-of-sight acceleration reaches $a \approx 10\text{ m/s}^2$. Over a linear step $\Delta t$, the midpoint quadratic phase error is $\frac{1}{8} a \Delta t^2$ (or $\frac{1}{2}a\Delta t^2$ end-to-end):
  - At $\Delta t = 100\text{ ms}$ (like `gps-sdr-sim`), $\frac{1}{2} a \Delta t^2 = 5\text{ cm} \approx \lambda_{L1}/4$, causing severe carrier phase distortion in LEO.
  - At $\Delta t = 1\text{ ms}$, $\frac{1}{2} a \Delta t^2 = 5\text{ µm} \approx 2.6 \times 10^{-5}\lambda_{L1}$ — completely negligible!
- **Phase precision:** Code phase is tracked as a `u64` fixed-point counter in units of $2^{-32}\text{ chips}$, and carrier phase as a wrapping `u32` in units of $2^{-32}\text{ turns}$.
- **Speed:** `Channel::add` processes 16 lanes at a time using a branchless quadrant-reduced Taylor polynomial `sin_cos(u32)` accurate to $10^{-4}$ (over $80\text{ dB}$ SFDR, far cleaner than 16-bit quantization and thermal noise). Ten satellites with noise take roughly $0.1\text{ ms}$ of CPU time per $1\text{ ms}$ of signal ($\sim 10\%$ of one core) with **zero heap allocations** in the hot loop (enforced by [`tests/no_alloc.rs`](../tests/no_alloc.rs)).

---

## 5. Real-Time Streaming, Timing, and Clock Linking

Generating accurate IQ samples is only half the battle; getting 16 MB/s ($4\text{ Msps} \times 4\text{ B/sample}$) from a 100 Hz cyclic flight-software loop out through USB 3.0 to an SDR DAC without a single dropped sample requires careful timing architecture.

### 5.1 One Target, Pipelined Ahead

Both `gps_sim` and `radio` run as cyclic systems in the **same fsw3 target** (passing `IqBlock` frames through lock-free shared-memory rings, never over TCP):

1. When `radio` opens the B200 and starts a stream (a **run**), it schedules sample 0 to leave the antenna $100\text{ ms}$ in the future on the radio's hardware clock.
2. A background `rf-watch` thread reads the B200's clock once per second, bracketed by the host's steady and wall clocks (`HostTime`). `Timebase` keeps the last 10 readings and uses the one with the **shortest round-trip time** (the least USB/OS jitter) to translate between `RadioTime` and host `WallTime` to within $< 100\text{ µs}$. If the host wall clock ever steps by $> 1\text{ ms}$ (e.g., an NTP jump), `Timebase` raises a `ClockStep` fault and mutes RF rather than jerking simulated time.
3. Each cycle, `radio` publishes `RadioState` containing a `Mark { run, sample, leaves }`: "sample `mark` of stream `run` leaves the antenna at host wall time `leaves`."
4. `gps_sim` reads `RadioState` (a cycle late — negligible at $\sim 2\text{ ppm}$ clock drift) and feeds it into `metor_sdr::ahead::Ahead`, configured with an **$80\text{ ms}$ lead**. Each cycle, `gps_sim` generates as many 1 ms blocks as needed so the latest block leaves $\ge 80\text{ ms}$ in the future, extrapolating `GpsTruth` forward to each block's exact air time (`leaves + 1 ms`).
5. `radio` copies those `IqBlock`s into recycled `Vec<Iq16>` buffers and pushes them to `RfThread`, which feeds the B200's 128-frame USB send queue ($\approx 64\text{ ms}$ buffered in hardware/UHD).

Why $80\text{ ms}$ lead and $64\text{ ms}$ hardware queue? Because a single OS scheduling hiccup of $30\text{–}50\text{ ms}$ must never starve the DAC. And to keep those hiccups from happening at all, `metor-sdr-pack` locks process memory into RAM (`mlockall`) and elevates threads to Linux `SCHED_FIFO` real-time priorities when permitted:
- **Priority 60:** `rf` and `rf-watch` (feeding the B200 DAC and reading its clock/events)
- **Priority 50:** `rx` (draining `RX2` in loopback mode)
- **Priority 40:** the fsw3 cycle thread (running `gps_sim` and `radio`, with `SCHED_RESET_ON_FORK` so child processes like `gnss-sdr` stay at normal priority!)

### 5.2 LO Offset Tuning

Direct-conversion SDRs like the USRP B200 (AD9361 RFIC) leak a small amount of their local oscillator (LO) tone at DC. If tuned directly to $1575.42\text{ MHz}$, that LO tone would sit dead center on the GPS L1 carrier. `metor-sdr-uhd` avoids this using UHD's two-stage tuning: it parks the analog RF LO $5\text{ MHz}$ above L1 ($1580.42\text{ MHz}$, outside the $2\text{ MHz}$ C/A mainlobe) and lets the FPGA's digital CORDIC shift the baseband signal by $-5\text{ MHz}$ back to exact L1 within a $20\text{ MHz}$ analog filter bandwidth.

---

## 6. RF Safety Model

> **GPS L1 is a protected radionavigation band.** Radiating simulated GPS signals over the air is illegal in almost every jurisdiction and can disrupt nearby aircraft, phones, and timing equipment. This stack is strictly **cabled-only**.

Safety is enforced in depth — both in hardware and inside `metor-sdr` right beside the radio driver:

1. **Physical attenuators + DC block.** At least $30\text{ dB}$ of fixed coaxial attenuation must be fitted on `TX/RX` (even a muted B200 leaks low-level LO/noise), plus a DC block before any active-antenna GPS receiver so its $3.3\text{ V}$ antenna bias does not feed into the B200.
2. **Enforced `PowerPlan`.** `RadioParams` refuses to initialize unless `attenuation_db >= 30.0`, `level_dbm <= -80.0` (default $-85\text{ dBm}$), `signal_dbfs < -3.0`, and the resulting B200 TX gain falls within $[0, 89.75]\text{ dB}$:
   $$G_{\text{tx}} = P_{\text{target}} + L_{\text{atten}} + G_{\max} - P_{\text{FS}} - P_{\text{sig}}$$
   For example, $-85\text{ dBm}$ target, $30\text{ dB}$ attenuation, and $-21.3\text{ dBFS}$ signal yields $G_{\text{tx}} = 36.05\text{ dB}$.
3. **Per-block power guard.** Before any block is transmitted, `Sender` computes its RMS power in dBFS. If it exceeds `signal_dbfs + 3.0 dB` (or is NaN), `Sender` immediately trips `Fault::Loud`, drops gain to $0\text{ dB}$, and sends zeros instead.
4. **Deadman operator arming (`rf_arm`).** The `rf_arm` sequence runs on an fsw3 channel that starts *stopped*. While running, it writes `RfEnable` every cycle tagged with its session start timestamp.
   - If `RfEnable` stops arriving for $> 100\text{ ms}$, `Sender` mutes.
   - If a session starts within $1\text{ s}$ of target boot (misconfigured auto-start channel), `radio` permanently refuses that session (`armed_at_boot`).
5. **Freshness & fault latching.** `gps_sim` marks blocks `valid = false` whenever `GpsTruth` is $> 50\text{ ms}$ old. Any fault — `Underrun`, `Late`, `Starved`, `OutOfStep`, `Loud`, `Radio`, or `ClockStep` — latches for the rest of the arming session, cuts TX gain to $0\text{ dB}$, and sends zeros until the operator explicitly stops and re-arms a fresh session. On hardware stream faults, `B200::stop()` sends an explicit end-of-burst packet and drains stale async events so one fault never cascades into the next run.

---

## 7. Receivers and End-to-End Verification

Both receivers emit the exact same [`metor-gnss-contracts`](../../metor-gnss-contracts/README.md) frames (`GnssFix` and `GnssSky`), so downstream flight software and the bench scorer are completely receiver-agnostic:

- **[`metor-ublox`](../../metor-ublox/README.md)** talks native binary UBX over UART to 9th-generation u-blox receivers (such as a SparkFun NEO-M9N). On connect, it configures `CFG-VALSET` (RAM layer) to enable `NAV-PVT` and `NAV-SAT`, disable NMEA, optionally restrict constellations to GPS+QZSS (`gps_only`), and issue a controlled GNSS-only cold start (`CFG-RST` mode 2) so old almanac/ephemeris from the real sky are wiped without clearing RAM settings.
- **[`metor-gnss-sdr`](../../metor-gnss-sdr/README.md)** runs external `gnss-sdr` (pinned to 0.0.21 in the `justfile`) in a temp directory, feeding continuous sample-ordered IQ into a POSIX FIFO (padding short gaps up to $1\text{ s}$ with zeros to preserve receiver time, restarting on longer gaps or if GNSS-SDR falls $> 1\text{ s}$ behind) and decoding its `MonitorPvt` and `Observables` UDP protobuf streams into `GnssFix` and `GnssSky`.

### Verification ladder

The stack is validated at five levels (see the repository's `justfile` and [`examples/gps-bench`](../../../examples/gps-bench/README.md)):

| Level | Command | What it proves |
|---|---|---|
| Unit & cross-check | `cargo test -p metor-gps-sim` | Gold codes, LNAV parity/bit-packing, orbits, pseudoranges match IS-GPS-200 & `gps-sdr-sim`; zero heap allocations per step |
| Offline software decode | `just gps-check` | GNSS-SDR locks and fixes static global sites, banking aircraft with lever arm/patch antenna, LEO orbit ($\pm 50\text{ kHz}$ Doppler), and synthetic orbits |
| Live FIFO receiver test | `just gps-gnss-sdr` | `gnss_sdr` pack acquires and holds sub-10 m fixes and calibrated $C/N_0$ live |
| Hardware B200 loopback | `just gps-loopback 30` | Real USRP B200 transmits over 30 dB coax to its own `RX2`, decoded live with zero underruns and accurate $C/N_0$ |
| Full bench (`gps-bench`) | `just gps-bench` | Full fsw3 target (`site` + `gps_sim` + `radio` + `rf_arm` + `ublox`/`gnss_sdr` + `check`) scored over an hour for TTFF, continuity, 3D ENU accuracy, $C/N_0$ error, and zero real-sky "strangers" |

---

## 8. Where to Go Next

Each crate in the stack has its own `README.md` (API, frames, params, quick start) and `DESIGN.md` (brief design decisions and the exact mathematics implemented in that crate):

- **Signal generation:** [`metor-gps-sim`](../README.md) ([design](../DESIGN.md)) · [`metor-gps-sim-contracts`](../contracts/README.md) ([design](../contracts/DESIGN.md)) · [`metor-gps-sim-pack`](../pack/README.md) ([design](../pack/DESIGN.md))
- **SDR & RF safety:** [`metor-sdr`](../../metor-sdr/README.md) ([design](../../metor-sdr/DESIGN.md)) · [`metor-sdr-contracts`](../../metor-sdr/contracts/README.md) ([design](../../metor-sdr/contracts/DESIGN.md)) · [`metor-sdr-uhd`](../../metor-sdr/uhd/README.md) ([design](../../metor-sdr/uhd/DESIGN.md)) · [`metor-sdr-pack`](../../metor-sdr/pack/README.md) ([design](../../metor-sdr/pack/DESIGN.md))
- **Receivers:** [`metor-gnss-contracts`](../../metor-gnss-contracts/README.md) ([design](../../metor-gnss-contracts/DESIGN.md)) · [`metor-gnss-sdr`](../../metor-gnss-sdr/README.md) ([design](../../metor-gnss-sdr/DESIGN.md)) · [`metor-ublox`](../../metor-ublox/README.md) ([design](../../metor-ublox/DESIGN.md))
