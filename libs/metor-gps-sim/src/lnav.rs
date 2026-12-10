//! The LNAV message, from IS-GPS-200 section 20.3.

use crate::broadcast::{Klobuchar, UtcParams};
use crate::consts::GPS_PI;
use crate::{Ephemeris, Epoch};

/// Words in a subframe.
pub const WORDS: usize = 10;
/// Bits in a word.
pub const WORD_BITS: usize = 30;
/// Bits in a subframe, each 20 ms long.
pub const SUBFRAME_BITS: usize = WORDS * WORD_BITS;
/// Subframes in a frame.
pub const SUBFRAMES: u32 = 5;
/// Subframes in a week, each 6 s long.
pub const SUBFRAMES_PER_WEEK: u32 = 100_800;

/// Frames in which every page is sent once.
const PAGES: u8 = 25;
/// The page that carries the ionosphere and UTC terms, counted from zero.
const IONO_PAGE: u32 = 17;
/// The first word's preamble, and the rest of it, which is left zero.
const TELEMETRY: u32 = 0x8B_0000;
/// The last leap second, at the end of 2016: its week and day.
const LEAP_WEEK: u32 = 1929;
const LEAP_DAY: u32 = 7;

/// Ten words as transmitted, each in the low 30 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subframe([u32; WORDS]);

impl Subframe {
    /// The bit sent in the given 20 ms of the subframe.
    pub fn bit(&self, index: usize) -> u8 {
        let word = self.0[index / WORD_BITS];
        (word >> (WORD_BITS - 1 - index % WORD_BITS) & 1) as u8
    }
}

/// How many frames pass from one ionosphere page to the next. A frame is 30 s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IonoPageInterval(u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the ionosphere page can come every 1 to {PAGES} frames, not every {0}")]
pub struct InvalidInterval(pub u8);

impl IonoPageInterval {
    /// Every frame, so a receiver soon has it.
    pub const EVERY_FRAME: Self = Self(1);
    /// As real satellites send it.
    pub const NOMINAL: Self = Self(PAGES);

    pub fn new(frames: u8) -> Result<Self, InvalidInterval> {
        match frames {
            1..=PAGES => Ok(Self(frames)),
            _ => Err(InvalidInterval(frames)),
        }
    }

    /// Whether a frame, counted from the week's start, carries the page.
    fn falls_in(self, frame: u32) -> bool {
        let every = u32::from(self.0);
        frame % every == IONO_PAGE % every
    }
}

impl Default for IonoPageInterval {
    fn default() -> Self {
        Self::EVERY_FRAME
    }
}

/// What one satellite sends.
#[derive(Clone, Debug)]
pub struct NavMessage {
    pub ephemeris: Ephemeris,
    pub klobuchar: Klobuchar,
    pub utc: UtcParams,
    pub iono_page: IonoPageInterval,
}

impl NavMessage {
    /// The subframe that starts `index` subframes into `week`.
    pub fn subframe(&self, week: u32, index: u32) -> Subframe {
        let id = index % SUBFRAMES + 1;
        let body = match id {
            1 => clock_page(&self.ephemeris, week),
            2 => orbit_page_1(&self.ephemeris),
            3 => orbit_page_2(&self.ephemeris),
            4 if self.iono_page.falls_in(index / SUBFRAMES) => {
                iono_page(&self.klobuchar, &self.utc)
            }
            _ => filler_page(),
        };
        encode(handover(index, id), &body)
    }
}

/// The second word: the next subframe's time, and this one's number.
fn handover(index: u32, id: u32) -> u32 {
    let next = (index + 1) % SUBFRAMES_PER_WEEK;
    next << 7 | id << 2
}

fn clock_page(eph: &Ephemeris, week: u32) -> Body {
    let iodc = u64::from(eph.iodc);
    let mut body = Body::default();
    body.unsigned(week % 1024, 10);
    // P code on L2.
    body.unsigned(1u8, 2);
    body.unsigned(accuracy_index(eph.accuracy), 4);
    body.unsigned(eph.health, 6);
    body.unsigned(iodc >> 8, 2);
    body.skip(24 * 3 + 16);
    body.scaled(eph.tgd, -31, 8);
    body.unsigned(iodc & 0xFF, 8);
    body.unsigned(sixteenths(eph.toc), 16);
    let [bias, drift, drift_rate] = eph.clock;
    body.scaled(drift_rate, -55, 8);
    body.scaled(drift, -43, 16);
    body.scaled(bias, -31, 22);
    body
}

fn orbit_page_1(eph: &Ephemeris) -> Body {
    let mut body = Body::default();
    body.unsigned(eph.iode, 8);
    body.scaled(eph.crs, -5, 16);
    body.angle(eph.delta_n, -43, 16);
    body.angle(eph.m0, -31, 32);
    body.scaled(eph.cuc, -29, 16);
    body.scaled_unsigned(eph.eccentricity, -33, 32);
    body.scaled(eph.cus, -29, 16);
    body.scaled_unsigned(eph.sqrt_a, -19, 32);
    body.unsigned(sixteenths(eph.toe), 16);
    body
}

fn orbit_page_2(eph: &Ephemeris) -> Body {
    let mut body = Body::default();
    body.scaled(eph.cic, -29, 16);
    body.angle(eph.omega0, -31, 32);
    body.scaled(eph.cis, -29, 16);
    body.angle(eph.i0, -31, 32);
    body.scaled(eph.crc, -5, 16);
    body.angle(eph.perigee, -31, 32);
    body.angle(eph.omega_dot, -43, 24);
    body.unsigned(eph.iode, 8);
    body.angle(eph.i_dot, -43, 14);
    body
}

fn iono_page(klobuchar: &Klobuchar, utc: &UtcParams) -> Body {
    let mut body = Body::default();
    body.page_id(56);
    for (term, exponent) in klobuchar.alpha.into_iter().zip([-30, -27, -24, -24]) {
        body.scaled(term, exponent, 8);
    }
    for (term, exponent) in klobuchar.beta.into_iter().zip([11, 14, 16, 16]) {
        body.scaled(term, exponent, 8);
    }
    body.scaled(utc.a1, -50, 24);
    body.scaled(utc.a0, -30, 32);
    body.unsigned(utc.tot >> 12, 8);
    body.unsigned(utc.week % 256, 8);
    body.signed(i64::from(utc.leap_seconds), 8);
    body.unsigned(LEAP_WEEK % 256, 8);
    body.unsigned(LEAP_DAY, 8);
    body.signed(i64::from(utc.leap_seconds), 8);
    body
}

/// A page about no satellite, which receivers skip.
fn filler_page() -> Body {
    let mut body = Body::default();
    body.page_id(0);
    while body.len < Body::BITS {
        body.unsigned(0b10u8, 2);
    }
    body
}

/// The 4-bit code for an expected accuracy (m).
fn accuracy_index(accuracy: f64) -> u8 {
    const LIMITS: [f64; 15] = [
        2.4, 3.4, 4.85, 6.85, 9.65, 13.65, 24.0, 48.0, 96.0, 192.0, 384.0, 768.0, 1536.0, 3072.0,
        6144.0,
    ];
    LIMITS.iter().take_while(|&&limit| accuracy > limit).count() as u8
}

/// The time of week of a reference time, in units of 16 s.
fn sixteenths(t: Epoch) -> u64 {
    t.to_time_of_week().1 / 16_000_000_000
}

/// The data bits of words 3 to 10, filled in order.
#[derive(Default)]
struct Body {
    words: [u32; WORDS - 2],
    len: usize,
}

impl Body {
    const WORD: usize = 24;
    const BITS: usize = Self::WORD * (WORDS - 2);

    fn unsigned(&mut self, value: impl Into<u64>, bits: usize) {
        let value = value.into();
        for shift in (0..bits).rev() {
            let bit = (value >> shift & 1) as u32;
            let place = Self::WORD - 1 - self.len % Self::WORD;
            self.words[self.len / Self::WORD] |= bit << place;
            self.len += 1;
        }
    }

    /// A two's complement value, limited to what the bits can hold.
    fn signed(&mut self, value: i64, bits: usize) {
        let limit = 1i64 << (bits - 1);
        self.unsigned(value.clamp(-limit, limit - 1) as u64, bits);
    }

    /// A value in units of two to the `exponent`.
    fn scaled(&mut self, value: f64, exponent: i32, bits: usize) {
        self.signed((value / f64::powi(2.0, exponent)).round() as i64, bits);
    }

    fn scaled_unsigned(&mut self, value: f64, exponent: i32, bits: usize) {
        self.unsigned((value / f64::powi(2.0, exponent)).round() as u64, bits);
    }

    /// An angle in radians, sent in semicircles.
    fn angle(&mut self, value: f64, exponent: i32, bits: usize) {
        self.scaled(value / GPS_PI, exponent, bits);
    }

    /// The header of a page in subframe 4 or 5.
    fn page_id(&mut self, id: u8) {
        self.unsigned(1u8, 2);
        self.unsigned(id, 6);
    }

    fn skip(&mut self, bits: usize) {
        self.len += bits;
    }
}

fn encode(handover: u32, body: &Body) -> Subframe {
    let mut words = [0; WORDS];
    let mut previous = 0;
    for (i, word) in words.iter_mut().enumerate() {
        *word = match i {
            0 => with_parity(TELEMETRY, previous),
            1 => with_even_tail(handover, previous),
            9 => with_even_tail(body.words[7], previous),
            _ => with_parity(body.words[i - 2], previous),
        };
        previous = *word;
    }
    Subframe(words)
}

/// Each parity bit: whether it takes the previous word's bit 30 rather than
/// 29, and the data bits it covers.
const PARITY: [(bool, u32); 6] = [
    (
        false,
        data_bits(&[1, 2, 3, 5, 6, 10, 11, 12, 13, 14, 17, 18, 20, 23]),
    ),
    (
        true,
        data_bits(&[2, 3, 4, 6, 7, 11, 12, 13, 14, 15, 18, 19, 21, 24]),
    ),
    (
        false,
        data_bits(&[1, 3, 4, 5, 7, 8, 12, 13, 14, 15, 16, 19, 20, 22]),
    ),
    (
        true,
        data_bits(&[2, 4, 5, 6, 8, 9, 13, 14, 15, 16, 17, 20, 21, 23]),
    ),
    (
        true,
        data_bits(&[1, 3, 5, 6, 7, 9, 10, 14, 15, 16, 17, 18, 21, 22, 24]),
    ),
    (
        false,
        data_bits(&[3, 5, 6, 8, 9, 10, 11, 13, 15, 19, 22, 23, 24]),
    ),
];

/// The mask of data bits numbered from 1, the first sent.
const fn data_bits(bits: &[u32]) -> u32 {
    let mut mask = 0;
    let mut i = 0;
    while i < bits.len() {
        mask |= 1 << (24 - bits[i]);
        i += 1;
    }
    mask
}

/// The word that sends 24 data bits after `previous`.
fn with_parity(data: u32, previous: u32) -> u32 {
    let (bit_29, bit_30) = (previous >> 1 & 1, previous & 1);
    let parity = PARITY.iter().fold(0, |parity, &(takes_30, covered)| {
        let carried = if takes_30 { bit_30 } else { bit_29 };
        parity << 1 | (carried ^ (data & covered).count_ones() & 1)
    });
    let sent = if bit_30 == 1 { data ^ 0xFF_FFFF } else { data };
    sent << 6 | parity
}

/// Like [`with_parity`], with the last two data bits chosen so that the word
/// ends in two zeros.
fn with_even_tail(data: u32, previous: u32) -> u32 {
    // PANIC Safety: the two bits set the two parity bits independently.
    (0..4)
        .map(|tail| with_parity(data | tail, previous))
        .find(|word| word & 0b11 == 0)
        .expect("a tail that ends the word in zeros")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reference;

    fn message(prn: usize) -> NavMessage {
        let broadcast = reference::broadcast();
        NavMessage {
            ephemeris: broadcast.ephemerides[prn - 1].clone(),
            klobuchar: broadcast.klobuchar,
            utc: broadcast.utc,
            iono_page: IonoPageInterval::EVERY_FRAME,
        }
    }

    /// A subframe's data bits as a receiver recovers them, with each word's
    /// parity checked by RTKLIB's masks.
    fn decode(words: &[u32; WORDS]) -> [u32; WORDS] {
        const MASKS: [u32; 6] = [
            0xBB1F3480, 0x5D8F9A40, 0xAEC7CD00, 0x5763E680, 0x6BB1F340, 0x8B7A89C0,
        ];
        let mut previous = 0;
        words.map(|word| {
            let mut whole = (previous & 0b11) << 30 | word;
            previous = word;
            if whole & 0x4000_0000 != 0 {
                whole ^= 0x3FFF_FFC0;
            }
            let parity = MASKS
                .iter()
                .fold(0, |p, mask| p << 1 | (whole & mask).count_ones() & 1);
            assert_eq!(parity, word & 0x3F, "{word:08x}");
            whole >> 6 & 0xFF_FFFF
        })
    }

    /// Reads a decoded subframe's fields in order, from word 3.
    struct Fields {
        words: [u32; WORDS],
        at: usize,
    }

    impl Fields {
        fn of(subframe: Subframe) -> Self {
            Self {
                words: decode(&subframe.0),
                at: 48,
            }
        }

        fn unsigned(&mut self, bits: usize) -> u64 {
            (0..bits).fold(0, |value, _| {
                let bit = self.words[self.at / 24] >> (23 - self.at % 24) & 1;
                self.at += 1;
                value << 1 | u64::from(bit)
            })
        }

        fn signed(&mut self, bits: usize) -> i64 {
            let shift = 64 - bits;
            (self.unsigned(bits) << shift) as i64 >> shift
        }

        /// Asserts that a field holds `value` as nearly as it can.
        fn check(&mut self, value: f64, exponent: i32, bits: usize) {
            let found = self.signed(bits) as f64;
            let lsb = 2f64.powi(exponent);
            assert!((found - value / lsb).abs() <= 0.5, "{found} for {value}");
        }

        fn check_unsigned(&mut self, value: f64, exponent: i32, bits: usize) {
            let found = self.unsigned(bits) as f64;
            let lsb = 2f64.powi(exponent);
            assert!((found - value / lsb).abs() <= 0.5, "{found} for {value}");
        }

        fn check_angle(&mut self, value: f64, exponent: i32, bits: usize) {
            self.check(value / GPS_PI, exponent, bits);
        }
    }

    #[test]
    fn test_parity_holds_everywhere() {
        for prn in 1..=32 {
            let message = message(prn);
            for index in (0..10).chain(100_790..SUBFRAMES_PER_WEEK) {
                let subframe = message.subframe(2190, index);
                let data = decode(&subframe.0);
                assert_eq!(data[0] >> 16, 0x8B);
                assert_eq!(subframe.0[1] & 0b11, 0);
                assert_eq!(subframe.0[9] & 0b11, 0);
            }
        }
    }

    #[test]
    fn test_clock_survives_the_message() {
        for prn in 1..=32 {
            let message = message(prn);
            let eph = &message.ephemeris;
            let mut fields = Fields::of(message.subframe(2190, 0));
            assert_eq!(fields.unsigned(10), 2190 - 2048);
            fields.unsigned(6);
            assert_eq!(fields.unsigned(6), u64::from(eph.health));
            let iodc = fields.unsigned(2) << 8;
            fields.at += 88;
            fields.check(eph.tgd, -31, 8);
            assert_eq!(iodc | fields.unsigned(8), u64::from(eph.iodc));
            assert_eq!(fields.unsigned(16) * 16, 518_400);
            fields.check(eph.clock[2], -55, 8);
            fields.check(eph.clock[1], -43, 16);
            fields.check(eph.clock[0], -31, 22);
        }
    }

    #[test]
    fn test_orbit_survives_the_message() {
        for prn in 1..=32 {
            let message = message(prn);
            let eph = &message.ephemeris;
            let mut fields = Fields::of(message.subframe(2190, 1));
            assert_eq!(fields.unsigned(8), u64::from(eph.iode));
            fields.check(eph.crs, -5, 16);
            fields.check_angle(eph.delta_n, -43, 16);
            fields.check_angle(eph.m0, -31, 32);
            fields.check(eph.cuc, -29, 16);
            fields.check_unsigned(eph.eccentricity, -33, 32);
            fields.check(eph.cus, -29, 16);
            fields.check_unsigned(eph.sqrt_a, -19, 32);
            assert_eq!(fields.unsigned(16) * 16, 518_400);

            let mut fields = Fields::of(message.subframe(2190, 2));
            fields.check(eph.cic, -29, 16);
            fields.check_angle(eph.omega0, -31, 32);
            fields.check(eph.cis, -29, 16);
            fields.check_angle(eph.i0, -31, 32);
            fields.check(eph.crc, -5, 16);
            fields.check_angle(eph.perigee, -31, 32);
            fields.check_angle(eph.omega_dot, -43, 24);
            assert_eq!(fields.unsigned(8), u64::from(eph.iode));
            fields.check_angle(eph.i_dot, -43, 14);
        }
    }

    #[test]
    fn test_words_match_gps_sdr_sim() {
        let reference = reference::load();
        let (week, nanos) = reference.time.to_time_of_week();
        let start = (nanos / 6_000_000_000) as u32;
        assert!(reference.words.len() > 100);
        for theirs in &reference.words {
            let prn = usize::from(theirs.prn.get());
            let ours = message(prn).subframe(week, start + theirs.subframe - 1);
            let (ours, theirs_data) = (decode(&ours.0), decode(&theirs.words));
            for (i, (ours, theirs_word)) in ours.into_iter().zip(theirs_data).enumerate() {
                let ignored = match (theirs.subframe, i) {
                    // gps-sdr-sim always sends the best accuracy.
                    (1, 2) => 0xF << 8,
                    // The solved bits follow from the words before.
                    (_, 9) => 0b11,
                    _ => 0,
                };
                assert_eq!(
                    ours & !ignored,
                    theirs_word & !ignored,
                    "PRN {prn} word {i}"
                );
            }
        }
    }

    #[test]
    fn test_time_of_week_wraps() {
        let time = |index| decode(&message(1).subframe(2190, index).0)[1] >> 7;
        assert_eq!(time(0), 1);
        assert_eq!(time(SUBFRAMES_PER_WEEK - 2), SUBFRAMES_PER_WEEK - 1);
        assert_eq!(time(SUBFRAMES_PER_WEEK - 1), 0);
    }

    #[test]
    fn test_subframe_numbers_cycle() {
        let id = |index| decode(&message(1).subframe(2190, index).0)[1] >> 2 & 7;
        assert_eq!([0, 1, 2, 3, 4, 5].map(id), [1, 2, 3, 4, 5, 1]);
    }

    #[test]
    fn test_iono_page_falls_where_its_interval_puts_it() {
        let frames_with_page = |every| {
            let mut message = message(1);
            message.iono_page = IonoPageInterval::new(every).unwrap();
            let is_iono = |frame: &u32| {
                let subframe = message.subframe(2190, frame * SUBFRAMES + 3);
                Fields::of(subframe).unsigned(8) == 0b01 << 6 | 56
            };
            (0..50).filter(is_iono).collect::<Vec<_>>()
        };
        assert_eq!(frames_with_page(1), (0..50).collect::<Vec<_>>());
        assert_eq!(frames_with_page(2), (1..50).step_by(2).collect::<Vec<_>>());
        assert_eq!(frames_with_page(25), [17, 42]);
        assert_eq!(IonoPageInterval::new(0), Err(InvalidInterval(0)));
        assert_eq!(IonoPageInterval::new(26), Err(InvalidInterval(26)));
    }

    #[test]
    fn test_accuracy_codes() {
        assert_eq!(accuracy_index(2.0), 0);
        assert_eq!(accuracy_index(2.8), 1);
        assert_eq!(accuracy_index(4096.0), 14);
        assert_eq!(accuracy_index(1e9), 15);
    }

    #[test]
    fn test_values_too_large_for_their_field_saturate() {
        let mut body = Body::default();
        body.signed(1000, 8);
        body.signed(-1000, 8);
        assert_eq!(body.words[0] >> 8, 0x7F80);
    }

    #[test]
    fn test_bits_come_first_to_last() {
        let subframe = message(1).subframe(2190, 0);
        let preamble = (0..8).fold(0, |p, i| p << 1 | subframe.bit(i));
        assert_eq!(preamble, 0x8B);
        assert_eq!(subframe.bit(SUBFRAME_BITS - 1), 0);
    }
}
