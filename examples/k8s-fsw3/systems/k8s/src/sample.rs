//! Pieces the systems share: pacing, their params, and times.

use std::time::{Duration, Instant};

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use metor_fsw_3::{FrameStr, JsonSchema, Stop, Timestamp};
use serde::Deserialize;

/// Configuration for the systems that write one frame of many objects.
#[derive(Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct KindParams {
    /// Frames per second.
    #[serde(default = "default_rate")]
    pub rate_hz: f64,
    /// Objects written at most, per kind, in namespace and name order.
    #[serde(default = "default_max_items")]
    pub max_items: u32,
}

/// Configuration for the systems that also read resource usage.
#[derive(Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct UsageParams {
    /// Frames per second.
    #[serde(default = "default_rate")]
    pub rate_hz: f64,
    /// Objects written at most, in namespace and name order.
    #[serde(default = "default_max_items")]
    pub max_items: u32,
    /// Read CPU and memory usage from metrics-server.
    #[serde(default = "default_metrics")]
    pub metrics: bool,
}

fn default_rate() -> f64 {
    1.0
}

fn default_max_items() -> u32 {
    200
}

fn default_metrics() -> bool {
    true
}

/// Paces a loop at a fixed rate on the system's thread.
#[derive(Debug)]
pub struct Pace {
    period: Duration,
    next: Option<Instant>,
}

impl Pace {
    /// A pace of `rate_hz` wakes a second, at least one an hour.
    pub fn new(rate_hz: f64) -> Self {
        let period = 1.0 / rate_hz.max(1.0 / 3600.0);
        Self {
            period: Duration::from_secs_f64(period),
            next: None,
        }
    }

    /// Sleeps until the next wake, returning `false` once `stop` is set. The
    /// first call returns at once.
    pub async fn wait(&mut self, stop: &Stop) -> bool {
        let now = Instant::now();
        let next = self.next.map_or(now, |next| next.max(now));
        self.next = Some(next + self.period);
        let sleep = async {
            stellarator::sleep(next.saturating_duration_since(now)).await;
        };
        futures_lite::future::or(sleep, stop.wait()).await;
        !stop.is_set()
    }
}

/// Seconds from `then` to `now`, or NaN if `then` is unset.
pub fn since(then: Option<&Time>, now: Timestamp) -> f64 {
    then.map_or(f64::NAN, |then| {
        (now.0 - then.0.as_microsecond()) as f64 / 1e6
    })
}

/// `text` cut to fit a frame.
pub fn text<const N: usize>(text: &str) -> FrameStr<N> {
    FrameStr::truncated(text)
}

/// A count as the API gives it, where unset or negative reads zero.
pub fn count(n: Option<i32>) -> u32 {
    n.and_then(|n| n.try_into().ok()).unwrap_or(0)
}

/// A collection's size as a frame carries it.
pub fn len(n: usize) -> u32 {
    n.try_into().unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_since() {
        let then: Time = serde_json::from_str("\"2026-01-01T00:00:00Z\"").expect("a time");
        let now = Timestamp(then.0.as_microsecond() + 90_500_000);
        assert_eq!(since(Some(&then), now), 90.5);
        assert!(since(None, now).is_nan());
    }

    #[test]
    fn test_count() {
        assert_eq!(count(Some(3)), 3);
        assert_eq!(count(Some(-1)), 0);
        assert_eq!(count(None), 0);
    }
}
