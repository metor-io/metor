# gps-bench

Sends a GPS receiver the signals of a place it is not at, and checks that it
fixes there. A USRP B200 sends them, over a cable, to a SparkFun NEO-M9N.

```
systems/bench/    the site and check systems
bench.py          the bench at 100 Hz, and a db for a panel
```

## Wiring

**Only ever send over a cable.** GPS signals sent over the air are illegal
almost everywhere, and mislead every receiver that hears them.

```
B200 TX/RX ── 30 dB attenuator ── DC block ── NEO-M9N antenna input
```

- `ATTENUATION_DB` in `bench.py` must be what is fitted. The power sent depends
  on it.
- The DC block keeps the receiver's antenna supply out of the B200.

For `loopback`, the B200 hears itself instead, and GNSS-SDR is the receiver:

```
B200 TX/RX ── 30 dB attenuator ── B200 RX2
```

## Running

```
just gps-bench
```

Nothing is sent until the `gps` channel is started from a panel on port 2250.
The whole network can reach that port, so run this only on one you trust.
Stopping or aborting it stops the signal. After a fault, stop
it, reset it, and start it again.

Without a panel, the `channel` example commands it through the db, as a panel
would. Starting it turns the RF on:

```
cargo run -p gps-bench-systems --example channel -- 127.0.0.1:2250 gps start
```

| Variable | Is | Or else |
|---|---|---|
| `METOR_GPS_BENCH` | `loopback` for the B200 to hear itself through GNSS-SDR | `hardware`, the NEO-M9N |
| `METOR_GPS_BENCH_RECEIVER` | The receiver's serial port | `/dev/ttyACM0` |
| `METOR_GPS_BENCH_DB` | Where to keep the recording | It is deleted at the end |
| `METOR_GPS_BENCH_PORTS` | The publish and db ports | `2240,2250` |

## The check

A run begins when the RF comes on, and `check` writes how it goes to
`bench.check.bench`. By default it passes if:

- the first fix comes within two minutes;
- for an hour after, there is a fix every second;
- 95% of fixes are within 5 m, and none is past 10 m;
- the radio never runs out of signal.

`cn0_error` is how far the C/N0 heard is above what was sent, and `strangers`
counts satellites heard that were not sent, which would be the real sky getting
in.

## Tests

`cargo test -p gps-bench-systems` needs no hardware.
