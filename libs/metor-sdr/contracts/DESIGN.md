# `metor-sdr-contracts` Design & Math

For the full simulator stack context, see [`../../metor-gps-sim/docs/ARCHITECTURE.md`](../../metor-gps-sim/docs/ARCHITECTURE.md).

---

## Design Decisions in Brief

1. **Opaque `FrameBytes<16_000>` instead of `[i16; 8000]`.** fsw3's reflection schema describes every element of a fixed-size Rust array individually; an 8,000-element array descriptor exceeds fsw3's 1 MiB pack-descriptor limit. Wrapping the 16,000-byte payload in `FrameBytes<BLOCK_BYTES>` keeps the descriptor tiny while preserving zero-copy `#[repr(C)]` layout.
2. **Deep ring buffer (`#[fsw(depth = 8)]`).** fsw3 multiplies the base 8-slot ring by `depth`, giving 64 slots ($64\text{ ms}$ of IQ blocks, $\approx 1\text{ MiB}$) between `gps_sim` and `radio` (and between `radio` and `gnss_sdr`). At $100\text{ Hz}$ ($10\text{ ms}$ per cycle), `gps_sim` normally writes 10 blocks per cycle, and can burst up to 64 blocks on startup or after a late cycle without overflowing the ring.
3. **Do not record `IqBlock` in telemetry databases.** At $4\text{ Msps} \times 4\text{ B/sample} = 16\text{ MB/s}$ ($57.6\text{ GB/hour}$ per direction), `IqBlock` ports are kept strictly local to the target and omitted from `Publish` lists (see `examples/gps-bench/bench.py`).
4. **Integer `u64` flags and flat `#[repr(C)]` fields.** Using `u64` for `valid`, `rf_on`, and `muted` (rather than `bool` or Rust `enum`s) satisfies `zerocopy::FromBytes` without invalid bit patterns and aligns every field naturally with zero padding bytes.
5. **Microsecond `Timestamp` on `RadioState::leaves`.** fsw3 timestamps have $1\text{ µs}$ resolution, whereas `metor-sdr` uses nanosecond `WallTime`. Truncating `leaves` to microseconds (`div_euclid(1_000)`) loses at most $1\text{ µs}$ — about $7.6\text{ mm}$ at LEO speed ($7.6\text{ km/s}$) and far smaller than `Timebase`'s USB round-trip uncertainty ($\sim 50\text{ µs}$).

---

## Bandwidth & Buffer Sizing Math

At $f_s = 4\text{ MHz}$ with `Iq16` ($2 \times 2 = 4\text{ bytes/sample}$):

$$\text{Block size} = \frac{4\,000\,000\text{ samples/s}}{1000\text{ ms/s}} \times 4\text{ B/sample} = 16\,000\text{ B} = \text{BLOCK\_BYTES}$$

$$\text{Data rate} = 1000\text{ blocks/s} \times 16\,000\text{ B/block} = 16.0\text{ MB/s} = 57.6\text{ GB/h}$$

With `#[fsw(depth = 8)]`, the inter-system ring holds $8 \times 8 = 64\text{ blocks} = 64\text{ ms}$ ($\approx 1.024\text{ MB}$ of sample payload), which exceeds a full $10\text{ ms}$ cycle by $6.4\times$ and leaves headroom for initial $80\text{ ms}$ lead fill across two cycles without dropping frames.
