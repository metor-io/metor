//! RINEX 2 and 3 navigation files. Only GPS records are read.

use std::ops::Range;

use hifitime::{Epoch, TimeScale};

use crate::broadcast::{Klobuchar, UtcParams};
use crate::{Broadcast, Ephemeris, Prn};

/// Lines in a GPS record.
const RECORD_LINES: usize = 8;
/// Width of a record's number.
const NUMBER: usize = 19;

/// Why a file could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RinexError {
    #[error("the file has no end of header")]
    NoEndOfHeader,
    #[error("the header has no {0}")]
    MissingHeader(&'static str),
    #[error("RINEX version `{0}` is not a 2 or 3 navigation file")]
    Version(String),
    #[error("line {line}: the record has {found} lines of {RECORD_LINES}")]
    Truncated { line: usize, found: usize },
    #[error("line {line}: `{text}` is not a valid {what}")]
    Invalid {
        line: usize,
        what: &'static str,
        text: String,
    },
}

impl Broadcast {
    /// Reads a navigation file's GPS records.
    pub fn from_rinex(text: &str) -> Result<Self, RinexError> {
        let lines: Vec<Line> = text
            .lines()
            .enumerate()
            .map(Line::new)
            .filter(|line| !line.text.trim().is_empty())
            .collect();
        let end = lines
            .iter()
            .position(|line| line.label() == "END OF HEADER")
            .ok_or(RinexError::NoEndOfHeader)?;
        let (header, body) = lines.split_at(end);
        let layout = Layout::of(header)?;
        Ok(Self {
            klobuchar: klobuchar(header, layout)?,
            utc: utc(header, layout)?,
            ephemerides: body[1..]
                .chunk_by(|_, next| next.is_blank(0..3))
                .filter(|record| layout.is_gps(&record[0]))
                .map(|record| ephemeris(record, layout))
                .collect::<Result<_, _>>()?,
        })
    }
}

/// A header line's label, and the text it starts with.
type HeaderKey = (&'static str, &'static str);

/// The columns of one RINEX version.
struct Layout {
    version: u8,
    alpha: HeaderKey,
    beta: HeaderKey,
    /// Where the ionosphere terms start.
    iono: usize,
    utc: HeaderKey,
    /// A0, A1, reference time, and reference week.
    utc_terms: [Range<usize>; 4],
    prn: Range<usize>,
    /// Year, month, day, hour, minute, and second.
    date: [Range<usize>; 6],
    /// Where the first line's numbers start.
    clock: usize,
    /// Where the other lines' numbers start.
    orbit: usize,
}

static V2: Layout = Layout {
    version: 2,
    alpha: ("ION ALPHA", ""),
    beta: ("ION BETA", ""),
    iono: 2,
    utc: ("DELTA-UTC", ""),
    utc_terms: [3..22, 22..41, 41..50, 50..59],
    prn: 0..2,
    date: [3..5, 6..8, 9..11, 12..14, 15..17, 17..22],
    clock: 22,
    orbit: 3,
};

static V3: Layout = Layout {
    version: 3,
    alpha: ("IONOSPHERIC CORR", "GPSA"),
    beta: ("IONOSPHERIC CORR", "GPSB"),
    iono: 5,
    utc: ("TIME SYSTEM CORR", "GPUT"),
    utc_terms: [5..22, 22..38, 38..45, 45..50],
    prn: 1..3,
    date: [4..8, 9..11, 12..14, 15..17, 18..20, 21..23],
    clock: 23,
    orbit: 4,
};

impl Layout {
    fn of(header: &[Line]) -> Result<&'static Self, RinexError> {
        let line = find(header, ("RINEX VERSION", ""))?;
        match (line.number(0..9, "version")? as u8, line.slice(20..21)) {
            (2, "N") => Ok(&V2),
            (3, "N") => Ok(&V3),
            _ => Err(RinexError::Version(line.slice(0..21).trim().into())),
        }
    }

    /// The columns of a record's number.
    fn columns(&self, row: usize, column: usize) -> Range<usize> {
        let first = if row == 0 { self.clock } else { self.orbit };
        let start = first + NUMBER * column;
        start..start + NUMBER
    }

    /// Whether a record is a GPS satellite's. Version 2 files hold no others.
    fn is_gps(&self, first: &Line) -> bool {
        self.version == 2 || first.slice(0..1) == "G"
    }

    fn year(&self, year: i32) -> i32 {
        match (self.version, year) {
            (2, 0..80) => year + 2000,
            (2, _) => year + 1900,
            _ => year,
        }
    }
}

/// A line and its number in the file.
struct Line<'a> {
    number: usize,
    text: &'a str,
}

impl<'a> Line<'a> {
    fn new((index, text): (usize, &'a str)) -> Self {
        Self {
            number: index + 1,
            text,
        }
    }

    /// The given columns, or as many as the line has.
    fn slice(&self, columns: Range<usize>) -> &'a str {
        let end = columns.end.min(self.text.len());
        self.text.get(columns.start..end).unwrap_or("")
    }

    fn label(&self) -> &'a str {
        self.slice(60..80).trim()
    }

    fn is_blank(&self, columns: Range<usize>) -> bool {
        self.slice(columns).trim().is_empty()
    }

    fn number(&self, columns: Range<usize>, what: &'static str) -> Result<f64, RinexError> {
        let text = self.slice(columns).trim();
        let number = text.replace(['D', 'd'], "e").parse().ok();
        number
            .filter(|n: &f64| n.is_finite())
            .ok_or_else(|| self.invalid(what, text))
    }

    fn invalid(&self, what: &'static str, text: &str) -> RinexError {
        RinexError::Invalid {
            line: self.number,
            what,
            text: text.into(),
        }
    }
}

/// The header line that `key` names.
fn find<'a, 'b>(header: &'b [Line<'a>], key: HeaderKey) -> Result<&'b Line<'a>, RinexError> {
    let (label, start) = key;
    header
        .iter()
        .find(|line| line.label().starts_with(label) && line.text.starts_with(start))
        .ok_or(RinexError::MissingHeader(label))
}

fn klobuchar(header: &[Line], layout: &Layout) -> Result<Klobuchar, RinexError> {
    let terms = |key| {
        let line = find(header, key)?;
        let term = |i: usize| {
            let start = layout.iono + 12 * i;
            line.number(start..start + 12, "ionosphere term")
        };
        Ok([term(0)?, term(1)?, term(2)?, term(3)?])
    };
    Ok(Klobuchar {
        alpha: terms(layout.alpha)?,
        beta: terms(layout.beta)?,
    })
}

fn utc(header: &[Line], layout: &Layout) -> Result<UtcParams, RinexError> {
    let line = find(header, layout.utc)?;
    let [a0, a1, tot, week] = layout.utc_terms.clone();
    let leap = find(header, ("LEAP SECONDS", ""))?;
    Ok(UtcParams {
        a0: line.number(a0, "UTC offset")?,
        a1: line.number(a1, "UTC rate")?,
        tot: line.number(tot, "UTC reference time")? as u32,
        week: line.number(week, "UTC reference week")? as u32,
        leap_seconds: leap.number(0..6, "leap second count")? as i8,
    })
}

fn ephemeris(record: &[Line], layout: &Layout) -> Result<Ephemeris, RinexError> {
    let first = &record[0];
    if record.len() != RECORD_LINES {
        return Err(RinexError::Truncated {
            line: first.number,
            found: record.len(),
        });
    }
    let n = |row: usize, column, what| record[row].number(layout.columns(row, column), what);
    let week_raw = n(5, 2, "week")?;
    if !(0.0..=f64::from(u32::MAX)).contains(&week_raw) {
        return Err(record[5].invalid("week", &week_raw.to_string()));
    }
    let week = week_raw as u32;
    let toe_raw = n(3, 0, "reference time")?;
    if !(0.0..=604_800.0).contains(&toe_raw) {
        return Err(record[3].invalid("reference time", &toe_raw.to_string()));
    }
    let toe_ns = (toe_raw.round() as u64)
        .checked_mul(1_000_000_000)
        .ok_or_else(|| record[3].invalid("reference time", &toe_raw.to_string()))?;
    Ok(Ephemeris {
        prn: prn(first, layout)?,
        toe: Epoch::from_time_of_week(week, toe_ns, TimeScale::GPST),
        toc: date(first, layout)?,
        clock: [
            n(0, 0, "clock bias")?,
            n(0, 1, "clock drift")?,
            n(0, 2, "clock drift rate")?,
        ],
        iode: n(1, 0, "IODE")? as u8,
        crs: n(1, 1, "Crs")?,
        delta_n: n(1, 2, "mean motion correction")?,
        m0: n(1, 3, "mean anomaly")?,
        cuc: n(2, 0, "Cuc")?,
        eccentricity: n(2, 1, "eccentricity")?,
        cus: n(2, 2, "Cus")?,
        sqrt_a: n(2, 3, "root of the semi-major axis")?,
        cic: n(3, 1, "Cic")?,
        omega0: n(3, 2, "ascending node")?,
        cis: n(3, 3, "Cis")?,
        i0: n(4, 0, "inclination")?,
        crc: n(4, 1, "Crc")?,
        perigee: n(4, 2, "argument of perigee")?,
        omega_dot: n(4, 3, "node rate")?,
        i_dot: n(5, 0, "inclination rate")?,
        accuracy: n(6, 0, "accuracy")?,
        health: n(6, 1, "health")? as u8,
        tgd: n(6, 2, "group delay")?,
        iodc: n(6, 3, "IODC")? as u16,
    })
}

fn prn(line: &Line, layout: &Layout) -> Result<Prn, RinexError> {
    let text = line.slice(layout.prn.clone()).trim();
    let prn = text.parse().ok().and_then(|n| Prn::new(n).ok());
    prn.ok_or_else(|| line.invalid("PRN", text))
}

fn date(line: &Line, layout: &Layout) -> Result<Epoch, RinexError> {
    let mut fields = [0.0; 6];
    for (field, columns) in fields.iter_mut().zip(&layout.date) {
        *field = line.number(columns.clone(), "date")?;
    }
    let [year, month, day, hour, minute, second] = fields;
    Epoch::maybe_from_gregorian(
        layout.year(year as i32),
        month as u8,
        day as u8,
        hour as u8,
        minute as u8,
        second as u8,
        0,
        TimeScale::GPST,
    )
    .map_err(|_| line.invalid("date", line.slice(0..layout.clock)))
}

#[cfg(test)]
mod tests {
    use approx::assert_abs_diff_eq;

    use super::*;
    use crate::reference;

    const V2_FILE: &str = include_str!("../tests/data/brdc0010.22n");

    /// The version 2 file in version 3's columns, with records of other
    /// constellations between its own.
    fn v3_file() -> String {
        let mut lines = vec![
            labeled(
                "     3.04           N: GNSS NAV DATA    M: MIXED",
                "RINEX VERSION / TYPE",
            ),
            labeled(
                "GPSA   0.1211D-07 -0.7451D-08 -0.5960D-07  0.1192D-06",
                "IONOSPHERIC CORR",
            ),
            labeled(
                "GPSB   0.1167D+06 -0.2458D+06 -0.6554D+05  0.1114D+07",
                "IONOSPHERIC CORR",
            ),
            labeled(
                "GPUT  2.7939677239D-09 7.993605777D-15 147456 2191",
                "TIME SYSTEM CORR",
            ),
            labeled("    18", "LEAP SECONDS"),
            labeled("", "END OF HEADER"),
        ];
        let body = V2_FILE.lines().skip(8).collect::<Vec<_>>();
        for record in body.chunks(RECORD_LINES) {
            let prn: u8 = record[0][..2].trim().parse().unwrap();
            lines.push("R01 2022 01 01 00 15 00 0.1D-04 0.0D+00".into());
            lines.extend(["     0.1D+05"; 3].map(String::from));
            let hour: u8 = record[0][12..14].trim().parse().unwrap();
            let clock = &record[0][22..];
            lines.push(format!("G{prn:02} 2022 01 01 {hour:02} 00 00{clock}"));
            lines.extend(record[1..].iter().map(|line| format!(" {line}")));
        }
        lines.join("\n")
    }

    fn labeled(text: &str, label: &str) -> String {
        format!("{text:<60}{label}")
    }

    fn error(text: &str) -> RinexError {
        Broadcast::from_rinex(text).unwrap_err()
    }

    #[test]
    fn test_reads_version_2() {
        let broadcast = reference::broadcast();
        assert_eq!(broadcast.ephemerides.len(), 90);
        assert_eq!(broadcast.klobuchar.alpha[1], -0.7451e-8);
        assert_eq!(broadcast.klobuchar.beta[3], 0.1114e7);
        assert_eq!(broadcast.utc.a0, 0.279396772385e-8);
        assert_eq!(broadcast.utc.tot, 147_456);
        assert_eq!(broadcast.utc.week, 2191);
        assert_eq!(broadcast.utc.leap_seconds, 18);

        let eph = &broadcast.ephemerides[0];
        assert_eq!(eph.prn, Prn::new(1).unwrap());
        assert_eq!(eph.toe.to_time_of_week(), (2190, 518_400_000_000_000));
        assert_eq!(eph.toc, eph.toe);
        assert_eq!(eph.clock[1], -0.100044417195e-10);
        assert_eq!(eph.sqrt_a, 0.515367499542e4);
        assert_eq!((eph.iode, eph.iodc, eph.health), (39, 39, 0));
    }

    #[test]
    fn test_version_3_reads_the_same() {
        let (v2, v3) = (
            reference::broadcast(),
            Broadcast::from_rinex(&v3_file()).unwrap(),
        );
        assert!(v3.ephemerides == v2.ephemerides);
        assert_eq!(v3.klobuchar, v2.klobuchar);
        assert_abs_diff_eq!(v3.utc.a0, v2.utc.a0, epsilon = 1e-18);
        assert_abs_diff_eq!(v3.utc.a1, v2.utc.a1, epsilon = 1e-23);
        assert_eq!((v3.utc.tot, v3.utc.week), (v2.utc.tot, v2.utc.week));
    }

    #[test]
    fn test_two_digit_years() {
        assert_eq!(V2.year(79), 2079);
        assert_eq!(V2.year(80), 1980);
        assert_eq!(V3.year(2022), 2022);
    }

    #[test]
    fn test_blank_optional_fields_are_ignored() {
        let cut: String = V2_FILE
            .lines()
            .map(|line| match line.contains("0.511218000000D+06") {
                true => "    0.511218000000D+06\n\n".into(),
                false => format!("{line}\n"),
            })
            .collect();
        assert!(Broadcast::from_rinex(&cut) == Ok(reference::broadcast()));
    }

    #[test]
    fn test_a_truncated_record_is_an_error() {
        let lines: Vec<_> = V2_FILE.lines().collect();
        let mut missing_one = lines.clone();
        missing_one.remove(10);
        let found = RinexError::Truncated { line: 9, found: 7 };
        assert_eq!(error(&missing_one.join("\n")), found);
        let found = RinexError::Truncated { line: 9, found: 1 };
        assert_eq!(error(&lines[..9].join("\n")), found);
    }

    #[test]
    fn test_a_bad_number_names_its_line() {
        let bad = V2_FILE.replacen("-0.141125000000D+03", "-0.14112x000000D+03", 1);
        let expected = RinexError::Invalid {
            line: 10,
            what: "Crs",
            text: "-0.14112x000000D+03".into(),
        };
        assert_eq!(error(&bad), expected);
        let blank = V2_FILE.replacen("-0.141125000000D+03", "                   ", 1);
        assert!(matches!(
            error(&blank),
            RinexError::Invalid { line: 10, .. }
        ));
        let huge_toe = V2_FILE.replacen("0.518400000000D+06", "0.999999999999D+20", 1);
        assert!(matches!(
            error(&huge_toe),
            RinexError::Invalid {
                what: "reference time",
                ..
            }
        ));
    }

    #[test]
    fn test_a_bad_header_is_an_error() {
        let without = |label| {
            let kept = V2_FILE.lines().filter(|line| !line.contains(label));
            kept.collect::<Vec<_>>().join("\n")
        };
        assert_eq!(error(""), RinexError::NoEndOfHeader);
        assert_eq!(error(&without("END OF HEADER")), RinexError::NoEndOfHeader);
        for label in [
            "RINEX VERSION",
            "ION ALPHA",
            "ION BETA",
            "DELTA-UTC",
            "LEAP SECONDS",
        ] {
            assert_eq!(error(&without(label)), RinexError::MissingHeader(label));
        }
        let version_4 = V2_FILE.replacen("     2 ", "     4 ", 1);
        assert!(matches!(error(&version_4), RinexError::Version(_)));
        let observations = V2_FILE.replacen("              NAV", "              OBS", 1);
        let observations = observations.replacen("N", "O", 1);
        assert!(matches!(error(&observations), RinexError::Version(_)));
    }
}
