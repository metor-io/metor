//! Checks `match`, which becomes a chain of `if`s.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;

use super::{Checker, Expr, ExprKind, Mode, Ty, VarKind, class};
use crate::db::Def;
use crate::syntax::{Span, name_of};
use crate::tree::{CompareOp, Stmt};

/// One of the shapes a value can have, for checking that a `match` covers all
/// of them.
#[derive(Clone, Debug, PartialEq)]
enum Shape<'db> {
    None,
    Class(Def<'db>),
    Member(Def<'db>, i128),
    Bool(bool),
    /// Any other value, which only a name or `_` covers.
    Rest,
}

/// What a pattern asks of a value, and gives names to.
#[derive(Default)]
struct Asked<'db> {
    /// All of these must hold. Later ones may read what earlier ones check.
    tests: Vec<Expr<'db>>,
    names: Vec<Capture<'db>>,
}

/// A name that a pattern gives to a part of the value.
struct Capture<'db> {
    name: Name,
    span: Span,
    part: Expr<'db>,
    /// Whether something else still has that part, so that changing this one
    /// would not do what it does in Python.
    copied: bool,
}

fn and<'db>(a: Expr<'db>, b: Expr<'db>) -> Expr<'db> {
    let span = b.span;
    Expr::new(Ty::Bool, span, ExprKind::And(Box::new([a, b])))
}

impl<'db> Checker<'db> {
    pub(super) fn stmt_match(&mut self, m: &ast::StmtMatch, out: &mut Vec<Stmt<'db>>) {
        let mut subject = self.expr(&m.subject);
        let (ty, span) = (subject.ty, subject.span);
        match ty {
            Ty::Error => return,
            Ty::None => {
                self.error(span, "a `None` cannot be matched");
                return;
            }
            _ => {}
        }
        // It is worked out once, but cases look at it many times. A scalar is read
        // once as well, so that a guard can use what it was borrowed from.
        let is_part = ty.is_scalar() && !matches!(subject.kind, ExprKind::Var(_));
        if is_part || !subject.is_place(self.db) || subject.has_call(self.db) {
            let lent = subject.is_place(self.db) && !ty.is_scalar();
            let kind = match lent {
                true => VarKind::Borrow(Mode::Read),
                false => VarKind::Local,
            };
            let var = self.new_var(None, ty, kind);
            let place = Expr::new(ty, span, ExprKind::Var(var));
            out.push(if lent {
                Stmt::Borrow(var, subject)
            } else {
                Stmt::Set(place.clone(), self.take(subject))
            });
            subject = place;
        }
        let left = self.shapes(ty);
        out.extend(self.cases(subject, &m.cases, left, m.range));
    }

    /// Whether the value that is matched has no other name, so that nothing
    /// else sees what is done to its parts.
    fn is_fresh(&self, part: &Expr<'db>) -> bool {
        match part.root().kind {
            ExprKind::Var(var) => {
                self.vars[var].name.is_none() && self.vars[var].kind == VarKind::Local
            }
            _ => false,
        }
    }

    fn shapes(&self, ty: Ty<'db>) -> Vec<Shape<'db>> {
        match ty {
            Ty::Option(of) => {
                let mut shapes = vec![Shape::None];
                shapes.extend(self.shapes(of.of(self.db)));
                shapes
            }
            Ty::Union(of) => {
                let all = of.all(self.db).iter();
                all.flat_map(|ty| self.shapes(*ty)).collect()
            }
            Ty::Class(of) => vec![Shape::Class(of.def(self.db))],
            Ty::Enum(def) => {
                let members = class(self.db, def).members.iter();
                members.map(|(_, n)| Shape::Member(def, *n)).collect()
            }
            Ty::Bool => vec![Shape::Bool(true), Shape::Bool(false)],
            _ => vec![Shape::Rest],
        }
    }

    /// The `case` that would cover a shape.
    fn case_for(&self, shape: &Shape<'db>) -> String {
        match shape {
            Shape::None => "None".into(),
            // Its cases ask what the text is.
            Shape::Class(def) if self.is_text_class(*def) => "_".into(),
            Shape::Class(def) => format!("{}()", def.name(self.db)),
            Shape::Bool(true) => "True".into(),
            Shape::Bool(false) => "False".into(),
            Shape::Member(def, value) => {
                let members = &class(self.db, *def).members;
                let member = members.iter().find(|(_, member)| member == value);
                let member = member.map_or("_", |(name, _)| name);
                format!("{}.{member}", def.name(self.db))
            }
            Shape::Rest => "_".into(),
        }
    }

    /// Checks `cases`. `left` is what no earlier case took.
    fn cases(
        &mut self,
        mut value: Expr<'db>,
        cases: &[ast::MatchCase],
        mut left: Vec<Shape<'db>>,
        span: Span,
    ) -> Vec<Stmt<'db>> {
        let Some((case, rest)) = cases.split_first() else {
            if let Some(shape) = left.first() {
                let missing = self.case_for(shape);
                self.error(span, format!("this `match` needs a `case {missing}`"));
            }
            self.known.reachable = false;
            return Vec::new();
        };
        // Once a case took `None`, the others see what is there.
        if matches!(value.ty, Ty::Option(_)) && !left.contains(&Shape::None) {
            value = self.inside(value);
        }
        let mut asked = Asked::default();
        let errors = self.errors.len();
        let covered = self.ask(&case.pattern, &value, &mut asked);
        let valid = self.errors.len() == errors;
        let Asked { tests, names } = asked;
        let mut test = tests.into_iter().reduce(and);
        let before = self.known.clone();
        // What a guard that does not hold leaves behind.
        let mut leaves = None;
        if let Some(guard) = &case.guard {
            leaves = self.rebind(&names, test.as_ref());
            let guard = self.guard(guard, &names);
            test = Some(match test {
                Some(test) => and(test, guard),
                None => guard,
            });
        } else {
            left.retain(|shape| !covered.contains(shape));
            // The last case needs no test if the others took everything else.
            test = test.filter(|_| !left.is_empty());
        }
        self.known.clone_from(&before);
        let mut body = self.bind_names(&names);
        if let Some(guard) = &case.guard {
            self.assume(guard, true);
        }
        body.extend(self.block(&case.body));
        let Some(test) = test else {
            // A pattern with an error only seems to take everything.
            if let Some(next) = rest.first().filter(|_| valid) {
                self.error(next.pattern.range(), "an earlier case takes everything");
            }
            return body;
        };
        let after_body = std::mem::replace(&mut self.known, before);
        let mut or_else = Vec::new();
        if let Some((stmt, known)) = leaves {
            or_else.push(stmt);
            self.known = std::mem::take(&mut self.known).join(known);
        }
        or_else.extend(self.cases(value, rest, left, span));
        let after_rest = std::mem::take(&mut self.known);
        self.known = after_body.join(after_rest);
        vec![Stmt::If {
            test,
            then: body,
            or_else,
        }]
    }

    /// Gives the names that a pattern sets their values.
    fn bind_names(&mut self, names: &[Capture<'db>]) -> Vec<Stmt<'db>> {
        let mut out = Vec::new();
        for capture in names {
            let (part, span) = (capture.part.clone(), capture.span);
            let part = match part.ty.is_scalar() {
                true => part,
                // One that is not `Copy` is of a value that nothing else uses.
                false => Expr::new(part.ty, span, ExprKind::Copy(Box::new(part))),
            };
            out.extend(self.set(&capture.name, span, part));
            if capture.copied
                && !capture.part.ty.is_scalar()
                && let Some(var) = self.var(&capture.name)
            {
                self.known.copied.insert(var);
            }
        }
        out
    }

    /// As Python does, gives names that were there before their values even if a
    /// guard does not hold. Returns that, and what is known after it.
    fn rebind(
        &mut self,
        names: &[Capture<'db>],
        test: Option<&Expr<'db>>,
    ) -> Option<(Stmt<'db>, super::Known)> {
        if names.iter().all(|name| self.var(&name.name).is_none()) {
            return None;
        }
        let before = self.known.clone();
        if let Some(capture) = names.iter().find(|name| !name.part.ty.is_copy(self.db)) {
            let message = "a case with a guard cannot move this to a name that is there already";
            self.error(capture.span, message);
        }
        let then = self.bind_names(names);
        let known = std::mem::replace(&mut self.known, before);
        let always = Expr::new(Ty::Bool, Span::default(), ExprKind::Bool(true));
        let stmt = Stmt::If {
            test: test.cloned().unwrap_or(always),
            then,
            or_else: Vec::new(),
        };
        Some((stmt, known))
    }

    /// Checks a guard, in which each name stands for its part of the value.
    fn guard(&mut self, guard: &ast::Expr, names: &[Capture<'db>]) -> Expr<'db> {
        for capture in names {
            let var = self.declare(&capture.name, capture.span, capture.part.ty);
            self.known.present.remove(&var);
            self.captures.push((var, capture.part.clone()));
        }
        let checked = self.expect(guard, Ty::Bool);
        self.captures.clear();
        if checked.has_effect(self.db) {
            // It could change the value that later cases look at.
            return self.error(guard.range(), "a guard cannot change anything");
        }
        checked
    }

    /// Adds what `pattern` asks of `value`, returning the shapes it takes all
    /// of.
    fn ask(
        &mut self,
        pattern: &ast::Pattern,
        value: &Expr<'db>,
        asked: &mut Asked<'db>,
    ) -> Vec<Shape<'db>> {
        let span = pattern.range();
        match pattern {
            ast::Pattern::MatchAs(m) => {
                let first = asked.names.len();
                let mut part = value.clone();
                let mut covered = self.shapes(value.ty);
                if let Some(inner) = &m.pattern {
                    covered = self.ask(inner, value, asked);
                    if let ast::Pattern::MatchClass(inner) = &**inner
                        && let Some((_, narrowed)) = self.part(value, &inner.cls)
                    {
                        part = narrowed;
                    }
                }
                if let Some(name) = &m.name {
                    self.capture(name, part, span, first, asked);
                }
                covered
            }
            ast::Pattern::MatchOr(m) => {
                let mut covered = Vec::new();
                let mut any: Option<Expr<'db>> = None;
                for one in &m.patterns {
                    let mut asks = Asked::default();
                    covered.extend(self.ask(one, value, &mut asks));
                    if let Some(capture) = asks.names.first() {
                        self.error(capture.span, "a name inside `|` is not supported yet");
                    }
                    let test = asks
                        .tests
                        .into_iter()
                        .reduce(and)
                        .unwrap_or_else(|| Expr::new(Ty::Bool, span, ExprKind::Bool(true)));
                    any = Some(match any {
                        Some(any) => {
                            let either = ExprKind::Or(Box::new([any, test]));
                            Expr::new(Ty::Bool, span, either)
                        }
                        None => test,
                    });
                }
                asked.tests.extend(any);
                covered
            }
            ast::Pattern::MatchSingleton(m) => match m.value {
                ast::Singleton::None => {
                    let Some(present) = self.is_some(value, span) else {
                        let ty = value.ty.show(self.db);
                        self.error(span, format!("a `{ty}` is never `None`"));
                        return self.shapes(value.ty);
                    };
                    let test = ExprKind::Not(Box::new(present));
                    asked.tests.push(Expr::new(Ty::Bool, span, test));
                    vec![Shape::None]
                }
                literal => {
                    let literal = ExprKind::Bool(literal == ast::Singleton::True);
                    self.ask_value(Expr::new(Ty::Bool, span, literal), value, asked)
                }
            },
            ast::Pattern::MatchValue(m) => {
                let literal = &*m.value;
                let ok = match literal {
                    ast::Expr::Attribute(e) => self.enum_named(&e.value).is_some(),
                    ast::Expr::UnaryOp(e) => {
                        matches!(e.op, ast::UnaryOp::USub | ast::UnaryOp::UAdd)
                            && is_int(&e.operand)
                    }
                    literal => is_int(literal),
                };
                let ty = value.ty.payload(self.db);
                if let ast::Expr::StringLiteral(literal) = literal
                    && (self.is_text(ty) || ty == Ty::Error)
                {
                    let literal = self.text(literal, None);
                    return self.ask_value(literal, value, asked);
                }
                if literal.is_string_literal_expr() {
                    let ty = ty.show(self.db);
                    self.error(span, format!("a `{ty}` does not match text"));
                    return self.shapes(value.ty);
                }
                if !ok {
                    self.error(span, "a case takes an integer, a `bool`, text, or a member");
                    return self.shapes(value.ty);
                }
                if !ty.is_scalar() {
                    let ty = ty.show(self.db);
                    self.error(span, format!("a `{ty}` does not match a value"));
                    return self.shapes(value.ty);
                }
                let literal = self.expr(literal);
                self.ask_value(literal, value, asked)
            }
            ast::Pattern::MatchClass(m) if m.cls.is_name_expr() => self.ask_class(m, value, asked),
            _ => {
                self.error(span, "this pattern is not supported yet");
                self.shapes(value.ty)
            }
        }
    }

    /// Gives `part` a name. Those from `first` on are for parts of it.
    fn capture(
        &mut self,
        name: &str,
        part: Expr<'db>,
        span: Span,
        first: usize,
        asked: &mut Asked<'db>,
    ) {
        if !self.can_name(name, span) {
            return;
        }
        let fresh = self.is_fresh(&part);
        let overlaps = asked.names.len() > first;
        if !part.ty.is_copy(self.db) && (overlaps || !fresh) {
            // The value stays where it is while other cases may look at it.
            let ty = part.ty.show(self.db);
            self.error(
                span,
                match overlaps {
                    true => format!(
                        "cannot bind `{name}` together with inner captures of non-Copy `{ty}`"
                    ),
                    false => format!("`{ty}` is not Copy, and a case cannot move it yet"),
                },
            );
            if self.var(name).is_none() {
                self.new_var(Some(name.into()), Ty::Error, VarKind::Local);
            }
            return;
        }
        for inner in &mut asked.names[first..] {
            inner.copied = true;
        }
        asked.names.push(Capture {
            name: name.into(),
            span,
            part,
            copied: overlaps || !fresh,
        });
    }

    /// Whether an optional value is there, or `None` if it is not optional.
    fn is_some(&self, value: &Expr<'db>, span: Span) -> Option<Expr<'db>> {
        let is_some = ExprKind::IsSome(Box::new(value.clone()));
        matches!(value.ty, Ty::Option(_)).then(|| Expr::new(Ty::Bool, span, is_some))
    }

    /// What is in `value` if it is optional, and `value` if it is not.
    fn payload(&self, value: &Expr<'db>) -> Expr<'db> {
        match value.ty {
            Ty::Option(_) => self.inside(value.clone()),
            _ => value.clone(),
        }
    }

    /// The part of a value that is a class, if it can be one, with a test if it
    /// could be another.
    fn part(&self, value: &Expr<'db>, cls: &ast::Expr) -> Option<(Option<Expr<'db>>, Expr<'db>)> {
        let wanted = self.named(cls)?;
        let value = self.payload(value);
        match value.ty {
            Ty::Class(of) if of.def(self.db) == wanted => Some((None, value)),
            Ty::Union(of) => {
                let mut all = of.all(self.db).iter();
                let index =
                    all.position(|ty| matches!(ty, Ty::Class(of) if of.def(self.db) == wanted))?;
                let span = value.span;
                let test = ExprKind::IsClass(Box::new(value.clone()), index);
                let part = Expr::new(
                    of.all(self.db)[index],
                    span,
                    ExprKind::Inside(Box::new(value)),
                );
                Some((Some(Expr::new(Ty::Bool, span, test)), part))
            }
            _ => None,
        }
    }

    fn ask_class(
        &mut self,
        m: &ast::PatternMatchClass,
        value: &Expr<'db>,
        asked: &mut Asked<'db>,
    ) -> Vec<Shape<'db>> {
        let name = name_of(&m.cls).unwrap_or_default();
        let Some((test, part)) = self.part(value, &m.cls) else {
            let ty = value.ty.show(self.db);
            self.error(m.range, format!("a `{ty}` is never a `{name}`"));
            return self.shapes(value.ty);
        };
        let Ty::Class(of) = part.ty else {
            return Vec::new();
        };
        let def = of.def(self.db);
        asked.tests.extend(self.is_some(value, m.range));
        asked.tests.extend(test);
        let mut covered = vec![Shape::Class(def)];
        let class = class(self.db, def);
        let by_place = m.arguments.patterns.iter().map(|pattern| (None, pattern));
        let by_name = m.arguments.keywords.iter();
        let by_name = by_name.map(|keyword| (Some(keyword.attr.as_str()), &keyword.pattern));
        let mut seen = Vec::new();
        for (i, (arg, pattern)) in by_place.chain(by_name).enumerate() {
            let field = match arg {
                Some(arg) => class.field(arg),
                None => (i < class.fields.len()).then_some(i),
            };
            let Some(field) = field else {
                let message = match arg {
                    Some(arg) => format!("`{name}` has no `{arg}`"),
                    None => format!("`{name}` has {} fields", class.fields.len()),
                };
                self.error(pattern.range(), message);
                continue;
            };
            let found = &class.fields[field];
            if seen.contains(&field) {
                let message = format!("`{}` is matched twice", found.name);
                self.error(pattern.range(), message);
                continue;
            }
            seen.push(field);
            self.check_private(def, &found.name, pattern.range());
            let ty = self.known_ty(of.field_ty(self.db, field));
            if ty == Ty::Error {
                self.broken = true;
                continue;
            }
            let inner = ExprKind::Field(Box::new(part.clone()), field);
            let inner = Expr::new(ty, pattern.range(), inner);
            let all = self.ask(pattern, &inner, asked);
            if self.shapes(ty).iter().any(|shape| !all.contains(shape)) {
                covered.clear();
            }
        }
        covered
    }

    fn ask_value(
        &mut self,
        literal: Expr<'db>,
        value: &Expr<'db>,
        asked: &mut Asked<'db>,
    ) -> Vec<Shape<'db>> {
        let span = literal.span;
        let part = self.payload(value);
        let part = self.as_str(part);
        let shape = match (&literal.kind, part.ty) {
            (ExprKind::Int(value), Ty::Enum(def)) => vec![Shape::Member(def, *value)],
            (ExprKind::Bool(value), _) => vec![Shape::Bool(*value)],
            _ => Vec::new(),
        };
        if self.unify(part.ty, literal.ty, span).is_none() {
            self.mismatch(part.ty, &literal);
            return self.shapes(value.ty);
        }
        asked.tests.extend(self.is_some(value, span));
        asked
            .tests
            .push(self.compare(part, vec![(CompareOp::Eq, literal)], span));
        shape
    }
}

fn is_int(e: &ast::Expr) -> bool {
    matches!(e, ast::Expr::NumberLiteral(e) if e.value.is_int())
}
