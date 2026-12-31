//! Checks `while` and `for`, which becomes a `while`.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::{Checker, Expr, ExprKind, Known, Mode, Op, Ty, VarKind};
use crate::syntax::{Span, literal_int, name_of};
use crate::tree::{CompareOp, Stmt};

/// What a `for` does, once it is known what it goes through.
struct Plan<'a, 'db> {
    start: Expr<'db>,
    end: Expr<'db>,
    step: Step,
    /// What gets the number that it is at.
    count: Option<&'a ast::Expr>,
    /// What gets the element at that number, and what that is in. There are more
    /// of them for a `zip`.
    elements: Vec<(&'a ast::Expr, Expr<'db>)>,
}

/// How far a `for` goes each time, which is not 0.
#[derive(Clone, Copy)]
struct Step {
    size: i128,
    is_down: bool,
    span: Span,
}

impl<'db> Checker<'db> {
    pub(super) fn stmt_while(&mut self, s: &ast::StmtWhile) -> Stmt<'db> {
        self.enter_loop();
        let test = self.expect(&s.test, Ty::Bool);
        let before = self.known.clone();
        self.assume(&s.test, false);
        let mut end = std::mem::replace(&mut self.known, before);
        end.reachable &= test.kind != ExprKind::Bool(true);
        self.assume(&s.test, true);
        let body = self.block(&s.body);
        let or_else = self.end_loop(end, &s.orelse);
        Stmt::While {
            test,
            body,
            or_else,
        }
    }

    fn enter_loop(&mut self) {
        // The body may run again, after it assigned `None` to anything but what
        // it can only read.
        self.known
            .present
            .retain(|var| self.vars[*var].kind == VarKind::Param(Mode::Read));
        self.loops.push(Known::default());
    }

    /// Goes to what comes after the loop around this.
    pub(super) fn leave_loop(&mut self, known: Known) {
        let before = self.loops.pop().expect("this is in a loop");
        self.loops.push(before.join(known));
    }

    /// Checks the `else` of a loop, which runs unless a `break` ended that. Until
    /// then, this knows what is in `end`.
    fn end_loop(&mut self, end: Known, or_else: &[ast::Stmt]) -> Vec<Stmt<'db>> {
        let after_break = self.loops.pop().expect("it was pushed at its start");
        self.known = end;
        // A `break` in here ends the loop around this one.
        let or_else = self.block(or_else);
        self.known = after_break.join(std::mem::take(&mut self.known));
        or_else
    }

    /// Checks a `for`. A variable without a name counts, and is one step further
    /// before the body starts, so that a `continue` needs nothing else.
    pub(super) fn stmt_for(&mut self, s: &ast::StmtFor, out: &mut Vec<Stmt<'db>>) {
        if !self.can_name_all(&s.target) {
            return;
        }
        let Some(plan) = self.plan(&s.target, &s.iter, out) else {
            return self.go_on(s);
        };
        let (ty, span) = (plan.start.ty, s.iter.range());
        let count = self.new_var(None, ty, VarKind::Local);
        let count = Expr::new(ty, span, ExprKind::Var(count));
        out.push(Stmt::Set(count.clone(), plan.start));
        let end = self.hold(plan.end, out);

        self.enter_loop();
        let before = self.known.clone();
        let mut body = Vec::new();
        if let Some(target) = plan.count {
            self.assign_part(target, count.clone(), &mut body);
        }
        for (target, array) in plan.elements {
            let element = self.element_class(array, count.clone(), target.range());
            self.name_element(target, element, &mut body);
        }
        let next = plan.step.after(&count, &end);
        body.push(Stmt::Set(count.clone(), next));
        body.extend(self.block(&s.body));
        let or_else = self.end_loop(before, &s.orelse);
        out.push(Stmt::While {
            test: plan.step.is_before(count, end),
            body,
            or_else,
        });
    }

    fn can_name_all(&mut self, target: &ast::Expr) -> bool {
        match target {
            ast::Expr::Tuple(all) => all.elts.iter().all(|target| self.can_name_all(target)),
            target => name_of(target).is_none_or(|name| self.can_name(name, target.range())),
        }
    }

    /// Finds what a `for` counts, and what it gives to its targets.
    fn plan<'a>(
        &mut self,
        mut target: &'a ast::Expr,
        mut iter: &'a ast::Expr,
        out: &mut Vec<Stmt<'db>>,
    ) -> Option<Plan<'a, 'db>> {
        let span = iter.range();
        let mut count = None;
        if let Some(call) = self.call_of("range", iter) {
            let (start, end, step) = self.range(call)?;
            return Some(Plan {
                start,
                end,
                step,
                count: Some(target),
                elements: Vec::new(),
            });
        }
        if let Some(call) = self.call_of("enumerate", iter) {
            iter = self.only_arg("enumerate", call)?;
            let both = target.as_tuple_expr().map(|both| &both.elts[..]);
            let Some([first, second]) = both else {
                self.error(target.range(), "write `for i, x in enumerate(..)`");
                return None;
            };
            (count, target) = (Some(first), second);
        }
        let mut elements = Vec::new();
        let end = match self.call_of("zip", iter) {
            Some(call) => {
                let mut least: Option<Expr<'db>> = None;
                for (target, iter) in self.zipped(target, call)? {
                    let (array, len) = self.go_through(iter, out)?;
                    elements.push((target, array));
                    least = Some(match least {
                        None => len,
                        Some(least) => {
                            let [least, len] = [least, len].map(|len| self.hold(len, out));
                            let is_less = vec![(CompareOp::Lt, least.clone())];
                            let is_less = ExprKind::Compare(Box::new(len.clone()), is_less);
                            let is_less = Expr::new(Ty::Bool, span, is_less);
                            let least = ExprKind::If(Box::new([is_less, len, least]));
                            Expr::new(Ty::U32, span, least)
                        }
                    });
                }
                least?
            }
            None => {
                let (array, len) = self.go_through(iter, out)?;
                elements.push((target, array));
                len
            }
        };
        Some(Plan {
            start: Expr::new(Ty::U32, span, ExprKind::Int(0)),
            end,
            step: Step::one(span),
            count,
            elements,
        })
    }

    /// The call that `e` is, if it is one of the builtin `name`.
    fn call_of<'a>(&self, name: &str, e: &'a ast::Expr) -> Option<&'a ast::ExprCall> {
        e.as_call_expr()
            .filter(|call| self.is_builtin(&call.func, name))
    }

    /// What each argument of a `zip` gives its elements to.
    fn zipped<'a>(
        &mut self,
        target: &'a ast::Expr,
        call: &'a ast::ExprCall,
    ) -> Option<impl Iterator<Item = (&'a ast::Expr, &'a ast::Expr)> + use<'a, 'db>> {
        let args = &call.arguments;
        if args.args.len() < 2 || !args.keywords.is_empty() {
            self.error(call.range, "`zip` takes two or more to go through");
            return None;
        }
        let targets = target.as_tuple_expr().map(|all| &all.elts);
        let Some(targets) = targets.filter(|all| all.len() == args.args.len()) else {
            let message = format!("this `zip` needs {} names, as in `x, y`", args.args.len());
            self.error(target.range(), message);
            return None;
        };
        Some(targets.iter().zip(&args.args))
    }

    /// Works out once what a `for` goes through, and how many elements that has.
    /// An array that has a name is borrowed until the loop ends, so that nothing
    /// changes it.
    fn go_through(
        &mut self,
        iter: &ast::Expr,
        out: &mut Vec<Stmt<'db>>,
    ) -> Option<(Expr<'db>, Expr<'db>)> {
        let span = iter.range();
        let array = self.expr(iter);
        let ty = self.known_ty(array.ty);
        if !ty.has_methods(self.db) {
            if ty != Ty::Error {
                let ty = ty.show(self.db);
                self.error(span, format!("a `for` cannot go through a `{ty}`"));
            }
            return None;
        }
        let array = if !array.is_place(self.db) || matches!(array.ty, Ty::Slice(_)) {
            self.hold(array, out)
        } else {
            let (ty, span) = (array.ty, array.span);
            let var = self.new_var(None, ty, VarKind::Element);
            out.push(Stmt::Borrow(var, array));
            Expr::new(ty, span, ExprKind::Var(var))
        };
        let len = self.len_of(array.clone(), span);
        (len.ty != Ty::Error).then_some((array, len))
    }

    /// Finds what else is wrong with a `for` after it is known not to work.
    fn go_on(&mut self, s: &ast::StmtFor) {
        if let Some(name) = name_of(&s.target)
            && self.var(name).is_none()
        {
            self.new_var(Some(name.into()), Ty::Error, VarKind::Local);
            self.broken = true;
            self.enter_loop();
            let before = self.known.clone();
            self.block(&s.body);
            self.end_loop(before, &s.orelse);
        }
    }

    /// Checks `range(end)`, `range(start, end)`, or `range(start, end, step)`.
    fn range(&mut self, call: &ast::ExprCall) -> Option<(Expr<'db>, Expr<'db>, Step)> {
        let span = call.range;
        let (start, end, step) = match (&call.arguments.args[..], &call.arguments.keywords[..]) {
            ([end], []) => (None, end, None),
            ([start, end], []) => (Some(start), end, None),
            ([start, end, step], []) => (Some(start), end, Some(step)),
            _ => {
                let message = "write `range(end)`, `range(start, end)`, or `range(start, end, 2)`";
                self.error(span, message);
                return None;
            }
        };
        let start = start.map(|start| self.expr(start));
        let end = self.expr(end);
        let step = match step.map(|step| (step, Step::read(step))) {
            None => Step::one(span),
            Some((_, Some(step))) => step,
            Some((step, None)) => {
                self.error(
                    step.range(),
                    "a step is a number other than 0, as in `2` or `-1`",
                );
                return None;
            }
        };
        let ty = start.as_ref().map_or(end.ty, |start| start.ty);
        let Some(ty) = self.unify(ty, end.ty, end.span) else {
            self.mismatch(ty, &end);
            return None;
        };
        let ty = self.variable_ty(ty, span);
        if !ty.is_integer() {
            if ty != Ty::Error {
                let ty = ty.show(self.db);
                self.error(span, format!("`range` counts in integers, not in a `{ty}`"));
            }
            return None;
        }
        let zero = Expr::new(ty, span, ExprKind::Int(0));
        let start = start.map_or(zero, |start| Expr { ty, ..start });
        Some((start, Expr { ty, ..end }, step))
    }

    /// Gives the target of a `for` its element. One that is not `Copy` is only
    /// lent.
    fn name_element(&mut self, target: &ast::Expr, element: Expr<'db>, out: &mut Vec<Stmt<'db>>) {
        let (ty, span) = (element.ty, target.range());
        if ty.is_copy(self.db) {
            self.assign_part(target, element, out);
            return self.mark_copied(target);
        }
        if !element.is_place(self.db) {
            return self.assign_part(target, element, out);
        }
        let Some(name) = name_of(target) else {
            let message = "these are not Copy, so give each a name and use its parts";
            self.error(span, message);
            return;
        };
        if let Some(var) = self.borrower(name, span, ty, VarKind::Element) {
            out.push(Stmt::Borrow(var, element));
        }
    }

    /// Notes that changing part of what these name does not change the original.
    fn mark_copied(&mut self, target: &ast::Expr) {
        if let ast::Expr::Tuple(all) = target {
            for target in &all.elts {
                self.mark_copied(target);
            }
        }
        if let Some(var) = name_of(target).and_then(|name| self.var(name))
            && !self.vars[var].ty.is_scalar()
        {
            self.known.copied.insert(var);
        }
    }
}

impl Step {
    fn one(span: Span) -> Self {
        Step {
            size: 1,
            is_down: false,
            span,
        }
    }

    /// Reads `2` or `-1`.
    fn read(e: &ast::Expr) -> Option<Self> {
        let (number, is_down) = match e {
            ast::Expr::UnaryOp(e) if e.op == ast::UnaryOp::USub => (&*e.operand, true),
            e => (e, false),
        };
        let size = literal_int(number).filter(|size| *size != 0)?;
        Some(Step {
            size,
            is_down,
            span: e.range(),
        })
    }

    /// Whether a `for` at `count` goes on.
    fn is_before<'db>(self, count: Expr<'db>, end: Expr<'db>) -> Expr<'db> {
        let (op, span) = (self.forward(), count.span);
        let is_before = ExprKind::Compare(Box::new(count), vec![(op, end)]);
        Expr::new(Ty::Bool, span, is_before)
    }

    /// Where a `for` goes from `count`. That is the end if its type has no numbers
    /// as far away as that, which it wraps around for.
    fn after<'db>(self, count: &Expr<'db>, end: &Expr<'db>) -> Expr<'db> {
        let (ty, span) = (count.ty, count.span);
        let size = Expr::new(ty, self.span, ExprKind::Int(self.size));
        let op = if self.is_down { Op::Sub } else { Op::Add };
        let next = ExprKind::Binary(op, Box::new([count.clone(), size]));
        let next = Expr::new(ty, span, next);
        if self.size == 1 {
            // It was before the end, so it is at most there now.
            return next;
        }
        let is_wrapped = self.is_before(next.clone(), count.clone());
        let next = ExprKind::If(Box::new([is_wrapped, end.clone(), next]));
        Expr::new(ty, span, next)
    }

    fn forward(self) -> CompareOp {
        match self.is_down {
            true => CompareOp::Gt,
            false => CompareOp::Lt,
        }
    }
}
