//! Checks f-strings. One adds each of its parts to a `FixedStr`, in order, for which
//! the prelude has a method for each kind of value.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;

use super::call::method;
use super::{CanBe, Checker, Expr, ExprKind, Mode, Ty, VarId, VarKind};
use crate::syntax::Span;
use crate::tree::CompareOp;
use crate::types::{Instance, Int, class};

/// The names that hold the values between the braces, in the order that they run in.
type Names<'db> = Vec<(VarId, Expr<'db>)>;

/// A part of an f-string.
enum Part<'db> {
    /// What is between the values.
    Text(String),
    /// A value with its style. Only text can have none.
    Value(Expr<'db>, Option<u64>),
}

/// Adds text to the end of an f-string.
fn add_text(parts: &mut Vec<Part<'_>>, more: &str) {
    match parts.last_mut() {
        Some(Part::Text(text)) => *text += more,
        _ if more.is_empty() => {}
        _ => parts.push(Part::Text(more.into())),
    }
}

impl<'db> Checker<'db> {
    /// Checks an f-string where a `wanted` is, which has to be a `FixedStr`.
    pub(super) fn format(&mut self, e: &ast::ExprFString, wanted: Option<Ty<'db>>) -> Expr<'db> {
        let span = e.range;
        let Some(of) = wanted.and_then(|ty| self.stored_text(ty)) else {
            let message = "this needs room for its text, as in `line: FixedStr[Literal[64]] = f\"..\"`; \
                           a `str` has none";
            return self.error(span, message);
        };
        let (mut names, parts) = self.format_parts(e);
        let fixed = parts.iter().map(|part| match part {
            Part::Text(text) => text.len(),
            Part::Value(..) => 0,
        });
        if let Some(error) = self.no_room(of, fixed.sum(), span) {
            return error;
        }
        let empty = self.text_of("", span);
        let empty = self.store_text(of, empty);
        let to = self.name_value(empty, VarKind::Local, &mut names);
        let all = self.add_parts(of, &to, parts, span);
        self.name_value(all, VarKind::Local, &mut names);
        Expr::new(to.ty, span, ExprKind::Let(names, Box::new(to)))
    }

    /// Checks `to += f".."`, which adds to a `FixedStr` where it is. Gives the values
    /// between the braces, and then what adds them.
    pub(super) fn add_format(
        &mut self,
        to: Expr<'db>,
        e: &ast::ExprFString,
        span: Span,
    ) -> Expr<'db> {
        let of = self.stored_text(to.ty).expect("the caller looked");
        let (mut names, parts) = self.format_parts(e);
        let to = match self.changeable(to) {
            Ok(to) => to,
            Err(reason) => return self.error(span, reason),
        };
        self.lend(&to);
        let to = self.name_value(to, VarKind::Borrow(Mode::Change), &mut names);
        let all = self.add_parts(of, &to, parts, span);
        Expr::new(Ty::Bool, span, ExprKind::Let(names, Box::new(all)))
    }

    /// Names a value, and gives that variable.
    fn name_value(&mut self, value: Expr<'db>, kind: VarKind, names: &mut Names<'db>) -> Expr<'db> {
        let (ty, span) = (value.ty, value.span);
        let var = self.new_var(None, ty, kind);
        names.push((var, value));
        Expr::new(ty, span, ExprKind::Var(var))
    }

    /// Checks the parts of an f-string, whose values all run before any is added.
    fn format_parts(&mut self, e: &ast::ExprFString) -> (Names<'db>, Vec<Part<'db>>) {
        let (mut names, mut parts) = (Vec::new(), Vec::new());
        for part in &e.value {
            let elements = match part {
                ast::FStringPart::Literal(text) => {
                    add_text(&mut parts, text);
                    continue;
                }
                ast::FStringPart::FString(f) => &f.elements,
            };
            for element in elements {
                match element {
                    ast::InterpolatedStringElement::Literal(text) => add_text(&mut parts, text),
                    ast::InterpolatedStringElement::Interpolation(element) => {
                        if let Some(shown) = &element.debug_text {
                            add_text(&mut parts, shown.as_str());
                        }
                        parts.extend(self.format_value(element, &mut names));
                    }
                }
            }
        }
        (names, parts)
    }

    /// Checks one `{value:style}`, or reports that it cannot be text.
    fn format_value(
        &mut self,
        element: &ast::InterpolatedElement,
        names: &mut Names<'db>,
    ) -> Option<Part<'db>> {
        if element.conversion != ast::ConversionFlag::None {
            self.error(element.range, "`!r` and the like are not supported");
            return None;
        }
        let mut value = self.expr(&element.expression);
        let span = value.span;
        let mut ty = self.known_ty(value.ty);
        if !self.is_text(ty)
            && let Ty::Class(_) = ty
            && let Some(show) = self.method_of(ty, "__str__", span)
        {
            value = self.operate(show, [(0, value)], span);
            ty = self.known_ty(value.ty);
        }
        let takes = match ty {
            Ty::Error => return None,
            Ty::Bool => vec![Takes::Nothing],
            Ty::Enum(_) => vec![Takes::Text],
            _ if self.is_text(ty) => vec![Takes::Text],
            _ => self.numbers(ty),
        };
        if takes.is_empty() {
            self.no_text(ty, span);
            return None;
        }
        let mut style = None;
        if let Some(spec) = &element.format_spec {
            for takes in takes {
                match read_style(&spec.elements, takes) {
                    Ok(found) => style = Some(found),
                    Err(message) => {
                        self.error(spec.range, message);
                        return None;
                    }
                }
            }
        }
        // A view is a borrow already.
        let value = if ty.is_scalar() || ty.can_borrow(self.db) {
            let value = self.take(value);
            self.name_value(value, VarKind::Local, names)
        } else {
            self.name_value(value, VarKind::Borrow(Mode::Read), names)
        };
        Some(match ty {
            Ty::Bool => {
                let [then, or_else] = ["True", "False"].map(|text| self.text_of(text, span));
                let ty = then.ty;
                let kind = ExprKind::If(Box::new([value, then, or_else]));
                Part::Value(Expr::new(ty, span, kind), style)
            }
            Ty::Enum(def) => {
                let mut members: Vec<_> = class(self.db, def).members.iter().collect();
                members.sort_by_key(|(_, number)| *number);
                Part::Value(self.member_name(&members, &value), style)
            }
            _ if self.is_text(ty) => Part::Value(value, style),
            _ => Part::Value(value, style.or(Some(0))),
        })
    }

    /// What a style can say for a number, or for each in an array or a slice. That is
    /// nothing if these are no numbers.
    fn numbers(&self, ty: Ty<'db>) -> Vec<Takes> {
        let floats = CanBe::Float;
        match ty {
            Ty::Array(of) => self.numbers(of.of(self.db)),
            Ty::Slice(of) => self.numbers(of.of(self.db)),
            Ty::Unknown { can_be, .. } if can_be == floats => vec![Takes::Float],
            _ if !ty.is_number() => Vec::new(),
            _ => {
                let each = ty.each(self.db).into_iter();
                let takes = each.map(|ty| match ty {
                    Ty::Float(_) => Takes::Float,
                    _ => Takes::Int,
                });
                takes.collect()
            }
        }
    }

    /// Reports that an f-string cannot show a `ty`.
    fn no_text(&mut self, ty: Ty<'db>, span: Span) {
        let shown = ty.show(self.db);
        let hint = match ty {
            Ty::Option(_) => "; check that it is not `None` first",
            Ty::Class(of) if of.def(self.db).file(self.db) == self.file => {
                "; give it a `def __str__(self) -> FixedStr[..]`"
            }
            _ => "",
        };
        self.error(span, format!("an f-string cannot show a `{shown}`{hint}"));
    }

    /// Finds the name of a member by halves. They are in the order of their numbers.
    fn member_name(&mut self, members: &[&(Name, i128)], number: &Expr<'db>) -> Expr<'db> {
        let span = number.span;
        let (low, high) = members.split_at(members.len() / 2);
        let (name, first) = high.first().expect("an enum has members");
        if low.is_empty() {
            return self.text_of(name, span);
        }
        let first = Expr::new(number.ty, span, ExprKind::Int(*first));
        let links = vec![(CompareOp::Lt, first)];
        let is_low = ExprKind::Compare(Box::new(number.clone()), links);
        let is_low = Expr::new(Ty::Bool, span, is_low);
        let [low, high] = [low, high].map(|half| self.member_name(half, number));
        Expr::new(low.ty, span, ExprKind::If(Box::new([is_low, low, high])))
    }

    /// Adds each part to `to`, until one does not fit.
    fn add_parts(
        &mut self,
        of: Instance<'db>,
        to: &Expr<'db>,
        parts: Vec<Part<'db>>,
        span: Span,
    ) -> Expr<'db> {
        let parts = parts.into_iter().map(|part| {
            let (value, style) = match part {
                Part::Text(text) => (self.text_of(&text, span), None),
                Part::Value(value, style) => (value, style),
            };
            let (to, at) = (to.clone(), value.span);
            let Some(style) = style else {
                return self.operate(self.text_method(of, "append"), [(0, to), (1, value)], at);
            };
            let style = Expr::new(Ty::Int(Int::U64), at, ExprKind::Int(style.into()));
            let types = vec![to.ty, value.ty, style.ty];
            let first = method(self.db, of.def(self.db), "_format").expect("the prelude has it");
            let all = first.versions(self.db).into_iter();
            let all = all.map(|version| (version, vec![0, 1, 2])).collect();
            match self.pick(all, of.types(self.db), types)[..] {
                [(version, _)] => {
                    let types = self.type_args(version, of.types(self.db), None);
                    let version = Instance::new(self.db, version, types);
                    self.operate(version, [(0, to), (1, value), (2, style)], at)
                }
                _ => {
                    self.no_text(self.known_ty(value.ty), at);
                    self.already_reported(at)
                }
            }
        });
        let all = parts.reduce(|a, b| Expr::new(Ty::Bool, span, ExprKind::And(Box::new([a, b]))));
        all.unwrap_or_else(|| Expr::new(Ty::Bool, span, ExprKind::Bool(true)))
    }
}

/// What a value is, for what its style can say.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    Nothing,
    Text,
    Int,
    Float,
}

/// What the extern has room for.
const MAX_PRECISION: u32 = 100;
const MAX_WIDTH: u32 = 1024;

/// Reads what is after the `:`, and packs it as `metor-lang-std/src/text.rs` says.
fn read_style(spec: &ast::InterpolatedStringElements, takes: Takes) -> Result<u64, String> {
    let mut text = String::new();
    for part in spec {
        let part = part.as_literal();
        text += part.ok_or("a format cannot have braces in it")?;
    }
    pack_style(&text, takes)
}

/// Packs `[[fill]align][sign][#][0][width][.precision][letter]`.
fn pack_style(spec: &str, takes: Takes) -> Result<u64, String> {
    if takes == Takes::Nothing {
        return Err("a `bool` takes no format".into());
    }
    let mut rest = spec;
    let mut chars = spec.chars();
    let (first, second) = (chars.next(), chars.next());
    let (mut fill, mut align) = (None, 0);
    if let Some(found) = second.and_then(alignment) {
        (fill, align, rest) = (first, found, chars.as_str());
    } else if let Some(found) = first.and_then(alignment) {
        (align, rest) = (found, &spec[1..]);
    }
    let sign = rest.chars().next().filter(|c| "+- ".contains(*c));
    rest = &rest[sign.map_or(0, char::len_utf8)..];
    let has_prefix = take(&mut rest, '#');
    if take(&mut rest, '0') {
        fill = fill.or(Some('0'));
        align = if align == 0 { AFTER_SIGN } else { align };
    }
    let is_for_numbers = align == AFTER_SIGN || sign.is_some() || has_prefix;
    let width = digits(&mut rest).unwrap_or(0);
    if width > MAX_WIDTH {
        return Err(format!("a width is at most {MAX_WIDTH}"));
    }
    let mut precision = None;
    if take(&mut rest, '.') {
        let found = digits(&mut rest).ok_or("the `.` needs a precision, as in `.3f`")?;
        if found > MAX_PRECISION {
            return Err(format!("a precision is at most {MAX_PRECISION}"));
        }
        precision = Some(found);
    }
    let mut chars = rest.chars();
    let letter = chars.next();
    if chars.next().is_some() || matches!(letter, Some(',' | '_')) {
        return Err(format!("`{spec}` is not a format that is supported"));
    }
    let (known, what, hint) = match takes {
        Takes::Text => ("s", "text", "`s` would"),
        Takes::Int => (
            "dxXob",
            "an integer",
            "`d`, `x`, `X`, `o`, and `b` would, or convert it to an `f64`",
        ),
        _ => ("fe", "a float", "`f` and `e` would"),
    };
    if let Some(letter) = letter.filter(|letter| !known.contains(*letter)) {
        return Err(format!("`{letter}` does not format {what}; {hint}"));
    }
    if takes == Takes::Text && is_for_numbers {
        return Err(format!("`{spec}` only formats numbers"));
    }
    if has_prefix && !matches!(letter, Some('x' | 'X' | 'o' | 'b')) {
        return Err("`#` goes with `x`, `X`, `o`, or `b`".into());
    }
    match (takes, precision, letter) {
        (Takes::Int, Some(_), _) => return Err("an integer has no precision".into()),
        (Takes::Float, Some(n), None) => {
            return Err(format!(
                "say how to write the digits, as in `.{n}f` or `.{n}e`"
            ));
        }
        _ => {}
    }
    let packed = [
        (align, 0),
        (
            sign.map_or(0, |sign| "-+ ".find(sign).unwrap_or(0) as u64),
            3,
        ),
        (has_prefix.into(), 5),
        (letter.map_or(0, u64::from), 8),
        (precision.map_or(0, |most| u64::from(most) + 1), 16),
        (fill.unwrap_or(' ').into(), 32),
        (width.into(), 53),
    ];
    Ok(packed.iter().fold(0, |all, (part, at)| all | part << at))
}

/// How a value stands in its width.
fn alignment(c: char) -> Option<u64> {
    Some("<>^=".find(c)? as u64 + 1)
}

/// What fills the width goes between the sign and the digits.
const AFTER_SIGN: u64 = 4;

/// Takes a character that `rest` may start with.
fn take(rest: &mut &str, prefix: char) -> bool {
    let after = rest.strip_prefix(prefix);
    *rest = after.unwrap_or(rest);
    after.is_some()
}

/// Takes the digits that `rest` starts with. More than a `u32` holds is too much for
/// anything.
fn digits(rest: &mut &str) -> Option<u32> {
    let end = rest.find(|c: char| !c.is_ascii_digit());
    let (number, after) = rest.split_at(end.unwrap_or(rest.len()));
    *rest = after;
    (!number.is_empty()).then(|| number.parse().unwrap_or(u32::MAX))
}
