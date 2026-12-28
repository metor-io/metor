"""Ports the UBX deframer and NAV-PVT decoder from `libs/metor-ublox`.

The Rust `next_message` returns a `Message<'a>` that borrows the buffer. A
struct here cannot hold a borrow, so the deframer is a cursor instead:
`advance` steps to the next message and `payload` lends its bytes.
"""

from dataclasses import dataclass
from typing import Literal

SYNC_1: u8 = 0xB5
SYNC_2: u8 = 0x62
HEADER_LEN: usize = 6
CHECKSUM_LEN: usize = 2
MAX_PAYLOAD_LEN: usize = 2048

# Header, longest payload, checksum, and one 512-byte serial read.
type Capacity = Literal[2568]


@derive(Copy)
@dataclass
class MessageId:
    cls: u8
    id: u8


ACK_ACK = MessageId(0x05, 0x01)
NAV_PVT = MessageId(0x01, 0x07)


@derive(Copy)
@dataclass
class Complete:
    """A valid message of `size` bytes, header and checksum included."""

    size: usize


@derive(Copy)
@dataclass
class Incomplete:
    """More bytes may complete a message."""


@derive(Copy)
@dataclass
class Discard:
    """The first `size` bytes cannot start a message."""

    size: usize


type Scan = Complete | Incomplete | Discard


def checksum(data: Slice[u8]) -> tuple[u8, u8]:
    a: u8 = 0
    b: u8 = 0
    for byte in data:
        a += byte
        b += a
    return a, b


def scan(buf: Slice[u8]) -> Scan:
    junk: usize = 0
    while junk < len(buf) and buf[junk] != SYNC_1:
        junk += 1
    if junk > 0:
        return Discard(junk)
    if len(buf) < HEADER_LEN:
        if len(buf) < 2 or buf[1] == SYNC_2:
            return Incomplete()
        return Discard(1)
    size = usize(u16.from_le_bytes(buf[4:6]))
    if buf[1] != SYNC_2 or size > MAX_PAYLOAD_LEN:
        return Discard(1)
    end = HEADER_LEN + size
    if len(buf) < end + CHECKSUM_LEN:
        return Incomplete()
    a, b = checksum(buf[2:end])
    if buf[end] != a or buf[end + 1] != b:
        return Discard(1)
    return Complete(end + CHECKSUM_LEN)


class Deframer:
    """Extracts UBX messages from an arbitrary byte stream."""

    buf: FixedList[u8, Capacity]
    consumed: usize

    def __init__(self) -> None:
        self.buf = FixedList()
        self.consumed = 0

    def push(self: mut[Self], data: Slice[u8]) -> bool:
        """Appends `data`, or returns False and changes nothing if it does not fit."""
        self.drop_consumed()
        return self.buf.extend(data)

    def advance(self: mut[Self]) -> MessageId | None:
        """Steps to the next message whose checksum holds."""
        self.drop_consumed()
        while True:
            match scan(self.buf):
                case Complete(size):
                    self.consumed = size
                    return MessageId(self.buf[2], self.buf[3])
                case Incomplete():
                    return None
                case Discard(size):
                    self.buf.remove_prefix(size)

    def payload(self) -> Slice[u8]:
        """Lends the current message's payload. While the caller holds it,
        `push` and `advance` are compile errors."""
        if self.consumed == 0:
            return self.buf[0:0]
        return self.buf[HEADER_LEN : self.consumed - CHECKSUM_LEN]

    def drop_consumed(self: mut[Self]) -> None:
        self.buf.remove_prefix(self.consumed)
        self.consumed = 0


@derive(Copy)
@dataclass
class Pvt:
    """A NAV-PVT position, velocity, and time solution."""

    valid: bool
    tow: f64
    latitude: f64
    longitude: f64
    height: f64
    vel_ned: Vec3
    satellites: u8


@derive(Copy)
@dataclass
class BadLength:
    got: usize
    expected: usize


PVT_LEN: usize = 92


def read_u32(p: Slice[u8], at: usize) -> f64:
    return f64(u32.from_le_bytes(p[at : at + 4]))


def read_i32(p: Slice[u8], at: usize) -> f64:
    return f64(i32.from_le_bytes(p[at : at + 4]))


def decode_pvt(p: Slice[u8]) -> Pvt | BadLength:
    if len(p) != PVT_LEN:
        return BadLength(got=len(p), expected=PVT_LEN)
    fix_type = p[20]
    fix_ok = p[21] & 1 != 0
    bad_position = p[78] & 1 != 0
    return Pvt(
        valid=(fix_type == 3 or fix_type == 4) and fix_ok and not bad_position,
        tow=read_u32(p, 0) / 1000.0,
        latitude=read_i32(p, 28) / 1e7,
        longitude=read_i32(p, 24) / 1e7,
        height=read_i32(p, 32) / 1000.0,
        vel_ned=vec3(read_i32(p, 48) / 1000.0, read_i32(p, 52) / 1000.0, read_i32(p, 56) / 1000.0),
        satellites=p[23],
    )


def newest_fix(d: mut[Deframer]) -> Pvt | None:
    """Drains `d` and returns the last valid fix in it."""
    fix: Pvt | None = None
    while True:
        id = d.advance()
        if id is None:
            return fix
        if id != NAV_PVT:
            continue
        match decode_pvt(d.payload()):
            case Pvt() as pvt if pvt.valid:
                fix = pvt
            case _:
                pass
