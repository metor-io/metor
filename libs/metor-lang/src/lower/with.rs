//! Lowers `with`, and what a function lends to be changed.

use super::*;
use crate::types::{init, is_host_made, method_of};

impl<'db> Lower<'db> {
    /// Lowers `with value as name:`.
    ///
    /// What it enters is a variable without a name, which borrows `value` if
    /// that is a place. So nothing else can use it until `__exit__` has.
    pub(super) fn stmt_with(
        &mut self,
        value: &syntax::Expr,
        name: Option<&(String, Span)>,
        body: &[syntax::Stmt],
        span: Span,
    ) {
        let named = match self.enter(value, name) {
            Some((scope, named)) => {
                self.scopes.push(scope);
                self.block(body);
                if self.flow.reachable {
                    self.exit(self.scopes.len() - 1, span);
                }
                self.scopes.pop();
                named
            }
            None => {
                // Already reported, so that nothing in the body is about this.
                if let Some((name, span)) = name
                    && self.var_named(name).is_none()
                {
                    self.declare(name, *span, Ty::Error, Place::local(0));
                }
                return self.block(body);
            }
        };
        // It is of no use once that ran, so another `with` can take the name.
        if let Some(var) = named {
            self.vars[var].name.clear();
            self.vars[var].needs_field_init = false;
        }
    }

    /// Calls `__enter__`. Returns the scope, and the variable that ends with it.
    fn enter(
        &mut self,
        value: &syntax::Expr,
        name: Option<&(String, Span)>,
    ) -> Option<(Scope, Option<usize>)> {
        let before = self.events.len();
        let loc = self.loc(value);
        let ty = loc.value.ty.clone();
        if ty == Ty::Error {
            return None;
        }
        let shown = ty.display(self.db);
        let method = |name| match ty {
            Ty::Struct(of) => method_of(self.db, of, name),
            _ => None,
        };
        let (Some(enter), Some(exit)) = (method("__enter__"), method("__exit__")) else {
            let message =
                format!("a `with` needs `__enter__` and `__exit__`, which `{shown}` lacks");
            self.error(value.span, message);
            return None;
        };
        let modes = [enter, exit].map(|(def, owner)| {
            let method = Instance::new(self.db, def, owner.args(self.db).to_vec());
            let this = signature(self.db, method).params.first();
            this.map(|this| this.mode)
        });
        if modes.contains(&Some(Mode::Own)) {
            let message =
                "`__enter__` and `__exit__` cannot take `own[Self]`; the `with` needs both";
            self.error(value.span, message);
            return None;
        }
        let entered = match (&loc.value.kind, &loc.value.path) {
            (
                Kind::Memory {
                    place,
                    owned: false,
                },
                Some(path),
            ) => {
                let mutable = modes.contains(&Some(Mode::Mut));
                if mutable && let Some(reason) = self.refusal(&loc) {
                    let reason = reason.split(';').next().unwrap_or_default();
                    let message = format!("this `with` needs `mut[{shown}]`, but {reason}");
                    self.error(value.span, message);
                    return None;
                }
                let (place, path) = (place.clone(), path.clone());
                let view = Ty::Slice(Box::new(ty.clone()));
                let from = self.lend_all(ty.clone(), Some(path), view, mutable, value.span, before);
                self.new_borrow("", ty.clone(), place, from, mutable.then_some(value.span))
            }
            _ => {
                self.declare_value("", value.span, None, loc.value, value.span);
                self.vars.len() - 1
            }
        };
        let root = self.vars[entered].root as usize;
        self.roots[root].label = Label::With;
        self.entering = true;
        let got = self.call_on(entered, "__enter__", value.span);
        self.entering = false;
        let mut scope = Scope {
            entered,
            new: None,
            loops: self.loops.len(),
        };
        let root = got.path.as_ref().map(|path| path.root);
        let lends = if root.is_some_and(|root| self.lent.contains(&root)) {
            signature(
                self.db,
                Instance::new(self.db, enter.0, enter.1.args(self.db).to_vec()),
            )
            .lends
        } else {
            None
        };
        let named = match (lends, name) {
            (Some(lends), Some((name, span))) => {
                if self.var_named(name).is_some() {
                    let message = format!("`{name}` is something else already; use another name");
                    self.error(*span, message);
                    return None;
                }
                let Kind::Memory { place, .. } = got.kind else {
                    return None;
                };
                let of = got.ty;
                let view = Ty::Slice(Box::new(of.clone()));
                let from = self.lend_all(of.clone(), got.path, view, true, *span, before);
                let var = self.new_borrow(name, of.clone(), place, from, Some(*span));
                if lends == Lends::New {
                    self.start(var, &of, *span)?;
                    scope.new = Some(var);
                }
                Some(var)
            }
            (Some(Lends::New), None) => {
                self.error(value.span, "name this with `as`, to fill it in");
                return None;
            }
            (_, None) => None,
            (None, Some((_, span))) if got.ty == Ty::None => {
                let message = format!("`__enter__` of `{shown}` returns nothing to name");
                self.error(*span, message);
                return None;
            }
            (None, Some((name, span))) => {
                self.set(name, *span, None, got, *span);
                None
            }
        };
        Some((scope, named))
    }

    /// Makes `var` a `new[T]`, which has only the fields with a default.
    fn start(&mut self, var: usize, ty: &Ty<'db>, span: Span) -> Option<()> {
        let of = match ty {
            Ty::Struct(of) if init(self.db, *of).is_none() && !is_host_made(self.db, ty) => *of,
            Ty::Error => return None,
            _ => {
                let ty = ty.display(self.db);
                let message = format!("a `{ty}` cannot be filled in field by field");
                self.error(span, message);
                return None;
            }
        };
        let to = Place::local(self.vars[var].local);
        let layout = layout(self.db, of);
        let fields = class(self.db, of).fields.iter().zip(&layout.offsets);
        for (at, (field, offset)) in fields.enumerate() {
            let slot = FieldSlot { var, field: at };
            if self.fill_default(field, &to.offset_by(*offset)) {
                self.flow.fields.insert(slot);
            } else {
                // From an earlier turn of a loop.
                self.flow.fields.remove(&slot);
            }
        }
        self.zero_padding(&to, layout);
        self.vars[var].needs_field_init = true;
        Some(())
    }

    /// Runs `__exit__` for each `with` that is in at least `loops` loops, which
    /// what is at `span` leaves.
    pub(super) fn leave(&mut self, loops: usize, span: Span) {
        for scope in (0..self.scopes.len()).rev() {
            if self.scopes[scope].loops < loops {
                break;
            }
            self.exit(scope, span);
        }
    }

    fn exit(&mut self, scope: usize, span: Span) {
        let Scope { entered, new, .. } = self.scopes[scope];
        if let Some(new) = new {
            self.check_filled(new, span);
        }
        self.call_on(entered, "__exit__", span);
    }

    /// Calls a method that takes nothing on a variable.
    fn call_on(&mut self, var: usize, name: &str, span: Span) -> Value<'db> {
        let before = self.events.len();
        let receiver = self.variable(var, span);
        match receiver.value.ty {
            Ty::Struct(of) => self.call_method(
                Receiver {
                    loc: receiver,
                    span,
                    events_before: before,
                },
                of,
                name,
                &[],
                span,
                None,
                None,
            ),
            _ => Value::error(),
        }
    }

    /// Lowers what a function that lends its result returns, which is a place
    /// that its caller can then change. Returns what has its loans.
    pub(super) fn lend_result_of(
        &mut self,
        value: &syntax::Expr,
        returns: &Ty<'db>,
    ) -> Option<u32> {
        let Ty::Slice(ty) = returns else {
            return None;
        };
        let before = self.events.len();
        let loc = self.loc(value);
        if loc.value.ty == Ty::Error {
            return None;
        }
        if loc.value.ty != **ty {
            self.mismatch(value.span, ty, &loc.value.ty);
            return None;
        }
        let reason = match loc.access {
            Access::Temp => {
                Some("this lends its result, so return something that has a name".into())
            }
            _ => self.refusal(&loc),
        };
        if let Some(reason) = reason {
            self.error(value.span, reason);
            return None;
        }
        let (Kind::Memory { place, .. }, Some(path)) = (loc.value.kind, loc.value.path) else {
            return None;
        };
        let ty = (**ty).clone();
        let root = self.lend_all(ty, Some(path), returns.clone(), true, value.span, before);
        let view = View {
            at: place,
            len: Expr::int(USIZE, 1),
            root,
        };
        self.store_view(&Place::local(0), view);
        Some(root)
    }
}
