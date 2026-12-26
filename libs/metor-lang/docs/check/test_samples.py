"""The Rust tests of the code the samples port, against the samples."""

import sys
from pathlib import Path

HERE = Path(__file__).parent
sys.path[:0] = [str(HERE), str(HERE.parent / "samples")]

import prelude
import test_systems
import ubx
from detumble import cross_dipole


def raw(data):
    return [u8(b) for b in data]


def encode(cls, id, payload):
    body = bytes([cls, id]) + len(payload).to_bytes(2, "little") + bytes(payload)
    return b"\xb5\x62" + body + bytes(ubx.checksum(raw(body)))


def drain(d):
    seen = []
    while (id := d.advance()) is not None:
        seen.append((id.cls, id.id, bytes(d.payload())))
    return seen


def deframe(data):
    d = ubx.Deframer()
    seen = []
    for at in range(0, len(data), 512):
        assert d.push(raw(data[at : at + 512]))
        seen += drain(d)
    return seen


ACK = (5, 1, bytes([6, 4]))


def test_known_message():
    data = bytes([0xB5, 0x62, 0x0A, 0x04, 0, 0, 0x0E, 0x34])
    assert encode(0x0A, 0x04, b"") == data
    assert deframe(data) == [(0x0A, 0x04, b"")]


def test_messages_split_anywhere_are_whole():
    payload = bytes([0xB5, 0x62, 1, 2, 3])
    data = encode(1, 7, payload) + encode(*ACK)
    for split in range(len(data)):
        d = ubx.Deframer()
        assert d.push(raw(data[:split]))
        seen = drain(d)
        assert d.push(raw(data[split:]))
        assert seen + drain(d) == [(1, 7, payload), ACK]


def test_other_lines_are_skipped():
    assert deframe(b"$GNRMC,,V*28\r\n\xb5\xb5" + encode(*ACK)) == [ACK]


def test_bad_checksum_loses_only_its_message():
    good = encode(*ACK)
    for spoiled in range(2, len(good)):
        bad = bytearray(good)
        bad[spoiled] ^= 1
        assert deframe(bytes(bad) + bytes(2056) + good) == [ACK], spoiled


def test_length_too_long_is_skipped():
    assert deframe(bytes([0xB5, 0x62, 1, 7, 0xFF, 0xFF]) + encode(*ACK)) == [ACK]


def test_push_compacts_and_reports_full():
    frame = raw(encode(1, 0x35, bytes([1]) * 2048))
    d = ubx.Deframer()
    for _ in range(2):
        assert d.push(frame)
        assert d.advance() is not None
    assert not ubx.Deframer().push(raw(bytes(2569)))


def pvt():
    p = bytearray(92)
    for at, v in [(0, 345_678_250), (24, 1_396_917_000), (28, -356_895_000), (32, -12_345)]:
        p[at : at + 4] = v.to_bytes(4, "little", signed=True)
    for at, v in [(48, 1_000), (52, -2_000), (56, 3_000)]:
        p[at : at + 4] = v.to_bytes(4, "little", signed=True)
    p[20], p[21], p[23] = 3, 1, 9
    return p


def test_a_fix_decodes():
    fix = ubx.decode_pvt(raw(pvt()))
    assert fix == ubx.Pvt(True, 345_678.25, -35.6895, 139.6917, -12.345, (1.0, -2.0, 3.0), 9)
    assert ubx.decode_pvt(raw(pvt()[1:])) == ubx.BadLength(91, 92)
    for fix_type, flags, flags3 in [(0, 1, 0), (2, 1, 0), (5, 1, 0), (3, 0, 0), (3, 1, 1)]:
        p = pvt()
        p[20], p[21], p[78] = fix_type, flags, flags3
        assert not ubx.decode_pvt(raw(p)).valid


def test_newest_fix_reads_through_the_cursor():
    d = ubx.Deframer()
    assert d.push(raw(encode(*ACK) + encode(1, 7, pvt()) + encode(1, 7, b"")))
    assert ubx.newest_fix(d).satellites == 9


B = Tensor((2e-5, -1e-5, 3e-5))


def test_dipole_opposes_rate():
    for x in [(0.01, 0.02, -0.005), (-1.0, 0.5, 0.25), (0.0, 3e-2, 0.0)]:
        x = Tensor(x)
        assert dot(cross(cross_dipole(0.1, x, B), B), x) < 0.0
    assert cross_dipole(0.1, B, vec3(0.0, 0.0, 0.0)) == (0.0, 0.0, 0.0)


def test_the_shim_wraps_and_traps():
    assert u8(usize(300)) == 44 and u8(300.5) == 255 and u8(-1.5) == 0
    assert u8(255) + 1 == 0 and usize(0) - 1 == usize(2**32 - 1)
    for bad in (lambda: u8(256), lambda: usize(-1)):
        try:
            bad()
        except prelude.Trap:
            continue
        raise AssertionError("no trap")


for name, test in [*globals().items(), *vars(test_systems).items()]:
    if name.startswith("test_") and callable(test):
        test()
        print("ok", name)
