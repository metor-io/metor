//! Per-system logging.
//!
//! Each system gets its own [`LogPort`], an output of [`LogEvent`] messages.
//! While a system runs, its port is set as the current thread's log port.
//! [`Log`] and the `tracing` [`LogLayer`] both write to whichever port is
//! current, so log lines end up on the running system's port.

use core::cell::Cell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, Ordering};
use std::borrow::Cow;

use metor_proto::types::Timestamp;
use metor_proto_wkt::{LogEvent, LogLevel};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::Context;

use crate::port::Output;
use crate::record::{DecodeError, EncodeError, Payload, Record, RecordSchema, postcard};

/// Builds the log lines the runtime writes itself.
pub(crate) trait LogEventExt {
    /// Creates a log line stamped `now`, with no module or source file.
    fn line(
        now: Timestamp,
        level: LogLevel,
        message: impl Into<Cow<'static, str>>,
        fields: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    ) -> Self;
}

impl LogEventExt for LogEvent {
    fn line(
        now: Timestamp,
        level: LogLevel,
        message: impl Into<Cow<'static, str>>,
        fields: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    ) -> Self {
        Self {
            timestamp: now,
            level,
            source: Cow::Borrowed(""),
            target: Cow::Borrowed(""),
            message: message.into(),
            span: None,
            fields,
            file: None,
            line: None,
        }
    }
}

impl Payload for LogEvent {
    type Read<'a> = Self;

    fn timestamp(&self) -> Option<Timestamp> {
        Some(self.timestamp)
    }

    fn encode<'a>(&'a self, buf: &'a mut [u8]) -> Result<&'a [u8], EncodeError> {
        postcard::encode(self, buf)
    }

    fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        postcard::decode(bytes)
    }
}

impl Record for LogEvent {
    const NAME: &'static str = "log";
    const MAX_LEN: usize = 4096;
    const DEPTH: usize = 8;

    fn schema_with_root(_root: &str) -> RecordSchema {
        RecordSchema::postcard::<Self>(Self::NAME)
    }
}

/// The output a system's log lines are written to.
///
/// Lines are stamped with the cycle time. Lines that don't fit in the ring are
/// counted, and the count is reported in a later line.
#[derive(Debug)]
pub struct LogPort {
    output: Output<LogEvent>,
    now: Timestamp,
    dropped: u32,
}

impl LogPort {
    pub fn new(output: Output<LogEvent>) -> Self {
        Self {
            output,
            now: Timestamp(0),
            dropped: 0,
        }
    }

    /// Writes an error line for a fault.
    ///
    /// The line's first field is `kind`, which the ground uses to identify the
    /// fault.
    pub(crate) fn fault(
        &mut self,
        now: Timestamp,
        kind: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) {
        with_log_port(self, now, || Log.fault(kind, message));
    }

    /// Reports and resets the count of failed port writes in `failed`.
    ///
    /// If the count was nonzero, writes one `publish_dropped` fault.
    pub(crate) fn report_failed_writes(&mut self, failed: &AtomicU32, now: Timestamp) {
        let count = failed.swap(0, Ordering::Relaxed);
        if count != 0 {
            self.fault(now, "publish_dropped", format!("{count} writes dropped"));
        }
    }

    /// Publishes one event.
    ///
    /// If the ring has no room, the event is counted as dropped.
    fn emit(&mut self, event: LogEvent) {
        if self.output.write(&event).is_err() {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Writes a warning with the number of dropped lines.
    ///
    /// The count resets only if the warning itself is written.
    fn report_dropped(&mut self) {
        if self.dropped == 0 {
            return;
        }
        let event = LogEvent::line(
            self.now,
            LogLevel::Warn,
            "log lines dropped",
            vec![(Cow::Borrowed("dropped"), self.dropped.to_string().into())],
        );
        if self.output.write(&event).is_ok() {
            self.dropped = 0;
        }
    }
}

/// Writes log lines for the running system.
///
/// Lines go to the current thread's [`LogPort`]. Outside a system, they are
/// discarded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Log;

impl Log {
    /// Writes an info line.
    pub fn info(&mut self, message: impl Into<Cow<'static, str>>) {
        self.write(LogLevel::Info, message, Vec::new());
    }

    /// Writes a warning line.
    pub fn warn(&mut self, message: impl Into<Cow<'static, str>>) {
        self.write(LogLevel::Warn, message, Vec::new());
    }

    /// Writes an error line for a fault.
    ///
    /// The line's first field is `kind`, which the ground uses to identify the
    /// fault.
    pub fn fault(
        &mut self,
        kind: impl Into<Cow<'static, str>>,
        message: impl Into<Cow<'static, str>>,
    ) {
        let fields = vec![(Cow::Borrowed("kind"), kind.into())];
        self.write(LogLevel::Error, message, fields);
    }

    /// Writes one line with the given level and fields.
    pub fn write(
        &mut self,
        level: LogLevel,
        message: impl Into<Cow<'static, str>>,
        fields: Vec<(Cow<'static, str>, Cow<'static, str>)>,
    ) {
        let message = message.into();
        with_port(|port| port.emit(LogEvent::line(port.now, level, message, fields)));
    }
}

thread_local! {
    static CURRENT_PORT: Cell<Option<NonNull<LogPort>>> = const { Cell::new(None) };
}

/// Runs `f` with `port` as this thread's log port.
///
/// Lines written during `f` are stamped `now`. The previous port is restored
/// afterwards, even if `f` panics.
///
/// ```compile_fail
/// use metor_fsw_3::log::{LogPort, with_log_port};
/// use metor_proto::types::Timestamp;
///
/// fn cannot_drop_port(mut port: LogPort) {
///     with_log_port(&mut port, Timestamp(0), || drop(port));
/// }
/// ```
pub fn with_log_port<R>(port: &mut LogPort, now: Timestamp, f: impl FnOnce() -> R) -> R {
    port.now = now;
    let _restore = RestorePort(CURRENT_PORT.replace(Some(NonNull::from(port))));
    let result = f();
    with_port(LogPort::report_dropped);
    result
}

/// Wraps a future so its logs go to `port`.
///
/// `port` is the thread's log port during each poll of `inner`. Lines are
/// stamped with the wall time of that poll.
pub fn with_logs<F: core::future::Future + Unpin>(port: &mut LogPort, inner: F) -> LogScope<'_, F> {
    LogScope { port, inner }
}

/// The future [`with_logs`] returns.
#[derive(Debug)]
pub struct LogScope<'a, F> {
    port: &'a mut LogPort,
    inner: F,
}

impl<F: core::future::Future + Unpin> core::future::Future for LogScope<'_, F> {
    type Output = F::Output;

    fn poll(
        self: core::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<F::Output> {
        let this = self.get_mut();
        with_log_port(this.port, Timestamp::now(), || {
            core::pin::Pin::new(&mut this.inner).poll(cx)
        })
    }
}

struct RestorePort(Option<NonNull<LogPort>>);

impl Drop for RestorePort {
    fn drop(&mut self) {
        CURRENT_PORT.set(self.0);
    }
}

/// Returns whether a log port is current on this thread, which is true
/// while a system runs.
pub fn has_port() -> bool {
    CURRENT_PORT.get().is_some()
}

fn with_port(f: impl FnOnce(&mut LogPort)) {
    let Some(mut port) = CURRENT_PORT.take() else {
        return;
    };
    let _restore = RestorePort(Some(port));
    // SAFETY: with_log_port borrows the port until its private guard restores
    // the previous slot, including on unwind. Removing this thread-local
    // pointer for the entire callback prevents recursive mutable access.
    f(unsafe { port.as_mut() });
}

/// A `tracing` layer that writes events to the current log port.
///
/// Each event becomes one [`LogEvent`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LogLayer;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for LogLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        with_port(|port| {
            let meta = event.metadata();
            let mut visitor = Fields::default();
            event.record(&mut visitor);
            port.emit(LogEvent {
                timestamp: port.now,
                level: level_of(meta.level()),
                source: Cow::Borrowed(meta.target()),
                target: Cow::Borrowed(meta.target()),
                message: visitor.message,
                span: None,
                fields: visitor.fields,
                file: meta.file().map(Cow::Borrowed),
                line: meta.line(),
            });
        });
    }
}

pub(crate) fn level_of(level: &tracing::Level) -> LogLevel {
    match *level {
        tracing::Level::TRACE => LogLevel::Trace,
        tracing::Level::DEBUG => LogLevel::Debug,
        tracing::Level::INFO => LogLevel::Info,
        tracing::Level::WARN => LogLevel::Warn,
        tracing::Level::ERROR => LogLevel::Error,
    }
}

/// Collects an event's `message` and other fields as strings.
#[derive(Default)]
struct Fields {
    message: Cow<'static, str>,
    fields: Vec<(Cow<'static, str>, Cow<'static, str>)>,
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn core::fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}").into();
        } else {
            self.fields
                .push((Cow::Borrowed(field.name()), format!("{value:?}").into()));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string().into();
        } else {
            self.fields
                .push((Cow::Borrowed(field.name()), value.to_string().into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use metor_fsw_3_ring::{RingBuffer, frame_len};
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;
    use crate::port::{Input, ring_capacity};
    use crate::record::Record;
    use crate::tests::utils::pair;

    /// A port whose ring holds `records` lines of `MAX_LEN`.
    fn log_pair(records: usize) -> (RingBuffer, LogPort, Input<LogEvent>) {
        let (ring, output, input) = pair(records);
        (ring, LogPort::new(output), input)
    }

    fn lines(input: &mut Input<LogEvent>) -> Vec<LogEvent> {
        input.drain().map(|r| r.expect("decodes")).collect()
    }

    #[test]
    fn test_log_metadata() {
        let (_ring, mut port, mut input) = log_pair(8);
        let mut log = Log;
        with_log_port(&mut port, Timestamp(5), || {
            log.info("hello");
            log.warn("careful");
            log.fault("sensor_stale", "no gps");
        });
        let seen = lines(&mut input);
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|l| l.timestamp == Timestamp(5)));
        assert_eq!(
            (seen[0].level, &*seen[0].message),
            (LogLevel::Info, "hello")
        );
        assert_eq!(seen[1].level, LogLevel::Warn);
        assert_eq!(seen[2].level, LogLevel::Error);
        assert_eq!(seen[2].fields, vec![("kind".into(), "sensor_stale".into())]);
    }

    #[test]
    fn test_trace_fields_and_location() {
        let (_ring, mut port, mut input) = log_pair(8);
        let subscriber = tracing_subscriber::registry().with(LogLayer);
        with_log_port(&mut port, Timestamp(9), || {
            tracing::subscriber::with_default(subscriber, || {
                tracing::warn!(slot = "nav", attempts = 3, "occupant failed");
            });
        });
        let seen = lines(&mut input);
        assert_eq!(seen.len(), 1);
        let ev = &seen[0];
        assert_eq!(ev.timestamp, Timestamp(9));
        assert_eq!(ev.level, LogLevel::Warn);
        assert_eq!(ev.message, "occupant failed");
        assert_eq!(ev.target, module_path!());
        assert!(ev.fields.contains(&("slot".into(), "nav".into())));
        assert!(ev.fields.contains(&("attempts".into(), "3".into())));
        assert_eq!(ev.file.as_deref(), Some(file!()));
        assert!(ev.line.is_some());
    }

    #[test]
    fn test_log_without_port() {
        let (_ring, mut port, mut input) = log_pair(8);
        let subscriber = tracing_subscriber::registry().with(LogLayer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("between systems");
        });
        with_log_port(&mut port, Timestamp(0), || {});
        assert!(lines(&mut input).is_empty());
    }

    #[test]
    fn test_nested_scope_restores_port() {
        let (_outer_ring, mut outer, mut outer_input) = log_pair(8);
        let (_inner_ring, mut inner, mut inner_input) = log_pair(8);
        let result = with_log_port(&mut outer, Timestamp(1), || {
            Log.info("before");
            with_log_port(&mut inner, Timestamp(2), || Log.info("inner"));
            Log.info("after");
            42
        });
        Log.info("outside");
        assert_eq!(result, 42);
        let outer = lines(&mut outer_input);
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[0].message, "before");
        assert_eq!(outer[1].message, "after");
        assert!(outer.iter().all(|line| line.timestamp == Timestamp(1)));
        let inner = lines(&mut inner_input);
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0].message, "inner");
        assert_eq!(inner[0].timestamp, Timestamp(2));
    }

    #[test]
    fn test_callback_panic_restores_port() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let (_outer_ring, mut outer, mut outer_input) = log_pair(8);
        let (_inner_ring, mut inner, mut inner_input) = log_pair(8);
        with_log_port(&mut outer, Timestamp(1), || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                with_log_port(&mut inner, Timestamp(2), || {
                    Log.info("inner");
                    // PANIC Safety: caught to verify scope cleanup.
                    panic!("callback failed");
                });
            }));
            assert!(result.is_err());
            drop(inner);
            Log.info("outer");
        });
        drop(outer);
        Log.info("outside");
        assert!(CURRENT_PORT.get().is_none());
        assert_eq!(lines(&mut inner_input).len(), 1);
        let outer = lines(&mut outer_input);
        assert_eq!(outer.len(), 1);
        assert_eq!(outer[0].message, "outer");
    }

    #[test]
    fn test_thread_local_scopes() {
        let (_ring, mut port, mut input) = log_pair(8);
        with_log_port(&mut port, Timestamp(1), || {
            let worker = std::thread::spawn(|| {
                assert!(CURRENT_PORT.get().is_none());
                let (_ring, mut port, mut input) = log_pair(8);
                with_log_port(&mut port, Timestamp(2), || Log.info("worker"));
                lines(&mut input)
            });
            Log.info("main");
            let worker = worker.join().expect("worker completed");
            assert_eq!(worker.len(), 1);
            assert_eq!(worker[0].timestamp, Timestamp(2));
            assert_eq!(worker[0].message, "worker");
            Log.info("main after worker");
        });
        let main = lines(&mut input);
        assert_eq!(main.len(), 2);
        assert!(main.iter().all(|line| line.timestamp == Timestamp(1)));
    }

    #[test]
    fn test_formatting_reentrancy() {
        struct Recursive;

        impl core::fmt::Debug for Recursive {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                Log.info("recursive direct log");
                tracing::info!("recursive tracing event");
                f.write_str("formatted")
            }
        }

        let (_ring, mut port, mut input) = log_pair(8);
        let subscriber = tracing_subscriber::registry().with(LogLayer);
        with_log_port(&mut port, Timestamp(3), || {
            tracing::subscriber::with_default(subscriber, || {
                tracing::info!(value = ?Recursive, "outer");
            });
            Log.info("after formatting");
        });
        let seen = lines(&mut input);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].message, "outer");
        assert_eq!(seen[0].fields, vec![("value".into(), "formatted".into())]);
        assert_eq!(seen[1].message, "after formatting");
    }

    #[test]
    fn test_formatting_panic_restores_port() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        struct Panics;

        impl core::fmt::Debug for Panics {
            fn fmt(&self, _: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                // PANIC Safety: caught to verify the temporarily removed slot.
                panic!("formatting failed");
            }
        }

        let (_ring, mut port, mut input) = log_pair(8);
        let subscriber = tracing_subscriber::registry().with(LogLayer);
        with_log_port(&mut port, Timestamp(4), || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                tracing::subscriber::with_default(subscriber, || {
                    tracing::info!(value = ?Panics);
                });
            }));
            assert!(result.is_err());
            Log.info("after panic");
        });
        let seen = lines(&mut input);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].message, "after panic");
        assert_eq!(seen[0].timestamp, Timestamp(4));
    }

    /// The drop count survives a full ring and is written once space is
    /// available again.
    #[test]
    fn test_log_overflow_report() {
        let padded = "p".repeat(LogEvent::MAX_LEN / 2);
        let (_ring, mut port, mut input) = log_pair(4);
        let records = ring_capacity(LogEvent::MAX_LEN, 4).expect("valid")
            / frame_len(encoded_len(&padded, Timestamp(1)));
        let mut log = Log;
        with_log_port(&mut port, Timestamp(1), || {
            for _ in 0..records + 3 {
                log.info(padded.clone());
            }
        });
        let seen = lines(&mut input);
        assert_eq!(seen.len(), records);
        assert!(seen.iter().all(|l| l.level == LogLevel::Info));

        // The reader releases what it drained on its next call, freeing the ring.
        assert!(lines(&mut input).is_empty());
        with_log_port(&mut port, Timestamp(2), || {});
        let seen = lines(&mut input);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].level, LogLevel::Warn);
        assert_eq!(seen[0].fields, vec![("dropped".into(), "3".into())]);

        with_log_port(&mut port, Timestamp(3), || {});
        assert!(lines(&mut input).is_empty());
    }

    /// The encoded length of the line `Log::info(message)` writes.
    fn encoded_len(message: &str, now: Timestamp) -> usize {
        let event = LogEvent::line(now, LogLevel::Info, message.to_string(), Vec::new());
        let mut buf = vec![0u8; LogEvent::MAX_LEN];
        event.encode(&mut buf).expect("encodes").len()
    }
}
