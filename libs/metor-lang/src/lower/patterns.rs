//! Lowers `match`.

use super::{Aside, Flow, Kind, Lower, M, Value, payload};
use crate::borrow::{Event, Path};
use crate::db::{Def, resolve};
use crate::mir::{Expr, Local, Place, Scalar, Stmt};
use crate::syntax::{self, Case, ClassKind, CompareOp, ExprKind, Head, Pattern, PatternKind, Span};
use crate::types::{Int, Ty, class, enumeration, layout, union_tag};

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
    tests: Vec<Expr>,
    /// These also hold wherever any of `tests` is tried.
    given: Vec<Expr>,
    names: Vec<Capture<'db>>,
}

/// A name that a pattern gives to a part of the value.
struct Capture<'db> {
    name: String,
    value: Value<'db>,
    span: Span,
    /// Whether something else still has that part, so that changing this one
    /// would not do what it does in Python.
    copied: bool,
}

impl<'db> Lower<'db> {
    pub(super) fn stmt_match(&mut self, subject: &syntax::Expr, cases: &[Case], span: Span) {
        let mut value = self.value(subject, None, None);
        if value.ty == Ty::Error {
            return;
        }
        if matches!(value.ty, Ty::None | Ty::Slice(_)) {
            let message = format!("a `{}` cannot be matched", value.ty.display(self.db));
            self.error(subject.span, message);
            return;
        }
        if let Ty::FrameStr(_) = value.ty {
            // So that not every case has to work out where the text ends.
            let before = self.events.len();
            let Some(view) = self.coerce_at(value, &Ty::Str, subject.span, before) else {
                return;
            };
            value = Value::view(Ty::Str, view);
        }
        if let Kind::View(view) = &value.kind {
            self.events
                .push(Event::Read(Path::root(view.root), subject.span));
        }
        if let Kind::Scalar(scalar) = value.kind {
            value.kind = Kind::Scalar(self.once(scalar));
        }
        if let Some(path) = &value.path {
            self.events.push(Event::Read(path.clone(), subject.span));
        }
        // No case may look at it.
        if let Kind::Memory { place, .. } = &mut value.kind {
            self.check_place(place);
        }
        let left = self.shapes(&value.ty);
        self.cases(&value, cases, left, span);
    }

    fn shapes(&self, ty: &Ty<'db>) -> Vec<Shape<'db>> {
        match ty {
            Ty::Option(inner) => {
                let mut shapes = vec![Shape::None];
                shapes.extend(self.shapes(inner));
                shapes
            }
            Ty::Union(all) => all.iter().flat_map(|ty| self.shapes(ty)).collect(),
            Ty::Struct(of) => vec![Shape::Class(of.def(self.db))],
            Ty::Enum(def) => {
                let members = enumeration(self.db, *def).members.iter();
                members
                    .map(|(_, value)| Shape::Member(*def, *value))
                    .collect()
            }
            Ty::Bool => vec![Shape::Bool(true), Shape::Bool(false)],
            _ => vec![Shape::Rest],
        }
    }

    /// Lowers `cases` as a chain of `if`s. `left` is what no earlier case took.
    fn cases(&mut self, value: &Value<'db>, cases: &[Case], mut left: Vec<Shape<'db>>, span: Span) {
        let Some((case, rest)) = cases.split_first() else {
            if let Some(shape) = left.first() {
                let missing = match shape {
                    Shape::None => "None".into(),
                    Shape::Class(def) => format!("{}()", def.name(self.db)),
                    Shape::Bool(value) => if *value { "True" } else { "False" }.into(),
                    Shape::Member(def, value) => {
                        let member = enumeration(self.db, *def)
                            .members
                            .iter()
                            .find(|(_, member)| member == value);
                        let member = member.map_or("_", |(name, _)| name);
                        format!("{}.{member}", def.name(self.db))
                    }
                    Shape::Rest => "_".into(),
                };
                self.error(span, format!("this `match` needs a `case {missing}`"));
            }
            self.flow.reachable = false;
            return;
        };
        // Once a case took `None`, the others see what is there.
        let inner;
        let value = if matches!(value.ty, Ty::Option(_)) && !left.contains(&Shape::None) {
            inner = self.inside(value);
            &inner
        } else {
            value
        };
        let mut asked = Asked::default();
        let errors = self.errors.len();
        let covered = self.ask(&case.pattern, value, &mut asked);
        let valid = self.errors.len() == errors;
        if case.guard.is_none() {
            left.retain(|shape| !covered.contains(shape));
        }
        let tests = asked.tests.into_iter();
        let test = tests.reduce(Expr::and);
        let test = match test {
            // The last case needs no test if the others took everything else.
            Some(test) if !left.is_empty() || case.guard.is_some() => test,
            _ => Expr::bool(true),
        };
        let before = self.flow.clone();
        let names = asked.names;
        let bind = |l: &mut Self| {
            for Capture {
                name,
                value,
                span,
                copied,
            } in names
            {
                l.set(&name, span, None, value, span);
                if copied && let Some(var) = l.var_named(&name) {
                    l.flow.copies.insert(var);
                }
            }
        };
        let Some(guard) = &case.guard else {
            let ((), body) = self.aside(|l| {
                bind(l);
                l.block(&case.body);
            });
            if let M::Bool(true) = *test.kind {
                // A pattern with an error only seems to take everything.
                if let Some(next) = rest.first().filter(|_| valid) {
                    self.error(next.pattern.span, "an earlier case takes everything");
                }
                return self.append(body);
            }
            return self.otherwise(value, test, body, before, rest, left, span);
        };
        // The guard needs the names, so whether it holds is worked out inside
        // the test and then tested again.
        let matched = Place::local(self.local(Local::Scalar(Scalar::Bool)));
        self.out.push(Stmt::Assign(matched.clone(), test));
        let load = Expr::load(Scalar::Bool, matched.clone());
        let effects = self.effects;
        let ((), inside) = self.aside(|l| {
            bind(l);
            let guard = l.condition(guard);
            l.out.push(Stmt::Assign(matched, guard));
        });
        if self.effects != effects {
            // It could change the value that later cases look at.
            self.error(guard.span, "a guard cannot change anything");
        }
        self.push_if(load.clone(), inside, Aside::default());
        let after_guard = self.flow.clone();
        self.assume(guard, true);
        let ((), body) = self.aside(|l| l.block(&case.body));
        let mut before = before;
        // Anything the names replaced is gone even if the guard failed.
        before.present = &before.present & &after_guard.present;
        self.otherwise(value, load, body, before, rest, left, span);
    }

    /// Finishes a case whose body is lowered, going on with the others.
    #[expect(clippy::too_many_arguments, reason = "it is the tail of `cases`")]
    fn otherwise(
        &mut self,
        value: &Value<'db>,
        test: Expr,
        body: Aside<'db>,
        before: Flow,
        rest: &[Case],
        left: Vec<Shape<'db>>,
        span: Span,
    ) {
        let after_body = std::mem::replace(&mut self.flow, before);
        let ((), rest) = self.aside(|l| l.cases(value, rest, left, span));
        let after_rest = std::mem::take(&mut self.flow);
        self.flow = after_body.join(after_rest);
        self.push_if(test, body, rest);
    }

    /// Adds what `pattern` asks of `value`, returning the shapes it takes all
    /// of.
    fn ask(
        &mut self,
        pattern: &Pattern,
        value: &Value<'db>,
        asked: &mut Asked<'db>,
    ) -> Vec<Shape<'db>> {
        match &pattern.kind {
            // What it might have covered would only be a second error.
            PatternKind::Error => self.shapes(&value.ty),
            PatternKind::Wildcard => self.shapes(&value.ty),
            PatternKind::Capture(name) => {
                self.capture(name, value.clone(), pattern.span, asked);
                self.shapes(&value.ty)
            }
            PatternKind::As(inner, name) => {
                let before = asked.names.len();
                let covered = self.ask(inner, value, asked);
                let narrowed = match &inner.kind {
                    PatternKind::Class(class, _) => self.part(value, class).map(|(_, part)| part),
                    _ => None,
                };
                let mut named = narrowed.unwrap_or_else(|| value.clone());
                if asked.names.len() > before {
                    // Inner sub-patterns already captured parts of this value.
                    // Disallow slot-stealing on both inner and outer captures
                    // (and reject overlapping non-Copy captures).
                    if !named.ty.is_copy(self.db) {
                        self.error(
                            pattern.span,
                            format!(
                                "cannot bind `{name}` together with inner captures of non-Copy `{}`",
                                named.ty.display(self.db)
                            ),
                        );
                        return covered;
                    }
                    if let Kind::Memory { owned, .. } = &mut named.kind {
                        *owned = false;
                    }
                    for captured in &mut asked.names[before..] {
                        captured.copied = true;
                        if let Kind::Memory { owned, .. } = &mut captured.value.kind {
                            *owned = false;
                        }
                    }
                }
                let overlaps = asked.names.len() > before;
                self.capture(name, named, pattern.span, asked);
                if overlaps && let Some(captured) = asked.names.last_mut() {
                    captured.copied = true;
                }
                covered
            }
            PatternKind::Or(all) => {
                let mut covered = Vec::new();
                let mut any: Option<Expr> = None;
                for one in all {
                    let mut asks = Asked {
                        given: [&asked.given[..], &asked.tests[..]].concat(),
                        ..Asked::default()
                    };
                    covered.extend(self.ask(one, value, &mut asks));
                    if let Some(Capture { span, .. }) = asks.names.first() {
                        self.error(*span, "a name inside `|` is not supported yet");
                    }
                    let tests = asks.tests.into_iter();
                    let test = tests.reduce(Expr::and);
                    let test = test.unwrap_or_else(|| Expr::bool(true));
                    any = Some(match any {
                        Some(any) => Expr::or(any, test),
                        None => test,
                    });
                }
                asked.tests.extend(any);
                covered
            }
            PatternKind::None => match self.option_is_some_expr(value) {
                Some(present) => {
                    asked.tests.push(Expr::not(present));
                    vec![Shape::None]
                }
                None => {
                    let ty = value.ty.display(self.db);
                    self.error(pattern.span, format!("a `{ty}` is never `None`"));
                    self.shapes(&value.ty)
                }
            },
            PatternKind::Value(literal) => self.ask_value(literal, value, asked),
            PatternKind::Class(name, args) => {
                self.ask_class(name, args, value, pattern.span, asked)
            }
        }
    }

    fn capture(&mut self, name: &str, value: Value<'db>, span: Span, asked: &mut Asked<'db>) {
        // The value stays where it is while other cases may look at it.
        if !value.ty.is_copy(self.db) && value.path.is_some() {
            let ty = value.ty.display(self.db);
            self.error(
                span,
                format!("`{ty}` is not Copy, and a case cannot move it yet"),
            );
            return;
        }
        asked.names.push(Capture {
            name: name.into(),
            copied: value.path.is_some(),
            value,
            span,
        });
    }

    /// Whether an optional value is there, or `None` if it is not optional.
    pub(super) fn option_is_some_expr(&self, value: &Value<'db>) -> Option<Expr> {
        match (&value.ty, &value.kind) {
            (Ty::Option(_), Kind::Nullable(pointer)) => Some(Expr::not_null(*pointer)),
            (Ty::Option(inner), Kind::Memory { place, .. }) => {
                let tag = place.offset_by(self.size(inner).size);
                Some(Expr::load(Scalar::Bool, tag))
            }
            _ => None,
        }
    }

    /// An optional value's payload, or the value itself.
    fn inside(&self, value: &Value<'db>) -> Value<'db> {
        let ty = payload(&value.ty).clone();
        let place = match &value.kind {
            Kind::Nullable(pointer) => Place::local(*pointer),
            Kind::Memory { place, .. } if ty != value.ty => place.clone(),
            _ => return value.clone(),
        };
        let mut inner = self.read(ty, place, value.path.clone());
        if let (Kind::Memory { owned, .. }, Kind::Memory { owned: outer, .. }) =
            (&mut inner.kind, &value.kind)
        {
            *owned = *outer;
        }
        inner
    }

    /// The `name` in a value that may be one, with its tag's test if there are
    /// other classes it could be.
    fn part(&mut self, value: &Value<'db>, name: &str) -> Option<(Option<Expr>, Value<'db>)> {
        let def = resolve(self.db, self.file, name.to_string())?;
        let mut value = self.inside(value);
        match &value.ty {
            Ty::Struct(found) if found.def(self.db) == def => Some((None, value)),
            Ty::Union(all) => {
                let is_it = |ty: &Ty| matches!(ty, Ty::Struct(of) if of.def(self.db) == def);
                let index = all.iter().position(is_it)?;
                let ty = all[index].clone();
                let Kind::Memory { place, .. } = &value.kind else {
                    return None;
                };
                let tag_scalar = Scalar::Int(Int::U8);
                let tag = Expr::load(tag_scalar, place.offset_by(union_tag(self.db, all)));
                let index = Expr::int(tag_scalar, index as i128);
                let test = Expr::compare(CompareOp::Eq, tag, index);
                value.ty = ty;
                Some((Some(test), value))
            }
            _ => None,
        }
    }

    fn ask_class(
        &mut self,
        name: &str,
        args: &[(Option<String>, Pattern)],
        value: &Value<'db>,
        span: Span,
        asked: &mut Asked<'db>,
    ) -> Vec<Shape<'db>> {
        let Some((test, part)) = self.part(value, name) else {
            let ty = value.ty.display(self.db);
            self.error(span, format!("a `{ty}` is never a `{name}`"));
            return self.shapes(&value.ty);
        };
        let Ty::Struct(def) = part.ty else {
            return Vec::new();
        };
        asked.tests.extend(self.option_is_some_expr(value));
        asked.tests.extend(test);
        let mut covered = vec![Shape::Class(def.def(self.db))];
        let (class, offsets) = (class(self.db, def), &layout(self.db, def).offsets);
        let Kind::Memory { place, .. } = &part.kind else {
            return covered;
        };
        let mut seen_fields = Vec::new();
        for (i, (arg, pattern)) in args.iter().enumerate() {
            let field = match arg {
                Some(arg) => class.field_index(arg),
                None => (i < class.fields.len()).then_some(i),
            };
            let Some(field) = field.filter(|field| *field < offsets.len()) else {
                let message = match arg {
                    Some(arg) => format!("`{name}` has no `{arg}`"),
                    None => format!("`{name}` has {} fields", class.fields.len()),
                };
                self.error(pattern.span, message);
                continue;
            };
            if seen_fields.contains(&field) {
                self.error(
                    pattern.span,
                    format!("`{}` is matched twice", class.fields[field].name),
                );
                continue;
            }
            seen_fields.push(field);
            self.check_private(
                class.fields[field].owner,
                &class.fields[field].name,
                pattern.span,
            );
            let ty = class.fields[field].ty.clone();
            let path = part.path.clone().map(|path| path.field(field));
            // Never propagate `owned = true` to field captures: a field at
            // offset 0 shares `Place::local` with the enclosing temporary and
            // would alias other captures if stolen.
            let inner = self.read(ty.clone(), place.offset_by(offsets[field]), path);
            let all = self.ask(pattern, &inner, asked);
            if self.shapes(&ty).iter().any(|shape| !all.contains(shape)) {
                covered.clear();
            }
        }
        covered
    }

    fn ask_value(
        &mut self,
        literal: &syntax::Expr,
        value: &Value<'db>,
        asked: &mut Asked<'db>,
    ) -> Vec<Shape<'db>> {
        let present = self.option_is_some_expr(value);
        let value = self.inside(value);
        if value.ty.is_text() {
            asked.tests.extend(present);
            self.ask_text(literal, value, asked);
            return Vec::new();
        }
        let ty = &value.ty;
        let wanted = self.scalar_literal(literal, ty);
        // An optional scalar parameter is read through its pointer.
        let found = match self.load_scalar(value.clone()).kind {
            Kind::Scalar(found) => found,
            _ => {
                let ty = ty.display(self.db);
                self.error(literal.span, format!("a `{ty}` does not match a value"));
                return self.shapes(&value.ty);
            }
        };
        asked.tests.extend(present);
        let Some(wanted) = wanted else {
            return self.shapes(ty);
        };
        let shape = match (&*wanted.kind, ty) {
            (M::Int(value), Ty::Enum(def)) => vec![Shape::Member(*def, *value)],
            (M::Bool(value), _) => vec![Shape::Bool(*value)],
            _ => Vec::new(),
        };
        let test = Expr::compare(CompareOp::Eq, found, wanted);
        asked.tests.push(test);
        shape
    }

    /// Compares text with a literal, but only once the tests before this hold:
    /// until then the text may not be there.
    fn ask_text(&mut self, literal: &syntax::Expr, value: Value<'db>, asked: &mut Asked<'db>) {
        let ExprKind::Str(_) = literal.kind else {
            self.error(literal.span, "a case for text is text in quotes");
            return;
        };
        let matched = Place::local(self.local(Local::Scalar(Scalar::Bool)));
        self.out
            .push(Stmt::Assign(matched.clone(), Expr::bool(false)));
        let given = asked.given.iter().chain(&asked.tests).cloned();
        let given = given.reduce(Expr::and);
        let ((), compare) = self.aside(|l| {
            let wanted = l.value(literal, Some(&Ty::Str), None);
            if let Some(same) = l.same_text(value, wanted, [literal.span; 2]) {
                l.out.push(Stmt::Assign(matched.clone(), same));
            }
        });
        self.push_if(
            given.unwrap_or_else(|| Expr::bool(true)),
            compare,
            Aside::default(),
        );
        asked.tests.push(Expr::load(Scalar::Bool, matched));
    }

    /// Lowers a pattern's literal, or reports that it is not one.
    fn scalar_literal(&mut self, literal: &syntax::Expr, ty: &Ty<'db>) -> Option<Expr> {
        let is_member = |base: &syntax::Expr| {
            matches!(&base.kind, ExprKind::Name(name) if {
                let def = resolve(self.db, self.file, name.clone());
                let head = def.map(|def| def.head(self.db));
                matches!(head, Some(Head::Class(head)) if head.kind == ClassKind::Enum)
            })
        };
        let ok = match &literal.kind {
            ExprKind::Attr(base, _) => is_member(base),
            ExprKind::Int(_) | ExprKind::Bool(_) => true,
            ExprKind::Neg(inner) | ExprKind::Plus(inner) => matches!(inner.kind, ExprKind::Int(_)),
            _ => false,
        };
        if !ok {
            self.error(
                literal.span,
                "a case takes an integer, a `bool`, or a member",
            );
            return None;
        }
        if !ty.is_scalar() {
            return None;
        }
        Some(self.scalar(literal, ty))
    }
}
