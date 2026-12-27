//! Kubernetes quantities, such as `250m` and `1536Mi`, as numbers.

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

/// Quantities by resource name, as specs and statuses hold them.
pub type Resources = BTreeMap<String, Quantity>;

/// Parses a quantity into its base unit: cores for CPU, bytes for memory.
pub fn parse(text: &str) -> Option<f64> {
    let text = text.trim();
    if let Ok(value) = text.parse::<f64>() {
        return value.is_finite().then_some(value);
    }
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let value: f64 = digits.parse().ok()?;
    Some(value * scale(&text[digits.len()..])?)
}

fn scale(suffix: &str) -> Option<f64> {
    let binary = |power: i32| 1024f64.powi(power);
    Some(match suffix {
        "n" => 1e-9,
        "u" => 1e-6,
        "m" => 1e-3,
        "k" => 1e3,
        "M" => 1e6,
        "G" => 1e9,
        "T" => 1e12,
        "P" => 1e15,
        "E" => 1e18,
        "Ki" => binary(1),
        "Mi" => binary(2),
        "Gi" => binary(3),
        "Ti" => binary(4),
        "Pi" => binary(5),
        "Ei" => binary(6),
        _ => return None,
    })
}

/// The quantity of `resource`, if `resources` sets one that parses.
pub fn get(resources: Option<&Resources>, resource: &str) -> Option<f64> {
    parse(&resources?.get(resource)?.0)
}

/// `part` as a percentage of `whole`, or NaN where either is unknown.
pub fn pct(part: f64, whole: f64) -> f64 {
    if whole > 0.0 {
        100.0 * part / whole
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse() {
        assert_eq!(parse("2"), Some(2.0));
        assert_eq!(parse("250m"), Some(0.25));
        assert_eq!(parse("1322661n"), Some(1322661.0 * 1e-9));
        assert_eq!(parse("24972Ki"), Some(24972.0 * 1024.0));
        assert_eq!(parse("1.5Gi"), Some(1.5 * 1024.0 * 1024.0 * 1024.0));
        assert_eq!(parse("128974848000m"), Some(128974848.0));
        assert_eq!(parse("1e3"), Some(1000.0));
        assert_eq!(parse("5E"), Some(5e18));
    }

    #[test]
    fn test_parse_refuses_malformed() {
        for bad in ["", "m", "12Q", "1 Gi", "inf", "NaN"] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn test_pct() {
        assert_eq!(pct(1.0, 4.0), 25.0);
        assert!(pct(1.0, 0.0).is_nan());
        assert!(pct(f64::NAN, 4.0).is_nan());
    }
}
