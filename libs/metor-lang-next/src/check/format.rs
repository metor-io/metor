//! Checks f-strings. One adds each of its parts to a `FixedStr`, in order, for which
//! the prelude has a method for each kind of value.

use ruff_python_ast as ast;

use super::call::method;
use super::{CanBe, Checker, Expr, ExprKind, Ty};
use crate::syntax::Span;
use crate::tree::Call;
use crate::types::{Instance, Int};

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
        let parts = self.format_parts(e);
        let fixed = parts.iter().map(|part| match part {
            Part::Text(text) => text.len(),
            Part::Value(..) => 0,
        });
        if let Some(error) = self.no_room(of, fixed.sum(), span) {
            return error;
        }
        let empty = self.text_of("", span);
        let empty = self.store_text(of, empty);
        let parts = self.part_calls(of, parts, span);
        Expr::new(empty.ty, span, ExprKind::Format(Box::new(empty), parts))
    }

    /// Checks `to += f".."`, which adds to a `FixedStr` where it is, and has no value.
    pub(super) fn add_format(
        &mut self,
        to: Expr<'db>,
        e: &ast::ExprFString,
        span: Span,
    ) -> Expr<'db> {
        let of = self.stored_text(to.ty).expect("the caller looked");
        let parts = self.format_parts(e);
        let to = self.lend_to_change(to, span);
        if to.ty == Ty::Error {
            return to;
        }
        let parts = self.part_calls(of, parts, span);
        Expr::new(Ty::None, span, ExprKind::Format(Box::new(to), parts))
    }

    /// Checks the parts of an f-string.
    fn format_parts(&mut self, e: &ast::ExprFString) -> Vec<Part<'db>> {
        let mut parts = Vec::new();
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
                        parts.extend(self.format_value(element));
                    }
                }
            }
        }
        parts
    }

    /// Checks one `{value:style}`, or reports that it cannot be text.
    fn format_value(&mut self, element: &ast::InterpolatedElement) -> Option<Part<'db>> {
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
        if ty.can_borrow(self.db) {
            value = self.take(value);
        }
        if let Ty::Enum(_) = ty {
            value = Expr::new(self.text_ty(), span, ExprKind::MemberName(Box::new(value)));
        }
        let has_style = !self.is_text(value.ty);
        Some(Part::Value(value, style.or(has_style.then_some(0))))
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

    /// What calls add each part, all without their `self`.
    fn part_calls(
        &mut self,
        of: Instance<'db>,
        parts: Vec<Part<'db>>,
        span: Span,
    ) -> Vec<Call<'db>> {
        let calls = parts.into_iter().filter_map(|part| {
            let (value, style) = match part {
                Part::Text(text) => (self.text_of(&text, span), None),
                Part::Value(value, style) => (value, style),
            };
            let at = value.span;
            let Some(style) = style else {
                return self.part_call(self.text_method(of, "append"), [(1, value)], at);
            };
            let style = Expr::new(Ty::Int(Int::U64), at, ExprKind::Int(style.into()));
            let types = vec![of.ty(self.db), value.ty, style.ty];
            let first = method(self.db, of.def(self.db), "_format").expect("the prelude has it");
            let all = first.versions(self.db).into_iter();
            let all = all.map(|version| (version, vec![0, 1, 2])).collect();
            let [(version, _)] = self.pick(all, of.types(self.db), types)[..] else {
                self.no_text(self.known_ty(value.ty), at);
                return None;
            };
            let types = self.type_args(version, of.types(self.db), None);
            let version = Instance::new(self.db, version, types);
            self.part_call(version, [(1, value), (2, style)], at)
        });
        calls.collect()
    }

    fn part_call(
        &mut self,
        method: Instance<'db>,
        args: impl IntoIterator<Item = (usize, Expr<'db>)>,
        span: Span,
    ) -> Option<Call<'db>> {
        match self.operate(method, args, span).kind {
            ExprKind::Call(method, args) => Some((method, args)),
            _ => None,
        }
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
