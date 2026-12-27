//! `events`: Kubernetes events as log lines, and counts of them.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use k8s_openapi::api::core::v1::Event;
use kube::ResourceExt;
use kube::runtime::watcher;
use metor_fsw_3::{Frame, JsonSchema, MakeError, Output, Stop, Timestamp, system};
use serde::Deserialize;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::client::Client;
use crate::sample::{Pace, count};

/// Events waiting for the system. More than this are dropped and counted.
const QUEUE: usize = 1024;

/// The least time between log lines for one repeating event.
const REPEAT: Duration = Duration::from_secs(10);

/// How long an event is remembered after it last happened. The API server
/// forgets it after an hour.
const FORGET: Duration = Duration::from_secs(2 * 3600);

/// The longest message logged, in bytes.
const MESSAGE: usize = 512;

/// How many events have happened since the system started.
#[derive(Frame, IntoBytes, Immutable, KnownLayout, FromBytes, Clone, Copy, Debug)]
#[frame(name = "events")]
#[repr(C)]
pub struct Events {
    #[frame(timestamp)]
    pub timestamp: Timestamp,
    pub warnings: u64,
    pub normal: u64,
    /// Events lost because they came faster than they were read.
    pub lost: u64,
}

/// Configuration for the events system.
#[derive(Deserialize, JsonSchema, Clone, Debug, PartialEq)]
pub struct EventsParams {
    /// Log normal events too, not only warnings.
    #[serde(default)]
    pub include_normal: bool,
}

/// One event, as logged.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Notice {
    uid: String,
    warning: bool,
    /// How often it has happened.
    count: u32,
    text: String,
}

impl Notice {
    fn new(event: &Event) -> Self {
        let series = event.series.as_ref().and_then(|s| s.count);
        let object = &event.involved_object;
        let namespace = object.namespace.as_deref().unwrap_or("");
        let slash = if namespace.is_empty() { "" } else { "/" };
        Self {
            uid: event.uid().unwrap_or_default(),
            warning: event.type_.as_deref() == Some("Warning"),
            count: count(series.or(event.count)).max(1),
            text: format!(
                "{namespace}{slash}{}  {}: {}",
                object.name.as_deref().unwrap_or("?"),
                event.reason.as_deref().unwrap_or("Event"),
                cut(event.message.as_deref().unwrap_or("").trim()),
            ),
        }
    }
}

/// The longest start of `text` within [`MESSAGE`] bytes.
fn cut(text: &str) -> &str {
    &text[..text.floor_char_boundary(MESSAGE)]
}

/// When the event last happened.
fn happened(event: &Event) -> Option<i64> {
    let series = event.series.as_ref();
    let last = event.last_timestamp.as_ref().map(|t| t.0);
    let repeated = series.and_then(|s| s.last_observed_time.as_ref().map(|t| t.0));
    let first = event.event_time.as_ref().map(|t| t.0);
    let created = event.metadata.creation_timestamp.as_ref().map(|t| t.0);
    [repeated, last, first]
        .into_iter()
        .flatten()
        .max()
        .or(created)
        .map(|time| time.as_microsecond())
}

/// What has been seen of one event.
#[derive(Debug)]
struct Seen {
    count: u32,
    logged: Instant,
    at: Instant,
}

/// Counts events, and picks the ones to log.
#[derive(Debug, Default)]
struct Ledger {
    seen: HashMap<String, Seen>,
    warnings: u64,
    normal: u64,
}

impl Ledger {
    /// Records `notice`, and returns whether to log it. A relist repeats
    /// events that haven't happened again.
    fn record(&mut self, notice: &Notice, now: Instant) -> bool {
        let before = self.seen.get(&notice.uid);
        let known = before.map_or(0, |s| s.count);
        let new = notice.count.saturating_sub(known);
        if new == 0 {
            return false;
        }
        let total = match notice.warning {
            true => &mut self.warnings,
            false => &mut self.normal,
        };
        *total += if before.is_some() { u64::from(new) } else { 1 };
        let log = before.is_none_or(|s| now.duration_since(s.logged) >= REPEAT);
        let logged = match before {
            Some(seen) if !log => seen.logged,
            _ => now,
        };
        let seen = Seen {
            count: notice.count,
            logged,
            at: now,
        };
        self.seen.insert(notice.uid.clone(), seen);
        log
    }

    fn forget(&mut self, now: Instant) {
        self.seen.retain(|_, s| now.duration_since(s.at) < FORGET);
    }
}

/// The events system's state.
#[derive(Debug)]
pub struct EventsState {
    pace: Pace,
    client: Client,
    notices: Receiver<Notice>,
    include_normal: bool,
    ledger: Ledger,
    lost: Arc<AtomicU64>,
}

impl EventsState {
    pub fn new(p: EventsParams) -> Result<Self, MakeError> {
        let client = Client::start()?;
        let (sender, notices) = sync_channel(QUEUE);
        let outbox = Outbox {
            sender,
            started: Timestamp::now(),
            lost: Arc::default(),
        };
        let lost = outbox.lost.clone();
        client.stream(move |change| outbox.forward(change));
        Ok(Self {
            pace: Pace::new(1.0),
            client,
            notices,
            include_normal: p.include_normal,
            ledger: Ledger::default(),
            lost,
        })
    }
}

/// Where the client's thread leaves events for the system.
#[derive(Debug)]
struct Outbox {
    sender: SyncSender<Notice>,
    started: Timestamp,
    lost: Arc<AtomicU64>,
}

impl Outbox {
    /// Passes on an event that happened since the system started.
    fn forward(&self, change: &watcher::Event<Event>) {
        let (watcher::Event::Apply(event) | watcher::Event::InitApply(event)) = change else {
            return;
        };
        let recent = happened(event).is_some_and(|at| at >= self.started.0);
        if recent && self.sender.try_send(Notice::new(event)).is_err() {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl EventsState {
    /// Logs the events that arrived since the last call.
    fn log(&mut self) {
        self.client.log_reports();
        let now = Instant::now();
        for notice in self.notices.try_iter() {
            if self.ledger.record(&notice, now) && (notice.warning || self.include_normal) {
                log(&notice);
            }
        }
        self.ledger.forget(now);
    }
}

fn log(notice: &Notice) {
    let Notice { text, count, .. } = notice;
    match notice.warning {
        true => tracing::warn!("{text} (x{count})"),
        false => tracing::info!("{text} (x{count})"),
    }
}

#[system]
/// Logs events once a second, and writes their counts.
pub async fn events(#[state] state: &mut EventsState, events: &mut Output<Events>, stop: Stop) {
    while state.pace.wait(&stop).await {
        state.log();
        // A failed write is counted and logged by the runtime.
        let _ = events.write(&Events {
            timestamp: Timestamp::now(),
            warnings: state.ledger.warnings,
            normal: state.ledger.normal,
            lost: state.lost.load(Ordering::Relaxed),
        });
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn event(count: i32, last: &str) -> Event {
        let event: Value = json!({
            "metadata": {"uid": "u", "name": "e", "namespace": "a"}, "type": "Warning",
            "reason": "BackOff", "message": "Back-off restarting ", "count": count,
            "lastTimestamp": last, "involvedObject": {"namespace": "a", "name": "p"}});
        serde_json::from_value(event).expect("an event")
    }

    #[test]
    fn test_notice_text() {
        let notice = Notice::new(&event(12, "2026-01-01T00:00:00Z"));
        assert_eq!(notice.text, "a/p  BackOff: Back-off restarting");
        assert_eq!((notice.count, notice.warning), (12, true));
        assert_eq!(cut(&"é".repeat(MESSAGE)).len(), MESSAGE);
    }

    #[test]
    fn test_repeats_count_but_log_seldom() {
        let mut ledger = Ledger::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let notice = |count| Notice::new(&event(count, "2026-01-01T00:00:00Z"));
        assert!(ledger.record(&notice(5), at(0)));
        assert!(!ledger.record(&notice(5), at(1)), "a relist");
        assert!(!ledger.record(&notice(6), at(2)), "too soon");
        assert!(ledger.record(&notice(8), at(20)));
        assert_eq!((ledger.warnings, ledger.normal), (4, 0));
        ledger.forget(at(20) + FORGET);
        assert!(ledger.seen.is_empty());
    }

    #[test]
    fn test_forwards_only_events_since_the_start() {
        let (sender, notices) = sync_channel(1);
        let recent = event(1, "2026-01-01T00:00:10Z");
        let outbox = Outbox {
            sender,
            started: Timestamp(happened(&recent).expect("a time") - 1),
            lost: Arc::default(),
        };
        outbox.forward(&watcher::Event::InitApply(event(1, "2026-01-01T00:00:00Z")));
        assert!(notices.try_recv().is_err());
        outbox.forward(&watcher::Event::Apply(recent.clone()));
        outbox.forward(&watcher::Event::Apply(recent.clone()));
        outbox.forward(&watcher::Event::Delete(recent));
        assert_eq!(notices.try_iter().count(), 1);
        assert_eq!(outbox.lost.load(Ordering::Relaxed), 1);
    }
}
