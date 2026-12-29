//! Lowers slices, `FixedList`, indexing, and `for`.

use super::{Access, Aside, I64_TY, Kind, Loc, Lower, M, USIZE, USIZE_TY, Value, View, is_const};
use crate::borrow::{Event, Label, Path, RootKind};
use crate::mir::{Expr, Index, Local, Note, Op, Place, Scalar, Stmt};
use crate::syntax::{self, CompareOp, ExprKind, Span};
use crate::types::{Int, Ty, is_host_made, list_items};

/// `base[from:to]`, as it is written.
#[derive(Clone, Copy)]
pub(super) struct SliceOf<'a> {
    base: &'a syntax::Expr,
    from: Option<&'a syntax::Expr>,
    to: Option<&'a syntax::Expr>,
    /// Of what is between the brackets.
    span: Span,
}

impl<'a> SliceOf<'a> {
    pub(super) fn new(e: &'a syntax::Expr) -> Option<Self> {
        let ExprKind::Index(base, index) = &e.kind else {
            return None;
        };
        let ExprKind::Slice(from, to) = &index.kind else {
            return None;
        };
        Some(SliceOf {
            base,
            from: from.as_deref(),
            to: to.as_deref(),
            span: index.span,
        })
    }
}

enum SliceBound {
    FromStart(Expr),
    FromEnd(u32),
}

pub(super) fn compare(op: CompareOp, a: &Expr, b: &Expr) -> Expr {
    if let (M::Int(a), M::Int(b)) = (&*a.kind, &*b.kind) {
        return Expr::bool(match op {
            CompareOp::Eq => a == b,
            CompareOp::Ne => a != b,
            CompareOp::Lt => a < b,
            CompareOp::Le => a <= b,
            CompareOp::Gt => a > b,
            CompareOp::Ge => a >= b,
        });
    }
    Expr::compare(op, a.clone(), b.clone())
}

fn arithmetic(op: Op, a: &Expr, b: &Expr) -> Expr {
    match (op, &*a.kind, &*b.kind) {
        // Only ever given a result that is in range.
        (Op::Sub, M::Int(a), M::Int(b)) if a >= b => Expr::int(USIZE, a - b),
        (Op::Add | Op::Sub, _, M::Int(0)) => a.clone(),
        _ => Expr::binary(op, a.clone(), b.clone()),
    }
}

/// `at` moved on by `index` elements, without a check.
pub(super) fn advance(at: &Place, index: &Expr, stride: u32) -> Place {
    if let M::Int(index) = *index.kind
        && let Some(off) = u32::try_from(index)
            .ok()
            .and_then(|i| i.checked_mul(stride))
            .and_then(|off| at.offset.checked_add(off))
    {
        return Place {
            offset: off,
            ..at.clone()
        };
    }
    let mut at = at.clone();
    at.indices.push(Index {
        index: index.clone(),
        stride,
        len: None,
    });
    at
}

/// Views.
impl<'db> Lower<'db> {
    /// Converts a compile-time `Dim` to a MIR `usize` expression. Symbolic
    /// generic parameters map to one canonical local per parameter name so
    /// `a[len(a)]` is detected as out of bounds without magic sentinel numbers.
    pub(super) fn dim_expr(&mut self, dim: &crate::types::Dim) -> Expr {
        match dim {
            crate::types::Dim::Known(n) => Expr::usize(*n),
            crate::types::Dim::Param(name) => {
                let local = if let Some(&local) = self.symbolic_dims.get(name) {
                    local
                } else {
                    let local = self.local(Local::Scalar(USIZE));
                    self.symbolic_dims.insert(name.clone(), local);
                    local
                };
                Expr::load(USIZE, Place::local(local))
            }
        }
    }

    fn symbolic_dim_name(&self, expr: &Expr) -> Option<&str> {
        let M::Load(place) = &*expr.kind else {
            return None;
        };
        if !place.is_direct_local() {
            return None;
        }
        self.symbolic_dims
            .iter()
            .find(|(_, local)| **local == place.local)
            .map(|(name, _)| name.as_str())
    }

    /// The element type, first element, and length of a sequence.
    fn sequence(&mut self, value: &Value<'db>) -> Option<(Ty<'db>, Place, Expr)> {
        Some(match (&value.ty, &value.kind) {
            (Ty::Array(element, dims), Kind::Memory { place, .. }) => {
                let len = self.dim_expr(&dims[0]);
                (Ty::row(element, dims), place.clone(), len)
            }
            (Ty::FixedList(element, _), Kind::Memory { place, .. }) => {
                let items = place.offset_by(list_items(self.size(element)));
                let len = Expr::load(USIZE, place.clone());
                ((**element).clone(), items, len)
            }
            (Ty::Slice(element), Kind::View(view)) => {
                ((**element).clone(), view.at.clone(), view.len.clone())
            }
            _ => return None,
        })
    }

    /// Makes the locals of a view that is not set yet.
    pub(super) fn new_view(&mut self, label: Label, ty: &Ty<'db>) -> View {
        let local = self.local(Local::Pointer);
        self.local(Local::Scalar(USIZE));
        View {
            at: Place::local(local),
            len: Expr::load(USIZE, Place::local(local + 1)),
            root: self.root(label, ty, RootKind::View),
        }
    }

    /// How far apart the elements of a view are.
    pub(super) fn stride(&self, ty: &Ty<'db>) -> u32 {
        match ty {
            Ty::Slice(element) => self.size(element).size,
            _ => 1,
        }
    }

    /// Sets the view at `local` and `local + 1`.
    pub(super) fn set_view(&mut self, local: u32, root: u32, view: View) {
        self.hold(root, &[view.root]);
        // The new address and length may both come from the old ones.
        let len = if view.at.local == local {
            self.once(view.len)
        } else {
            view.len
        };
        self.point_at(local, view.at);
        self.out.push(Stmt::Assign(Place::local(local + 1), len));
        self.note_view(local, root);
    }

    /// Notes that the view at `local` now borrows what it looks at.
    pub(super) fn note_view(&mut self, local: u32, root: u32) {
        let ty = self.roots[root as usize].ty.clone();
        if ty.is_view() {
            let stride = self.stride(&ty);
            let note = Note::View {
                view: local,
                stride,
            };
            self.out.push(Stmt::Note(note));
        }
    }

    /// Views all of `value`, if it is something a `Slice` can view.
    /// `before` is the index in `self.events` before `value` was evaluated so a
    /// reused temporary's `Event::Overwrite` runs before any views read by `value`.
    fn view_all(
        &mut self,
        value: Value<'db>,
        span: Span,
        before: usize,
    ) -> Option<(Ty<'db>, View)> {
        if value.ty.is_text() {
            return Some((Ty::Str, self.text_view(value, span, before)?));
        }
        let value = self.loaded(value, span);
        let (element, at, len) = self.sequence(&value)?;
        let ty = Ty::Slice(Box::new(element));
        if let Kind::View(view) = value.kind {
            return Some((ty, view));
        }
        let root = self.lend_all(value.ty, value.path, ty.clone(), false, span, before);
        Some((ty, View { at, len, root }))
    }

    /// Makes what holds the loan of a view of all of an `of`, or of a borrow
    /// that can change it.
    pub(super) fn lend_all(
        &mut self,
        of: Ty<'db>,
        path: Option<Path>,
        view: Ty<'db>,
        mutable: bool,
        span: Span,
        before: usize,
    ) -> u32 {
        let root = self.root(Label::Temp, &view, RootKind::View);
        if let (Some(path), Some(inner)) = (&path, self.roots[root as usize].inner) {
            self.hold(inner, &[self.within(path.root)]);
        }
        let path = path.unwrap_or_else(|| {
            let temp = self.root(Label::Temp, &of, RootKind::Owned);
            let at = before.min(self.events.len());
            self.events.insert(at, Event::Overwrite(temp, span));
            Path::root(temp)
        });
        self.events.push(Event::ClearLoans(root));
        self.events.push(Event::Lend {
            holder: root,
            path,
            mutable,
            span,
        });
        root
    }

    /// Turns `value` into a view of type `ty`.
    pub(super) fn coerce(&mut self, value: Value<'db>, ty: &Ty<'db>, span: Span) -> Option<View> {
        let before = self.events.len();
        self.coerce_at(value, ty, span, before)
    }

    pub(super) fn coerce_at(
        &mut self,
        value: Value<'db>,
        ty: &Ty<'db>,
        span: Span,
        before: usize,
    ) -> Option<View> {
        let found = value.ty.clone();
        match self.view_all(value, span, before) {
            Some((view_ty, view)) if view_ty == *ty => Some(view),
            _ => {
                self.mismatch(span, ty, &found);
                None
            }
        }
    }

    /// Lowers `e` to a view of type `ty`.
    pub(super) fn view(&mut self, e: &syntax::Expr, ty: &Ty<'db>) -> Option<View> {
        let before = self.events.len();
        let value = self.value(e, Some(ty), None);
        self.coerce_at(value, ty, e.span, before)
    }

    /// Lowers `then if test else orelse` to a view of type `ty`. Each arm may
    /// be something else that a slice can view.
    pub(super) fn view_either(
        &mut self,
        test: &syntax::Expr,
        then: &syntax::Expr,
        orelse: &syntax::Expr,
        ty: &Ty<'db>,
    ) -> Value<'db> {
        let view = self.new_view(Label::Temp, ty);
        let (local, root) = (view.at.local, view.root);
        let arm = |e| {
            move |l: &mut Self| {
                if let Some(arm) = l.view(e, ty) {
                    l.set_view(local, root, arm);
                }
            }
        };
        self.branch(test, arm(then), arm(orelse));
        Value::view(ty.clone(), view)
    }

    /// How far before the end `index` is, if it is a negative constant.
    fn distance_from_end(&mut self, index: &syntax::Expr) -> Option<u32> {
        if !self.is_literal(index) || self.has_float(index) {
            return None;
        }
        let value = self.attempt(|l| l.scalar(index, &I64_TY));
        match *value.kind {
            M::Int(at) if at < 0 => u32::try_from(-at).ok(),
            _ => None,
        }
    }

    /// Lowers `base[from:to]`.
    pub(super) fn slice(&mut self, slice: SliceOf<'_>) -> Value<'db> {
        let before = self.events.len();
        let value = self.loc(slice.base).value;
        self.slice_of(value, slice, before)
    }

    /// Lowers `base[from:to]` as something to assign to. Returns its type, the
    /// elements, and what they are part of.
    pub(super) fn slice_to_change(
        &mut self,
        slice: SliceOf<'_>,
    ) -> Option<(Ty<'db>, View, Option<Path>)> {
        let SliceOf { base, .. } = slice;
        let before = self.events.len();
        let mut loc = self.loc(base);
        if loc.value.ty.is_text() {
            self.error(base.span, "text cannot be changed in place");
            return None;
        }
        if let Kind::View(_) = loc.value.kind {
            loc.access = Access::View;
        }
        let (refusal, path) = (self.refusal(&loc), loc.value.path.clone());
        let value = self.slice_of(loc.value, slice, before);
        let (Ty::Slice(element), Kind::View(view)) = (&value.ty, value.kind) else {
            return None;
        };
        if let Some(reason) = refusal {
            self.error(base.span, reason);
            return None;
        }
        if !element.is_copy(self.db) {
            let name = element.display(self.db);
            let message = format!("a `{name}` is not Copy, so assign one element at a time");
            self.error(base.span, message);
            return None;
        }
        Some((value.ty, view, path))
    }

    /// Lowers a slice of `base`, which `slice.base` was lowered to. `before` is
    /// as in [`view_all`](Self::view_all).
    fn slice_of(&mut self, base: Value<'db>, slice: SliceOf<'_>, before: usize) -> Value<'db> {
        if base.ty == Ty::Error {
            return base;
        }
        let SliceOf { from, to, span, .. } = slice;
        let base_span = slice.base.span;
        let name = base.ty.display(self.db);
        let Some((ty, mut view)) = self.view_all(base, base_span, before) else {
            return self.error(base_span, format!("a `{name}` cannot be sliced"));
        };
        let stride = self.stride(&ty);
        // Counted from the start, or else from the end.
        let bound = |l: &mut Self, bound: Option<&syntax::Expr>| {
            bound.map(|bound| match l.distance_from_end(bound) {
                Some(back) => SliceBound::FromEnd(back),
                None => {
                    let bound = l.scalar(bound, &USIZE_TY);
                    SliceBound::FromStart(l.once(bound))
                }
            })
        };
        let (from, to) = self.after(
            |l| l.freeze_view(&mut view),
            |l| (bound(l, from), bound(l, to)),
        );
        let len = self.once(view.len.clone());
        let mut bound = |bound: Option<SliceBound>| {
            bound.map(|bound| match bound {
                SliceBound::FromStart(expr) => expr,
                // Before the start this wraps, to a bound past the end.
                SliceBound::FromEnd(back) => {
                    let bound = match *len.kind {
                        M::Int(len) if len < back.into() => Expr::int(USIZE, i128::from(u32::MAX)),
                        _ => arithmetic(Op::Sub, &len, &Expr::usize(back)),
                    };
                    self.once(bound)
                }
            })
        };
        let (from, to) = (bound(from), bound(to));
        let ends = [from.clone(), to.clone()];
        let from = from.unwrap_or_else(|| Expr::usize(0));
        let end = to.clone().unwrap_or_else(|| len.clone());
        let ordered = compare(CompareOp::Le, &from, &end);
        let inside = to.map(|to| compare(CompareOp::Le, &to, &len));
        for check in [Some(ordered), inside].into_iter().flatten() {
            match *check.kind {
                M::Bool(true) => {}
                M::Bool(false) => {
                    return self.error(span, "this range is out of order or past the end");
                }
                _ => self.out.push(Stmt::Assert(check)),
            }
        }
        if ty == Ty::Str {
            view.len = len.clone();
            for end in ends.into_iter().flatten() {
                self.check_edge(&view, &end);
            }
        }
        // Its own root, so that `rest = rest[1:]` can replace `rest`'s loans.
        let root = self.root(Label::Temp, &ty, RootKind::View);
        self.hold(root, &[view.root]);
        let view = View {
            at: advance(&view.at, &from, stride),
            len: arithmetic(Op::Sub, &end, &from),
            root,
        };
        Value::view(ty, view)
    }

    /// Lowers `base[index]` to a place.
    pub(super) fn element(
        &mut self,
        base: &syntax::Expr,
        index: &syntax::Expr,
        span: Span,
    ) -> Loc<'db> {
        let mut base = self.loc(base);
        if base.value.ty == Ty::Error {
            return base;
        }
        if base.value.ty.is_text() {
            let message = "text has no single bytes; write `s.as_bytes()[i]`, or `s[i:j]` for text";
            base.value = self.error(span, message);
            return base;
        }
        if let Ty::Array(..) = base.value.ty {
            return self.array_element(base, index, span);
        }
        if let (Ty::Tuple(parts), Kind::Memory { place, .. }) = (&base.value.ty, &base.value.kind) {
            let at = match index.kind {
                ExprKind::Int(at) => usize::try_from(at).ok().filter(|at| *at < parts.len()),
                _ => self
                    .distance_from_end(index)
                    .and_then(|back| parts.len().checked_sub(back as usize)),
            };
            let value = match at {
                Some(at) => {
                    let offset = crate::types::struct_layout(self.db, parts.iter()).offsets[at];
                    let path = base.value.path.clone();
                    Value::memory(parts[at].clone(), place.offset_by(offset), path)
                }
                None => {
                    let message = format!(
                        "a tuple's index is a literal, and this one has {} parts",
                        parts.len()
                    );
                    self.error(index.span, message)
                }
            };
            return Loc {
                value,
                access: Access::Temp,
            };
        }
        let Some((element, mut place, len)) = self.sequence(&base.value) else {
            let message = format!("a `{}` cannot be indexed", base.value.ty.display(self.db));
            let value = self.error(span, message);
            return Loc { value, ..base };
        };
        let stride = self.size(&element).size;
        self.index_place(&mut place, index, len, stride);
        let mut path = base.value.path.take().map(Path::element);
        if let Kind::View(view) = &base.value.kind {
            base.access = Access::View;
            path = Some(Path::root(view.root));
        }
        Loc {
            value: Value::memory(element, place, path),
            access: base.access,
        }
    }

    /// Moves `place` to the element `index` of `len`, each `stride` bytes long.
    pub(super) fn index_place(
        &mut self,
        place: &mut Place,
        index: &syntax::Expr,
        mut len: Expr,
        stride: u32,
    ) {
        let from_end = self.distance_from_end(index);
        // A list has its length beside its elements, and the index could have
        // called something that changed it. Any other length stays what it was.
        let list = match *len.kind {
            M::Load(ref at) if at.local == place.local && at.indices == place.indices => {
                Some(at.offset)
            }
            _ => None,
        };
        let freeze = |l: &mut Self| {
            l.freeze_place(place);
            match list {
                Some(offset) => {
                    let at = Place {
                        offset,
                        ..place.clone()
                    };
                    len = Expr::load(USIZE, at);
                }
                None => l.freeze_expr(&mut len),
            }
        };
        let mut at = match from_end {
            Some(_) => Expr::usize(0),
            None => self.after(freeze, |l| l.scalar(index, &USIZE_TY)),
        };
        if let Some(back) = from_end {
            if let M::Int(len) = *len.kind
                && i128::from(back) > len
            {
                let message = format!("index -{back} is before the start, and there are {len}");
                self.error(index.span, message);
                return;
            }
            // Before the start this wraps, to an index past the end.
            at = arithmetic(Op::Sub, &len, &Expr::usize(back));
        }
        match (&*at.kind, &*len.kind) {
            (M::Int(at_val), M::Int(len_val)) if at_val < len_val => {
                if let Some(off) = u32::try_from(*at_val)
                    .ok()
                    .and_then(|i| i.checked_mul(stride))
                    .and_then(|off| place.offset.checked_add(off))
                {
                    place.offset = off;
                } else {
                    place.indices.push(Index {
                        index: at,
                        stride,
                        len: Some(len),
                    });
                }
            }
            (M::Int(at_val), M::Int(len_val)) => {
                let message = format!("index {at_val} is past the end, which is {len_val}");
                self.error(index.span, message);
            }
            _ if at == len => {
                if let Some(name) = self.symbolic_dim_name(&len) {
                    let message = format!("index {name} is past the end, which is {name}");
                    self.error(index.span, message);
                } else {
                    place.indices.push(Index {
                        index: at,
                        stride,
                        len: Some(len),
                    });
                }
            }
            _ => place.indices.push(Index {
                index: at,
                stride,
                len: Some(len),
            }),
        }
    }
}

/// Library functions on sequences.
impl<'db> Lower<'db> {
    /// The single unnamed argument of `name`, or an error.
    pub(super) fn single_unnamed_arg<'a>(
        &mut self,
        name: &str,
        args: &'a [syntax::Arg],
        span: Span,
    ) -> Option<&'a syntax::Expr> {
        match args {
            [arg] if arg.name.is_none() => Some(&arg.value),
            _ => {
                self.error(span, format!("`{name}` takes one unnamed argument"));
                None
            }
        }
    }

    pub(super) fn length(&mut self, args: &[syntax::Arg], span: Span) -> Value<'db> {
        let Some(arg) = self.single_unnamed_arg("len", args, span) else {
            return Value::error();
        };
        let value = self.loc(arg).value;
        if let Some(path) = &value.path {
            self.events.push(Event::Read(path.clone(), arg.span));
        }
        if value.ty.is_text() {
            let before = self.events.len();
            let Some(view) = self.coerce_at(value, &Ty::Str, arg.span, before) else {
                return Value::error();
            };
            self.events
                .push(Event::Read(Path::root(view.root), arg.span));
            return Value::scalar(USIZE_TY, view.len);
        }
        match self.sequence(&value) {
            Some((_, mut place, len)) => {
                // An array's length is known without looking at it.
                if let Ty::Array(..) = value.ty {
                    self.check_place(&mut place);
                }
                Value::scalar(USIZE_TY, len)
            }
            None => self.no_operator("len", &value.ty, arg.span),
        }
    }

    pub(super) fn copy_of(
        &mut self,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
    ) -> Value<'db> {
        let Some(arg) = self.single_unnamed_arg("copy", args, span) else {
            return Value::error();
        };
        let mut value = self.value(arg, want, None);
        if let Kind::View(_) = value.kind {
            return self.error(arg.span, "a view cannot be copied; it is only borrowed");
        }
        let Some(path) = value.path.take() else {
            return value;
        };
        if is_host_made(self.db, &value.ty) {
            let ty = value.ty.display(self.db);
            let message = format!("only a host can make an `{ty}`, so it cannot be copied");
            return self.error(arg.span, message);
        }
        let from = self.within(path.root);
        self.events.push(Event::Read(path, arg.span));
        // Nothing owns memory elsewhere, so a copy of the bytes is a copy.
        let ty = value.ty.clone();
        let to = self.temp(&ty);
        self.store_same(&to, value, arg.span);
        self.made(ty, to, &[from], arg.span)
    }

    pub(super) fn empty_list(
        &mut self,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if let Some(arg) = args.first() {
            return self.error(arg.value.span, "a `FixedList` starts empty");
        }
        let Some(ty @ Ty::FixedList(..)) = want else {
            let message = "this needs a type, as in `xs: FixedList[u8, Literal[8]] = FixedList()`";
            return self.error(span, message);
        };
        let to = self.target(ty, to);
        self.out.push(Stmt::Assign(to.clone(), Expr::usize(0)));
        self.made(ty.clone(), to, &[], span)
    }

    /// Lowers a call to one of `FixedList`'s own methods.
    pub(super) fn list_method(
        &mut self,
        list: Loc<'db>,
        list_span: Span,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
    ) -> Value<'db> {
        let refusal = self.refusal(&list);
        let value = list.value;
        let Some((element, ..)) = self.sequence(&value) else {
            return Value::error();
        };
        let (Ty::FixedList(_, room), Kind::Memory { place, .. }) = (&value.ty, &value.kind) else {
            return Value::error();
        };
        let (room, mut place) = (room.clone(), place.clone());
        let room = self.dim_expr(&room);
        let stride = self.size(&element).size;
        let first = list_items(self.size(&element));
        let parts = |place: &Place| (place.offset_by(first), Expr::load(USIZE, place.clone()));
        if !matches!(name, "append" | "extend" | "remove_prefix" | "clear") {
            return self.no_attribute(&value.ty, name, span);
        }
        if let Some(reason) = refusal {
            return self.error(list_span, reason);
        }
        let arg = if name == "clear" {
            if let Some(arg) = args.first() {
                return self.error(arg.value.span, "`clear` takes no arguments");
            }
            None
        } else {
            match self.single_unnamed_arg(name, args, span) {
                Some(arg) => Some(arg),
                None => return Value::error(),
            }
        };
        // Which list this is, is known before the argument is worked out. How
        // long it is, is not: that can call something which also changes it.
        let freeze = |l: &mut Self| l.freeze_place(&mut place);
        let result = Place::local(self.local(Local::Scalar(Scalar::Bool)));
        match (name, arg) {
            ("append", Some(arg)) => {
                let mut new = self.after(freeze, |l| l.value_for(arg, &element));
                // It may be read from this list.
                self.freeze(&mut new);
                let (items, len) = parts(&place);
                self.mark_list_changed(&place, &value.ty, value.path.as_ref(), list_span);
                let fits = compare(CompareOp::Lt, &len, &room);
                self.out.push(Stmt::Assign(result.clone(), fits));
                let ((), add) = self.aside(|l| {
                    let from = l.keep(&advance(&items, &len, stride), &element, new, arg.span);
                    let len = arithmetic(Op::Add, &len, &Expr::usize(1));
                    l.out.push(Stmt::Assign(place, len));
                    if let Some(path) = &value.path {
                        l.gain(path, &from, arg.span);
                    }
                });
                let fits = Expr::load(Scalar::Bool, result.clone());
                self.push_if(fits, add, Aside::default());
            }
            ("extend", Some(arg)) => {
                let ty = Ty::Slice(Box::new(element.clone()));
                if !element.is_copy(self.db) {
                    return self.no_operator("extend", &value.ty, span);
                }
                let Some(more) = self.after(freeze, |l| l.view(arg, &ty)) else {
                    return Value::error();
                };
                let (items, len) = parts(&place);
                self.mark_list_changed(&place, &value.ty, value.path.as_ref(), list_span);
                self.events
                    .push(Event::Read(Path::root(more.root), arg.span));
                if let Some(path) = value.path.as_ref().filter(|_| element.borrows(self.db)) {
                    self.gain(path, &[self.within(more.root)], arg.span);
                }
                let count = self.once(more.len);
                // Subtracted, because adding could wrap.
                let left = Expr::binary(Op::Sub, room, len.clone());
                let fits = compare(CompareOp::Le, &count, &left);
                self.out.push(Stmt::Assign(result.clone(), fits));
                let ((), add) = self.aside(|l| {
                    l.out.push(Stmt::Move {
                        to: advance(&items, &len, stride),
                        from: more.at,
                        size: bytes(&count, stride),
                    });
                    let len = arithmetic(Op::Add, &len, &count);
                    l.out.push(Stmt::Assign(place, len));
                });
                let fits = Expr::load(Scalar::Bool, result.clone());
                self.push_if(fits, add, Aside::default());
            }
            ("remove_prefix", Some(arg)) => {
                let count = self.after(freeze, |l| l.scalar(arg, &USIZE_TY));
                let count = self.once(count);
                let (items, len) = parts(&place);
                self.mark_list_changed(&place, &value.ty, value.path.as_ref(), list_span);
                self.out
                    .push(Stmt::Assert(compare(CompareOp::Le, &count, &len)));
                let left = Expr::binary(Op::Sub, len, count.clone());
                self.out.push(Stmt::Assign(place.clone(), left));
                let len = Expr::load(USIZE, place);
                self.out.push(Stmt::Move {
                    from: advance(&items, &count, stride),
                    to: items,
                    size: bytes(&len, stride),
                });
                return Value::none();
            }
            _ => {
                self.mark_list_changed(&place, &value.ty, value.path.as_ref(), list_span);
                self.out.push(Stmt::Assign(place, Expr::usize(0)));
                return Value::none();
            }
        }
        Value::scalar(Ty::Bool, Expr::load(Scalar::Bool, result))
    }

    fn mark_list_changed(&mut self, place: &Place, ty: &Ty<'db>, path: Option<&Path>, span: Span) {
        self.effects += 1;
        let size = self.size(ty).size;
        self.out.push(Stmt::Note(Note::Changed {
            at: place.clone(),
            size,
        }));
        if let Some(path) = path {
            self.events.push(Event::Mutate(path.clone(), span));
        }
    }
}

pub(super) fn bytes(count: &Expr, stride: u32) -> Expr {
    match (stride, &*count.kind) {
        (1, _) => count.clone(),
        (_, M::Int(c)) => match u32::try_from(*c).ok().and_then(|c| c.checked_mul(stride)) {
            Some(total) => Expr::usize(total),
            None => Expr::binary(Op::Mul, count.clone(), Expr::usize(stride)),
        },
        _ => Expr::binary(Op::Mul, count.clone(), Expr::usize(stride)),
    }
}

/// `for`.
impl<'db> Lower<'db> {
    pub(super) fn stmt_for(
        &mut self,
        target: &syntax::Expr,
        iter: &syntax::Expr,
        body: &[syntax::Stmt],
    ) {
        if let ExprKind::Call(func, args) = &iter.kind
            && let ExprKind::Attr(text, method) = &func.kind
            && method == "split"
        {
            let ExprKind::Name(name) = &target.kind else {
                self.error(target.span, "`split` gives one part at a time");
                return;
            };
            return self.for_split((name, target.span), text, args, iter.span, body);
        }
        if let Some(args) = self.builtin_call_args("range", iter) {
            return self.for_range(target, args, iter.span, body);
        }
        let (mut counter, mut target, mut iter) = (None, target, iter);
        if let Some(args) = self.builtin_call_args("enumerate", iter) {
            let Some(inner) = self.single_unnamed_arg("enumerate", args, iter.span) else {
                return;
            };
            let ExprKind::Tuple(targets) = &target.kind else {
                self.error(target.span, "write `for i, x in enumerate(..)`");
                return;
            };
            let [i, x] = &targets[..] else {
                self.error(target.span, "`enumerate` gives an index and an element");
                return;
            };
            (counter, target, iter) = (Some(i), x, inner);
        }
        let single = std::slice::from_ref(target);
        let (targets, iters) = match (self.builtin_call_args("zip", iter), &target.kind) {
            (Some(args), ExprKind::Tuple(targets)) if args.len() == targets.len() => {
                if let Some(arg) = args.iter().find(|arg| arg.name.is_some()) {
                    self.error(arg.value.span, "`zip` takes unnamed arguments");
                    return;
                }
                (&targets[..], args.iter().map(|arg| &arg.value).collect())
            }
            (Some(args), _) => {
                let message = format!("this `zip` needs {} names", args.len());
                self.error(target.span, message);
                return;
            }
            (None, _) => (single, vec![iter]),
        };
        let mut names = Vec::with_capacity(targets.len());
        for target in counter.into_iter().chain(targets) {
            let ExprKind::Name(name) = &target.kind else {
                self.error(target.span, "a loop assigns to a name");
                return;
            };
            names.push((name, target.span));
        }
        let mut items = Vec::with_capacity(iters.len());
        let mut len: Option<Expr> = None;
        for iter in iters {
            let Some((view, element)) = self.looped(iter) else {
                return;
            };
            len = Some(match len {
                None => view.len.clone(),
                // `zip` ends with the shortest.
                Some(len) => {
                    let less = compare(CompareOp::Lt, &view.len, &len);
                    let least = Expr::select(less, view.len.clone(), len);
                    self.once(least)
                }
            });
            items.push((view, element, iter.span));
        }
        let Some(len) = len else {
            return;
        };
        let next = Place::local(self.local(Local::Scalar(USIZE)));
        self.out.push(Stmt::Assign(next.clone(), Expr::usize(0)));
        let at = Expr::load(USIZE, next.clone());
        let test = compare(CompareOp::Lt, &at, &len);
        let after = arithmetic(Op::Add, &at, &Expr::usize(1));
        self.count_loop(test, |l| {
            for (view, _, span) in &items {
                l.events.push(Event::Read(Path::root(view.root), *span));
            }
            let mut names = names.into_iter();
            if counter.is_some()
                && let Some((name, span)) = names.next()
            {
                l.set(name, span, None, Value::scalar(USIZE_TY, at.clone()), span);
            }
            for ((name, name_span), (view, element, span)) in names.zip(items) {
                let place = advance(&view.at, &at, l.size(&element).size);
                if !element.is_copy(l.db) {
                    l.set_borrow(name, name_span, element, place, view.root, None);
                    continue;
                }
                let path = element.borrows(l.db).then(|| Path::root(view.root));
                let value = l.read(element, place, path);
                l.set(name, name_span, None, value, span);
            }
            l.out.push(Stmt::Assign(next, after));
            l.block(body);
        });
    }

    /// Lowers a loop that runs `body` while `test` holds.
    fn count_loop(&mut self, test: Expr, body: impl FnOnce(&mut Self)) {
        self.stmt_loop(|l| {
            l.join_loop_exit(l.flow.clone());
            l.break_unless(test);
            body(l);
        });
    }

    /// Returns the argument slice if `expr` is a call to the builtin `name`.
    fn builtin_call_args<'a>(
        &self,
        name: &str,
        expr: &'a syntax::Expr,
    ) -> Option<&'a [syntax::Arg]> {
        let ExprKind::Call(func, args) = &expr.kind else {
            return None;
        };
        self.is_builtin(func, name).then_some(&args[..])
    }

    /// Views what a loop goes over, and gives the type of its elements.
    fn looped(&mut self, iter: &syntax::Expr) -> Option<(View, Ty<'db>)> {
        let before = self.events.len();
        let value = self.loc(iter).value;
        if value.ty == Ty::Error {
            return None;
        }
        if value.ty.is_text() {
            let message = "loop over `s.split(\",\")` or `s.as_bytes()`";
            self.error(iter.span, message);
            return None;
        }
        let ty = value.ty.display(self.db);
        let Some((view_ty, view)) = self.view_all(value, iter.span, before) else {
            self.error(iter.span, format!("a `{ty}` cannot be looped over"));
            return None;
        };
        let Ty::Slice(element) = &view_ty else {
            return None;
        };
        let all = self.new_view(Label::Loop, &view_ty);
        self.set_view(all.at.local, all.root, view);
        Some((all, (**element).clone()))
    }

    /// The type that a `range` counts in: that of its first bound that has one,
    /// or else `usize`, unless a bound is negative.
    fn range_type(&mut self, bounds: &[&syntax::Expr]) -> Int {
        let mut found = None;
        for bound in bounds {
            if self.is_literal(bound) {
                if found.is_none() && self.distance_from_end(bound).is_some() {
                    found = Some(Int::I64);
                }
            } else if let Ty::Int(int) = self.probe(bound) {
                return int;
            }
        }
        found.unwrap_or(Int::Usize)
    }

    /// Lowers `for i in range(start, stop, step)`.
    fn for_range(
        &mut self,
        target: &syntax::Expr,
        args: &[syntax::Arg],
        span: Span,
        body: &[syntax::Stmt],
    ) {
        let ExprKind::Name(name) = &target.kind else {
            self.error(target.span, "a `range` gives one number at a time");
            return;
        };
        if args.is_empty() || args.len() > 3 || args.iter().any(|arg| arg.name.is_some()) {
            self.error(span, "`range` takes 1 to 3 unnamed arguments");
            return;
        }
        let bounds: Vec<_> = args.iter().take(2).map(|arg| &arg.value).collect();
        let int = self.range_type(&bounds);
        let (ty, scalar) = (Ty::Int(int), Scalar::Int(int));
        let mut ends = Vec::with_capacity(2);
        for bound in &bounds {
            let end = self.scalar(bound, &ty);
            ends.push(self.constant_or_local(end));
        }
        let number = |value: i128| Expr::int(scalar, value);
        let (start, stop) = match &ends[..] {
            [start, stop] => (start.clone(), stop.clone()),
            _ => (number(0), ends[0].clone()),
        };
        let step = match args.get(2) {
            None => 1,
            Some(arg) => match *self.scalar(&arg.value, &I64_TY).kind {
                M::Int(0) => {
                    self.error(arg.value.span, "a step cannot be 0");
                    return;
                }
                M::Int(step) => step,
                _ => {
                    self.error(arg.value.span, "a step has to be a constant");
                    return;
                }
            },
        };
        let next = Place::local(self.local(Local::Scalar(scalar)));
        self.out.push(Stmt::Assign(next.clone(), start));
        let at = Expr::load(scalar, next.clone());
        let (test, op) = if step > 0 {
            (CompareOp::Lt, Op::Add)
        } else {
            (CompareOp::Gt, Op::Sub)
        };
        let test = Expr::compare(test, at.clone(), stop.clone());
        let by = step.abs();
        let after = if by == 1 {
            // This cannot pass `stop`, so it cannot wrap.
            Expr::binary(op, at.clone(), number(1))
        } else {
            // A larger step could wrap, so it stops short at `stop`. How far
            // that is fits the unsigned type, whatever the bounds are.
            let unsigned = Scalar::Int(int.to_unsigned());
            let most = i128::from(u64::MAX >> (64 - int.bits()));
            let (high, low) = if step > 0 { (&stop, &at) } else { (&at, &stop) };
            let left = Expr::binary(Op::Sub, high.clone(), low.clone());
            let left = if unsigned == scalar {
                left
            } else {
                Expr::convert(unsigned, left)
            };
            if by > most {
                stop.clone()
            } else {
                let step = Expr::int(unsigned, by);
                let more = Expr::compare(CompareOp::Gt, left, step.clone());
                let step = if unsigned == scalar {
                    step
                } else {
                    Expr::convert(scalar, step)
                };
                let after = Expr::binary(op, at.clone(), step);
                Expr::select(more, after, stop.clone())
            }
        };
        self.count_loop(test, |l| {
            // The body may change its variable, but not the count.
            let value = Value::scalar(ty, at);
            l.set(name, target.span, None, value, span);
            l.out.push(Stmt::Assign(next, after));
            l.block(body);
        });
    }

    /// Reads `value` now, into a local nothing else changes.
    fn constant_or_local(&mut self, value: Expr) -> Expr {
        if is_const(&value) {
            return value;
        }
        let place = Place::local(self.local(Local::Scalar(value.ty)));
        let load = Expr::load(value.ty, place.clone());
        self.out.push(Stmt::Assign(place, value));
        load
    }
}
