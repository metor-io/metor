//! UBX binary protocol framing, checksums, and incremental deframing.

use std::fmt;

/// Maximum UBX payload length accepted by [`Deframer`] (fits multi-constellation
/// `NAV-SAT` with up to 170 satellites).
pub const MAX_PAYLOAD_LEN: usize = 2048;
/// Maximum byte chunk expected per serial read.
pub(crate) const MAX_PUSH_LEN: usize = 512;

const SYNC: [u8; 2] = [0xb5, 0x62];
/// Sync (2) + class (1) + id (1) + little-endian payload length (2).
const HEADER_LEN: usize = 6;
/// Fletcher-8 checksum length (CK_A, CK_B).
const CHECKSUM_LEN: usize = 2;

/// UBX message class and ID pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MessageId {
    /// UBX message class byte.
    pub class: u8,
    /// UBX message identifier byte.
    pub id: u8,
}

impl MessageId {
    /// `UBX-ACK-ACK` (0x05, 0x01): message acknowledged.
    pub const ACK_ACK: Self = Self::new(0x05, 0x01);
    /// `UBX-ACK-NAK` (0x05, 0x00): message rejected.
    pub const ACK_NAK: Self = Self::new(0x05, 0x00);
    /// `UBX-CFG-RST` (0x06, 0x04): receiver reset / cold start.
    pub const CFG_RST: Self = Self::new(0x06, 0x04);
    /// `UBX-CFG-VALSET` (0x06, 0x8a): set configuration key-value pairs.
    pub const CFG_VALSET: Self = Self::new(0x06, 0x8a);
    /// `UBX-NAV-PVT` (0x01, 0x07): navigation position, velocity, and time.
    pub const NAV_PVT: Self = Self::new(0x01, 0x07);
    /// `UBX-NAV-SAT` (0x01, 0x35): satellite tracking information.
    pub const NAV_SAT: Self = Self::new(0x01, 0x35);

    /// Creates a [`MessageId`] from its class and ID bytes.
    #[must_use]
    pub const fn new(class: u8, id: u8) -> Self {
        Self { class, id }
    }
}

impl fmt::Display for MessageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:02x}:0x{:02x}", self.class, self.id)
    }
}

/// Decoded `UBX-ACK-ACK` or `UBX-ACK-NAK` response identifying the target
/// message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Ack {
    /// The receiver accepted the message with this [`MessageId`].
    Ack(MessageId),
    /// The receiver refused the message with this [`MessageId`].
    Nak(MessageId),
}

impl Ack {
    /// Returns the [`MessageId`] that was acknowledged or refused.
    #[must_use]
    pub const fn target(self) -> MessageId {
        match self {
            Self::Ack(id) | Self::Nak(id) => id,
        }
    }
}

/// Error returned by [`Message::encode`] when a payload exceeds the UBX 16-bit
/// length field (`u16::MAX` bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("UBX payload length {len} exceeds maximum {max} bytes")]
pub struct PayloadTooLarge {
    /// Supplied payload length in bytes.
    pub len: usize,
    /// Maximum encodable payload length (`u16::MAX`).
    pub max: usize,
}

/// A borrowed UBX message (identifier and payload slice).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message<'a> {
    /// UBX message class and ID.
    pub id: MessageId,
    /// Raw payload bytes (excluding header and checksum).
    pub payload: &'a [u8],
}

impl<'a> Message<'a> {
    /// Creates a borrowed UBX [`Message`].
    #[must_use]
    pub const fn new(id: MessageId, payload: &'a [u8]) -> Self {
        Self { id, payload }
    }

    /// Parses this message as a `UBX-ACK-ACK` or `UBX-ACK-NAK`, if applicable.
    #[must_use]
    pub fn as_ack(&self) -> Option<Ack> {
        match (self.id, self.payload) {
            (MessageId::ACK_ACK, &[class, id]) => Some(Ack::Ack(MessageId::new(class, id))),
            (MessageId::ACK_NAK, &[class, id]) => Some(Ack::Nak(MessageId::new(class, id))),
            _ => None,
        }
    }

    /// Serializes this message with sync bytes, header, payload, and Fletcher-8
    /// checksum.
    ///
    /// # Errors
    ///
    /// Returns [`PayloadTooLarge`] if `self.payload.len() > u16::MAX`.
    pub fn encode(&self) -> Result<Vec<u8>, PayloadTooLarge> {
        let len = u16::try_from(self.payload.len()).map_err(|_| PayloadTooLarge {
            len: self.payload.len(),
            max: usize::from(u16::MAX),
        })?;
        let mut bytes = Vec::with_capacity(HEADER_LEN + self.payload.len() + CHECKSUM_LEN);
        bytes.extend_from_slice(&SYNC);
        bytes.extend([self.id.class, self.id.id]);
        bytes.extend(len.to_le_bytes());
        bytes.extend_from_slice(self.payload);
        bytes.extend(checksum(&bytes[SYNC.len()..]));
        Ok(bytes)
    }
}

fn checksum(bytes: &[u8]) -> [u8; CHECKSUM_LEN] {
    bytes.iter().fold([0u8, 0u8], |[a, b], &byte| {
        let a = a.wrapping_add(byte);
        [a, b.wrapping_add(a)]
    })
}

/// Error returned by [`Deframer::push`] when the internal buffer lacks space
/// for the incoming slice without reallocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("UBX deframer buffer full")]
pub struct BufferFull;

/// Incremental UBX frame extractor for an arbitrary byte stream.
#[derive(Clone, Debug)]
pub struct Deframer {
    bytes: Vec<u8>,
    /// Number of bytes occupied by the most recently yielded message.
    consumed: usize,
}

impl Default for Deframer {
    fn default() -> Self {
        Self::new()
    }
}

impl Deframer {
    /// Creates an empty [`Deframer`] pre-allocated to hold a maximum-length
    /// incomplete frame plus one full serial read without reallocating.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: Vec::with_capacity(HEADER_LEN + MAX_PAYLOAD_LEN + CHECKSUM_LEN + MAX_PUSH_LEN),
            consumed: 0,
        }
    }

    /// Appends newly arrived bytes to the internal buffer.
    ///
    /// # Errors
    ///
    /// Returns [`BufferFull`] (leaving the buffer unchanged) if `bytes` does
    /// not fit in the pre-allocated capacity even after compacting previously
    /// yielded frames.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), BufferFull> {
        if self.consumed > 0 {
            self.drop_first(self.consumed);
        }
        if bytes.len() > self.bytes.capacity() - self.bytes.len() {
            return Err(BufferFull);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    /// Discards all buffered bytes.
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.consumed = 0;
    }

    /// Returns the next complete, checksum-verified UBX message in the buffer.
    pub fn next_message(&mut self) -> Option<Message<'_>> {
        if self.consumed > 0 {
            self.drop_first(self.consumed);
        }
        self.consumed = loop {
            match scan_frame(&self.bytes) {
                ScanStatus::Complete(len) => break len,
                ScanStatus::Incomplete => return None,
                ScanStatus::Discard(len) => self.drop_first(len),
            }
        };
        let whole = &self.bytes[..self.consumed];
        Some(Message {
            id: MessageId::new(whole[2], whole[3]),
            payload: &whole[HEADER_LEN..self.consumed - CHECKSUM_LEN],
        })
    }

    fn drop_first(&mut self, len: usize) {
        self.bytes.drain(..len);
        self.consumed = 0;
    }
}

/// Result of inspecting the prefix of a byte buffer for a UBX frame.
enum ScanStatus {
    /// A valid UBX frame of this total length (header + payload + checksum).
    Complete(usize),
    /// Prefix may form a valid frame once more bytes arrive.
    Incomplete,
    /// Leading bytes cannot start a valid frame and should be discarded.
    Discard(usize),
}

fn scan_frame(bytes: &[u8]) -> ScanStatus {
    let junk = bytes
        .iter()
        .position(|&byte| byte == SYNC[0])
        .unwrap_or(bytes.len());
    if junk > 0 {
        return ScanStatus::Discard(junk);
    }
    let Some(header) = bytes.first_chunk::<HEADER_LEN>() else {
        let synced = bytes.get(1).is_none_or(|&byte| byte == SYNC[1]);
        return if synced {
            ScanStatus::Incomplete
        } else {
            ScanStatus::Discard(1)
        };
    };
    let payload_len = usize::from(u16::from_le_bytes([header[4], header[5]]));
    if header[1] != SYNC[1] || payload_len > MAX_PAYLOAD_LEN {
        return ScanStatus::Discard(1);
    }
    let body_end = HEADER_LEN + payload_len;
    let Some(sum) = bytes.get(body_end..body_end + CHECKSUM_LEN) else {
        return ScanStatus::Incomplete;
    };
    if *sum != checksum(&bytes[SYNC.len()..body_end]) {
        return ScanStatus::Discard(1);
    }
    ScanStatus::Complete(body_end + CHECKSUM_LEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_ok(id: MessageId, payload: &[u8]) -> Vec<u8> {
        Message::new(id, payload).encode().unwrap()
    }

    fn drain_all(deframer: &mut Deframer) -> Vec<(MessageId, Vec<u8>)> {
        let mut seen = Vec::new();
        while let Some(message) = deframer.next_message() {
            seen.push((message.id, message.payload.to_vec()));
        }
        seen
    }

    fn deframe(bytes: &[u8]) -> Vec<(MessageId, Vec<u8>)> {
        let mut deframer = Deframer::new();
        deframer.push(bytes).unwrap();
        drain_all(&mut deframer)
    }

    /// Polls `UBX-MON-VER`, as u-blox's own software writes it.
    #[test]
    fn test_a_known_message() {
        let poll = MessageId::new(0x0a, 0x04);
        let bytes = [0xb5, 0x62, 0x0a, 0x04, 0x00, 0x00, 0x0e, 0x34];
        assert_eq!(encode_ok(poll, &[]), bytes);
        assert_eq!(deframe(&bytes), [(poll, vec![])]);
    }

    #[test]
    fn test_oversized_payload_encode_is_rejected() {
        let huge = vec![0u8; usize::from(u16::MAX) + 1];
        assert_eq!(
            Message::new(MessageId::NAV_SAT, &huge).encode(),
            Err(PayloadTooLarge {
                len: huge.len(),
                max: usize::from(u16::MAX),
            })
        );
    }

    #[test]
    fn test_messages_split_anywhere_are_whole() {
        let payload = [0xb5, 0x62, 1, 2, 3];
        let bytes = [
            encode_ok(MessageId::NAV_PVT, &payload),
            encode_ok(MessageId::ACK_ACK, &[6, 4]),
        ]
        .concat();
        for split in 0..bytes.len() {
            let mut deframer = Deframer::new();
            deframer.push(&bytes[..split]).unwrap();
            let mut seen = drain_all(&mut deframer);
            deframer.push(&bytes[split..]).unwrap();
            seen.extend(drain_all(&mut deframer));
            assert_eq!(
                seen,
                [
                    (MessageId::NAV_PVT, payload.to_vec()),
                    (MessageId::ACK_ACK, vec![6, 4])
                ]
            );
        }
    }

    #[test]
    fn test_other_lines_are_skipped() {
        let mut bytes = b"$GNRMC,,V*28\r\n\xb5\xb5".to_vec();
        bytes.extend(encode_ok(MessageId::ACK_ACK, &[6, 4]));
        assert_eq!(deframe(&bytes), [(MessageId::ACK_ACK, vec![6, 4])]);
    }

    #[test]
    fn test_a_bad_checksum_loses_only_its_message() {
        let good = encode_ok(MessageId::ACK_ACK, &[6, 4]);
        for spoiled in 2..good.len() {
            let mut bad = good.clone();
            bad[spoiled] ^= 1;
            // Filler guarantees a corrupted length still terminates before `good`.
            let filler = vec![0; MAX_PAYLOAD_LEN + HEADER_LEN + CHECKSUM_LEN];
            let bytes = [bad, filler, good.clone()].concat();
            let seen = deframe(&bytes);
            assert_eq!(
                seen,
                [(MessageId::ACK_ACK, vec![6, 4])],
                "spoiled byte {spoiled}"
            );
        }
        let mut bad = good.clone();
        bad[7] ^= 1;
        assert_eq!(
            deframe(&[bad, good].concat()),
            [(MessageId::ACK_ACK, vec![6, 4])]
        );
    }

    #[test]
    fn test_a_length_too_long_to_be_real_is_skipped() {
        let mut bytes = vec![0xb5, 0x62, 1, 7, 0xff, 0xff];
        bytes.extend(encode_ok(MessageId::ACK_ACK, &[6, 4]));
        assert_eq!(deframe(&bytes), [(MessageId::ACK_ACK, vec![6, 4])]);
    }

    #[test]
    fn test_the_longest_message_fits() {
        let bytes = encode_ok(MessageId::NAV_SAT, &[7; MAX_PAYLOAD_LEN]);
        let mut deframer = Deframer::new();
        let capacity = deframer.bytes.capacity();
        for part in bytes.chunks(MAX_PUSH_LEN) {
            deframer.push(part).unwrap();
        }
        assert_eq!(drain_all(&mut deframer).len(), 1);
        assert_eq!(deframer.bytes.capacity(), capacity);
    }

    #[test]
    fn test_push_compacts_previously_consumed_frame() {
        let frame = encode_ok(MessageId::NAV_SAT, &[1; MAX_PAYLOAD_LEN]);
        let mut deframer = Deframer::new();
        deframer.push(&frame).unwrap();
        assert!(deframer.next_message().is_some());
        // Pushing another full-size frame succeeds without needing an extra
        // `next_message()` call to drain `consumed`.
        deframer.push(&frame).unwrap();
        assert!(deframer.next_message().is_some());
    }

    #[test]
    fn test_push_returns_err_when_buffer_is_full() {
        let mut deframer = Deframer::new();
        let oversized = vec![0u8; deframer.bytes.capacity() + 1];
        assert_eq!(deframer.push(&oversized), Err(BufferFull));
    }

    #[test]
    fn test_noise_does_not_stop_it() {
        let mut deframer = Deframer::new();
        let mut byte = 1u8;
        for _ in 0..1_000 {
            let noise = [(); 100].map(|()| {
                byte = byte.wrapping_mul(73).wrapping_add(29);
                byte
            });
            let _ = deframer.push(&noise);
            let _ = drain_all(&mut deframer);
        }
        for _ in 0..500 {
            deframer
                .push(&encode_ok(MessageId::ACK_ACK, &[6, 4]))
                .unwrap();
            let _ = drain_all(&mut deframer);
        }
        deframer.push(&encode_ok(MessageId::NAV_PVT, &[])).unwrap();
        assert!(drain_all(&mut deframer).contains(&(MessageId::NAV_PVT, vec![])));
    }

    #[test]
    fn test_only_acks_decode_as_ack() {
        assert_eq!(
            Message::new(MessageId::ACK_ACK, &[6, 4]).as_ack(),
            Some(Ack::Ack(MessageId::CFG_RST))
        );
        assert_eq!(
            Message::new(MessageId::ACK_NAK, &[6, 0x8a]).as_ack(),
            Some(Ack::Nak(MessageId::CFG_VALSET))
        );
        assert_eq!(Message::new(MessageId::ACK_ACK, &[6]).as_ack(), None);
        assert_eq!(Message::new(MessageId::NAV_PVT, &[6, 4]).as_ack(), None);
    }
}
