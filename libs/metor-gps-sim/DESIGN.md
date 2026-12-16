# `metor-gps-sim` Design & Math

> Looking for the full ten-crate simulator stack (SDR transport, clock linking, RF safety, and receivers)? Read [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md). This document focuses specifically on the design decisions and mathematics inside the `metor-gps-sim` engine crate.

---

## 1. Design Decisions in Brief

| Decision | Choice | Why |
|---|---|---|
| **Step duration** | Fixed $1\text{ ms}$ ($4000$ samples at $4\text{ Msps}$) | In LEO, line-of-sight acceleration is $\sim 10\text{ m/s}^2$. Linear phase interpolation over $100\text{ ms}$ errs by $\frac{1}{2}a\Delta t^2 = 5\text{ cm} \approx \lambda_{L1}/4$ (breaking carrier lock); over $1\text{ ms}$ the error is $5\text{ µm}$. |
| **Time representation** | Whole-millisecond `Epoch` + `f64` sub-ms delays | `hifitime::Epoch` has $1\text{ ns}$ resolution, which is $1.575$ L1 carrier cycles ($\approx 30\text{ cm}$). Keeping `now` on exact milliseconds and delays in `f64` seconds preserves picosecond (sub-mm) phase resolution. |
| **Orbit consistency** | Drive both signal physics and LNAV bits from one `Ephemeris` struct | Real RINEX and synthetic orbits both emit IS-GPS-200 broadcast parameters. The receiver therefore solves with the exact orbits used to synthesize the waveform. |
| **Ephemeris changeover** | 10-second cubic smoothstep blend (`FADE_MS = 10_000`) | Real RINEX ephemerides jump by up to meters every 2 hours. Blending old and new `Delays` smoothly prevents carrier phase steps and cycle slips. |
| **Ionosphere page cadence** | Default `IonoPageInterval::EVERY_FRAME` (every 30 s) | Real satellites send Subframe 4 Page 18 only once every 25 frames (12.5 minutes). Sending it every frame lets receivers acquire Klobuchar and UTC parameters in $\le 30\text{ s}$ during short tests; `NOMINAL` reproduces the 12.5-minute cycle. |
| **Sample synthesis** | Fixed-point NCO + 16-lane unrolled loop + branchless `sin_cos` | Vectorizes cleanly on modern CPUs ($\sim 100\text{ µs}$ per ms for 10 satellites), achieves $\sim 10^{-4}$ trig accuracy ($>80\text{ dB}$ SFDR), and requires zero heap allocations per step. |
| **Signal & noise scaling** | Complex AWGN $\sigma = 2000$ counts/axis ($-21.3\text{ dBFS}$) | Leaves $> 20\text{ dB}$ crest-factor headroom against `i16` saturation while keeping total RMS power nearly constant regardless of satellite count, enabling a strict power cap in `metor-sdr`. |
| **Zero runtime allocation** | Pre-allocated `Vec<f32>` I/Q accumulators and fixed channel table | `Engine::step` runs on a real-time cycle thread; `tests/no_alloc.rs` asserts zero allocations under a custom global allocator. |

---

## 2. Constants (`consts.rs`)

IS-GPS-200 specifies slightly rounded values for $\mu$, $\dot{\Omega}_e$, and $\pi$. Receivers use these exact values when decoding LNAV, so the simulator must use them verbatim:

| Symbol | Constant | Value | Units |
|---|---|---|---|
| $c$ | `SPEED_OF_LIGHT` | $299\,792\,458.0$ | $\text{m/s}$ |
| $f_{L1}$ | `L1_HZ` | $1\,575.42 \times 10^6$ | $\text{Hz}$ |
| $f_{\text{chip}}$ | `CHIP_HZ` | $1.023 \times 10^6$ | $\text{chips/s}$ |
| $\mu$ | `MU` | $3.986005 \times 10^{14}$ | $\text{m}^3/\text{s}^2$ |
| $\dot{\Omega}_e$ | `EARTH_RATE` | $7.292\,115\,146\,7 \times 10^{-5}$ | $\text{rad/s}$ |
| $\pi_{\text{GPS}}$ | `GPS_PI` | $3.141\,592\,653\,589\,8$ | $\text{rad}$ |
| $F$ | `RELATIVITY` | $-4.442\,807\,633 \times 10^{-10}$ | $\text{s}/\sqrt{\text{m}}$ |
| $a$ | `WGS84_A` | $6\,378\,137.0$ | $\text{m}$ |
| $e^2$ | `WGS84_E2` | $6.694\,379\,990\,141\,316 \times 10^{-3}$ | — |
| $R_E$ | `MEAN_RADIUS` | $6\,371\,000.0$ | $\text{m}$ |

---

## 3. Geodesy and Visibility (`geodesy.rs`)

### Geodetic $\leftrightarrow$ WGS84 ECEF

Given geodetic latitude $\phi$, longitude $\lambda$, and ellipsoidal height $h$, let the prime vertical radius of curvature be:

$$N(\phi) = \frac{a}{\sqrt{1 - e^2 \sin^2\phi}}$$

Then:

$$\mathbf{r}_{\text{ECEF}} = \begin{bmatrix} (N(\phi) + h)\cos\phi\cos\lambda \\ (N(\phi) + h)\cos\phi\sin\lambda \\ \bigl(N(\phi)(1 - e^2) + h\bigr)\sin\phi \end{bmatrix}$$

For the inverse (`Geodetic::from_ecef`), with $p = \sqrt{x^2 + y^2}$, we initialize $\phi_0 = \operatorname{atan2}(z,\, p(1 - e^2))$ and run 8 fixed-point steps:

$$\phi_{k+1} = \operatorname{atan2}\!\bigl(z + e^2 N(\phi_k)\sin\phi_k,\; p\bigr)$$

Then $\lambda = \operatorname{atan2}(y, x)$ and altitude is evaluated via the pole-safe form:

$$h = p\cos\phi + z\sin\phi - a\sqrt{1 - e^2\sin^2\phi}$$

Notice that this avoids dividing by $\cos\phi$, so it stays well-conditioned right at $\phi = \pm 90^\circ$.

### Local ENU Frame & Look Angles

For a line-of-sight vector $\mathbf{d} = \mathbf{r}_{\text{sat}} - \mathbf{r}_{\text{rx}} = [d_x, d_y, d_z]^T$ in ECEF seen from $(\phi, \lambda)$:

$$o = d_x \cos\lambda + d_y \sin\lambda$$
$$\begin{bmatrix} E \\ N \\ U \end{bmatrix} = \begin{bmatrix} d_y \cos\lambda - d_x \sin\lambda \\ d_z \cos\phi - o \sin\phi \\ d_z \sin\phi + o \cos\phi \end{bmatrix}$$

Azimuth (clockwise from North, $[0, 2\pi)$) and elevation are:

$$\text{Az} = \operatorname{atan2}(E, N) \bmod 2\pi, \qquad \text{El} = \operatorname{atan2}\!\bigl(U, \sqrt{E^2 + N^2}\bigr)$$

The ENU-to-ECEF attitude quaternion `enu_to_ecef` is built directly as $\mathbf{q}_z(\lambda + \tfrac{\pi}{2}) \otimes \mathbf{q}_x(\tfrac{\pi}{2} - \phi)$.

### Earth-Limb Masking

On the ground, the horizon sits at $\text{El} = 0$. At orbital altitude $h > 0$, the tangent ray to a spherical Earth of radius $R_E$ dips below horizontal to:

$$\text{El}_{\text{edge}} = -\arccos\!\left(\frac{R_E}{R_E + \max(h, 0)}\right)$$

A satellite is visible only if $\text{El} \ge \text{El}_{\text{edge}} + \text{El}_{\text{mask}}$. At $h = 400\text{ km}$, $\text{El}_{\text{edge}} = -19.79^\circ$, so satellites visible past Earth's limb are naturally tracked.

---

## 4. Vehicle Extrapolation & Antenna Geometry (`vehicle.rs`, `antenna.rs`, `signal.rs`)

Between flight-software updates, `Motion::at(t)` propagates the vehicle state over $\Delta t = t - t_{\text{motion}}$ assuming constant ECEF velocity and constant body angular rate:

$$\mathbf{r}(t) = \mathbf{r}_0 + \mathbf{v}_{\text{ECEF}} \, \Delta t$$
$$\mathbf{q}_{\text{ECEF}\leftarrow b}(t) = \mathbf{q}_0 \otimes \mathbf{q}\!\left(\hat{\boldsymbol{\omega}}_b,\; \|\boldsymbol{\omega}_b\|\,\Delta t\right)$$

Right-multiplying by the body-axis rotation rotates the body frame around its own axes. `Signal` rejects any `Motion` with non-finite components or a zero-norm quaternion, and marks blocks invalid if $|t_{\text{now}} - t_{\text{motion}}| > 50\text{ ms}$ (`STATE_AGE_NANOS`).

Given body-frame lever arm $\mathbf{l}_b$ and unit boresight $\hat{\mathbf{b}}_b$:

$$\mathbf{r}_{\text{ant}} = \mathbf{r}_{\text{ECEF}} + \mathbf{q}_{\text{ECEF}\leftarrow b}\,\mathbf{l}_b, \qquad \hat{\mathbf{b}}_{\text{ECEF}} = \mathbf{q}_{\text{ECEF}\leftarrow b}\,\hat{\mathbf{b}}_b$$

For a line-of-sight vector $\mathbf{d}$, the off-boresight angle is $\theta = \arccos\!\left(\operatorname{clamp}(\hat{\mathbf{b}}_{\text{ECEF}} \cdot \mathbf{d} / \|\mathbf{d}\|, -1, 1)\right)$. `GainPattern` linearly interpolates gain $G(\theta)$ (in dBi) over sorted $(\theta_i, g_i)$ pairs starting at $\theta_0 = 0$ and returns `None` (blocked) for $\theta > \theta_{\text{last}}$.

---

## 5. Broadcast Ephemeris & Synthetic Constellation (`ephemeris.rs`, `synthetic.rs`)

### IS-GPS-200 Orbit & Clock Evaluation

Given `Ephemeris::at(t, delay)`, we form $t_k = (t - t_{oe}) - \tau$ and $\Delta t_c = (t - t_{oc}) - \tau$ in `f64` seconds:

1. **Mean & eccentric anomaly:**
   $$A = (\sqrt{A})^2, \qquad n = \sqrt{\frac{\mu}{A^3}} + \Delta n, \qquad M_k = M_0 + n t_k$$
   Solve $E_k - e\sin E_k = M_k$ via 5 Newton-Raphson iterations starting from $E^{(0)} = M_k$:
   $$E^{(j+1)} = E^{(j)} - \frac{E^{(j)} - e\sin E^{(j)} - M_k}{1 - e\cos E^{(j)}}$$
2. **Argument of latitude and second-harmonic corrections:**
   $$\nu_k = \operatorname{atan2}\!\bigl(\sqrt{1-e^2}\sin E_k,\; \cos E_k - e\bigr), \qquad \Phi_k = \nu_k + \omega$$
   $$u_k = \Phi_k + C_{us}\sin(2\Phi_k) + C_{uc}\cos(2\Phi_k)$$
   $$r_k = A(1 - e\cos E_k) + C_{rs}\sin(2\Phi_k) + C_{rc}\cos(2\Phi_k)$$
   $$i_k = i_0 + \dot{i}\,t_k + C_{is}\sin(2\Phi_k) + C_{ic}\cos(2\Phi_k)$$
3. **Corrected longitude of ascending node & ECEF coordinates:**
   $$\Omega_k = \Omega_0 + (\dot{\Omega} - \dot{\Omega}_e) t_k - \dot{\Omega}_e t_{oe,\text{tow}}$$
   $$x' = r_k\cos u_k, \qquad y' = r_k\sin u_k$$
   $$\mathbf{r}_{\text{sat}} = \begin{bmatrix} x'\cos\Omega_k - y'\cos i_k\sin\Omega_k \\ x'\sin\Omega_k + y'\cos i_k\cos\Omega_k \\ y'\sin i_k \end{bmatrix}$$
4. **Satellite L1 clock advance ahead of GPST:**
   $$\delta t_{\text{sv}} = a_{f0} + a_{f1}\Delta t_c + a_{f2}\Delta t_c^2 + F\, e \sqrt{A}\sin E_k - T_{GD}$$
   The relativistic term $F\,e\sqrt{A}\sin E_k$ (with $F = -2\sqrt{\mu}/c^2$) accounts for periodic time dilation and gravitational redshift along an elliptical orbit, and $-T_{GD}$ accounts for the satellite's L1–L2 hardware group delay differential.

### Synthetic 24-Slot Constellation (`synthetic.rs`)

When no RINEX file is supplied, `Broadcast::synthetic` places 24 circular ($e = 0$), zero-clock-error satellites at the 2020 GPS SPS Performance Standard slots (Table 3.2-1, reference GPS week 1930, Greenwich RA $100.765^\circ$, radius $R = 26\,559.7\text{ km}$, inclination $i = 55^\circ$, nodal precession $\dot{\Omega} = -8.0 \times 10^{-9}\text{ rad/s}$) and emits fresh `Ephemeris` records every 2 hours with distinct `IODE`/`IODC` numbers. Because $\Omega_0$ and $M_0$ are propagated analytically with $\dot{\Omega} - \dot{\Omega}_e$ and $\sqrt{\mu/R^3}$, adjacent 2-hour ephemerides agree to $< 1\text{ m}$ at handover.

---

## 6. Light-Time Iteration & Observables (`observe.rs`)

To find the exact signal travel time $\tau$ for a photon arriving at receiver position $\mathbf{r}_{\text{rx}}$ at epoch $t$:

Starting with $\tau_0 = 0.075\text{ s}$, we run 3 iterations of:

$$\mathbf{r}_{\text{sat}}(\tau_k) = \text{Ephemeris::at}(t, \tau_k).\text{pos\_ecef}$$
$$\mathbf{d}_k = \mathbf{R}_z(\dot{\Omega}_e \tau_k)\,\mathbf{r}_{\text{sat}}(\tau_k) - \mathbf{r}_{\text{rx}}, \qquad \tau_{k+1} = \frac{\|\mathbf{d}_k\|}{c}$$

where the Earth-rotation matrix transforming emission-time ECEF to arrival-time ECEF is:

$$\mathbf{R}_z(\theta) = \begin{bmatrix} \cos\theta & \sin\theta & 0 \\ -\sin\theta & \cos\theta & 0 \\ 0 & 0 & 1 \end{bmatrix}, \qquad \theta = \dot{\Omega}_e \tau_k$$

(Because Earth rotates counterclockwise around $+Z$ by $+\theta$ while the signal is in flight, a fixed point in inertial space has its ECEF azimuth *decreased* by $\theta$ at arrival.)

Each step contracts the error by $v_{\text{sat}}/c \approx 1.3 \times 10^{-5}$, so 3 iterations achieve $< 10^{-14}\text{ s}$ ($< 10^{-6}\text{ m}$) accuracy.

Combining geometric travel time, satellite clock, atmosphere, and injected faults:

$$\tau_{\text{code}} = \tau_{\text{travel}} - \delta t_{\text{sv}} + \tau_{\text{tropo}} + \tau_{\text{iono}} + \tau_{\text{err}}$$
$$\tau_{\text{carrier}} = \tau_{\text{travel}} - \delta t_{\text{sv}} + \tau_{\text{tropo}} - \tau_{\text{iono}} + \tau_{\text{err}}$$

Note the minus sign on $\delta t_{\text{sv}}$ (a satellite clock running *ahead* of GPST transmits a given code epoch earlier, making it *arrive* earlier) and the opposite signs on $\tau_{\text{iono}}$ (ionospheric plasma delays the code envelope but advances carrier phase).

---

## 7. Atmospheric Models (`atmosphere.rs`)

### Troposphere (Saastamoinen Standard Atmosphere)

For altitude $h = \max(h_{\text{rx}}, 0)$:
- **Dry (hydrostatic) zenith delay** (meters), zero where $1 - 2.2557\times 10^{-5} h \le 0$ ($h \gtrsim 44.3\text{ km}$):
  $$P = 1013.25\,(1 - 2.2557 \times 10^{-5} h)^{5.2568}\text{ hPa}$$
  $$g(\phi, h) = 1 - 0.00266\cos(2\phi) - 0.00028\,(h / 1000)$$
  $$Z_{\text{dry}} = \frac{0.0022768\, P}{g(\phi, h)}$$
- **Wet zenith delay** (meters), zero above the tropopause ($h > 11\,000\text{ m}$), with $\text{RH} = 0.7$:
  $$T = 288.16 - 0.0065 h\text{ K}, \qquad e_w = 6.108 \cdot \text{RH} \cdot \exp\!\left(\frac{17.15 T - 4684.0}{T - 38.45}\right)$$
  $$Z_{\text{wet}} = 0.002277\left(\frac{1255.0}{T} + 0.05\right) e_w$$
- **Slant mapping:** $\tau_{\text{tropo}} = \frac{Z_{\text{dry}} + Z_{\text{wet}}}{c\,\sin(\max(\text{El},\; 3^\circ))}$ (at sea level, $45^\circ$ latitude, zenith delay $\approx 2.43\text{ m}$).

### Ionosphere (Klobuchar + Chapman LEO Ray Integral)

1. **Ground model ($h \le 100\text{ km}$):** Exact IS-GPS-200 Section 20.3.3.5.2.5 Klobuchar model (all angles in semicircles, $\text{sc} = \text{rad}/\pi_{\text{GPS}}$):
   - Earth's central angle to ionospheric pierce point (IPP): $\psi = \frac{0.0137}{E_{\text{sc}} + 0.11} - 0.022$.
   - Pierce latitude $\phi_I = \operatorname{clamp}(\phi_{\text{sc}} + \psi\cos\text{Az},\; -0.416,\; 0.416)$, pierce longitude $\lambda_I = \lambda_{\text{sc}} + \frac{\psi\sin\text{Az}}{\cos(\phi_I \pi_{\text{GPS}})}$.
   - Geomagnetic latitude $\phi_m = \phi_I + 0.064\cos\!\bigl((\lambda_I - 1.617)\pi_{\text{GPS}}\bigr)$.
   - Local time $t_L = (43200\lambda_I + t_{\text{sod}}) \bmod 86400$.
   - Amplitude $A_I = \max\!\bigl(0, \sum_{n=0}^3 \alpha_n \phi_m^n\bigr)$, period $P_I = \max\!\bigl(72000, \sum_{n=0}^3 \beta_n \phi_m^n\bigr)$, phase $x = 2\pi(t_L - 50400)/P_I$.
   - Vertical delay: $T_v = 5\times 10^{-9} + A_I\left(1 - \frac{x^2}{2} + \frac{x^4}{24}\right)$ for $|x| < 1.57$, else $5\times 10^{-9}\text{ s}$.
   - Slant obliquity factor: $F_{\text{obl}} = 1 + 16(0.53 - E_{\text{sc}})^3$, giving $\tau_{\text{ground}} = F_{\text{obl}} T_v$.

2. **Orbital model ($h \ge 200\text{ km}$):** Following Montenbruck & Gill, electron density follows a Chapman profile with peak $h_0 = 420\text{ km}$, scale height $H = 100\text{ km}$, and cutoff $h_{\text{top}} = 2000\text{ km}$:
   $$\rho(h) = \exp\!\bigl(1 - z - e^{-z}\bigr), \qquad z = \frac{h - h_0}{H}$$
   Its analytical vertical integral from $0$ to $\infty$ is $H\bigl(e - \exp(1 - e^{h_0/H})\bigr)$. Along a 3D ray leaving radius $r_0 = R_E + h$ at elevation $E$ (including negative elevations in LEO!) to $r_{\text{top}} = R_E + h_{\text{top}}$:
   $$L = \sqrt{r_{\text{top}}^2 - (r_0\cos E)^2} - r_0\sin E$$
   We integrate $\rho(r(s) - R_E)$ over $s \in [0, L]$ using 64 midpoint steps (with $r(s) = \sqrt{r_0^2 + s^2 + 2 r_0 s \sin E}$), divide by the total vertical integral from ground to infinity to get the dimensionless slant fraction $f_{\text{slant}}(h, E)$, and multiply by the overhead Klobuchar vertical delay $T_v(\phi, \lambda, t)$.

3. **Transition ($100\text{ km} < h < 200\text{ km}$):** Blended with smoothstep $s(u) = u^2(3 - 2u)$ for $u = \operatorname{clamp}((h - 100\text{ km}) / 100\text{ km}, 0, 1)$, guaranteeing $C^1$ continuity across altitude and elevation.

---

## 8. C/A Gold Codes & LNAV Encoding (`ca_code.rs`, `lnav.rs`)

### C/A Codes (`ca_code.rs`)

Each PRN's 1023-chip Gold code is generated from two 10-stage LFSRs initialized to all ones (`0b11_1111_1111`):
- $G_1$: feedback polynomial $1 + x^3 + x^{10}$, output from stage 10.
- $G_2$: feedback polynomial $1 + x^2 + x^3 + x^6 + x^8 + x^9 + x^{10}$, output is the XOR of two PRN-specific tap stages $(a, b)$ from IS-GPS-200 Table 3-Ia.
- Output chip $c_i = G_{1,\text{out}} \oplus G_{2,a} \oplus G_{2,b} \in \{0, 1\}$, mapped to BPSK sign $1 - 2c_i \in \{+1, -1\}$.

### LNAV Bitstream & Parity (`lnav.rs`)

LNAV runs at $50\text{ bps}$ ($20\text{ ms}$/bit):
- **Word:** 30 bits = 24 data bits + 6 parity bits ($D_{25}\dots D_{30}$).
- **Subframe:** 10 words = 300 bits = $6\text{ s}$ ($100\,800$ subframes per week).
  - Word 1 (TLM): preamble `0x8B` in top 8 bits.
  - Word 2 (HOW): 17-bit truncated TOW of the *next* subframe (`(index + 1) % 100_800`), 3-bit subframe ID (`1..=5`), and 2 non-information bits solved so $D_{29} = D_{30} = 0$.
  - Words 3–10: Subframe 1 (clock, $T_{GD}$, week mod 1024, URA index, health, IODC), Subframes 2 & 3 (ephemeris + IODE), Subframe 4 (Page 18 = SV ID 56 carrying Klobuchar $\alpha/\beta$ and UTC parameters, or alternating-bit filler `0b10...`), Subframe 5 (filler).
  - Word 10 also solves its last two bits (`with_even_tail`) so every subframe ends with $D_{29} = D_{30} = 0$, decoupling parity between consecutive subframes.
- **GPS $(32, 26)$ parity:** Each word's 6 parity bits depend on the previous word's last two transmitted bits ($D_{29}^*, D_{30}^*$) and specific subsets of the 24 data bits; if $D_{30}^* = 1$, the 24 transmitted data bits are bitwise inverted (`data ^ 0xFF_FFFF`).
- **Bit scaling:** Fixed-point fields are quantized as $\operatorname{round}(v / 2^k)$ (and angles divided by $\pi_{\text{GPS}}$ first to convert radians to semicircles), clamped to two's-complement bit widths.

---

## 9. Baseband IQ Synthesis & Vectorized NCO (`channel.rs`, `engine.rs`, `noise.rs`)

### Splitting Phase for Numerical Precision

At GPS epoch `millis` (an `i64` count of milliseconds since 1980, currently $\sim 1.45 \times 10^{12}$), adding $-\tau_{\text{code}}$ directly to `millis` in `f64` would lose fractional precision. `Phase::new` therefore splits the delay *before* adding:

$$e = -1000\,\tau_{\text{code}}, \qquad m_{\text{sv}} = \text{millis} + \lfloor e \rfloor, \qquad f_{\text{sv}} = e - \lfloor e \rfloor \in [0, 1)$$
$$\phi_{\text{carrier}} = -f_{L1}\,\tau_{\text{carrier}}\quad(\text{cycles})$$

Across a 1 ms step ($N = 4000$ samples) from `start` to `end`:
- Code periods elapsed: $\Delta P = (m_{\text{end}} - m_{\text{start}}) + (f_{\text{end}} - f_{\text{start}})$.
- Fixed-point code accumulator (`u64` in units of $2^{-32}$ chips, period $1023 \cdot 2^{32}$):
  $$\text{code\_step} = \operatorname{round}\!\left(\frac{\Delta P}{N} \cdot 1023 \cdot 2^{32}\right)$$
- Wrapping carrier phase accumulator (`u32` in units of $2^{-32}$ turns):
  $$\text{carrier\_step} = \operatorname{round}\!\left(\left(\frac{\phi_{\text{end}} - \phi_{\text{start}}}{N} \bmod 1\right) \cdot 2^{32}\right)$$

Whenever the code accumulator wraps past `PERIOD`, `period` increments by 1 ms and `Channel::bit(period)` fetches the LNAV bit for `period.rem_euclid(6000) / 20`, rebuilding the cached `Subframe` only once every 6 seconds.

### Branchless `sin_cos(u32)` & 16-Lane Vectorization

To keep the inner sample loop branchless and auto-vectorizable (16 lanes at a time), `sin_cos(turns: u32)` performs range reduction in integer arithmetic:
1. Nearest quadrant $q = (\text{turns} + 2^{29}) \gg 30 \in \{0, 1, 2, 3\}$.
2. Reduced angle $x = \text{int32}(\text{turns} - (q \ll 30)) \cdot \frac{\pi}{2^{31}} \in [-\tfrac{\pi}{4}, +\tfrac{\pi}{4}]$.
3. Horner polynomials:
   $$\sin(x) \approx x\left(1 - \frac{x^2}{6} + \frac{x^4}{120}\right), \qquad \cos(x) \approx 1 - \frac{x^2}{2} + \frac{x^4}{24} - \frac{x^6}{720}$$
4. Bitwise swap of `sin`/`cos` bits on odd quadrants and XOR of IEEE-754 sign bits for quadrants 2 and 3 — zero branches, accuracy $< 10^{-4}$ across all $2^{32}$ inputs.

The C/A code table is padded by one zero element (`[f32; 1024]`) so the tail lanes can index `code[(phase >> 32) as usize & 1023]` with zero bounds checks.

### Noise Floor and $C/N_0$ Calibration

Each I and Q sample begins with independent $\mathcal{N}(0, \sigma^2)$ noise ($\sigma = 2000.0$):
- Total complex noise variance per sample: $E[I^2 + Q^2] = 2\sigma^2 = 8 \times 10^6$.
- Against 16-bit full scale ($32\,768^2$): $10\log_{10}(2\sigma^2 / 32\,768^2) = -21.28\text{ dBFS}$ (`SIGNAL_DBFS = -21.3`).
- Noise spectral density: $N_0 = 2\sigma^2 / f_s$.
- Satellite $k$ with effective $(C/N_0)_k = (C/N_0)_0 + G(\theta_k) + \Delta(C/N_0)_{\text{fault}}$ adds $A_k \, D_k C_k \, (\cos\phi + j\sin\phi)$ with carrier power $C = A_k^2$, so:

$$A_k = \sigma \sqrt{\frac{2 \cdot 10^{(C/N_0)_k / 10}}{f_s}}$$

Finally, floating-point accumulators are rounded to nearest `i16` with saturation (`(v + 0.5f32.copysign(v)) as i16`).
