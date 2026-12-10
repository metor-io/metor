# Test data

- `brdc0010.22n`: the 00:00, 02:00, and 04:00 records of the IGS broadcast ephemeris for
  2022-01-01, from NASA's CDDIS archive by way of gps-sdr-sim.
- `reference.txt`: gps-sdr-sim's own values for a receiver in Tokyo at 00:30
  GPS time that day. `time` is the GPS week and second; `site` the receiver's
  position. `sat` is a PRN, its position (m), and its clock (s). `range` is a
  PRN, azimuth and elevation (rad), range, pseudorange, and ionospheric delay
  (m). `words` is a PRN, a subframe, and its ten 30-bit words as transmitted.

To make `reference.txt` again, take
[gps-sdr-sim](https://github.com/osqzss/gps-sdr-sim) at
`28ca29a6719475195e3aabd5930c4ed02d67190f`, and copy `reference.c` into it.
gps-sdr-sim truncates message fields where they should round, so fix that
first:

```
sed -i -E 's/\((unsigned )?long\)\(eph\.([a-z0-9]+)\/(POW2_M[0-9]+(\/PI)?)\)/lround(eph.\2\/\3)/' gpssim.c
gcc -O1 -w reference.c -lm -o reference
./reference brdc0010.22n > reference.txt
```

`reference.c` includes gps-sdr-sim's source, which is MIT licensed, copyright
2015-2025 Takuji Ebinuma. None of that source is here.
