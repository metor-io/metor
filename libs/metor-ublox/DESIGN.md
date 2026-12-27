# `metor-ublox` Design & Math

For the full simulator stack context, see [`../metor-gps-sim/docs/ARCHITECTURE.md`](../metor-gps-sim/docs/ARCHITECTURE.md).

---

## 1. Design Decisions in Brief

1. **Native UBX binary instead of NMEA.** NMEA lacks 3D vertical velocity, ellipsoidal height accuracy estimates, and reliable configuration acknowledgments. UBX gives exact fixed-point 3D position/velocity (`NAV-PVT`), per-constellation satellite tracking (`NAV-SAT`), and ACK/NAK handshakes (`CFG-VALSET`).
2. **RAM-layer `CFG-VALSET` + GNSS-only cold start (`resetMode = 2`).** On every connection, the driver writes constellation, protocol, rate, and dynamic-model keys to the receiver's volatile **RAM** layer (`layer = 1`) — never wearing out onboard flash or permanently altering a bench receiver. When `cold_start = true`, it sends `CFG-RST` with `navBbrMask = 0xFFFF` (wipe ephemeris, almanac, health, klobuchar, position, clock) and `resetMode = 0x02` (**controlled GNSS-only restart**), which resets the navigation engine *without* wiping the RAM-layer `CFG-VALSET` configuration just applied!
3. **Both USB and UART1 output keys configured together.** A NEO-M9N may be wired over USB CDC (`/dev/ttyACM0`) or hardware UART1 (`/dev/ttyUSB0`). `outputs()` enables UBX (`NAV-PVT`, `NAV-SAT` every fix) and disables NMEA on *both* ports in a single `CFG-VALSET` transaction so the driver works identically over either interface.
4. **Suppress fixes until setup finishes (`link.ready`).** Before `CFG-VALSET` is ACKed and `CFG-RST` completes, the receiver may still emit stale fixes from its previous sky or real-sky BBR cache. `hear()` processes `ACK`/`NAK` during setup but drops `NAV-PVT`/`NAV-SAT` until `link.ready` becomes `true`.
5. **Concurrent read/setup + quiet-port watchdog.** `ublox` runs `read` and `set_up` concurrently via `futures_lite::future::zip` over the same `Handle<Uart>` using cell-based coordination (`Link`). Because an unplugged USB-serial device may return `Ok(0)` instead of an error, `read` declares the port lost if no bytes arrive for $\max(3\text{ s},\; 3 \times \text{period\_ms})$, cleanly cancels any in-flight write, closes the port, and reconnects with doubling backoff.
6. **Fixed-capacity `Deframer` without reallocation.** `Deframer` pre-allocates `HEADER (6) + MAX_PAYLOAD (2048) + CHECKSUM (2) + MAX_PUSH (512) = 2568` bytes — large enough to hold a maximum-size multi-constellation `NAV-SAT` (up to 170 satellites) plus one full UART read without reallocating. Noise, NMEA sentences, bogus lengths ($> 2048$), and checksum failures advance by 1 byte so embedded valid UBX frames are never missed.

---

## 2. Protocol & Fixed-Point Decoding Math

### UBX Frame & 8-Bit Fletcher Checksum (`ubx.rs`)

Every UBX frame has the wire layout:

```
┌──────┬──────┬───────┬────┬──────────────┬─────────────────┬──────┬──────┐
│ 0xB5 │ 0x62 │ class │ id │ len (u16 LE) │ payload [0..len]│ CK_A │ CK_B │
└──────┴──────┴───────┴────┴──────────────┴─────────────────┴──────┴──────┘
               └────────────────── checksummed ─────────────┘
```

The 2-byte checksum `(CK_A, CK_B)` is an 8-bit Fletcher checksum over bytes `2 .. 6 + len` (class, id, length, and payload), computed modulo $256$:

$$\text{CK\_A}_0 = 0, \qquad \text{CK\_B}_0 = 0$$
$$\text{CK\_A}_{i} = (\text{CK\_A}_{i-1} + b_i) \bmod 256, \qquad \text{CK\_B}_{i} = (\text{CK\_B}_{i-1} + \text{CK\_A}_{i}) \bmod 256$$

### `UBX-NAV-PVT` Fixed-Point Scaling (`nav.rs`)

A `NAV-PVT` payload is exactly 92 bytes (little-endian). Integer wire fields convert to physical SI / degree units as:

| Offset | Wire Type | Scale | Field | Units |
|---|---|---|---|---|
| `0..4` | `u32` (`iTOW`) | $\times 10^{-3}$ | `tow` | s |
| `20` | `u8` (`fixType`) | `3` (3D) or `4` (GNSS+DR) | `valid` | — |
| `21` | `u8` (`flags`) | bit 0 (`gnssFixOK`) | `valid` | — |
| `23` | `u8` (`numSV`) | $1$ | `satellites` | count |
| `24..28` | `i32` (`lon`) | $\times 10^{-7}$ | `longitude` | deg |
| `28..32` | `i32` (`lat`) | $\times 10^{-7}$ | `latitude` | deg |
| `32..36` | `i32` (`height`) | $\times 10^{-3}$ | `height` (WGS84 ellipsoid) | m |
| `40..44` | `u32` (`hAcc`) | $\times 10^{-3}$ | `horizontal_error` | m |
| `44..48` | `u32` (`vAcc`) | $\times 10^{-3}$ | `vertical_error` | m |
| `48..60` | `[i32; 3]` (`velN,E,D`) | $\times 10^{-3}$ | `vel_ned` | m/s |
| `68..72` | `u32` (`sAcc`) | $\times 10^{-3}$ | `speed_error` | m/s |
| `76..78` | `u16` (`pDOP`) | $\times 10^{-2}$ | `pdop` | — |
| `78` | `u8` (`flags3`) | bit 0 (`invalidLlh == 0`) | `valid` | — |

A fix is marked `valid = true` iff $(\text{fixType} \in \{3, 4\}) \land (\text{gnssFixOK} = 1) \land (\text{invalidLlh} = 0)$.

### `UBX-NAV-SAT` Decoding (`nav.rs`)

A `NAV-SAT` payload has an 8-byte header (`version` at byte 4 must equal `1`, `numSvs` at byte 5) followed by `numSvs` 12-byte records (exact length $8 + 12 \cdot \text{numSvs}$). Each record contains `gnssId` (`0` = GPS), `svId` (PRN), `cno` (`u8`, dB-Hz), `elev` (`i8`, deg), `azim` (`i16` LE, deg), and `flags` (byte 8, bit 3 = `svUsed`). Entries with `cno == 0` (almanac-predicted but untracked satellites) are filtered out.

### `UBX-CFG-VALSET` Key Size Encoding (`settings.rs`)

Each 32-bit u-blox 9 configuration key encodes its own value width in bits `28..30` (`(key >> 28) & 7`):
- `1` (1-bit flag `L`) or `2` (`U1`/`I1`) $\Rightarrow$ 1 byte
- `3` (`U2`/`I2`) $\Rightarrow$ 2 bytes
- `4` (`U4`/`I4`) $\Rightarrow$ 4 bytes
- `5` (`U8`/`I8`) $\Rightarrow$ 8 bytes
