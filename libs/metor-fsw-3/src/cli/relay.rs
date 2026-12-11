//! Turns a child's `--format json` lines back into events on the parent's
//! `Ui`, so a multi-target run reads as one program.

use core::time::Duration;
use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use metor_proto_wkt::LogLevel;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::diagnostic;
use super::ui::Ui;
use super::ui::event::{Event, LogLine, Source, TargetSummary};
use crate::coordinator::Location;

/// What a child's lines are shown through. Clones share the summary rows.
#[derive(Clone, Debug)]
pub struct Relay {
    ui: Ui,
    /// The deployment's targets, in order; a target's place picks its hue.
    namespaces: Arc<[String]>,
    rows: Arc<Mutex<Vec<TargetSummary>>>,
}

impl Relay {
    pub fn new(ui: Ui, namespaces: &[&str]) -> Self {
        Self {
            ui,
            namespaces: namespaces.iter().map(|ns| ns.to_string()).collect(),
            rows: Arc::default(),
        }
    }

    /// Shows one line of a child's stdout. A line that is not an event is
    /// shown as it is.
    pub fn line(&self, line: &str) {
        let shown = serde_json::from_str::<WireEvent>(line)
            .ok()
            .and_then(|event| self.emit(event));
        if shown.is_none() {
            self.output(line);
        }
    }

    /// Shows one line a child wrote to stderr.
    pub fn output(&self, line: &str) {
        self.ui.emit(Event::Output(format!("{line}\n").as_bytes()));
    }

    /// Every target's summary row so far, in deployment order.
    pub fn rows(&self) -> Vec<TargetSummary> {
        let mut rows = self.rows.lock().unwrap_or_else(|e| e.into_inner()).clone();
        rows.sort_by_key(|row| self.namespaces.iter().position(|ns| *ns == row.name));
        rows
    }

    fn emit(&self, event: WireEvent) -> Option<()> {
        match event {
            WireEvent::Log {
                secs,
                level,
                target,
                system,
                message,
                fields,
            } => {
                let target = target.as_deref().map(|name| {
                    let hue = self
                        .namespaces
                        .iter()
                        .position(|ns| ns == name)
                        .unwrap_or(0);
                    (name, hue)
                });
                let fields: Vec<(Cow<'static, str>, Cow<'static, str>)> = fields
                    .into_iter()
                    .map(|(k, v)| {
                        let text = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                        (k.into(), text.into())
                    })
                    .collect();
                self.ui.emit(Event::Log(&LogLine {
                    elapsed: secs.and_then(|s| Duration::try_from_secs_f64(s).ok()),
                    level: level.into(),
                    source: Source {
                        target,
                        system: &system,
                    },
                    message: &message,
                    fields: &fields,
                }));
            }
            WireEvent::Diagnostic {
                code,
                message,
                help,
                file,
                line,
            } => {
                let at = file.zip(line).map(|(file, line)| Location { file, line });
                self.ui.emit(Event::Diagnostic(&*diagnostic::from_parts(
                    code, message, help, at,
                )));
            }
            WireEvent::Ended { targets } => {
                let rows: Vec<TargetSummary> = targets
                    .into_iter()
                    .map(|row| {
                        Some(TargetSummary {
                            name: row.name,
                            cycles: row.cycles,
                            max_cycle: Duration::try_from_secs_f64(row.max_cycle_secs).ok()?,
                            overruns: row.overruns,
                        })
                    })
                    .collect::<Option<_>>()?;
                self.rows
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend(rows);
            }
            WireEvent::Output { text } => self.ui.emit(Event::Output(text.as_bytes())),
        }
        Some(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireEvent {
    Log {
        secs: Option<f64>,
        level: WireLevel,
        target: Option<String>,
        system: String,
        message: String,
        #[serde(default)]
        fields: Map<String, Value>,
    },
    Diagnostic {
        code: String,
        message: String,
        help: Option<String>,
        file: Option<String>,
        line: Option<u32>,
    },
    Ended {
        targets: Vec<WireSummary>,
    },
    Output {
        text: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

impl From<WireLevel> for LogLevel {
    fn from(level: WireLevel) -> Self {
        match level {
            WireLevel::Trace => Self::Trace,
            WireLevel::Debug => Self::Debug,
            WireLevel::Info => Self::Info,
            WireLevel::Warn => Self::Warn,
            WireLevel::Error => Self::Error,
        }
    }
}

#[derive(Deserialize)]
struct WireSummary {
    name: String,
    cycles: u64,
    max_cycle_secs: f64,
    overruns: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::ui::Reporter;
    use crate::cli::ui::caps::Caps;

    /// Keeps a one-line description of each event.
    struct Seen(Arc<Mutex<Vec<String>>>);

    impl Reporter for Seen {
        fn event(&mut self, event: &Event<'_>) {
            let line = match event {
                Event::Log(line) => format!(
                    "log {:?} {:?}.{} {} {:?}",
                    line.level, line.source.target, line.source.system, line.message, line.fields
                ),
                Event::Diagnostic(d) => {
                    format!("diagnostic {:?} {d}", d.code().map(|c| c.to_string()))
                }
                Event::Output(bytes) => format!("output {:?}", String::from_utf8_lossy(bytes)),
                _ => "other".into(),
            };
            self.0.lock().expect("not poisoned").push(line);
        }
    }

    fn relay() -> (Relay, Arc<Mutex<Vec<String>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let ui = Ui::with(Box::new(Seen(seen.clone())), Caps::plain());
        (Relay::new(ui, &["plant", "fsw"]), seen)
    }

    #[test]
    fn test_events_become_the_parents() {
        let (relay, seen) = relay();
        relay.line(r#"{"v":1,"type":"log","secs":1.5,"level":"warn","target":"fsw","system":"ctrl","message":"saturated","fields":{"axis":"z"}}"#);
        relay.line(r#"{"v":1,"type":"diagnostic","code":"M0501","message":"latched","help":null,"file":null,"line":null}"#);
        relay.line(r#"{"v":1,"type":"output","text":"hello\n"}"#);
        let seen = seen.lock().expect("not poisoned");
        assert_eq!(
            *seen,
            [
                r#"log Warn Some(("fsw", 1)).ctrl saturated [("axis", "z")]"#,
                r#"diagnostic Some("M0501") latched"#,
                r#"output "hello\n""#,
            ]
        );
    }

    #[test]
    fn test_anything_else_is_shown_as_it_is() {
        let (relay, seen) = relay();
        relay.line("thread 'main' panicked");
        relay.line(r#"{"v":1,"type":"log","level":"loud"}"#);
        relay.line(r#"{"v":1,"type":"mystery"}"#);
        let seen = seen.lock().expect("not poisoned");
        assert_eq!(seen.len(), 3);
        assert!(
            seen.iter().all(|line| line.starts_with("output")),
            "{seen:?}"
        );
    }

    #[test]
    fn test_summaries_gather_in_deployment_order() {
        let (relay, _) = relay();
        let ended = |name: &str, cycles| {
            format!(
                r#"{{"v":1,"type":"ended","secs":1.0,"interrupted":false,"targets":[{{"name":"{name}","cycles":{cycles},"max_cycle_secs":0.001,"overruns":0}}]}}"#
            )
        };
        relay.line(&ended("fsw", 9));
        relay.line(&ended("plant", 7));
        let names: Vec<_> = relay
            .rows()
            .into_iter()
            .map(|row| (row.name, row.cycles))
            .collect();
        assert_eq!(names, [("plant".to_string(), 7), ("fsw".to_string(), 9)]);
        relay.line(r#"{"v":1,"type":"ended","targets":[{"name":"x"}]}"#);
        assert_eq!(relay.rows().len(), 2, "a malformed row adds nothing");
    }
}
