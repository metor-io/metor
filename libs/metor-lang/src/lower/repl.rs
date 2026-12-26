//! What only the REPL can call: it wraps what is typed in these.

use super::sequences::usize_;
use super::*;

impl<'db> Lower<'db> {
    /// Lowers `_repl_show(value)`, a view of the value whatever its type, which
    /// goes to `shown`. `_repl_mark("..")` logs where a new entry starts.
    pub(super) fn repl_call(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
    ) -> Option<Value<'db>> {
        let value = match (name, args) {
            ("_repl_show", [arg]) => &arg.value,
            ("_repl_mark", _) => return Some(self.log_call("debug", args, span)),
            _ => return None,
        };
        // A literal has no type of its own.
        let want = self.is_literal(value).then(|| match self.has_float(value) {
            true => F64,
            false => Ty::Int(Int::I64),
        });
        let at = value.span;
        let value = self.value(value, want.as_ref(), None);
        if let Some(path) = &value.path {
            self.events.push(Event::Read(path.clone(), at));
        }
        self.touch(&value, at);
        let bytes = types::Size { size: 16, align: 8 };
        let place = match value.kind {
            Kind::Memory { place, .. } => place,
            Kind::Nothing | Kind::Nullable(_) => self.shown_at(bytes),
            Kind::Scalar(scalar) => {
                let place = self.shown_at(bytes);
                self.out.push(Stmt::Assign(place.clone(), scalar));
                place
            }
            Kind::View(view) => {
                let place = self.shown_at(bytes);
                let address = expr(Scalar::Address, M::Address(view.at));
                self.out.push(Stmt::Assign(place.clone(), address));
                self.out.push(Stmt::Assign(place.at(VIEW_LEN), view.len));
                place
            }
        };
        self.shown = Some(value.ty);
        // It lends nothing, so that a local's can leave the function. The REPL
        // reads it before anything else runs.
        let ty = Ty::Slice(Box::new(Ty::Int(Int::U8)));
        let root = self.root(Label::Temp, &ty, RootKind::View);
        self.events.push(Event::View(root));
        let view = View {
            at: place,
            len: usize_(1),
            root,
        };
        Some(Value {
            ty,
            kind: Kind::View(view),
            path: None,
        })
    }

    fn shown_at(&mut self, types::Size { size, align }: types::Size) -> Place {
        Place::local(self.local(Local::Memory { size, align }))
    }
}
