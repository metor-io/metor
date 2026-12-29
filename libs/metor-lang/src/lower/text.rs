//! Lowers bytes and text.

use super::sequences::{USIZE_TY, advance, usize_};
use super::*;
use crate::db::{GenericArg, Project, defs};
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

    /// Calls a function of the prelude that borrows nothing past the call, and
    /// gives a scalar.
    fn helper(&mut self, name: &str, args: Vec<Arg>, returns: &Ty<'db>) -> mir::Expr {
        let to = self.temp(returns);
        self.out.push(Stmt::Call {
            to: Some(to.clone()),
            callee: Callee::Def(Instance::plain(self.db, self.prelude(name))),
            args,
        });
        let scalar = self.scalar_of(returns).expect("the result is a scalar");
        expr(scalar, M::Load(to))
    }

    /// Passes a view, which has to be good until now.
    fn view_args(&mut self, view: View, span: Span) -> [Arg; 2] {
        self.events.push(Event::Read(Path::root(view.root), span));
        let at = expr(Scalar::Address, M::Address(view.at));
        [Arg::Value(at), Arg::Value(view.len)]
    }

    fn same(
        &mut self,
        ty: &Ty<'db>,
        values: [Value<'db>; 2],
        spans: [Span; 2],
    ) -> Option<mir::Expr> {
        let mut views = Vec::with_capacity(2);
        for (value, span) in values.into_iter().zip(spans) {
            views.push((self.coerce(value, ty, span)?, span));
        }
        let mut args = Vec::with_capacity(4);
        for (view, span) in views {
            args.extend(self.view_args(view, span));
        }
        Some(self.helper("_Bytes.same", args, &Ty::Bool))
    }

    /// Lowers `a == b` for two runs of bytes that could differ in length.
    pub(super) fn same_bytes(
        &mut self,
        left: Value<'db>,
        right: Value<'db>,
        spans: [Span; 2],
    ) -> Option<mir::Expr> {
        self.same(&Ty::Slice(Box::new(U8)), [left, right], spans)
    }

    /// Lowers `a == b` for text.
    pub(super) fn same_text(
        &mut self,
        left: Value<'db>,
        right: Value<'db>,
        spans: [Span; 2],
    ) -> Option<mir::Expr> {
        self.same(&Ty::Str, [left, right], spans)
    }

    /// Compares text inside two values that are being compared.
    pub(super) fn equal_text(&mut self, ty: &Ty<'db>, a: &Place, b: &Place) -> mir::Expr {
        let [a, b] = [a, b].map(|place| Value::memory(ty.clone(), place.clone(), None));
        self.same_text(a, b, [Span::default(); 2])
            .unwrap_or_else(|| bool_(true))
    }

    /// Lowers `part in whole`.
    pub(super) fn contains(
        &mut self,
        part: &syntax::Expr,
        whole: &syntax::Expr,
        negated: bool,
        span: Span,
    ) -> Value<'db> {
        let before = self.events.len();
        let mut value = self.value(part, None, None);
        let mark = self.mark();
        let within = self.events.len();
        let all = self.value(whole, None, None);
        self.settle(mark, &mut value);
        if value.ty == Ty::Error || all.ty == Ty::Error {
            return Value::error();
        }
        let ty = if value.ty.is_text() && all.ty.is_text() {
            Ty::Str
        } else if self.is_bytes(&value.ty) && self.is_bytes(&all.ty) {
            Ty::Slice(Box::new(U8))
        } else {
            let (part, all) = (value.ty.display(self.db), all.ty.display(self.db));
            let message = format!("`in` looks for text in text, not a `{part}` in a `{all}`");
            return self.error(span, message);
        };
        // The later one first, so that its place in the events still holds.
        let Some(all) = self.coerce_at(all, &ty, whole.span, within) else {
            return Value::error();
        };
        let Some(value) = self.coerce_at(value, &ty, part.span, before) else {
            return Value::error();
        };
        let mut args = self.view_args(all, whole.span).to_vec();
        args.extend(self.view_args(value, part.span));
        let found = self.helper("_Bytes.contains", args, &Ty::Bool);
        Value::scalar(Ty::Bool, if negated { not(found) } else { found })
    }
}

/// Text.
impl<'db> Lower<'db> {
    /// Lowers `".."`: a view of it, or a `FrameStr` if one is wanted.
    pub(super) fn text_literal(
        &mut self,
        text: &str,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
        span: Span,
    ) -> Value<'db> {
        let Some(ty @ Ty::FrameStr(size)) = want else {
            return self.constant_view(text.as_bytes(), Ty::Str);
        };
        // Every size is at least 1.
        let size = size.known().unwrap_or(1);
        if text.len() >= size as usize {
            let (ty, len) = (ty.display(self.db), text.len());
            let room = size - 1;
            let message = format!("a `{ty}` holds at most {room} bytes, and this has {len}");
            return self.error(span, message);
        }
        if text.contains('\0') {
            return self.error(span, "a NUL would end this text");
        }
        let to = self.target(ty, to.zip(want));
        self.out.push(Stmt::Zero {
            at: to.clone(),
            size,
        });
        if !text.is_empty() {
            let from = self.data(text.as_bytes());
            self.out.push(Stmt::Copy {
                to: to.clone(),
                from,
                size: text.len() as u32,
            });
        }
        Value::owned(ty.clone(), to)
    }

    /// Calls a kernel that the prelude declares.
    pub(super) fn kernel(
        &mut self,
        name: &str,
        generics: Vec<GenericArg<'db>>,
        args: Vec<Arg>,
        to: Option<Place>,
    ) {
        let instance = Instance::new(self.db, self.prelude(name), generics);
        self.call_external(instance, to, args);
    }

    /// Views text. What a `FrameStr` holds ends where it stops being text.
    pub(super) fn text_view(
        &mut self,
        value: Value<'db>,
        span: Span,
        before: usize,
    ) -> Option<View> {
        let value = self.loaded(value, span);
        let (size, place) = match (&value.ty, value.kind) {
            (_, Kind::View(view)) => return Some(view),
            (Ty::FrameStr(size), Kind::Memory { place, .. }) => (size.clone(), place),
            _ => return None,
        };
        let root = self.lend_all(value.ty, value.path, Ty::Str, false, span, before);
        let at = self.local(Local::Pointer);
        self.out.push(Stmt::Point {
            to: at,
            address: expr(Scalar::Address, M::Address(place)),
        });
        let at = Place::local(at);
        let len = self.text_len(&at, &size);
        Some(View { at, len, root })
    }

    /// How much of the `size` bytes at `at` is text.
    pub(super) fn text_len(&mut self, at: &Place, size: &Dim) -> mir::Expr {
        let size = self.dim_expr(size);
        let len = Place::local(self.local(Local::Scalar(USIZE)));
        let address = expr(Scalar::Address, M::Address(at.clone()));
        let args = vec![Arg::Value(address), Arg::Value(size)];
        self.kernel("_text_len", Vec::new(), args, Some(len.clone()));
        expr(USIZE, M::Load(len))
    }

    /// Stops unless `at` is between two characters of `text`, or at an end.
    pub(super) fn check_edge(&mut self, text: &View, at: &mir::Expr) {
        if let M::Int(0) = *at.kind {
            return;
        }
        if *at == text.len {
            return;
        }
        let view = expr(Scalar::Address, M::Address(text.at.clone()));
        let args = [view, text.len.clone(), at.clone()].map(Arg::Value);
        let test = self.helper("_Text.is_edge", args.into(), &Ty::Bool);
        self.out.push(Stmt::Assert(test));
    }

    /// Stores other text in a `FrameStr`, as much as fits.
    pub(super) fn store_text(&mut self, to: &Place, size: &Dim, value: Value<'db>, span: Span) {
        let Some(view) = self.coerce(value, &Ty::Str, span) else {
            return;
        };
        // The text could be what `to` has now.
        let ty = Ty::FrameStr(size.clone());
        let temp = self.temp(&ty);
        let len = self.write_view(&temp, size, usize_(0), view, Style::default(), span);
        self.write_end(&temp, size, len);
        self.copy(to, temp, &ty);
    }

    /// Adds text to what is being built at `out`, which has `len` bytes so far.
    /// Returns how many it has then.
    pub(super) fn write_view(
        &mut self,
        out: &Place,
        size: &Dim,
        len: mir::Expr,
        view: View,
        style: Style,
        span: Span,
    ) -> mir::Expr {
        let mut args = vec![Arg::Address(out.clone()), Arg::Value(len)];
        args.extend(self.view_args(view, span));
        args.extend(style.args());
        let after = Place::local(self.local(Local::Scalar(USIZE)));
        let generics = vec![GenericArg::Size(size.clone())];
        self.kernel("_write_text", generics, args, Some(after.clone()));
        expr(USIZE, M::Load(after))
    }

    pub(super) fn write_end(&mut self, out: &Place, size: &Dim, len: mir::Expr) {
        let args = vec![Arg::Address(out.clone()), Arg::Value(len)];
        let generics = vec![GenericArg::Size(size.clone())];
        self.kernel("_write_end", generics, args, None);
    }

    /// Lowers `text.name(..)`.
    pub(super) fn text_method(
        &mut self,
        receiver: (Loc<'db>, Span, usize),
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        match name {
            _ if BYTES_METHODS.contains(&name) => {
                let def = self.prelude(&format!("_Text.{name}"));
                self.invoke(def, &[], Some(receiver), args, span, want, to)
            }
            "as_bytes" => {
                if let Some(arg) = args.first() {
                    return self.error(arg.value.span, "`as_bytes` takes no arguments");
                }
                let (receiver, at, before) = receiver;
                let Some(view) = self.coerce_at(receiver.value, &Ty::Str, at, before) else {
                    return Value::error();
                };
                Value {
                    ty: Ty::Slice(Box::new(U8)),
                    kind: Kind::View(view),
                    path: None,
                }
            }
            "split" => self.error(span, "`split` only works in a `for`"),
            _ => self.no_attribute(&receiver.0.value.ty, name, span),
        }
    }

    /// Lowers `i32.parse(s)`, which is `None` if `s` is not one.
    pub(super) fn parse(&mut self, ty: Ty<'db>, args: &[syntax::Arg], span: Span) -> Value<'db> {
        let Some(arg) = self.only("parse", args, span) else {
            return Value::error();
        };
        let Some(view) = self.view(arg, &Ty::Str) else {
            return Value::error();
        };
        let args = self.view_args(view, arg.span).to_vec();
        // The kernels have no name for a `usize`, which is a `u32` in memory.
        let read = match ty {
            Ty::Int(Int::Usize) => Ty::Int(Int::U32),
            _ => ty.clone(),
        };
        let to = self.temp(&Ty::Option(Box::new(ty.clone())));
        let generics = vec![GenericArg::Type(read)];
        self.kernel("_parse", generics, args, Some(to.clone()));
        Value::owned(Ty::Option(Box::new(ty)), to)
    }

    /// Lowers `for part in text.split(separator)`.
    pub(super) fn for_split(
        &mut self,
        (name, name_span): (&str, Span),
        text: &syntax::Expr,
        args: &[syntax::Arg],
        span: Span,
        body: &[syntax::Stmt],
    ) {
        let Some(separator) = self.only("split", args, span) else {
            return;
        };
        if matches!(&separator.kind, ExprKind::Str(text) if text.is_empty()) {
            self.error(separator.span, "this has to split at something");
            return;
        }
        let Some(all) = self.view(text, &Ty::Str) else {
            return;
        };
        let rest = self.new_view(Label::Loop, &Ty::Str);
        self.set_view(rest.at.local, rest.root, all);
        let Some(by) = self.view(separator, &Ty::Str) else {
            return;
        };
        let separator_view = self.new_view(Label::Loop, &Ty::Str);
        self.set_view(separator_view.at.local, separator_view.root, by);
        let by = separator_view;
        if !matches!(separator.kind, ExprKind::Str(_)) {
            let some = M::Compare(CompareOp::Gt, by.len.clone(), usize_(0));
            self.out.push(Stmt::Assert(expr(Scalar::Bool, some)));
        }
        let more = Place::local(self.local(Local::Scalar(Scalar::Bool)));
        self.out.push(Stmt::Assign(more.clone(), bool_(true)));
        self.stmt_loop(|l| {
            let end = l.flow.clone();
            let broken = l.loops.pop().expect("`stmt_loop` pushed it");
            l.loops.push(broken.join(end));
            l.break_unless(expr(Scalar::Bool, M::Load(more.clone())));
            let mut args = l.view_args(rest.clone(), span).to_vec();
            args.extend(l.view_args(by.clone(), separator.span));
            let end = l.helper("_Bytes.until", args, &USIZE_TY);
            let ends = M::Compare(CompareOp::Lt, end.clone(), rest.len.clone());
            let ends = l.once(expr(Scalar::Bool, ends));
            l.out.push(Stmt::Assign(more, ends.clone()));
            let start = l.local(Local::Pointer);
            let address = expr(Scalar::Address, M::Address(rest.at.clone()));
            l.out.push(Stmt::Point { to: start, address });
            let part_root = l.root(Label::Temp, &Ty::Str, RootKind::View);
            l.events.push(Event::View(part_root));
            l.events.push(Event::Join {
                holder: part_root,
                from: rest.root,
            });
            let part = View {
                at: Place::local(start),
                len: end.clone(),
                root: part_root,
            };
            let ((), skip) = l.aside(|l| {
                let next = M::Binary(Op::Add, end, by.len.clone());
                let next = l.once(expr(USIZE, next));
                let len = expr(USIZE, M::Binary(Op::Sub, rest.len.clone(), next.clone()));
                let at = advance(&rest.at, &next, 1);
                let root = rest.root;
                l.set_view(rest.at.local, root, View { at, len, root });
            });
            l.push_if(ends, skip, Aside::default());
            let part = Value {
                ty: Ty::Str,
                kind: Kind::View(part),
                path: None,
            };
            l.set(name, name_span, None, part, span);
            l.block(body);
        });
    }
}

/// What follows the `:` in `{x:>8.3f}`.
#[derive(Clone, Copy)]
pub(super) struct Style {
    pub fill: char,
    pub width: u32,
    /// As the kernels unpack it.
    pub bits: u32,
}

impl Default for Style {
    fn default() -> Self {
        Style {
            fill: ' ',
            width: 0,
            bits: 0,
        }
    }
}

impl Style {
    pub(super) fn args(self) -> [Arg; 3] {
        let u32_ = |value: u32| expr(Scalar::Int(Int::U32), M::Int(value.into()));
        [
            Arg::Value(u32_(self.fill.into())),
            Arg::Value(usize_(self.width)),
            Arg::Value(u32_(self.bits)),
        ]
    }
}
