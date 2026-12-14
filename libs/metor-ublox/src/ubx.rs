//! UBX messages, as bytes on a serial line.

/// The longest payload taken. Fits multi-constellation `NAV-SAT` (up to 170 SVs).
pub const MAX_PAYLOAD: usize = 2048;
/// The most bytes pushed at once.
pub const MAX_PUSH: usize = 512;

const SYNC: [u8; 2] = [0xb5, 0x62];
/// Sync, class, id, and length.
const HEADER: usize = 6;
const CHECKSUM: usize = 2;

/// What kind of message one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Kind {
    pub class: u8,
    pub id: u8,
}

pub const ACK: Kind = Kind { class: 5, id: 1 };
pub const NAK: Kind = Kind { class: 5, id: 0 };
pub const CFG_RST: Kind = Kind { class: 6, id: 4 };
pub const CFG_VALSET: Kind = Kind { class: 6, id: 0x8a };
pub const NAV_PVT: Kind = Kind { class: 1, id: 7 };
pub const NAV_SAT: Kind = Kind { class: 1, id: 0x35 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message<'a> {
    pub kind: Kind,
    pub payload: &'a [u8],
}

impl Message<'_> {
    /// The kind of message this acknowledges or refuses.
    pub fn answers(&self) -> Option<Kind> {
        match (self.kind, self.payload) {
            (ACK | NAK, &[class, id]) => Some(Kind { class, id }),
            _ => None,
        }
    }
}

/// A message's bytes. A payload past 64 KiB is cut short.
pub fn encode(kind: Kind, payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len()).unwrap_or(u16::MAX);
    let payload = &payload[..usize::from(len)];
    let mut bytes = Vec::with_capacity(HEADER + payload.len() + CHECKSUM);
    bytes.extend_from_slice(&SYNC);
    bytes.extend([kind.class, kind.id]);
    bytes.extend(len.to_le_bytes());
    bytes.extend(payload);
    let sum = checksum(&bytes[SYNC.len()..]);
    bytes.extend(sum);
    bytes
}

fn checksum(bytes: &[u8]) -> [u8; CHECKSUM] {
    bytes.iter().fold([0, 0], |[a, b], byte| {
        let a = a.wrapping_add(*byte);
        [a, b.wrapping_add(a)]
    })
}

/// Finds the messages in what arrives on a line.
#[derive(Debug)]
pub struct Deframer {
    bytes: Vec<u8>,
    /// How many bytes the last message took.
    taken: usize,
}

impl Default for Deframer {
    fn default() -> Self {
        Self {
            // Holds a maximum-length incomplete frame plus one full `MAX_PUSH`
            // read without reallocating.
            bytes: Vec::with_capacity(HEADER + MAX_PAYLOAD + CHECKSUM + MAX_PUSH),
            taken: 0,
        }
    }
}

impl Deframer {
    /// Takes what has arrived. If messages are left waiting for too long, it
    /// is dropped.
    pub fn push(&mut self, bytes: &[u8]) {
        if bytes.len() <= self.bytes.capacity() - self.bytes.len() {
            self.bytes.extend_from_slice(bytes);
        }
    }

    pub fn clear(&mut self) {
        self.bytes.clear();
        self.taken = 0;
    }

    /// The next whole message.
    pub fn next_message(&mut self) -> Option<Message<'_>> {
        self.drop_first(self.taken);
        self.taken = loop {
            match find(&self.bytes) {
                Found::Message(len) => break len,
                Found::Part => return None,
                Found::Junk(len) => self.drop_first(len),
            }
        };
        let whole = &self.bytes[..self.taken];
        Some(Message {
            kind: Kind {
                class: whole[2],
                id: whole[3],
            },
            payload: &whole[HEADER..self.taken - CHECKSUM],
        })
    }

    fn drop_first(&mut self, len: usize) {
        self.bytes.drain(..len);
        self.taken = 0;
    }
}

/// What some bytes begin with.
enum Found {
    /// A message this long.
    Message(usize),
    /// What may be the beginning of one.
    Part,
    /// This much that is not one.
    Junk(usize),
}

fn find(bytes: &[u8]) -> Found {
    let junk = bytes.iter().take_while(|byte| **byte != SYNC[0]).count();
    if junk > 0 {
        return Found::Junk(junk);
    }
    let Some(header) = bytes.first_chunk::<HEADER>() else {
        let synced = bytes.get(1).is_none_or(|byte| *byte == SYNC[1]);
        return if synced { Found::Part } else { Found::Junk(1) };
    };
    let payload = usize::from(u16::from_le_bytes([header[4], header[5]]));
    if header[1] != SYNC[1] || payload > MAX_PAYLOAD {
        return Found::Junk(1);
    }
    let body = HEADER + payload;
    let Some(sum) = bytes.get(body..body + CHECKSUM) else {
        return Found::Part;
    };
    if *sum != checksum(&bytes[SYNC.len()..body]) {
        return Found::Junk(1);
    }
    Found::Message(body + CHECKSUM)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(deframer: &mut Deframer) -> Vec<(Kind, Vec<u8>)> {
        let mut seen = Vec::new();
        while let Some(message) = deframer.next_message() {
            seen.push((message.kind, message.payload.to_vec()));
        }
        seen
    }

    fn deframe(bytes: &[u8]) -> Vec<(Kind, Vec<u8>)> {
        let mut deframer = Deframer::default();
        deframer.push(bytes);
        all(&mut deframer)
    }

    /// Polls `UBX-MON-VER`, as u-blox's own software writes it.
    #[test]
    fn test_a_known_message() {
        let poll = Kind {
            class: 0x0a,
            id: 0x04,
        };
        let bytes = [0xb5, 0x62, 0x0a, 0x04, 0x00, 0x00, 0x0e, 0x34];
        assert_eq!(encode(poll, &[]), bytes);
        assert_eq!(deframe(&bytes), [(poll, vec![])]);
    }

    #[test]
    fn test_messages_split_anywhere_are_whole() {
        let payload = [0xb5, 0x62, 1, 2, 3];
        let bytes = [encode(NAV_PVT, &payload), encode(ACK, &[6, 4])].concat();
        for split in 0..bytes.len() {
            let mut deframer = Deframer::default();
            deframer.push(&bytes[..split]);
            let mut seen = all(&mut deframer);
            deframer.push(&bytes[split..]);
            seen.extend(all(&mut deframer));
            assert_eq!(seen, [(NAV_PVT, payload.to_vec()), (ACK, vec![6, 4])]);
        }
    }

    #[test]
    fn test_other_lines_are_skipped() {
        let mut bytes = b"$GNRMC,,V*28\r\n\xb5\xb5".to_vec();
        bytes.extend(encode(ACK, &[6, 4]));
        assert_eq!(deframe(&bytes), [(ACK, vec![6, 4])]);
    }

    #[test]
    fn test_a_bad_checksum_loses_only_its_message() {
        let good = encode(ACK, &[6, 4]);
        for spoiled in 2..good.len() {
            let mut bad = good.clone();
            bad[spoiled] ^= 1;
            // Filler guarantees a corrupted length still terminates before `good`.
            let filler = vec![0; MAX_PAYLOAD + HEADER + CHECKSUM];
            let bytes = [bad, filler, good.clone()].concat();
            let seen = deframe(&bytes);
            assert_eq!(seen, [(ACK, vec![6, 4])], "spoiled byte {spoiled}");
        }
        let mut bad = good.clone();
        bad[7] ^= 1;
        assert_eq!(deframe(&[bad, good].concat()), [(ACK, vec![6, 4])]);
    }

    #[test]
    fn test_a_length_too_long_to_be_real_is_skipped() {
        let mut bytes = vec![0xb5, 0x62, 1, 7, 0xff, 0xff];
        bytes.extend(encode(ACK, &[6, 4]));
        assert_eq!(deframe(&bytes), [(ACK, vec![6, 4])]);
    }

    #[test]
    fn test_the_longest_message_fits() {
        let bytes = encode(NAV_SAT, &[7; MAX_PAYLOAD]);
        let mut deframer = Deframer::default();
        let capacity = deframer.bytes.capacity();
        for part in bytes.chunks(MAX_PUSH) {
            deframer.push(part);
        }
        assert_eq!(all(&mut deframer).len(), 1);
        assert_eq!(deframer.bytes.capacity(), capacity);
    }

    #[test]
    fn test_noise_does_not_stop_it() {
        let mut deframer = Deframer::default();
        let mut byte = 1u8;
        for _ in 0..1_000 {
            let noise = [(); 100].map(|()| {
                byte = byte.wrapping_mul(73).wrapping_add(29);
                byte
            });
            deframer.push(&noise);
            let _ = all(&mut deframer);
        }
        for _ in 0..500 {
            deframer.push(&encode(ACK, &[6, 4]));
            let _ = all(&mut deframer);
        }
        deframer.push(&encode(NAV_PVT, &[]));
        assert!(all(&mut deframer).contains(&(NAV_PVT, vec![])));
    }

    #[test]
    fn test_only_answers_answer() {
        let message = |kind, payload| Message { kind, payload };
        assert_eq!(message(ACK, &[6, 4]).answers(), Some(CFG_RST));
        assert_eq!(message(NAK, &[6, 0x8a]).answers(), Some(CFG_VALSET));
        assert_eq!(message(ACK, &[6]).answers(), None);
        assert_eq!(message(NAV_PVT, &[6, 4]).answers(), None);
    }
}
