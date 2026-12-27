//! Lowers byte literals, and what is searched for in bytes.

use super::sequences::usize_;
use super::*;
use crate::db::{Project, defs};
use crate::mir::{Arg, Callee};
use crate::types::{MAX_LEN, list_items};

const U8: Ty<'static> = Ty::Int(Int::U8);

/// Methods of anything that a `Slice[u8]` can view, which the prelude has.
pub(super) const BYTES_METHODS: [&str; 4] = ["startswith", "endswith", "find", "strip"];

impl<'db> Lower<'db> {
    /// A function of the prelude.
    pub(super) fn prelude(&self, name: &str) -> Def<'db> {
        let prelude = Project::get(self.db).prelude(self.db);
        let mut defs = defs(self.db, prelude).iter();
        let def = defs.find(|def| def.name(self.db) == name);
        *def.unwrap_or_else(|| panic!("the prelude has `{name}`"))
    }

    /// Makes a pointer to `bytes`, which the module holds.
    pub(super) fn data(&mut self, bytes: &[u8]) -> Place {
        let local = self.local(Local::Pointer);
        // Even an empty view has an address.
        let bytes = if bytes.is_empty() { &[0] } else { bytes };
        self.out.push(Stmt::Point {
            to: local,
            address: expr(Scalar::Address, M::Data(bytes.into())),
        });
        Place::local(local)
    }

    /// A view of `bytes`, which borrows nothing.
    pub(super) fn constant_view(&mut self, bytes: &[u8], ty: Ty<'db>) -> Value<'db> {
        let at = self.data(bytes);
        let root = self.root(Label::Temp, &ty, RootKind::View);
        self.events.push(Event::View(root));
        Value {
            ty,
            kind: Kind::View(View {
                at,
                len: usize_(bytes.len() as u32),
                root,
            }),
            path: None,
        }
    }

    /// Lowers `b".."`: an array, unless a view or a list is wanted.
    pub(super) fn byte_literal(
        &mut self,
        bytes: &[u8],
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
        span: Span,
    ) -> Value<'db> {
        let len = match u32::try_from(bytes.len()) {
            Ok(len) if len <= MAX_LEN => len,
            _ => return self.error(span, format!("an array holds at most {MAX_LEN} elements")),
        };
        match want {
            Some(ty @ Ty::Slice(element)) if **element == U8 => {
                return self.constant_view(bytes, ty.clone());
            }
            Some(ty @ Ty::FixedList(element, room)) if **element == U8 => {
                // Every size is at least 1.
                if room.known().unwrap_or(1) < len {
                    let ty = ty.display(self.db);
                    let message = format!("a `{ty}` cannot hold these {len} bytes");
                    return self.error(span, message);
                }
                let to = self.target(ty, to.zip(want));
                if len > 0 {
                    let from = self.data(bytes);
                    self.out.push(Stmt::Copy {
                        to: to.at(list_items(self.size(&U8))),
                        from,
                        size: len,
                    });
                }
                self.out.push(Stmt::Assign(to.clone(), usize_(len)));
                return Value::owned(ty.clone(), to);
            }
            _ => {}
        }
        if len == 0 {
            return self.error(span, "an array has at least 1 element");
        }
        let ty = Ty::Array(Box::new(U8), vec![Dim::Known(len)]);
        let place = self.data(bytes);
        Value::memory(ty, place, None)
    }

    /// Whether a `Slice[u8]` can view a `ty`.
    pub(super) fn is_bytes(&self, ty: &Ty<'db>) -> bool {
        match ty {
            Ty::Array(element, dims) => **element == U8 && dims.len() == 1,
            Ty::FixedList(element, _) | Ty::Slice(element) => **element == U8,
            _ => false,
        }
    }

    /// Calls a function of the prelude that takes two views and gives a scalar.
    fn call_views(
        &mut self,
        name: &str,
        views: [View; 2],
        returns: &Ty<'db>,
        span: Span,
    ) -> Value<'db> {
        let mut args = Vec::with_capacity(4);
        for view in views {
            self.events.push(Event::Read(Path::root(view.root), span));
            args.push(Arg::Value(expr(Scalar::Address, M::Address(view.at))));
            args.push(Arg::Value(view.len));
        }
        let to = self.temp(returns);
        self.out.push(Stmt::Call {
            to: Some(to.clone()),
            callee: Callee::Def(Instance::plain(self.db, self.prelude(name))),
            args,
        });
        self.read(returns.clone(), to, None)
    }

    /// Lowers `a == b` for two runs of bytes that could differ in length.
    pub(super) fn same_bytes(
        &mut self,
        left: Value<'db>,
        right: Value<'db>,
        spans: [Span; 2],
    ) -> Option<mir::Expr> {
        let ty = Ty::Slice(Box::new(U8));
        let left = self.coerce(left, &ty, spans[0])?;
        let right = self.coerce(right, &ty, spans[1])?;
        match self
            .call_views("_Bytes.same", [left, right], &Ty::Bool, spans[0])
            .kind
        {
            Kind::Scalar(same) => Some(same),
            _ => None,
        }
    }
}
