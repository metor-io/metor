//! Lowers `log.info(..)` and the others like it.
//!
//! Text in quotes stays in the manifest. A record holds only which call made it
//! and the values of its fields, so logging formats nothing but f-strings.

use super::format::Room;
use super::*;
use crate::describe;
use crate::manifest::{Level, LogField, LogValue};
use crate::mir::{Arg, Callee, Site};
use crate::types::is_quat;

/// The most elements an array can have and be logged.
const MAX_LOGGED: u32 = 16;
/// The size of the longest text in a record.
const MAX_TEXT: u32 = 128;
/// Records start at a multiple of this, so that every field is aligned.
const RECORD_ALIGN: u32 = 8;

enum LogEntry<'db> {
    Static(String),
    Dynamic {
        ty: Ty<'db>,
        value: Value<'db>,
        span: Span,
    },
}

struct PendingField<'db> {
    name: String,
    entry: LogEntry<'db>,
}

impl<'db> Lower<'db> {
    pub(super) fn log_call(&mut self, name: &str, args: &[syntax::Arg], span: Span) -> Value<'db> {
        let level = match name {
            "debug" => Level::Debug,
            "info" => Level::Info,
            "warn" => Level::Warn,
            "error" => Level::Error,
            _ => return self.error(span, format!("`log` has no `{name}`")),
        };
        let first = args.split_first().filter(|(arg, _)| arg.name.is_none());
        let Some((message_arg, args)) = first else {
            return self.error(span, "this starts with its message, which is text");
        };
        let at = message_arg.value.span;
        let mut message_entry = match &message_arg.value.kind {
            ExprKind::Str(text) => LogEntry::Static(text.clone()),
            _ => {
                let mut value = self.loggable(&message_arg.value);
                match logged_text(&value) {
                    Some(ty) => {
                        self.fix(&mut value);
                        LogEntry::Dynamic {
                            ty,
                            value,
                            span: at,
                        }
                    }
                    None if value.ty == Ty::Error => return Value::error(),
                    None => {
                        return self.error(at, "this starts with its message, which is text");
                    }
                }
            }
        };
        let mut pending: Vec<PendingField<'db>> = Vec::new();
        for arg in args {
            let at = arg.value.span;
            let Some(name) = &arg.name else {
                self.error(at, "name this field, as in `rate=rate`");
                continue;
            };
            if pending.iter().any(|existing| existing.name == *name) {
                self.error(at, format!("`{name}` is logged twice"));
                continue;
            }
            if let ExprKind::Str(text) = &arg.value.kind {
                pending.push(PendingField {
                    name: name.clone(),
                    entry: LogEntry::Static(text.clone()),
                });
                continue;
            }
            let mut value = self.after(
                |l| {
                    if let LogEntry::Dynamic { value, .. } = &mut message_entry {
                        l.freeze(value);
                    }
                    for field in &mut pending {
                        if let LogEntry::Dynamic { value, .. } = &mut field.entry {
                            l.freeze(value);
                        }
                    }
                },
                |l| l.loggable(&arg.value),
            );
            let short = match &value.ty {
                Ty::Struct(def) => is_quat(self.db, *def),
                ty => ty.numbers().is_some_and(|(_, dims)| {
                    crate::types::count(dims).is_none_or(|len| len <= MAX_LOGGED)
                }),
            };
            let ty = logged_text(&value).unwrap_or_else(|| value.ty.clone());
            if !value.ty.is_scalar() && !short && !ty.is_text() {
                if value.ty != Ty::Error {
                    let ty = value.ty.display(self.db);
                    self.error(at, format!("a `{ty}` cannot be logged"));
                }
                continue;
            }
            self.fix(&mut value);
            pending.push(PendingField {
                name: name.clone(),
                entry: LogEntry::Dynamic {
                    ty,
                    value,
                    span: at,
                },
            });
        }
        // The index of its call comes first in a record.
        let mut record_types = vec![Ty::Int(Int::U32)];
        if let LogEntry::Dynamic { ty, .. } = &message_entry {
            record_types.push(ty.clone());
        }
        for field in &pending {
            if let LogEntry::Dynamic { ty, .. } = &field.entry {
                record_types.push(ty.clone());
            }
        }
        let layout = struct_layout(self.db, record_types.iter());
        let mut offsets = layout.offsets.iter().copied().skip(1);
        let mut stores: Vec<(Ty<'db>, u32, Value<'db>, Span)> = Vec::new();
        let message = match message_entry {
            LogEntry::Static(text) => LogValue::Text(text),
            LogEntry::Dynamic { ty, value, span } => {
                let offset = offsets.next().expect("layout offset per dynamic entry");
                let log_val = LogValue::At(offset, describe::ty(self.db, &ty));
                stores.push((ty, offset, value, span));
                log_val
            }
        };
        let fields = pending
            .into_iter()
            .map(|field| {
                let value = match field.entry {
                    LogEntry::Static(text) => LogValue::Text(text),
                    LogEntry::Dynamic { ty, value, span } => {
                        let offset = offsets.next().expect("layout offset per dynamic entry");
                        let log_val = LogValue::At(offset, describe::ty(self.db, &ty));
                        stores.push((ty, offset, value, span));
                        log_val
                    }
                };
                LogField {
                    name: field.name,
                    value,
                }
            })
            .collect();
        let site = Site {
            level,
            message,
            fields,
            size: layout.size.size.next_multiple_of(RECORD_ALIGN),
            span,
        };
        let size = Arg::Value(Expr::usize(site.size));
        let at = Place::local(self.local(Local::Scalar(Scalar::Address)));
        self.out.push(Stmt::Call {
            to: Some(at.clone()),
            callee: Callee::Record,
            args: vec![Arg::Site(site), size],
        });
        let at = Expr::load(Scalar::Address, at);
        let record = self.local(Local::Pointer);
        let ((), write) = self.aside(|l| {
            l.out.push(Stmt::Point {
                to: record,
                address: at.clone(),
            });
            for (ty, offset, value, span) in stores {
                l.store(&Place::local(record).offset_by(offset), &ty, value, span);
            }
        });
        let null = Expr::int(Scalar::Address, 0);
        let fits = Expr::compare(CompareOp::Ne, at, null);
        self.push_if(fits, write, Aside::default());
        Value::none()
    }

    /// Lowers what a record is to hold. An f-string is cut if it is too long.
    fn loggable(&mut self, e: &syntax::Expr) -> Value<'db> {
        match &e.kind {
            ExprKind::Format(parts) => self.format(parts, Room::AtMost(MAX_TEXT), e.span),
            _ => self.value(e, None, None),
        }
    }

    /// Evaluate a value before `Callee::Record` reserves a log slot so a
    /// trap in one cannot publish a partial/stale record (and still
    /// traps when the log buffer is full).
    fn fix(&mut self, value: &mut Value<'db>) {
        match &mut value.kind {
            Kind::Scalar(e) => {
                *e = self.once(e.clone());
            }
            Kind::Memory { place, .. } => {
                self.check_place(place);
            }
            // Its place may be worked out again once the record is there.
            Kind::View(view) => {
                for index in &mut view.at.indices {
                    index.index = self.once(index.index.clone());
                }
                view.len = self.once(view.len.clone());
            }
            _ => {}
        }
    }
}

/// The type that holds `value` in a record, if it is text. Text is copied, up
/// to what a line has room for.
fn logged_text<'db>(value: &Value<'db>) -> Option<Ty<'db>> {
    let size = match (&value.ty, &value.kind) {
        (Ty::Str, Kind::View(view)) => match *view.len.kind {
            M::Int(len) if len < i128::from(MAX_TEXT) => len as u32 + 1,
            _ => MAX_TEXT,
        },
        // Every size is at least 1.
        (Ty::FrameStr(size), _) => size.known().unwrap_or(1).min(MAX_TEXT),
        _ => return None,
    };
    Some(Ty::FrameStr(Dim::Known(size)))
}
