//! Checks `with`, which becomes calls of `__enter__` and `__exit__`.
//!
//! What it enters is a variable without a name, which borrows the value until the last
//! `__exit__`. So the borrow checker needs no rules for this.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::{Checker, Expr, ExprKind, Mode, Ty, VarKind};
use crate::syntax::{Span, name_of};
use crate::tree::Stmt;
use crate::types::{ENTER, EXIT, Instance, conforms, signature};

/// A `with` around what is checked now.
pub(super) struct Entered<'db> {
    value: Expr<'db>,
    exit: Instance<'db>,
    /// How many loops are around it.
    loops: usize,
}

impl<'db> Checker<'db> {
    /// Checks the block of a `with`. Each item is in the one before it.
    pub(super) fn stmt_with(
        &mut self,
        items: &[ast::WithItem],
        body: &[ast::Stmt],
        out: &mut Vec<Stmt<'db>>,
    ) {
        let Some((item, rest)) = items.split_first() else {
            return out.extend(self.block(body));
        };
        let span = item.context_expr.range();
        match self.enter(&item.context_expr, out) {
            Some((entered, got)) => {
                self.entered.push(entered);
                self.name_entered(got, item.optional_vars.as_deref(), out);
                self.stmt_with(rest, body, out);
                if self.known.reachable {
                    self.exit(self.entered.len() - 1, span, out);
                }
                self.entered.pop();
            }
            None => {
                self.broken = true;
                // So that nothing in the block is about this.
                if let Some(name) = item.optional_vars.as_deref().and_then(name_of)
                    && self.var(name).is_none()
                {
                    self.new_var(Some(name.into()), Ty::Error, VarKind::Local);
                }
                self.stmt_with(rest, body, out);
            }
        }
    }

    /// Calls `__enter__`. Returns what this entered, and what that returns.
    fn enter(
        &mut self,
        value: &ast::Expr,
        out: &mut Vec<Stmt<'db>>,
    ) -> Option<(Entered<'db>, Expr<'db>)> {
        let span = value.range();
        let mut value = self.expr(value);
        let ty = self.known_ty(value.ty);
        if ty == Ty::Error {
            return None;
        }
        let methods = [ENTER, EXIT].map(|name| self.method_of(ty, name, span));
        let [Some(enter), Some(exit)] = methods else {
            let ty = ty.show(self.db);
            let message = format!("a `with` needs `__enter__` and `__exit__`, which `{ty}` lacks");
            self.error(span, message);
            return None;
        };
        // Something else reports what is wrong with them.
        let (class, _) = enter.def(self.db).method(self.db)?;
        if !conforms(self.db, class) {
            return None;
        }
        let modes = [enter, exit].map(|of| signature(self.db, of.def(self.db)).params[0].mode);
        let mode = match modes.contains(&Mode::Change) {
            true => Mode::Change,
            false => Mode::Read,
        };
        if value.is_place(self.db) {
            if mode == Mode::Change {
                value = match self.changeable(value) {
                    Ok(value) => value,
                    Err(reason) => {
                        let ty = ty.show(self.db);
                        let reason = reason.split(';').next().unwrap_or_default();
                        let message = format!("this `with` needs `mut[{ty}]`, but {reason}");
                        self.error(span, message);
                        return None;
                    }
                };
                self.lend(&value);
            }
            let var = self.new_var(None, ty, VarKind::Borrow(mode));
            out.push(Stmt::Borrow(var, value));
            value = Expr::new(ty, span, ExprKind::Var(var));
        } else {
            value = self.hold(value, out);
        }
        let got = self.operate(enter, [(0, value.clone())], span);
        let loops = self.loops.len();
        Some((Entered { value, exit, loops }, got))
    }

    /// Gives what `__enter__` returned its name, if it has one.
    fn name_entered(&mut self, got: Expr<'db>, name: Option<&ast::Expr>, out: &mut Vec<Stmt<'db>>) {
        let Some(target) = name else {
            return out.push(Stmt::Eval(got));
        };
        let (ty, span) = (got.ty, target.range());
        let Some(name) = name_of(target) else {
            self.error(span, "a `with` gives its value one name");
            return;
        };
        if ty == Ty::None {
            self.error(span, "this `__enter__` returns nothing to name");
            return;
        }
        let lends = match &got.kind {
            ExprKind::Call(callee, _) => signature(self.db, callee.def(self.db)).lends,
            _ => None,
        };
        out.extend(match lends {
            Some(mode) => {
                let var = self.borrower(name, span, ty, VarKind::Borrow(mode));
                var.map(|var| {
                    self.known.present.remove(&var);
                    Stmt::Borrow(var, got)
                })
            }
            None => self.set(name, span, got),
        });
    }

    /// Calls `__exit__` for each `with` that is in at least `loops` loops, from the
    /// inside out. What is at `span` leaves those.
    pub(super) fn leave(&mut self, loops: usize, span: Span, out: &mut Vec<Stmt<'db>>) {
        for i in (0..self.entered.len()).rev() {
            if self.entered[i].loops >= loops {
                self.exit(i, span, out);
            }
        }
    }

    fn exit(&mut self, i: usize, span: Span, out: &mut Vec<Stmt<'db>>) {
        let Entered { value, exit, .. } = &self.entered[i];
        let (value, exit) = (value.clone(), *exit);
        let call = self.operate(exit, [(0, Expr { span, ..value })], span);
        out.push(Stmt::Eval(call));
    }

    /// Works out what a `return` in a `with` returns before each `__exit__` runs.
    pub(super) fn return_from_with(
        &mut self,
        value: Option<Expr<'db>>,
        span: Span,
        out: &mut Vec<Stmt<'db>>,
    ) -> Option<Expr<'db>> {
        let value = value.and_then(|value| match (self.lends, value.ty) {
            (_, Ty::Error) => Some(value),
            (_, Ty::None) => {
                out.push(Stmt::Eval(value));
                None
            }
            (Some(mode), ty) => {
                let var = self.new_var(None, ty, VarKind::Borrow(mode));
                let place = Expr::new(ty, value.span, ExprKind::Var(var));
                out.push(Stmt::Borrow(var, value));
                Some(place)
            }
            (None, _) => {
                let place = self.hold(value, out);
                Some(self.take(place))
            }
        });
        self.leave(0, span, out);
        value
    }
}
