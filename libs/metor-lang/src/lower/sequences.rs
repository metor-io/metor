//! Lowers slices, `FixedList`, indexing, and `for`.

use super::calls::conversion;
use super::{
    Access, Aside, Kind, Loc, Lower, M, Mark, USIZE, Value, View, bool_, expr, is_const, payload,
};
use crate::borrow::{Event, Label, Path, RootKind};
use crate::mir::{self, Index, Local, Note, Op, Place, Scalar, Stmt};
use crate::syntax::{self, CompareOp, ExprKind, Span};
use crate::types::{Int, Ty, list_items};

pub(super) const USIZE_TY: Ty<'static> = Ty::Int(Int::Usize);

pub(super) fn usize_(value: u32) -> mir::Expr {
    expr(USIZE, M::Int(value.into()))
}

fn compare(op: CompareOp, a: &mir::Expr, b: &mir::Expr) -> mir::Expr {
    if let (M::Int(a), M::Int(b)) = (&*a.kind, &*b.kind) {
        return bool_(match op {
            CompareOp::Eq => a == b,
            CompareOp::Ne => a != b,
            CompareOp::Lt => a < b,
            CompareOp::Le => a <= b,
            CompareOp::Gt => a > b,
            CompareOp::Ge => a >= b,
        });
    }
    expr(Scalar::Bool, M::Compare(op, a.clone(), b.clone()))
}

fn arithmetic(op: Op, a: &mir::Expr, b: &mir::Expr) -> mir::Expr {
    match (op, &*a.kind, &*b.kind) {
        // Only ever given a result that is in range.
        (Op::Sub, M::Int(a), M::Int(b)) if a >= b => expr(USIZE, M::Int(a - b)),
        (Op::Add | Op::Sub, _, M::Int(0)) => a.clone(),
        _ => expr(USIZE, M::Binary(op, a.clone(), b.clone())),
    }
}

/// `at` moved on by `index` elements, without a check.
pub(super) fn advance(at: &Place, index: &mir::Expr, stride: u32) -> Place {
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
    pub(super) fn dim_expr(&mut self, dim: &crate::types::Dim) -> mir::Expr {
        match dim {
            crate::types::Dim::Known(n) => usize_(*n),
            crate::types::Dim::Param(name) => {
                let local = if let Some(&local) = self.symbolic_dims.get(name) {
                    local
                } else {
                    let local = self.local(Local::Scalar(USIZE));
                    self.symbolic_dims.insert(name.clone(), local);
                    local
                };
                expr(USIZE, M::Load(Place::local(local)))
            }
        }
    }

    fn symbolic_dim_name(&self, expr: &mir::Expr) -> Option<&str> {
        let M::Load(place) = &*expr.kind else {
            return None;
        };
        if place.offset != 0 || !place.indices.is_empty() {
            return None;
        }
        self.symbolic_dims
            .iter()
            .find(|(_, local)| **local == place.local)
            .map(|(name, _)| name.as_str())
    }

    /// The element type, first element, and length of a sequence.
    fn sequence(&mut self, value: &Value<'db>) -> Option<(Ty<'db>, Place, mir::Expr)> {
        Some(match (&value.ty, &value.kind) {
            (Ty::Array(element, dims), Kind::Memory { place, .. }) => {
                let len = self.dim_expr(&dims[0]);
                (Ty::row(element, dims), place.clone(), len)
            }
            (Ty::FixedList(element, _), Kind::Memory { place, .. }) => {
                let items = place.at(list_items(self.size(element)));
                let len = expr(USIZE, M::Load(place.clone()));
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
            len: expr(USIZE, M::Load(Place::local(local + 1))),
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
        if view.root != root {
            self.events.push(Event::View(root));
            self.events.push(Event::Join {
                holder: root,
                from: view.root,
            });
        }
        // The new address and length may both come from the old ones.
        let len = if view.at.local == local {
            self.once(view.len)
        } else {
            view.len
        };
        self.out.push(Stmt::Point {
            to: local,
            address: expr(Scalar::Address, M::Address(view.at)),
        });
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
    /// reused temporary's `Event::Write` runs before any views read by `value`.
    fn view_all(
        &mut self,
        value: Value<'db>,
        span: Span,
        before: usize,
    ) -> Option<(Ty<'db>, View)> {
        if value.ty.is_text() {
            return Some((Ty::Str, self.text_view(value, span, before)?));
        }
        let (element, at, len) = self.sequence(&value)?;
        let ty = Ty::Slice(Box::new(element));
        if let Kind::View(view) = value.kind {
            return Some((ty, view));
        }
        let root = self.lend_all(value.ty, value.path, ty.clone(), span, before);
        Some((ty, View { at, len, root }))
    }

    /// Makes what holds the loan of a view of all of an `of`.
    pub(super) fn lend_all(
        &mut self,
        of: Ty<'db>,
        path: Option<Path>,
        view: Ty<'db>,
        span: Span,
        before: usize,
    ) -> u32 {
        let root = self.root(Label::Temp, &view, RootKind::View);
        let path = path.unwrap_or_else(|| {
            let temp = self.root(Label::Temp, &of, RootKind::Owned);
            let at = before.min(self.events.len());
            self.events.insert(at, Event::Write(temp, span));
            Path::root(temp)
        });
        self.events.push(Event::View(root));
        self.events.push(Event::Lend {
            holder: root,
            path,
            mutable: false,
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
        Value {
            ty: ty.clone(),
            kind: Kind::View(view),
            path: None,
        }
    }

    /// Lowers `base[from:to]`.
    pub(super) fn slice(
        &mut self,
        base: &syntax::Expr,
        from: Option<&syntax::Expr>,
        to: Option<&syntax::Expr>,
        span: Span,
    ) -> Value<'db> {
        let before = self.events.len();
        let base_value = self.loc(base).value;
        if base_value.ty == Ty::Error {
            return base_value;
        }
        let name = base_value.ty.display(self.db);
        let Some((ty, mut view)) = self.view_all(base_value, base.span, before) else {
            return self.error(base.span, format!("a `{name}` cannot be sliced"));
        };
        let stride = self.stride(&ty);
        let mark = self.mark();
        let mut bound = |bound: Option<&syntax::Expr>| {
            bound.map(|bound| {
                let bound = self.scalar(bound, &USIZE_TY);
                self.once(bound)
            })
        };
        let (from, to) = (bound(from), bound(to));
        let ends = [from.clone(), to.clone()];
        for index in &mut view.at.indices {
            self.settle_expr(mark, &mut index.index);
        }
        self.settle_expr(mark, &mut view.len);
        let from = from.unwrap_or_else(|| usize_(0));
        let len = self.once(view.len.clone());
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
        self.events.push(Event::View(root));
        self.events.push(Event::Join {
            holder: root,
            from: view.root,
        });
        let view = View {
            at: advance(&view.at, &from, stride),
            len: arithmetic(Op::Sub, &end, &from),
            root,
        };
        Value {
            ty,
            kind: Kind::View(view),
            path: None,
        }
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
                _ => None,
            };
            let value = match at {
                Some(at) => {
                    let offset = crate::types::struct_layout(self.db, parts.iter()).offsets[at];
                    let path = base.value.path.clone();
                    Value::memory(parts[at].clone(), place.at(offset), path)
                }
                None => {
                    let message = format!("a tuple's index is a literal below {}", parts.len());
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
        let mut path = base.value.path.take().map(|p| p.field(u32::MAX as usize));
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
        mut len: mir::Expr,
        stride: u32,
    ) {
        let mark = self.mark();
        let at = self.scalar(index, &USIZE_TY);
        // A list has its length beside its elements, and the index could have
        // called something that changed it. Any other length stays what it was.
        let list = match *len.kind {
            M::Load(ref at) if at.local == place.local && at.indices == place.indices => {
                Some(at.offset)
            }
            _ => None,
        };
        for index in &mut place.indices {
            self.settle_expr(mark, &mut index.index);
        }
        match list {
            Some(offset) => {
                let at = Place {
                    offset,
                    ..place.clone()
                };
                len = expr(USIZE, M::Load(at));
            }
            None => self.settle_expr(mark, &mut len),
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
    /// The one unnamed argument of `name`.
    pub(super) fn only<'a>(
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
        let Some(arg) = self.only("len", args, span) else {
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
            Some((_, _, len)) => Value::scalar(USIZE_TY, len),
            None => self.no_operator("len", &value.ty, arg.span),
        }
    }

    pub(super) fn copy_of(
        &mut self,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
    ) -> Value<'db> {
        let Some(arg) = self.only("copy", args, span) else {
            return Value::error();
        };
        let mut value = self.value(arg, want, None);
        if let Kind::View(_) = value.kind {
            return self.error(arg.span, "a view cannot be copied; it is only borrowed");
        }
        let Some(path) = value.path.take() else {
            return value;
        };
        self.events.push(Event::Read(path, arg.span));
        // Nothing owns memory elsewhere, so a copy of the bytes is a copy.
        let ty = value.ty.clone();
        let to = self.temp(&ty);
        self.store(&to, &ty, value, arg.span);
        Value::owned(ty, to)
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
        self.out.push(Stmt::Assign(to.clone(), usize_(0)));
        Value::owned(ty.clone(), to)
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
        let parts = |place: &Place| (place.at(first), expr(USIZE, M::Load(place.clone())));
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
            match self.only(name, args, span) {
                Some(arg) => Some(arg),
                None => return Value::error(),
            }
        };
        // Which list this is, is known before the argument is worked out. How
        // long it is, is not: that can call something which also changes it.
        let settle_receiver = |l: &mut Self, mark: Mark, place: &mut Place| {
            for index in &mut place.indices {
                l.settle_expr(mark, &mut index.index);
            }
        };
        let result = Place::local(self.local(Local::Scalar(Scalar::Bool)));
        match (name, arg) {
            ("append", Some(arg)) => {
                let recv_mark = self.mark();
                let mut new = self.value(arg, Some(payload(&element)), None);
                if let Kind::Scalar(e) = new.kind {
                    new.kind = Kind::Scalar(self.once(e));
                }
                settle_receiver(self, recv_mark, &mut place);
                let (items, len) = parts(&place);
                let arg_mark = self.mark();
                self.effects += 1;
                let size = self.size(&value.ty).size;
                self.out.push(Stmt::Note(Note::Changed {
                    at: place.clone(),
                    size,
                }));
                if let Some(path) = &value.path {
                    self.events.push(Event::Change(path.clone(), list_span));
                }
                self.settle(arg_mark, &mut new);
                let fits = compare(CompareOp::Lt, &len, &room);
                self.out.push(Stmt::Assign(result.clone(), fits));
                let ((), add) = self.aside(|l| {
                    l.store(&advance(&items, &len, stride), &element, new, arg.span);
                    let len = arithmetic(Op::Add, &len, &usize_(1));
                    l.out.push(Stmt::Assign(place, len));
                });
                let fits = expr(Scalar::Bool, M::Load(result.clone()));
                self.push_if(fits, add, Aside::default());
            }
            ("extend", Some(arg)) => {
                let ty = Ty::Slice(Box::new(element.clone()));
                if !element.is_copy(self.db) {
                    return self.no_operator("extend", &value.ty, span);
                }
                let recv_mark = self.mark();
                let Some(more) = self.view(arg, &ty) else {
                    return Value::error();
                };
                settle_receiver(self, recv_mark, &mut place);
                let (items, len) = parts(&place);
                self.effects += 1;
                let size = self.size(&value.ty).size;
                self.out.push(Stmt::Note(Note::Changed {
                    at: place.clone(),
                    size,
                }));
                if let Some(path) = &value.path {
                    self.events.push(Event::Change(path.clone(), list_span));
                }
                self.events
                    .push(Event::Read(Path::root(more.root), arg.span));
                let count = self.once(more.len);
                // Subtracted, because adding could wrap.
                let left = expr(USIZE, M::Binary(Op::Sub, room, len.clone()));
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
                let fits = expr(Scalar::Bool, M::Load(result.clone()));
                self.push_if(fits, add, Aside::default());
            }
            ("remove_prefix", Some(arg)) => {
                let recv_mark = self.mark();
                let count = self.scalar(arg, &USIZE_TY);
                let count = self.once(count);
                settle_receiver(self, recv_mark, &mut place);
                let (items, len) = parts(&place);
                self.effects += 1;
                let size = self.size(&value.ty).size;
                self.out.push(Stmt::Note(Note::Changed {
                    at: place.clone(),
                    size,
                }));
                if let Some(path) = &value.path {
                    self.events.push(Event::Change(path.clone(), list_span));
                }
                self.out
                    .push(Stmt::Assert(compare(CompareOp::Le, &count, &len)));
                let left = expr(USIZE, M::Binary(Op::Sub, len, count.clone()));
                self.out.push(Stmt::Assign(place.clone(), left));
                let len = expr(USIZE, M::Load(place));
                self.out.push(Stmt::Move {
                    from: advance(&items, &count, stride),
                    to: items,
                    size: bytes(&len, stride),
                });
                return Value::none();
            }
            _ => {
                self.effects += 1;
                let size = self.size(&value.ty).size;
                self.out.push(Stmt::Note(Note::Changed {
                    at: place.clone(),
                    size,
                }));
                if let Some(path) = &value.path {
                    self.events.push(Event::Change(path.clone(), list_span));
                }
                self.out.push(Stmt::Assign(place, usize_(0)));
                return Value::none();
            }
        }
        Value::scalar(Ty::Bool, expr(Scalar::Bool, M::Load(result)))
    }

    /// Lowers `u16.from_le_bytes(x)`, which traps unless `x` is the right size.
    pub(super) fn int_from_bytes(
        &mut self,
        ty: &str,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
    ) -> Value<'db> {
        if let ("parse", Some(number)) = (name, conversion(ty)) {
            return self.parse(number, args, span);
        }
        let Some(int @ Ty::Int(_)) = conversion(ty).filter(|_| name == "from_le_bytes") else {
            return self.error(span, format!("`{ty}` has no `{name}`"));
        };
        let Some(arg) = self.only(name, args, span) else {
            return Value::error();
        };
        let byte_slice = Ty::Slice(Box::new(Ty::Int(Int::U8)));
        let Some(view) = self.view(arg, &byte_slice) else {
            return Value::error();
        };
        self.events
            .push(Event::Read(Path::root(view.root), arg.span));
        let size = self.size(&int).size;
        let right = compare(CompareOp::Eq, &view.len, &usize_(size));
        match *right.kind {
            M::Bool(true) => {}
            M::Bool(false) => {
                return self.error(arg.span, format!("a `{ty}` is {size} bytes"));
            }
            _ => self.out.push(Stmt::Assert(right)),
        }
        // Copied, because the bytes may not be aligned.
        let to = Place::local(self.local(Local::Memory { size, align: size }));
        self.out.push(Stmt::Copy {
            to: to.clone(),
            from: view.at,
            size,
        });
        self.read(int, to, None)
    }
}

fn bytes(count: &mir::Expr, stride: u32) -> mir::Expr {
    match (stride, &*count.kind) {
        (1, _) => count.clone(),
        (_, M::Int(c)) => match u32::try_from(*c).ok().and_then(|c| c.checked_mul(stride)) {
            Some(total) => usize_(total),
            None => expr(USIZE, M::Binary(Op::Mul, count.clone(), usize_(stride))),
        },
        _ => expr(USIZE, M::Binary(Op::Mul, count.clone(), usize_(stride))),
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
        let ExprKind::Name(name) = &target.kind else {
            self.error(target.span, "a loop assigns to one name");
            return;
        };
        if let ExprKind::Call(func, args) = &iter.kind
            && let ExprKind::Attr(text, method) = &func.kind
            && method == "split"
        {
            return self.for_split((name, target.span), text, args, iter.span, body);
        }
        let range = match &iter.kind {
            ExprKind::Call(func, args) => match &func.kind {
                ExprKind::Name(name) if name == "range" => Some(args),
                _ => None,
            },
            _ => None,
        };
        // The length, and each element's place if this is not a range.
        let (len, items) = if let Some(args) = range {
            let Some(end) = self.only("range", args, iter.span) else {
                return;
            };
            let end = self.scalar(end, &USIZE_TY);
            (self.constant_or_local(end), None)
        } else {
            let before = self.events.len();
            let value = self.loc(iter).value;
            if value.ty == Ty::Error {
                return;
            }
            if value.ty.is_text() {
                let message = "loop over `s.split(\",\")` or `s.as_bytes()`";
                self.error(iter.span, message);
                return;
            }
            let ty = value.ty.display(self.db);
            let Some((view_ty, view)) = self.view_all(value, iter.span, before) else {
                self.error(iter.span, format!("a `{ty}` cannot be looped over"));
                return;
            };
            let Ty::Slice(element) = &view_ty else { return };
            if !element.is_copy(self.db) {
                let message = format!(
                    "`{}` is not Copy; loop over `range(len(..))` instead",
                    element.display(self.db)
                );
                self.error(iter.span, message);
                return;
            }
            let all = self.new_view(Label::Loop, &view_ty);
            self.set_view(all.at.local, all.root, view);
            (all.len, Some((all.at, all.root, (**element).clone())))
        };
        let next = Place::local(self.local(Local::Scalar(USIZE)));
        self.out.push(Stmt::Assign(next.clone(), usize_(0)));
        let at = expr(USIZE, M::Load(next.clone()));
        self.stmt_loop(|l| {
            let end = l.flow.clone();
            let broken = l.loops.pop().expect("`stmt_loop` pushed it");
            l.loops.push(broken.join(end));
            if let Some((_, root, _)) = &items {
                let path = Path::root(*root);
                l.events.push(Event::Read(path, iter.span));
            }
            l.break_unless(compare(CompareOp::Lt, &at, &len));
            let value = match items {
                None => {
                    // The body may change its variable, but not the count.
                    Value::scalar(USIZE_TY, at.clone())
                }
                Some((items, _, element)) => {
                    let stride = l.size(&element).size;
                    l.read(element, advance(&items, &at, stride), None)
                }
            };
            l.set(name, target.span, None, value, iter.span);
            let after = arithmetic(Op::Add, &at, &usize_(1));
            l.out.push(Stmt::Assign(next, after));
            l.block(body);
        });
    }

    /// Reads `value` now, into a local nothing else changes.
    fn constant_or_local(&mut self, value: mir::Expr) -> mir::Expr {
        if is_const(&value) {
            return value;
        }
        let place = Place::local(self.local(Local::Scalar(value.ty)));
        let load = expr(value.ty, M::Load(place.clone()));
        self.out.push(Stmt::Assign(place, value));
        load
    }
}
