//! Writes out short loops, such as one over a small array, for every backend. Then
//! each index is known, and so is that it is in bounds.
//!
//! This goes through a function as if it ran it, with the integers that are known.

use crate::mir::{CompareOp, Expr, ExprKind, Function, Home, Op, Place, Scalar, Stmt};

/// The most statements and expressions that a loop can become. It has room for the
/// product of a 3x3 matrix and a vector.
const MAX_SIZE: usize = 160;

/// Writes out the loops in `function` that are short and end after a known number of
/// times.
pub(crate) fn unroll(function: &mut Function<'_>) {
    let mut unroller = Unroller {
        known: vec![None; function.locals.len()],
        is_register: Vec::with_capacity(function.locals.len()),
    };
    for local in &function.locals {
        let is_register = matches!(local.home, Home::Register(_));
        unroller.is_register.push(is_register);
    }
    let mut body = unroller.block(&function.body);
    // All else than a register can be read through a pointer.
    let is_register = unroller.is_register.iter();
    let mut is_read: Vec<_> = is_register.map(|is_register| !is_register).collect();
    mark_read(&body, &mut is_read);
    drop_unread(&mut body, &is_read);
    function.body = body;
}

struct Unroller {
    is_register: Vec<bool>,
    /// The integer in each register, if it is known.
    known: Vec<Option<i128>>,
}

impl Unroller {
    fn block<'db>(&mut self, stmts: &[Stmt<'db>]) -> Vec<Stmt<'db>> {
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            self.stmt(stmt, &mut out);
        }
        out
    }

    fn stmt<'db>(&mut self, stmt: &Stmt<'db>, out: &mut Vec<Stmt<'db>>) {
        let mut stmt = stmt.clone();
        match &mut stmt {
            Stmt::Set(to, value, _) => {
                self.expr(value);
                self.place(to);
                if self.is_register[to.local] {
                    self.known[to.local] = match value.kind {
                        ExprKind::Int(value) => Some(value),
                        _ => None,
                    };
                }
            }
            Stmt::New(place, ..) | Stmt::Borrow { place, .. } | Stmt::Open(_, place, _) => {
                self.place(place);
            }
            Stmt::Copy { to, from, .. } => {
                self.place(to);
                self.place(from);
            }
            Stmt::Check(test) => {
                self.expr(test);
                if test.kind == ExprKind::Bool(true) {
                    return;
                }
            }
            Stmt::Call { to, args, .. } => {
                for arg in args {
                    self.expr(arg);
                }
                if let Some(to) = to {
                    self.known[*to] = None;
                }
            }
            Stmt::Return(Some(value), _) => self.expr(value),
            Stmt::If {
                test,
                then,
                or_else,
            } => {
                self.expr(test);
                if let ExprKind::Bool(test) = test.kind {
                    out.extend(self.block(if test { then } else { or_else }));
                    return;
                }
                let before = self.known.clone();
                *then = self.block(then);
                let after = std::mem::replace(&mut self.known, before);
                *or_else = self.block(or_else);
                for (known, other) in self.known.iter_mut().zip(after) {
                    known.take_if(|known| Some(*known) != other);
                }
            }
            Stmt::Loop(body) => {
                let before = self.known.clone();
                if let Some(all) = self.write_out(body) {
                    out.extend(all);
                    return;
                }
                self.known = before;
                self.forget(body);
                let before = self.known.clone();
                *body = self.block(body);
                self.known = before;
            }
            Stmt::Null(_) | Stmt::Return(None, _) | Stmt::Break(_) | Stmt::Continue(_) => {}
        }
        out.push(stmt);
    }

    /// Goes through a loop until it ends, unless that takes too long or depends on what
    /// is not known.
    fn write_out<'db>(&mut self, body: &[Stmt<'db>]) -> Option<Vec<Stmt<'db>>> {
        // What lowering makes of a `while`.
        let (first, rest) = body.split_first()?;
        let Stmt::If { test, then, .. } = first else {
            return None;
        };
        let (Stmt::Break(0), end) = then.split_last()? else {
            return None;
        };
        if jumps_out(end, 0) || jumps_out(rest, 0) {
            return None;
        }
        let mut all = Vec::new();
        for times in 0.. {
            let mut test = test.clone();
            self.expr(&mut test);
            match test.kind {
                ExprKind::Bool(true) => break,
                ExprKind::Bool(false) => all.extend(self.block(rest)),
                _ => return None,
            }
            if size(&all) + times > MAX_SIZE {
                return None;
            }
        }
        all.extend(self.block(end));
        Some(all)
    }

    /// Forgets what `stmts` can change.
    fn forget(&mut self, stmts: &[Stmt<'_>]) {
        for stmt in stmts {
            match stmt {
                Stmt::Set(to, ..) => self.known[to.local] = None,
                Stmt::Call { to: Some(to), .. } => self.known[*to] = None,
                _ => {}
            }
            for inner in stmt.blocks() {
                self.forget(inner);
            }
        }
    }

    /// Moves each index that is known into the offset.
    fn place(&self, place: &mut Place<'_>) {
        let mut added = 0_u32;
        place.indices.retain(|(index, stride)| {
            let Some(index) = self.known[*index] else {
                return true;
            };
            // One that is too large is out of bounds, and trapped before this.
            added = added.saturating_add((index as u32).saturating_mul(*stride));
            false
        });
        place.offset = place.offset.saturating_add(added);
    }

    /// Works out what is known of `e`.
    fn expr(&self, e: &mut Expr<'_>) {
        for part in e.parts_mut() {
            self.expr(part);
        }
        let int = |value| match e.ty {
            Scalar::Int(int) if int.contains(value) => Some(ExprKind::Int(value)),
            _ => None,
        };
        let found = match &mut e.kind {
            ExprKind::Load(place, _) if self.is_register[place.local] => {
                self.known[place.local].map(ExprKind::Int)
            }
            ExprKind::Load(place, _) | ExprKind::Pointer(place, _) => {
                self.place(place);
                None
            }
            ExprKind::Convert(a) => match a.kind {
                ExprKind::Int(a) => int(a),
                _ => None,
            },
            ExprKind::Not(a) => match a.kind {
                ExprKind::Bool(a) => Some(ExprKind::Bool(!a)),
                _ => None,
            },
            ExprKind::Binary(op, sides) => match (*op, &sides[0].kind, &sides[1].kind) {
                (Op::Add, ExprKind::Int(a), ExprKind::Int(b)) => int(a + b),
                (Op::Sub, ExprKind::Int(a), ExprKind::Int(b)) => int(a - b),
                _ => None,
            },
            ExprKind::Compare(op, sides) => match (&sides[0].kind, &sides[1].kind) {
                (ExprKind::Int(a), ExprKind::Int(b)) => Some(ExprKind::Bool(match op {
                    CompareOp::Eq => a == b,
                    CompareOp::Ne => a != b,
                    CompareOp::Lt => a < b,
                    CompareOp::Le => a <= b,
                    CompareOp::Gt => a > b,
                    CompareOp::Ge => a >= b,
                })),
                _ => None,
            },
            ExprKind::If(parts) => match parts[0].kind {
                ExprKind::Bool(true) => Some(parts[1].kind.clone()),
                ExprKind::Bool(false) => Some(parts[2].kind.clone()),
                _ => None,
            },
            _ => None,
        };
        if let Some(kind) = found {
            e.kind = kind;
        }
    }
}

/// Whether anything in here goes to a loop that is this many loops around it, or
/// further out.
fn jumps_out(stmts: &[Stmt<'_>], inside: u32) -> bool {
    stmts.iter().any(|stmt| match stmt {
        Stmt::Break(out) | Stmt::Continue(out) => *out >= inside,
        Stmt::Loop(body) => jumps_out(body, inside + 1),
        _ => stmt.blocks().iter().any(|inner| jumps_out(inner, inside)),
    })
}

/// How many statements and expressions there are.
pub(crate) fn size(stmts: &[Stmt<'_>]) -> usize {
    let sizes = stmts.iter().map(|stmt| {
        let exprs = stmt.exprs().iter().map(expr_size);
        let blocks = stmt.blocks().into_iter().map(size);
        exprs.chain(blocks).sum::<usize>()
    });
    stmts.len() + sizes.sum::<usize>()
}

fn expr_size(e: &Expr<'_>) -> usize {
    1 + e.parts().into_iter().map(expr_size).sum::<usize>()
}

/// Notes which registers anything reads.
fn mark_read(stmts: &[Stmt<'_>], is_read: &mut [bool]) {
    for stmt in stmts {
        for place in stmt.places() {
            mark_indices(place, is_read);
        }
        if let Stmt::Copy {
            count: Some(count), ..
        } = stmt
        {
            is_read[*count] = true;
        }
        for e in stmt.exprs() {
            mark_expr(e, is_read);
        }
        for inner in stmt.blocks() {
            mark_read(inner, is_read);
        }
    }
}

fn mark_expr(e: &Expr<'_>, is_read: &mut [bool]) {
    if let ExprKind::Load(place, _) | ExprKind::Pointer(place, _) = &e.kind {
        is_read[place.local] = true;
        mark_indices(place, is_read);
    }
    for part in e.parts() {
        mark_expr(part, is_read);
    }
}

fn mark_indices(place: &Place<'_>, is_read: &mut [bool]) {
    for (index, _) in &place.indices {
        is_read[*index] = true;
    }
}

/// Drops where integers go to registers that nothing reads, as what counted a loop.
fn drop_unread(stmts: &mut Vec<Stmt<'_>>, is_read: &[bool]) {
    stmts.retain_mut(|stmt| {
        for inner in stmt.blocks_mut() {
            drop_unread(inner, is_read);
        }
        match stmt {
            Stmt::Set(to, value, _) => is_read[to.local] || !matches!(value.kind, ExprKind::Int(_)),
            _ => true,
        }
    });
}
