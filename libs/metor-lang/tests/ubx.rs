//! Runs the UBX sample against the Rust it was ported from.

mod common;

use common::{Host, compile, sample};
use metor_ublox::nav::Pvt;
use metor_ublox::ubx::{Deframer, Message, MessageId};
use wasmi::Val;

fn pointer(at: u32) -> Val {
    Val::I32(at as i32)
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"))
}

/// Exports the methods of the sample's `Deframer`.
const EXPORTS: &str = "
def push(d: Mut[Deframer], data: Slice[u8]) -> bool:
    return d.push(data)

def advance(d: Mut[Deframer]) -> MessageId | None:
    return d.advance()

def payload(d: Deframer) -> Slice[u8]:
    return d.payload()
";

/// The sample's `Deframer`, driven through functions that a host can call.
struct Port {
    host: Host,
    this: u32,
    input: u32,
    result: u32,
    view: u32,
}

impl Port {
    fn new() -> Port {
        let mut host = compile(&[("ubx", &(sample("ubx") + EXPORTS))], "ubx");
        let this = host.alloc(4096);
        let input = host.alloc(4096);
        let result = host.alloc(128);
        let view = host.alloc(16);
        let mut port = Port {
            host,
            this,
            input,
            result,
            view,
        };
        port.reset();
        port
    }

    fn reset(&mut self) {
        let this = pointer(self.this);
        self.host
            .call("ubx.Deframer.__init__", &[this])
            .expect("no trap");
    }

    fn push(&mut self, bytes: &[u8]) -> bool {
        self.host.write(self.input, bytes);
        let args = [self.this, self.input, bytes.len() as u32].map(pointer);
        let result = self.host.call("push", &args).expect("no trap");
        result.and_then(|v| v.i32()) == Some(1)
    }

    fn next(&mut self) -> Option<(MessageId, Vec<u8>)> {
        let args = [self.result, self.this].map(pointer);
        self.host.call("advance", &args).expect("no trap");
        let id = self.host.read(self.result, 3);
        if id[2] == 0 {
            return None;
        }
        // An address in machine code differs from one in WASM.
        let args = [self.view, self.this].map(pointer);
        self.host.call("payload", &args).expect("no trap");
        let view = self.host.read(self.view, 12);
        let payload = self.host.read(word(&view), word(&view[8..]) as usize);
        Some((MessageId::new(id[0], id[1]), payload))
    }

    /// Calls `decode_pvt`, returning the bytes of its result.
    fn decode(&mut self, payload: &[u8]) -> Vec<u8> {
        self.host.write(self.input, payload);
        let args = [self.result, self.input, payload.len() as u32].map(pointer);
        self.host.call("decode_pvt", &args).expect("no trap");
        self.host.read(self.result, 80)
    }
}

/// The bytes of the sample's `Pvt`, up to where its padding starts.
fn pvt_bytes(pvt: &Pvt) -> Vec<u8> {
    let mut bytes = Vec::new();
    for x in [pvt.tow, pvt.latitude, pvt.longitude, pvt.height] {
        bytes.extend(x.to_le_bytes());
    }
    bytes.extend(pvt.vel_ned.iter().flat_map(|x| x.to_le_bytes()));
    bytes.push(pvt.satellites);
    bytes
}

/// A small generator, so that a failure repeats.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % end
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.below(256) as u8).collect()
    }
}

/// Bytes a receiver might send: messages, broken messages, and noise that
/// looks like the start of one.
fn stream(random: &mut Random) -> Vec<u8> {
    let mut bytes = Vec::new();
    for _ in 0..1 + random.below(6) {
        let len = match random.below(8) {
            0 => 0,
            1 => 92,
            2 => 2040 + random.below(16),
            _ => random.below(60),
        };
        let payload = random.bytes(len);
        let id = MessageId::new(random.below(4) as u8, random.below(8) as u8);
        let mut message = Message::new(id, &payload).encode().expect("short enough");
        match random.below(6) {
            0 => {
                let at = random.below(message.len());
                message[at] ^= 1 << random.below(8);
            }
            1 => message.truncate(random.below(message.len())),
            2 => bytes.extend([0xB5, 0xB5, 0x62][random.below(3)..].iter()),
            3 => {
                let len = random.below(20);
                bytes.extend(random.bytes(len));
            }
            _ => {}
        }
        bytes.extend(message);
    }
    bytes
}

#[test]
fn deframer_matches_rust() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut port = Port::new();
    let (mut messages, mut refused) = (0, 0);
    for case in 0..250 {
        port.reset();
        let mut rust = Deframer::new();
        let stream = stream(&mut random);
        let mut rest = &stream[..];
        // Sometimes more than one push goes by before anything is read.
        let greedy = random.below(4) != 0;
        while !rest.is_empty() {
            let most = [3, 80, 512, 2600][random.below(4)];
            let (chunk, after) = rest.split_at(rest.len().min(1 + random.below(most)));
            rest = after;
            let fits = rust.push(chunk).is_ok();
            assert_eq!(port.push(chunk), fits, "case {case}");
            refused += usize::from(!fits);
            while greedy || random.below(3) == 0 {
                let expected = rust.next_message().map(|m| (m.id, m.payload.to_vec()));
                let found = port.next();
                assert_eq!(found, expected, "case {case}");
                if found.is_none() {
                    break;
                }
                messages += 1;
            }
        }
    }
    // Otherwise this compared little.
    assert!(
        messages > 300 && refused > 5,
        "{messages} messages, {refused} refused"
    );
}

#[test]
fn decode_pvt_matches_rust() {
    let mut random = Random(42);
    let mut port = Port::new();
    let mut valid = 0;
    for _ in 0..500 {
        let mut payload = random.bytes(92);
        // Random bytes are rarely a fix.
        payload[20] = random.below(6) as u8;
        payload[78] &= 0xFE | random.below(2) as u8;
        let rust = Pvt::decode(&payload).expect("the right length");
        let found = port.decode(&payload);
        assert_eq!(found[72], 0, "the tag of `Pvt`");
        assert_eq!(found[0], u8::from(rust.valid));
        assert_eq!(found[8..65], pvt_bytes(&rust));
        valid += usize::from(rust.valid);
    }
    assert!(valid > 30);
    for len in [0, 91, 93] {
        let found = port.decode(&random.bytes(len));
        assert_eq!(found[72], 1, "the tag of `BadLength`");
        assert_eq!((word(&found), word(&found[4..])), (len as u32, 92));
    }
}

#[test]
fn newest_fix_reads_through_the_cursor() {
    let mut port = Port::new();
    let mut fix = vec![0; 92];
    (fix[20], fix[21]) = (3, 1);
    let encode = |id, payload: &[u8]| Message::new(id, payload).encode().expect("short enough");
    let mut bytes = encode(MessageId::ACK_ACK, &[6, 4]);
    for satellites in [7, 9] {
        fix[23] = satellites;
        bytes.extend(encode(MessageId::NAV_PVT, &fix));
    }
    fix[21] = 0;
    bytes.extend(encode(MessageId::NAV_PVT, &fix));
    bytes.extend(encode(MessageId::NAV_PVT, &[]));
    assert!(port.push(&bytes));
    let args = [port.result, port.this].map(pointer);
    port.host.call("newest_fix", &args).expect("no trap");
    let found = port.host.read(port.result, 80);
    assert_eq!((found[72], found[64]), (1, 9));
    port.host.call("newest_fix", &args).expect("no trap");
    assert_eq!(port.host.read(port.result, 80)[72], 0);
}
