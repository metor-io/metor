//! RINEX 2 and 3 GPS navigation file parser. Non-GPS constellation records are skipped.

use std::ops::Range;

use hifitime::{Epoch, TimeScale};

use crate::broadcast::{Klobuchar, UtcParams};
use crate::ephemeris::SatelliteClock;
use crate::{Broadcast, Ephemeris, Prn};

/// Number of lines in one GPS ephemeris record.
const RECORD_LINES: usize = 8;
/// Character width of each numeric field in an ephemeris record.
const FIELD_WIDTH: usize = 19;

/// Error returned when parsing a RINEX 2 or 3 navigation file fails.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RinexError {
    /// The file did not contain an `END OF HEADER` marker.
    #[error("the file has no end of header")]
    NoEndOfHeader,
    /// A required header record label was absent.
    #[error("the header has no {0}")]
    MissingHeader(&'static str),
    /// The RINEX version or file type is not a version 2 or 3 navigation file.
    #[error("RINEX version `{0}` is not a 2 or 3 navigation file")]
    UnsupportedVersion(String),
    /// An ephemeris record had fewer or more than 8 lines.
    #[error("line {line}: the record has {found} lines of {RECORD_LINES}")]
    TruncatedRecord {
        /// 1-based starting line number of the record.
        line: usize,
        /// Number of lines actually present.
        found: usize,
    },
    /// A field could not be parsed or fell outside its valid numeric range.
    #[error("line {line}: `{text}` is not a valid {field}")]
    InvalidField {
        /// 1-based line number.
        line: usize,
        /// Human-readable field name.
        field: &'static str,
        /// Raw field text from the file.
        text: String,
    },
}

impl Broadcast {
    /// Parses GPS ephemeris, Klobuchar ionosphere, and UTC records from RINEX 2 or 3
    /// navigation file contents.
    ///
    /// # Errors
    ///
    /// Returns [`RinexError`] if the header is missing required fields, the RINEX version is
    /// unsupported, or any GPS record is truncated or malformed.
    pub fn from_rinex(text: &str) -> Result<Self, RinexError> {
        let lines: Vec<Line<'_>> = text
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
        let layout = Layout::detect(header)?;
        Ok(Self {
            klobuchar: parse_klobuchar(header, layout)?,
            utc: parse_utc(header, layout)?,
            ephemerides: body[1..]
                .chunk_by(|_, next| next.is_blank(0..3))
                .filter(|record| layout.is_gps(&record[0]))
                .map(|record| parse_ephemeris(record, layout))
                .collect::<Result<_, _>>()?,
        })
    }
}

/// Header label prefix and line start prefix.
type HeaderKey = (&'static str, &'static str);

/// Column layout for one RINEX major version.
struct Layout {
    version: u8,
    alpha: HeaderKey,
    beta: HeaderKey,
    /// Starting column of ionosphere terms.
    iono_col: usize,
    utc: HeaderKey,
    /// Columns for `A0`, `A1`, `tot`, and `week`.
    utc_terms: [Range<usize>; 4],
    prn: Range<usize>,
    /// Columns for year, month, day, hour, minute, and second.
    date: [Range<usize>; 6],
    /// Starting column of the first record line's floating-point fields.
    clock_col: usize,
    /// Starting column of continuation lines' floating-point fields.
    orbit_col: usize,
}

static V2: Layout = Layout {
    version: 2,
    alpha: ("ION ALPHA", ""),
    beta: ("ION BETA", ""),
    iono_col: 2,
    utc: ("DELTA-UTC", ""),
    utc_terms: [3..22, 22..41, 41..50, 50..59],
    prn: 0..2,
    date: [3..5, 6..8, 9..11, 12..14, 15..17, 17..22],
    clock_col: 22,
    orbit_col: 3,
};

static V3: Layout = Layout {
    version: 3,
    alpha: ("IONOSPHERIC CORR", "GPSA"),
    beta: ("IONOSPHERIC CORR", "GPSB"),
    iono_col: 5,
    utc: ("TIME SYSTEM CORR", "GPUT"),
    utc_terms: [5..22, 22..38, 38..45, 45..50],
    prn: 1..3,
    date: [4..8, 9..11, 12..14, 15..17, 18..20, 21..23],
    clock_col: 23,
    orbit_col: 4,
};

impl Layout {
    fn detect(header: &[Line<'_>]) -> Result<&'static Self, RinexError> {
        let line = find_header(header, ("RINEX VERSION", ""))?;
        let version_f = line.number(0..9, "version")?;
        if !(0.0..=255.0).contains(&version_f) {
            return Err(RinexError::UnsupportedVersion(
                line.slice(0..21).trim().into(),
            ));
        }
        let major = version_f.trunc() as u8;
        match (major, line.slice(20..21)) {
            (2, "N") => Ok(&V2),
            (3, "N") => Ok(&V3),
            _ => Err(RinexError::UnsupportedVersion(
                line.slice(0..21).trim().into(),
            )),
        }
    }

    fn columns(&self, row: usize, column: usize) -> Range<usize> {
        let first = if row == 0 {
            self.clock_col
        } else {
            self.orbit_col
        };
        let start = first + FIELD_WIDTH * column;
        start..start + FIELD_WIDTH
    }

    /// Whether a record belongs to GPS (RINEX 2 GPS nav files contain only GPS).
    fn is_gps(&self, first: &Line<'_>) -> bool {
        self.version == 2 || first.slice(0..1) == "G"
    }

    fn expand_year(&self, year: i32) -> i32 {
        match (self.version, year) {
            (2, 0..80) => year + 2000,
            (2, _) => year + 1900,
            _ => year,
        }
    }
}

/// One non-empty line together with its 1-based line number.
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

    fn number(&self, columns: Range<usize>, field: &'static str) -> Result<f64, RinexError> {
        let text = self.slice(columns).trim();
        let number = text.replace(['D', 'd'], "e").parse().ok();
        number
            .filter(|n: &f64| n.is_finite())
            .ok_or_else(|| self.invalid(field, text))
    }

    /// Parses a RINEX numeric field (which may be formatted in Fortran scientific notation)
    /// and validates that it lies within `[min, max]` as an integer before converting.
    fn integer_in_range(
        &self,
        columns: Range<usize>,
        field: &'static str,
        min: i64,
        max: i64,
    ) -> Result<i64, RinexError> {
        let text = self.slice(columns.clone()).trim();
        let value = self.number(columns, field)?;
        let rounded = value.round();
        if (value - rounded).abs() > 1e-6 || rounded < min as f64 || rounded > max as f64 {
            return Err(self.invalid(field, text));
        }
        Ok(rounded as i64)
    }

    fn invalid(&self, field: &'static str, text: &str) -> RinexError {
        RinexError::InvalidField {
            line: self.number,
            field,
            text: text.into(),
        }
    }
}

fn find_header<'a, 'b>(header: &'b [Line<'a>], key: HeaderKey) -> Result<&'b Line<'a>, RinexError> {
    let (label, start) = key;
    header
        .iter()
        .find(|line| line.label().starts_with(label) && line.text.starts_with(start))
        .ok_or(RinexError::MissingHeader(label))
}

fn parse_klobuchar(header: &[Line<'_>], layout: &Layout) -> Result<Klobuchar, RinexError> {
    let terms = |key| {
        let line = find_header(header, key)?;
        let term = |i: usize| {
            let start = layout.iono_col + 12 * i;
            line.number(start..start + 12, "ionosphere term")
        };
        Ok([term(0)?, term(1)?, term(2)?, term(3)?])
    };
    Ok(Klobuchar {
        alpha: terms(layout.alpha)?,
        beta: terms(layout.beta)?,
    })
}

fn parse_utc(header: &[Line<'_>], layout: &Layout) -> Result<UtcParams, RinexError> {
    let line = find_header(header, layout.utc)?;
    let [a0, a1, tot, week] = layout.utc_terms.clone();
    let leap = find_header(header, ("LEAP SECONDS", ""))?;
    Ok(UtcParams {
        a0: line.number(a0, "UTC offset")?,
        a1: line.number(a1, "UTC rate")?,
        tot: u32::try_from(line.integer_in_range(tot, "UTC reference time", 0, 604_800)?)
            .expect("range checked"),
        week: u32::try_from(line.integer_in_range(
            week,
            "UTC reference week",
            0,
            i64::from(u32::MAX),
        )?)
        .expect("range checked"),
        leap_seconds: i8::try_from(leap.integer_in_range(
            0..6,
            "leap second count",
            i64::from(i8::MIN),
            i64::from(i8::MAX),
        )?)
        .expect("range checked"),
    })
}

fn parse_ephemeris(record: &[Line<'_>], layout: &Layout) -> Result<Ephemeris, RinexError> {
    let first = &record[0];
    if record.len() != RECORD_LINES {
        return Err(RinexError::TruncatedRecord {
            line: first.number,
            found: record.len(),
        });
    }
    let num = |row: usize, column, field| record[row].number(layout.columns(row, column), field);
    let int = |row: usize, column, field, min, max| {
        record[row].integer_in_range(layout.columns(row, column), field, min, max)
    };
    let week = u32::try_from(int(5, 2, "week", 0, i64::from(u32::MAX))?).expect("range checked");
    let toe_raw = num(3, 0, "reference time")?;
    if !(0.0..=604_800.0).contains(&toe_raw) {
        return Err(record[3].invalid("reference time", &toe_raw.to_string()));
    }
    let toe_ns = (toe_raw.round() as u64)
        .checked_mul(1_000_000_000)
        .ok_or_else(|| record[3].invalid("reference time", &toe_raw.to_string()))?;
    let iode = u8::try_from(int(1, 0, "IODE", 0, i64::from(u8::MAX))?).expect("range checked");
    let health = u8::try_from(int(6, 1, "health", 0, i64::from(u8::MAX))?).expect("range checked");
    let iodc = u16::try_from(int(6, 3, "IODC", 0, i64::from(u16::MAX))?).expect("range checked");
    Ok(Ephemeris {
        prn: parse_prn(first, layout)?,
        toe: Epoch::from_time_of_week(week, toe_ns, TimeScale::GPST),
        toc: parse_date(first, layout)?,
        clock: SatelliteClock {
            bias_s: num(0, 0, "clock bias")?,
            drift_s_per_s: num(0, 1, "clock drift")?,
            drift_rate_s_per_s2: num(0, 2, "clock drift rate")?,
        },
        iode,
        crs: num(1, 1, "Crs")?,
        delta_n: num(1, 2, "mean motion correction")?,
        m0: num(1, 3, "mean anomaly")?,
        cuc: num(2, 0, "Cuc")?,
        eccentricity: num(2, 1, "eccentricity")?,
        cus: num(2, 2, "Cus")?,
        sqrt_a: num(2, 3, "root of the semi-major axis")?,
        cic: num(3, 1, "Cic")?,
        omega0: num(3, 2, "ascending node")?,
        cis: num(3, 3, "Cis")?,
        i0: num(4, 0, "inclination")?,
        crc: num(4, 1, "Crc")?,
        perigee: num(4, 2, "argument of perigee")?,
        omega_dot: num(4, 3, "node rate")?,
        i_dot: num(5, 0, "inclination rate")?,
        accuracy: num(6, 0, "accuracy")?,
        health,
        tgd: num(6, 2, "group delay")?,
        iodc,
    })
}

fn parse_prn(line: &Line<'_>, layout: &Layout) -> Result<Prn, RinexError> {
    let text = line.slice(layout.prn.clone()).trim();
    let prn = text.parse().ok().and_then(|n| Prn::new(n).ok());
    prn.ok_or_else(|| line.invalid("PRN", text))
}

fn parse_date(line: &Line<'_>, layout: &Layout) -> Result<Epoch, RinexError> {
    let year = i32::try_from(line.integer_in_range(layout.date[0].clone(), "date", 0, 9_999)?)
        .expect("range checked");
    let month = u8::try_from(line.integer_in_range(layout.date[1].clone(), "date", 1, 12)?)
        .expect("range checked");
    let day = u8::try_from(line.integer_in_range(layout.date[2].clone(), "date", 1, 31)?)
        .expect("range checked");
    let hour = u8::try_from(line.integer_in_range(layout.date[3].clone(), "date", 0, 23)?)
        .expect("range checked");
    let minute = u8::try_from(line.integer_in_range(layout.date[4].clone(), "date", 0, 59)?)
        .expect("range checked");
    let second_f = line.number(layout.date[5].clone(), "date")?;
    if !(0.0..60.0).contains(&second_f) {
        return Err(line.invalid("date", line.slice(0..layout.clock_col)));
    }
    let second = second_f.trunc() as u8;
    let nanos = ((second_f - second_f.trunc()) * 1e9).round() as u32;
    Epoch::maybe_from_gregorian(
        layout.expand_year(year),
        month,
        day,
        hour,
        minute,
        second,
        nanos,
        TimeScale::GPST,
    )
    .map_err(|_| line.invalid("date", line.slice(0..layout.clock_col)))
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
        assert_eq!(eph.clock.drift_s_per_s, -0.100044417195e-10);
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
        assert_eq!(V2.expand_year(79), 2079);
        assert_eq!(V2.expand_year(80), 1980);
        assert_eq!(V3.expand_year(2022), 2022);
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
        let found = RinexError::TruncatedRecord { line: 9, found: 7 };
        assert_eq!(error(&missing_one.join("\n")), found);
        let found = RinexError::TruncatedRecord { line: 9, found: 1 };
        assert_eq!(error(&lines[..9].join("\n")), found);
    }

    #[test]
    fn test_a_bad_number_names_its_line() {
        let bad = V2_FILE.replacen("-0.141125000000D+03", "-0.14112x000000D+03", 1);
        let expected = RinexError::InvalidField {
            line: 10,
            field: "Crs",
            text: "-0.14112x000000D+03".into(),
        };
        assert_eq!(error(&bad), expected);
        let blank = V2_FILE.replacen("-0.141125000000D+03", "                   ", 1);
        assert!(matches!(
            error(&blank),
            RinexError::InvalidField { line: 10, .. }
        ));
        let huge_toe = V2_FILE.replacen("0.518400000000D+06", "0.999999999999D+20", 1);
        assert!(matches!(
            error(&huge_toe),
            RinexError::InvalidField {
                field: "reference time",
                ..
            }
        ));
        let out_of_range_iode = V2_FILE.replacen("0.390000000000D+02", "0.999000000000D+03", 1);
        assert!(matches!(
            error(&out_of_range_iode),
            RinexError::InvalidField { field: "IODE", .. }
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
        assert!(matches!(
            error(&version_4),
            RinexError::UnsupportedVersion(_)
        ));
        let observations = V2_FILE.replacen("              NAV", "              OBS", 1);
        let observations = observations.replacen("N", "O", 1);
        assert!(matches!(
            error(&observations),
            RinexError::UnsupportedVersion(_)
        ));
    }
}
