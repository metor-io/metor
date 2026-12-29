//! Lowers f-strings, which a `FrameStr` holds.
//!
//! Everything between braces is evaluated first. Then kernels write each part
//! in turn, and cut the text at a character if it does not fit.

use super::text::Style;
use super::*;
use crate::db::GenericArg;
use crate::mir::Arg;
use crate::types::{MAX_LEN, count, enumeration};

/// The most elements an array in an f-string can have.
const MAX_ELEMENTS: u32 = 16;
/// What the kernels have room for.
const MAX_PRECISION: u32 = 100;
const MAX_WIDTH: u32 = 1024;

/// How much room text gets.
pub(super) enum Room {
    Exact(Dim),
    /// As much as it could take.
    Longest,
    /// As much as it could take, but at most this.
    AtMost(u32),
}

/// What to write next.
enum Step {
    Text(String),
    View(View, Style, Span),
    Number(Expr, Style),
}

/// The parts of an f-string, once their values are known.
struct Steps {
    all: Vec<Step>,
    /// The most bytes they take.
    longest: u64,
    /// The first part that could be of any length.
    endless: Option<Span>,
}

impl Steps {
    fn text(&mut self, text: &str) {
        self.longest += text.len() as u64;
        if let Some(Step::Text(last)) = self.all.last_mut() {
            last.push_str(text);
        } else {
            self.all.push(Step::Text(text.into()));
        }
    }
}

/// A value between braces.
struct Braced<'db> {
    value: Value<'db>,
    style: Style,
    span: Span,
    /// Where the events of this value start.
    before: usize,
}

/// An evaluated f-string segment before text values are coerced to views.
enum FormatPart<'a, 'db> {
    Text(&'a str),
    Value(Braced<'db>),
}

/// An f-string segment after text values have been coerced to `str` views.
enum ResolvedPart<'a, 'db> {
    Text(&'a str),
    TextView {
        view: View,
        longest: Option<u64>,
        style: Style,
        span: Span,
    },
    Value(Braced<'db>),
}

impl<'db> Lower<'db> {
    /// Lowers `f".."`.
    pub(super) fn format(&mut self, parts: &[syntax::Part], room: Room, span: Span) -> Value<'db> {
        let Some(steps) = self.steps(parts) else {
            return Value::error();
        };
        let longest = steps.longest.saturating_add(1);
        let size = match (room, steps.endless) {
            (Room::Exact(size), _) => size,
            (Room::AtMost(most), Some(_)) => Dim::Known(most),
            (Room::AtMost(most), None) => Dim::Known(longest.min(most.into()) as u32),
            (Room::Longest, Some(at)) => {
                let message = "this could be of any length, so give the text a type, as in \
                               `s: FrameStr[Literal[64]] = f\"..\"`";
                return self.error(at, message);
            }
            (Room::Longest, None) if longest > MAX_LEN.into() => {
                let message = format!("this text could take {longest} bytes; give it a type");
                return self.error(span, message);
            }
            (Room::Longest, None) => Dim::Known(longest as u32),
        };
        let ty = Ty::FrameStr(size.clone());
        let out = self.temp(&ty);
        self.write_steps(&out, &size, Expr::usize(0), steps);
        Value::owned(ty, out)
    }

    /// Lowers the right side of `left += right`.
    fn steps_to_add(&mut self, right: &syntax::Expr) -> Option<Steps> {
        match &right.kind {
            ExprKind::Format(parts) => self.steps(parts),
            _ => {
                let before = self.events.len();
                let value = self.value(right, None, None);
                match &value.ty {
                    Ty::Error => None,
                    ty if ty.is_text() => {
                        let braced = Braced {
                            style: Style::default(),
                            span: right.span,
                            before,
                            value,
                        };
                        self.steps_of(vec![FormatPart::Value(braced)])
                    }
                    ty => {
                        let ty = ty.display(self.db);
                        let message = format!("a `{ty}` does not join text; write `f\"{{x}}\"`");
                        self.error(right.span, message);
                        None
                    }
                }
            }
        }
    }

    /// Lowers `left += right`, where `left` was just lowered.
    pub(super) fn add_text(
        &mut self,
        mut left: Value<'db>,
        right: &syntax::Expr,
        span: Span,
    ) -> Value<'db> {
        let steps = self.after(|l| l.freeze(&mut left), |l| l.steps_to_add(right));
        let Some(steps) = steps else {
            return Value::error();
        };
        let (Ty::FrameStr(size), Kind::Memory { place, .. }) = (&left.ty, left.kind) else {
            let message = "a `str` is a view, which cannot grow; give this a type that has \
                           room, as in `s: FrameStr[Literal[64]]`";
            return self.error(span, message);
        };
        // What is added could be part of `left`.
        let out = self.temp(&left.ty);
        self.copy(&out, place, &left.ty);
        let len = self.text_len(&out, size);
        self.write_steps(&out, size, len, steps);
        Value::owned(left.ty, out)
    }

    fn write_steps(&mut self, out: &Place, size: &Dim, mut len: Expr, steps: Steps) {
        for step in steps.all {
            len = match step {
                Step::Text(text) => {
                    let view = View {
                        at: self.data(text.as_bytes()),
                        len: Expr::usize(text.len() as u32),
                        root: self.root(Label::Temp, &Ty::Str, RootKind::View),
                    };
                    self.events.push(Event::ClearLoans(view.root));
                    self.write_view(out, size, len, view, Style::default(), Span::default())
                }
                Step::View(view, style, span) => self.write_view(out, size, len, view, style, span),
                Step::Number(number, style) => self.write_number(out, size, len, number, style),
            };
        }
        self.write_end(out, size, len);
    }

    fn write_number(
        &mut self,
        out: &Place,
        size: &Dim,
        len: Expr,
        number: Expr,
        style: Style,
    ) -> Expr {
        let is_float_style = matches!(style.kind(), b'f' | b'e');
        let (ty, scalar) = match number.ty {
            Scalar::Float(float) => (Ty::Float(float), number.ty),
            _ if is_float_style => (F64, Scalar::Float(Float::F64)),
            Scalar::Int(int) if int.is_signed() => (Ty::Int(Int::I64), Scalar::I64),
            _ => (Ty::Int(Int::U64), Scalar::Int(Int::U64)),
        };
        let number = if number.ty == scalar {
            number
        } else {
            Expr::convert(scalar, number)
        };
        let mut args = vec![
            Arg::Address(out.clone()),
            Arg::Value(len),
            Arg::Value(number),
        ];
        args.extend(style.args());
        let after = Place::local(self.local(Local::Scalar(USIZE)));
        let generics = vec![GenericArg::Type(ty), GenericArg::Size(size.clone())];
        self.kernel("_write_number", generics, args, Some(after.clone()));
        Expr::load(USIZE, after)
    }

    fn steps<'a>(&mut self, parts: &'a [syntax::Part]) -> Option<Steps> {
        let mut all: Vec<FormatPart<'a, 'db>> = Vec::with_capacity(parts.len());
        let mut is_fine = true;
        for part in parts {
            match part {
                syntax::Part::Text(text) => all.push(FormatPart::Text(text.as_str())),
                syntax::Part::Value(e, spec) => {
                    let before = self.events.len();
                    let value = self.after(
                        |l| {
                            for part in &mut all {
                                if let FormatPart::Value(braced) = part {
                                    l.freeze(&mut braced.value);
                                }
                            }
                        },
                        |l| l.value(e, None, None),
                    );
                    if let Some(style) = self.style_of(&value.ty, spec, e.span) {
                        all.push(FormatPart::Value(Braced {
                            value,
                            style,
                            span: e.span,
                            before,
                        }));
                    } else {
                        is_fine = false;
                    }
                }
            }
        }
        if !is_fine {
            return None;
        }
        self.steps_of(all)
    }

    /// Reads what follows the `:` for a value that is a `ty`.
    fn style_of(&mut self, ty: &Ty<'db>, spec: &str, span: Span) -> Option<Style> {
        let of = match ty {
            Ty::Error => return None,
            Ty::Bool => Of::Bool,
            Ty::Enum(_) => Of::Text,
            ty if ty.is_text() => Of::Text,
            ty => {
                let (element, dims) = ty.numbers().unwrap_or((ty, &[]));
                if count(dims).is_some_and(|len| len > MAX_ELEMENTS) {
                    let ty = ty.display(self.db);
                    let message = format!(
                        "a `{ty}` has more than {MAX_ELEMENTS} elements, too many for text"
                    );
                    self.error(span, message);
                    return None;
                }
                match element {
                    Ty::Int(_) => Of::Int,
                    Ty::Float(_) => Of::Float,
                    _ => {
                        let ty = ty.display(self.db);
                        self.error(span, format!("a `{ty}` cannot go in text"));
                        return None;
                    }
                }
            }
        };
        match Style::parse(spec, of) {
            Ok(style) => Some(style),
            Err(message) => {
                self.error(span, message);
                None
            }
        }
    }

    fn steps_of(&mut self, all: Vec<FormatPart<'_, 'db>>) -> Option<Steps> {
        // Coerce text parts from right to left so each `coerce_at(..., before)`
        // inserts its temporary `Overwrite` before earlier event indices shift.
        let mut resolved = Vec::with_capacity(all.len());
        for part in all.into_iter().rev() {
            let next = match part {
                FormatPart::Text(text) => ResolvedPart::Text(text),
                FormatPart::Value(braced) if braced.value.ty.is_text() => {
                    let longest = match (&braced.value.ty, &braced.value.kind) {
                        (Ty::FrameStr(size), _) => Some(u64::from(size.known().unwrap_or(1)) - 1),
                        (_, Kind::View(view)) => match *view.len.kind {
                            M::Int(len) => Some(len as u64),
                            _ => None,
                        },
                        _ => None,
                    };
                    let view =
                        self.coerce_at(braced.value, &Ty::Str, braced.span, braced.before)?;
                    ResolvedPart::TextView {
                        view,
                        longest,
                        style: braced.style,
                        span: braced.span,
                    }
                }
                FormatPart::Value(braced) => ResolvedPart::Value(braced),
            };
            resolved.push(next);
        }
        resolved.reverse();
        let mut steps = Steps {
            all: Vec::new(),
            longest: 0,
            endless: None,
        };
        for part in resolved {
            let Braced {
                value, style, span, ..
            } = match part {
                ResolvedPart::Text(text) => {
                    steps.text(text);
                    continue;
                }
                ResolvedPart::TextView {
                    view,
                    longest,
                    style,
                    span,
                } => {
                    match style.longest_text(longest) {
                        Some(longest) => steps.longest += longest,
                        None => steps.endless = steps.endless.or(Some(span)),
                    }
                    steps.all.push(Step::View(view, style, span));
                    continue;
                }
                ResolvedPart::Value(braced) => braced,
            };
            match (value.ty, value.kind) {
                (Ty::Bool, Kind::Scalar(test)) => {
                    let view = self.choose(vec![(test, "True".into())], "False");
                    steps.longest += 5;
                    steps.all.push(Step::View(view, style, span));
                }
                (Ty::Enum(def), Kind::Scalar(value)) => {
                    let value = self.once(value);
                    let mut names: Vec<_> = enumeration(self.db, def)
                        .members
                        .iter()
                        .map(|(name, member)| {
                            let member = Expr::int(value.ty, *member);
                            let test = Expr::compare(CompareOp::Eq, value.clone(), member);
                            (test, name.to_string())
                        })
                        .collect();
                    let longest = names.iter().map(|(_, name)| style.padded(name)).max();
                    let (_, last) = names.pop()?;
                    let view = self.choose(names, &last);
                    steps.longest += longest.unwrap_or(0);
                    steps.all.push(Step::View(view, style, span));
                }
                (_, Kind::Scalar(number)) => number_step(&mut steps, number, style),
                (Ty::Array(element, dims), Kind::Memory { place, .. }) => {
                    let scalar = self.scalar_of(&element)?;
                    let start = self.local(Local::Pointer);
                    self.point_at(start, place);
                    // A size that is not known yet is checked once it is.
                    let dims: Vec<u32> = dims.iter().map(|dim| dim.known().unwrap_or(1)).collect();
                    let stride = self.size(&element).size;
                    let mut next = 0;
                    let mut number = || {
                        let at = Place::local(start).offset_by(next);
                        next += stride;
                        Expr::load(scalar, at)
                    };
                    array_steps(&mut steps, &dims, style, &mut number);
                }
                _ => return None,
            }
        }
        Some(steps)
    }

    /// Views the text of the last test that holds, or else `otherwise`.
    fn choose(&mut self, options: Vec<(Expr, String)>, otherwise: &str) -> View {
        let view = self.new_view(Label::Temp, &Ty::Str);
        let (local, root) = (view.at.local, view.root);
        let set = |l: &mut Self, text: &str| {
            let value = l.constant_view(text.as_bytes(), Ty::Str);
            if let Kind::View(text) = value.kind {
                l.set_view(local, root, text);
            }
        };
        set(self, otherwise);
        for (test, text) in options {
            let ((), then) = self.aside(|l| set(l, &text));
            self.push_if(test, then, Aside::default());
        }
        view
    }
}

fn number_step(steps: &mut Steps, number: Expr, style: Style) {
    steps.longest += style.longest_number(number.ty);
    steps.all.push(Step::Number(number, style));
}

/// Writes an array as Python writes a list.
fn array_steps(steps: &mut Steps, dims: &[u32], style: Style, number: &mut impl FnMut() -> Expr) {
    let [len, rest @ ..] = dims else {
        return number_step(steps, number(), style);
    };
    steps.text("[");
    for i in 0..*len {
        if i > 0 {
            steps.text(", ");
        }
        array_steps(steps, rest, style, number);
    }
    steps.text("]");
}

/// What a style is for.
#[derive(Clone, Copy, PartialEq)]
enum Of {
    Bool,
    Text,
    Int,
    Float,
}

const AFTER_SIGN: u32 = 4;
const PREFIX: u32 = 1 << 5;

impl Style {
    /// Reads `[[fill]align][sign][#][0][width][.precision][type]`.
    fn parse(spec: &str, of: Of) -> Result<Style, String> {
        let mut style = Style::default();
        if spec.is_empty() {
            return Ok(style);
        }
        if of == Of::Bool {
            return Err("a `bool` takes no format".into());
        }
        let align = |c: char| Some("<>^=".find(c)? as u32 + 1);
        let mut rest = spec;
        let mut chars = spec.chars();
        let (first, second) = (chars.next(), chars.next());
        let mut has_fill = false;
        if let (Some(fill), Some(found)) = (first, second.and_then(align)) {
            (style.fill, style.bits, has_fill) = (fill, found, true);
            rest = &spec[fill.len_utf8() + 1..];
        } else if let Some(found) = first.and_then(align) {
            style.bits = found;
            rest = &spec[1..];
        }
        if style.fill == '\0' {
            return Err("a NUL would end this text".into());
        }
        let mut is_for_numbers = style.bits == AFTER_SIGN;
        if let Some(after) = rest.strip_prefix(['+', '-', ' ']) {
            style.bits |= match rest.as_bytes()[0] {
                b'+' => 1 << 3,
                b' ' => 2 << 3,
                _ => 0,
            };
            is_for_numbers = true;
            rest = after;
        }
        if let Some(after) = rest.strip_prefix('#') {
            style.bits |= PREFIX;
            is_for_numbers = true;
            rest = after;
        }
        if let Some(after) = rest.strip_prefix('0') {
            if !has_fill {
                style.fill = '0';
            }
            if style.bits & 7 == 0 {
                style.bits |= AFTER_SIGN;
            }
            is_for_numbers = true;
            rest = after;
        }
        if let Some(width) = digits(&mut rest) {
            if width > MAX_WIDTH {
                return Err(format!("a width is at most {MAX_WIDTH}"));
            }
            style.width = width;
        }
        let mut precision = None;
        if let Some(after) = rest.strip_prefix('.') {
            rest = after;
            let found = digits(&mut rest).ok_or("the `.` needs a precision, as in `.3f`")?;
            // Text is only cut.
            if found > MAX_PRECISION && of != Of::Text {
                return Err(format!("a precision is at most {MAX_PRECISION}"));
            }
            let found = found.min(MAX_WIDTH);
            precision = Some(found);
            style.bits |= (found + 1) << 16;
        }
        let mut chars = rest.chars();
        let kind = chars.next();
        if chars.next().is_some() || matches!(kind, Some(',' | '_')) {
            return Err(format!("`{spec}` is not a format that is supported"));
        }
        let known = match of {
            Of::Text => "s",
            Of::Int => "dxXobfe",
            _ => "fe",
        };
        if let Some(kind) = kind.filter(|kind| !known.contains(*kind)) {
            let (what, known) = match of {
                Of::Text => ("text", "`s`"),
                Of::Int => ("an integer", "`d`, `x`, `X`, `o`, `b`, `f`, and `e`"),
                _ => ("a float", "`f` and `e`"),
            };
            return Err(format!("`{kind}` does not format {what}; {known} would"));
        }
        if of == Of::Text && is_for_numbers {
            return Err(format!("`{spec}` only formats numbers"));
        }
        if let Some(kind) = kind.filter(|kind| !matches!(kind, 'd' | 's')) {
            style.bits |= u32::from(kind) << 8;
        }
        let is_float_style = matches!(style.kind(), b'f' | b'e');
        if style.bits & PREFIX != 0 && !matches!(style.kind(), b'x' | b'X' | b'o' | b'b') {
            return Err("`#` goes with `x`, `X`, `o`, or `b`".into());
        }
        match (of, precision) {
            (Of::Float, Some(n)) if !is_float_style => Err(format!(
                "say how to write the digits, as in `.{n}f` or `.{n}e`"
            )),
            (Of::Int, Some(_)) if !is_float_style => {
                Err("an integer has no precision, except with `f` or `e`".into())
            }
            _ => Ok(style),
        }
    }

    fn kind(self) -> u8 {
        (self.bits >> 8) as u8
    }

    fn precision(self) -> Option<u64> {
        u64::from(self.bits >> 16).checked_sub(1)
    }

    /// How many bytes fill what `chars` characters leave of the width.
    fn padding_bytes(self, chars: u64) -> u64 {
        u64::from(self.width).saturating_sub(chars) * self.fill.len_utf8() as u64
    }

    /// How many bytes `text` takes.
    fn padded(self, text: &str) -> u64 {
        let most = self.precision().unwrap_or(u64::MAX);
        let chars = text.chars().take(most.try_into().unwrap_or(usize::MAX));
        let (count, len) = chars.fold((0, 0), |(count, len), c| {
            (count + 1, len + c.len_utf8() as u64)
        });
        len + self.padding_bytes(count)
    }

    /// The most bytes that text of up to `len` takes.
    fn longest_text(self, len: Option<u64>) -> Option<u64> {
        // A character is at most 4 bytes.
        let cut = self.precision().map(|most| 4 * most);
        let len = match (len, cut) {
            (Some(len), Some(cut)) => len.min(cut),
            (len, cut) => len.or(cut)?,
        };
        Some((len + self.padding_bytes(len.div_ceil(4))).max(self.padding_bytes(0)))
    }

    /// The most bytes that a number takes.
    fn longest_number(self, ty: Scalar) -> u64 {
        let part = |usual| match self.precision().unwrap_or(usual) {
            0 => 0,
            precision => 1 + precision,
        };
        let is_wide = ty == Scalar::Float(Float::F64);
        let (is_signed, bits, digits) = match ty {
            Scalar::Int(int) => {
                let most = 1_u128 << (int.bits() - u32::from(int.is_signed()));
                let digits = u64::from(most.ilog10()) + 1;
                (int.is_signed(), u64::from(int.bits()), digits)
            }
            _ => (true, 0, if is_wide { 309 } else { 39 }),
        };
        let len = match self.kind() {
            b'x' | b'X' => bits / 4,
            b'o' => bits.div_ceil(3),
            b'b' => bits,
            b'f' => digits + part(6),
            // `e+308`
            b'e' => 1 + part(6) + 5,
            // `2.2250738585072014e-308` and `1234567900000000.0`
            _ if bits == 0 => {
                if is_wide {
                    23
                } else {
                    18
                }
            }
            _ => digits,
        };
        let has_sign = is_signed || self.bits >> 3 & 3 != 0;
        let prefix = if self.bits & PREFIX != 0 { 2 } else { 0 };
        (len + u64::from(has_sign) + prefix).max(self.padding_bytes(0))
    }
}

/// Takes the digits that `rest` starts with.
fn digits(rest: &mut &str) -> Option<u32> {
    let end = rest.find(|c: char| !c.is_ascii_digit());
    let (number, after) = rest.split_at(end.unwrap_or(rest.len()));
    *rest = after;
    // More than a `u32` holds is too much for anything.
    (!number.is_empty()).then(|| number.parse().unwrap_or(u32::MAX))
}
