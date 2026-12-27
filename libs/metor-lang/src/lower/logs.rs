//! Lowers `log.info(..)` and the others like it, and calls that send messages.
//!
//! Text stays in the manifest. A record holds only which call made it and the
//! values of its fields, so logging formats nothing and allocates nothing.

use super::calls::Slot;
use super::sequences::usize_;
use super::*;
use crate::link::field_type;
use crate::manifest::{Level, LogField, LogValue, SiteKind};
use crate::mir::{Arg, Callee, Site};
use crate::types::MAX_RECORDED;

/// Records start at a multiple of this, so that every field is aligned.
const RECORD_ALIGN: u32 = 8;

/// What a record's field gets.
enum Recorded<'db> {
    Text(String),
    /// And where it was lowered.
    Value(Value<'db>, Mark, Span),
    /// A view in locals of its own.
    View(Ty<'db>, View, Span),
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
        let message = first.and_then(|(arg, rest)| match &arg.value.kind {
            ExprKind::Str(text) => Some((text.clone(), rest)),
            _ => None,
        });
        let Some((message, args)) = message else {
            return self.error(span, "this starts with its message, in quotes");
        };
        let mut fields: Vec<(String, Recorded<'db>)> = Vec::new();
        for arg in args {
            let at = arg.value.span;
            let Some(name) = &arg.name else {
                self.error(at, "name this field, as in `rate=rate`");
                continue;
            };
            if fields.iter().any(|(existing, _)| existing == name) {
                self.error(at, format!("`{name}` is logged twice"));
                continue;
            }
            if let ExprKind::Str(text) = &arg.value.kind {
                fields.push((name.clone(), Recorded::Text(text.clone())));
                continue;
            }
            // An integer literal has no type of its own.
            let want = is_literal(&arg.value).then_some(Ty::Int(Int::I64));
            let value = self.value(&arg.value, want.as_ref(), None);
            let short = value
                .ty
                .floats()
                .is_some_and(|(_, len)| len.is_none_or(|len| len <= MAX_RECORDED));
            if !value.ty.is_scalar() && !short {
                if value.ty != Ty::Error {
                    let ty = value.ty.display(self.db);
                    self.error(at, format!("a `{ty}` cannot be logged"));
                }
                continue;
            }
            let value = self.hold(value, at);
            fields.push((name.clone(), value));
        }
        self.record(SiteKind::Line(level), message, fields, span);
        Value::none()
    }

    /// Lowers a call of the `@message` function `def`.
    pub(super) fn send(&mut self, def: Def<'db>, args: &[syntax::Arg], span: Span) -> Value<'db> {
        let Some(instance) = self.specialize(def, 0, args, span, None) else {
            return Value::error();
        };
        let params = &signature(self.db, instance).params;
        let slots: Vec<_> = params.iter().map(Slot::param).collect();
        let (bound, order) = self.bind_ordered(&slots, args, span);
        let mut fields: Vec<_> = params.iter().map(|_| None).collect();
        for (index, arg) in order {
            fields[index] = self.sent(arg, &params[index].ty);
        }
        for ((field, param), bound) in fields.iter_mut().zip(params).zip(bound) {
            if bound.is_none()
                && let Some(default) = &param.default
            {
                self.expand(def, |l| {
                    l.elsewhere(def.file(l.db), |l| *field = l.sent(default, &param.ty));
                });
            }
        }
        let fields = params.iter().zip(fields);
        let fields = fields.filter_map(|(param, field)| Some((param.name.clone(), field?)));
        let name = def.name(self.db).to_string();
        self.record(SiteKind::Message, name, fields.collect(), span);
        Value::none()
    }

    /// Lowers what a message's parameter of type `ty` gets.
    fn sent(&mut self, arg: &syntax::Expr, ty: &Ty<'db>) -> Option<Recorded<'db>> {
        let at = arg.span;
        match ty {
            Ty::Error => {
                self.value(arg, None, None);
                None
            }
            Ty::Str => self.text(arg).map(Recorded::Text),
            Ty::Slice(_) => {
                let view = self.view(arg, ty)?;
                // Locals of its own, which nothing evaluated later changes.
                let held = self.new_view(Label::Temp, ty);
                self.set_view(held.at.local, held.root, view);
                Some(Recorded::View(ty.clone(), held, at))
            }
            _ if ty.is_scalar() => {
                let value = Value::scalar(ty.clone(), self.scalar(arg, ty));
                Some(self.hold(value, at))
            }
            _ => {
                let value = self.value(arg, Some(ty), None);
                if value.ty != *ty {
                    self.mismatch(at, ty, &value.ty);
                    return None;
                }
                Some(self.hold(value, at))
            }
        }
    }

    /// Reads literal text.
    pub(super) fn text(&mut self, e: &syntax::Expr) -> Option<String> {
        if let ExprKind::Str(text) = &e.kind {
            return Some(text.clone());
        }
        self.error(e.span, "this is text, written here in quotes");
        None
    }

    /// Evaluates a field before `Callee::Record` reserves a slot, so a trap in
    /// any field cannot publish a partial or stale record (and still traps when
    /// the buffer is full).
    fn hold(&mut self, mut value: Value<'db>, at: Span) -> Recorded<'db> {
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
            _ => {}
        }
        Recorded::Value(value, self.mark(), at)
    }

    fn record(
        &mut self,
        kind: SiteKind,
        message: String,
        mut recorded: Vec<(String, Recorded<'db>)>,
        span: Span,
    ) {
        for (_, field) in recorded.iter_mut().rev() {
            if let Recorded::Value(value, mark, _) = field {
                self.settle(*mark, value);
            }
        }
        // The index of its call comes first in a record.
        let mut types = vec![Ty::Int(Int::U32)];
        types.extend(recorded.iter().filter_map(|(_, field)| match field {
            Recorded::Text(_) => None,
            Recorded::Value(value, ..) => Some(value.ty.clone()),
            Recorded::View(ty, ..) => Some(ty.clone()),
        }));
        let layout = struct_layout(self.db, types.iter());
        let mut offsets = layout.offsets.iter().skip(1).copied();
        let mut fields = Vec::with_capacity(recorded.len());
        let mut stored = Vec::new();
        for (name, field) in recorded {
            let value = match &field {
                Recorded::Text(text) => LogValue::Text(text.clone()),
                Recorded::Value(Value { ty, .. }, ..) | Recorded::View(ty, ..) => {
                    let Some(offset) = offsets.next() else { break };
                    let ty = field_type(self.db, ty);
                    stored.push((offset, field));
                    LogValue::At(offset, ty)
                }
            };
            fields.push(LogField { name, value });
        }
        let site = Site {
            kind,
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
            for (offset, field) in stored {
                let to = Place::local(record).at(offset);
                match field {
                    Recorded::Text(_) => {}
                    Recorded::Value(value, _, span) => {
                        let ty = value.ty.clone();
                        l.store(&to, &ty, value, span);
                    }
                    Recorded::View(_, view, span) => {
                        l.events.push(Event::Read(Path::root(view.root), span));
                        let len = to.at(VIEW_LEN);
                        let address = expr(Scalar::Address, M::Address(view.at));
                        l.out.push(Stmt::Assign(to, address));
                        l.out.push(Stmt::Assign(len, view.len));
                    }
                }
            }
        });
        let null = expr(Scalar::Address, M::Int(0));
        let fits = M::Compare(CompareOp::Ne, at, null);
        self.push_if(expr(Scalar::Bool, fits), write, Aside::default());
    }
}
