//! Lowers `log.info(..)` and the others like it.
//!
//! Text stays in the manifest. A record holds only which call made it and the
//! values of its fields, so logging formats nothing and allocates nothing.

use super::sequences::usize_;
use super::*;
use crate::link::field_type;
use crate::manifest::{Level, LogField, LogValue};
use crate::mir::{Arg, Callee, Site};
use crate::types::is_quat;

/// The most elements an array can have and be logged.
const MAX_LOGGED: u32 = 16;
/// The size of the longest text in a record.
const MAX_TEXT: u32 = 128;
/// Records start at a multiple of this, so that every field is aligned.
const RECORD_ALIGN: u32 = 8;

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
        let message = first.and_then(|(arg, rest)| match &arg.value.kind {
            ExprKind::Str(text) => Some((text.clone(), rest)),
            _ => None,
        });
        let Some((message, args)) = message else {
            return self.error(span, "this starts with its message, in quotes");
        };
        // The index of its call comes first in a record.
        let mut types = vec![Ty::Int(Int::U32)];
        let mut names = Vec::new();
        let mut values = Vec::new();
        for arg in args {
            let at = arg.value.span;
            let Some(name) = &arg.name else {
                self.error(at, "name this field, as in `rate=rate`");
                continue;
            };
            if names.iter().any(|(existing, _)| existing == name) {
                self.error(at, format!("`{name}` is logged twice"));
                continue;
            }
            if let ExprKind::Str(text) = &arg.value.kind {
                names.push((name.clone(), Some(text.clone())));
                continue;
            }
            let mut value = self.value(&arg.value, None, None);
            let short = match &value.ty {
                Ty::Struct(def) => is_quat(self.db, *def),
                ty => ty.numbers().is_some_and(|(_, dims)| {
                    crate::types::count(dims).is_none_or(|len| len <= MAX_LOGGED)
                }),
            };
            // Text is copied, up to what a line has room for.
            let ty = match (&value.ty, &value.kind) {
                (Ty::Str, Kind::View(view)) => match *view.len.kind {
                    M::Int(len) if len < i128::from(MAX_TEXT) => Some(len as u32 + 1),
                    _ => Some(MAX_TEXT),
                },
                (Ty::FrameStr(size), _) => size.known().map(|size| size.min(MAX_TEXT)),
                _ => None,
            };
            let ty = match ty {
                Some(size) => Ty::FrameStr(Dim::Known(size)),
                None => value.ty.clone(),
            };
            if !value.ty.is_scalar() && !short && !ty.is_text() {
                if value.ty != Ty::Error {
                    let ty = value.ty.display(self.db);
                    self.error(at, format!("a `{ty}` cannot be logged"));
                }
                continue;
            }
            // Evaluate fields before `Callee::Record` reserves a log slot so a
            // trap in any field cannot publish a partial/stale record (and still
            // traps when the log buffer is full).
            match &mut value.kind {
                Kind::Scalar(e) => {
                    *e = self.once(e.clone());
                }
                Kind::Memory { place, .. } => {
                    for index in &mut place.indices {
                        index.index = self.once(index.index.clone());
                        if let Some(len) = &mut index.len {
                            *len = self.once(len.clone());
                            self.out.push(Stmt::Assert(expr(
                                Scalar::Bool,
                                M::Compare(CompareOp::Lt, index.index.clone(), len.clone()),
                            )));
                            index.len = None;
                        }
                    }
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
            types.push(ty);
            names.push((name.clone(), None));
            values.push((value, self.mark(), at));
        }
        for (value, mark, _) in values.iter_mut().rev() {
            self.settle(*mark, value);
        }
        let layout = struct_layout(self.db, types.iter());
        let typed = types.iter().zip(&layout.offsets).skip(1);
        let mut next = typed.clone();
        let fields = names
            .into_iter()
            .filter_map(|(name, text)| {
                let value = match text {
                    Some(text) => LogValue::Text(text),
                    None => {
                        let (ty, offset) = next.next()?;
                        LogValue::At(*offset, field_type(self.db, ty))
                    }
                };
                Some(LogField { name, value })
            })
            .collect();
        let site = Site {
            level,
            message,
            fields,
            size: layout.size.size.next_multiple_of(RECORD_ALIGN),
            span,
        };
        let size = Arg::Value(usize_(site.size));
        let at = Place::local(self.local(Local::Scalar(Scalar::Address)));
        self.out.push(Stmt::Call {
            to: Some(at.clone()),
            callee: Callee::Record,
            args: vec![Arg::Site(site), size],
        });
        let at = expr(Scalar::Address, M::Load(at));
        let record = self.local(Local::Pointer);
        let ((), write) = self.aside(|l| {
            l.out.push(Stmt::Point {
                to: record,
                address: at.clone(),
            });
            for ((ty, offset), (value, _, span)) in typed.zip(values) {
                l.store(&Place::local(record).at(*offset), ty, value, span);
            }
        });
        let null = expr(Scalar::Address, M::Int(0));
        let fits = M::Compare(CompareOp::Ne, at, null);
        self.push_if(expr(Scalar::Bool, fits), write, Aside::default());
        Value::none()
    }
}
