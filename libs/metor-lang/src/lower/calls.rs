//! Lowers calls, and what they build.

use super::convert::conversion;
use super::text::BYTES_METHODS;
use super::{Kind, Loc, Lower, M, Mark, USIZE, VIEW_LEN, Value, View, expr, payload};
use crate::borrow::{Event, Label, Moved, Path, RootKind};
use crate::db::{Def, GenericArg, Instance, math_name, resolve};
use crate::mir::{Arg, Callee, Local, Note, Place, Scalar, Stmt};
use crate::syntax::{self, ClassKind, ExprKind, Head, Span};
use crate::types::{
    Dim, F64, Field, Int, Lends, Mode, Param, Ty, class, init, is_quat, layout, method_of, misused,
    read_type, signature, static_of,
};

/// What a call binds arguments to: a parameter or a field.
struct Slot<'a> {
    name: &'a str,
    default: Option<&'a syntax::Expr>,
    positional_only: bool,
    keyword_only: bool,
}

/// A call being lowered.
struct Call<'a, 'db> {
    name: &'db str,
    returns: &'a Ty<'db>,
    /// Lends what it returns, which can then only be in a `mut` argument.
    lends: bool,
    /// Has a `mut` parameter.
    changes: bool,
    /// Each argument, where it was lowered, and its type if it is a place that
    /// the callee must see as a copy.
    passed: Vec<(Arg, Mark, Option<Ty<'db>>)>,
    /// What to lend to `mut` parameters, and to which views.
    mutable: Vec<(u32, Path, Span)>,
    /// Views that the call uses.
    holders: Vec<u32>,
    /// Views that its result may look into.
    from: Vec<u32>,
}

/// Whether a method is one that its class is asked for, rather than a value.
fn is_static(db: &dyn salsa::Database, def: Def<'_>) -> bool {
    matches!(def.head(db), Head::Function(head) if head.receiver.is_none())
}

/// Whether a callee may change something that its caller has. It may change
/// what it owns where that is.
fn can_change(params: &[Param<'_>]) -> bool {
    let mut modes = params.iter().map(|param| param.mode);
    modes.any(|mode| matches!(mode, Mode::Mut | Mode::Own))
}

impl<'db> Lower<'db> {
    pub(super) fn call(
        &mut self,
        func: &syntax::Expr,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<&Place>,
    ) -> Value<'db> {
        let name = match &func.kind {
            ExprKind::Name(name) => name,
            ExprKind::Attr(base, name) => {
                return self.method_call(base, name, args, span, want, to.zip(want));
            }
            ExprKind::Index(base, _) if self.names_class(base) => {
                return match self.type_of(func) {
                    Ty::Struct(class) => self.make(class, args, span, to.zip(want)),
                    _ => Value::error(),
                };
            }
            ExprKind::Error => return Value::error(),
            _ => return self.error(func.span, "only a function or a method can be called"),
        };
        if self.vars.iter().any(|var| var.name == *name) {
            return self.error(func.span, format!("`{name}` is a variable, not a function"));
        }
        let to = to.zip(want);
        let Some(def) = resolve(self.db, self.file, name.clone()) else {
            return self.builtin(name, args, span, want, to);
        };
        match def.head(self.db) {
            Head::Function(_) => self.invoke(def, &[], None, args, span, want, to),
            Head::Class(head) if head.kind == ClassKind::Enum => {
                self.member_from(def, args, span, to)
            }
            Head::Class(_) => match self.specialize_class(def, args, span, want) {
                Some(class) => self.make(class, args, span, to),
                None => Value::error(),
            },
            Head::Alias(_) => self.error(func.span, format!("call the class `{name}` stands for")),
            Head::Const { .. } => {
                self.error(func.span, format!("`{name}` is a constant, not a function"))
            }
        }
    }

    /// Whether `func` is the builtin of this name, and nothing else is.
    pub(super) fn is_builtin(&self, func: &syntax::Expr, name: &str) -> bool {
        matches!(&func.kind, ExprKind::Name(found) if found == name)
            && self.vars.iter().all(|var| var.name != name)
            && resolve(self.db, self.file, name.into()).is_none()
    }

    /// Reads a type that is written where a value could be.
    pub(super) fn type_of(&mut self, expr: &syntax::Expr) -> Ty<'db> {
        let ty = read_type(self.db, self.file, &self.generics, expr, &mut self.errors);
        match misused(self.db, &ty) {
            Some(message) => {
                self.error(expr.span, message);
                Ty::Error
            }
            None => ty,
        }
    }

    /// Whether `expr` is the name of a class.
    fn names_class(&self, expr: &syntax::Expr) -> bool {
        let ExprKind::Name(name) = &expr.kind else {
            return false;
        };
        let is_class = |def: Def<'db>| matches!(def.head(self.db), Head::Class(_));
        self.vars.iter().all(|var| var.name != *name)
            && resolve(self.db, self.file, name.clone()).is_some_and(is_class)
    }

    /// Makes a class.
    fn make(
        &mut self,
        class: Instance<'db>,
        args: &[syntax::Arg],
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let ty = Ty::Struct(class);
        let to = self.target(&ty, to);
        // Temporaries aside, whatever moves here moves to where it goes.
        let from = self.construct(class, args, span, &to);
        self.made(ty, to, &from, span)
    }

    /// Matches arguments to slots, returning slot bindings and the source-order
    /// list of `(slot_index, arg_expr)` so arguments evaluate left-to-right.
    fn bind_ordered<'a>(
        &mut self,
        slots: &[Slot<'_>],
        args: &'a [syntax::Arg],
        span: Span,
    ) -> (
        Vec<Option<&'a syntax::Expr>>,
        Vec<(usize, &'a syntax::Expr)>,
    ) {
        let mut bound = vec![None; slots.len()];
        let mut order = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let slot = match &arg.name {
                Some(name) => {
                    let found = slots.iter().position(|slot| slot.name == name);
                    if let Some(idx) = found
                        && slots[idx].positional_only
                    {
                        self.error(
                            arg.value.span,
                            format!("`{name}` is positional-only; pass it without `{name}=`"),
                        );
                        continue;
                    }
                    found
                }
                None => (slots.get(i).is_some_and(|slot| !slot.keyword_only)).then_some(i),
            };
            match (slot, &arg.name) {
                (Some(slot), _) if bound[slot].is_none() => {
                    bound[slot] = Some(&arg.value);
                    order.push((slot, &arg.value));
                }
                (Some(slot), _) => {
                    let message = format!("`{}` is given twice", slots[slot].name);
                    self.error(arg.value.span, message);
                }
                (None, Some(name)) => {
                    self.error(arg.value.span, format!("there is no `{name}`"));
                }
                (None, None) if i < slots.len() => {
                    let message = format!("write `{}=`", slots[i].name);
                    self.error(arg.value.span, message);
                }
                (None, None) => {
                    self.error(arg.value.span, "too many arguments");
                }
            }
        }
        for (slot, bound) in slots.iter().zip(&bound) {
            if bound.is_none() && slot.default.is_none() {
                self.error(span, format!("`{}` is missing", slot.name));
            }
        }
        (bound, order)
    }

    fn bind<'a>(
        &mut self,
        slots: &[Slot<'_>],
        args: &'a [syntax::Arg],
        span: Span,
    ) -> Vec<Option<&'a syntax::Expr>> {
        self.bind_ordered(slots, args, span).0
    }

    /// Matches arguments to a function's parameters.
    pub(super) fn bind_params<'a>(
        &mut self,
        params: &[syntax::Param],
        args: &'a [syntax::Arg],
        span: Span,
    ) -> Vec<Option<&'a syntax::Expr>> {
        let slots: Vec<_> = params
            .iter()
            .map(|param| Slot {
                name: &param.name,
                default: param.default.as_ref(),
                positional_only: param.positional_only,
                keyword_only: param.keyword_only,
            })
            .collect();
        self.bind(&slots, args, span)
    }

    /// Lowers `base.name(..)`.
    fn method_call(
        &mut self,
        base: &syntax::Expr,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if let ExprKind::Name(ty) = &base.kind
            && self.vars.iter().all(|var| var.name != *ty)
        {
            match resolve(self.db, self.file, ty.clone()) {
                None if conversion(ty).is_some() => {
                    return self.number_from(ty, name, args, span);
                }
                None if math_name(self.db, self.file, ty.clone()).is_some() => {
                    let message = match ty.as_str() {
                        "log" => {
                            "`log` is the logarithm here; to log too, write `from math import log \
                             as ln`"
                                .into()
                        }
                        _ => format!("`{ty}` has no `{name}`"),
                    };
                    return self.error(span, message);
                }
                None if ty == "log" => return self.log_call(name, args, span),
                Some(def) if matches!(def.head(self.db), Head::Class(_)) => {
                    return self.static_call(def, name, args, span, want, to);
                }
                Some(def) if matches!(def.head(self.db), Head::Alias(_)) => {
                    return self.error(span, "call a method on a value, not on its class");
                }
                _ => {}
            }
        }
        if let ExprKind::Index(class, _) = &base.kind
            && self.names_class(class)
        {
            let message = "a static method has its own type parameters; call it on the bare class";
            return self.error(base.span, message);
        }
        let before = self.events.len();
        let receiver = self.loc(base);
        match &receiver.value.ty {
            ty if ty.is_text() => {
                let receiver = (receiver, base.span, before);
                self.text_method(receiver, name, args, span, want, to)
            }
            ty if BYTES_METHODS.contains(&name) && self.is_bytes(ty) => {
                let def = self.prelude(&format!("_Bytes.{name}"));
                self.invoke(
                    def,
                    &[],
                    Some((receiver, base.span, before)),
                    args,
                    span,
                    want,
                    to,
                )
            }
            Ty::Struct(of) => {
                let of = *of;
                self.call_method(
                    (receiver, base.span, before),
                    of,
                    name,
                    args,
                    span,
                    want,
                    to,
                )
            }
            Ty::FixedList(..) => self.list_method(receiver, base.span, name, args, span),
            Ty::Int(_) | Ty::Float(_)
                if matches!(name, "to_le_bytes" | "to_be_bytes" | "to_bits") =>
            {
                self.number_to_bytes(receiver.value, name, args, span, to)
            }
            Ty::Duration if matches!(name, "seconds" | "millis" | "micros") => {
                self.time_in(receiver.value, name, args, span)
            }
            ty => self.no_attribute(&ty.clone(), name, span),
        }
    }

    /// Calls a method that has no `self`.
    fn static_call(
        &mut self,
        class: Def<'db>,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        match static_of(self.db, class, name) {
            Some((method, owner)) if is_static(self.db, method) => {
                self.check_private(Instance::plain(self.db, owner), name, span);
                self.invoke(method, &[], None, args, span, want, to)
            }
            Some(_) => self.error(span, "call a method on a value, not on its class"),
            None => {
                let message = format!("`{}` has no `{name}`", class.name(self.db));
                self.error(span, message)
            }
        }
    }

    /// Calls `def`, on `receiver` if it is a method. `class` is what its class
    /// has for type parameters, if that is known.
    #[expect(clippy::too_many_arguments, reason = "what a call is made of")]
    pub(super) fn invoke(
        &mut self,
        def: Def<'db>,
        class: &[GenericArg<'db>],
        receiver: Option<(Loc<'db>, Span, usize)>,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        let skip = usize::from(receiver.is_some());
        let Some(instance) = self.specialize(def, class, skip, args, span, want) else {
            return Value::error();
        };
        let sig = signature(self.db, instance);
        if sig.lends == Some(Lends::New) && !std::mem::take(&mut self.entering) {
            return self.error(span, "only a `with` can fill in what this returns");
        }
        let name = def.name(self.db);
        let name = name.split_once('.').map_or(name, |(_, method)| method);
        let mut call = Call {
            name,
            returns: &sig.returns,
            lends: sig.lends.is_some(),
            changes: can_change(&sig.params),
            passed: Vec::new(),
            mutable: Vec::new(),
            holders: Vec::new(),
            from: Vec::new(),
        };
        let mut params = &sig.params[..];
        if let Some((receiver, at, before)) = receiver
            && let Some((this, rest)) = params.split_first()
        {
            params = rest;
            if this.ty.is_view() {
                if let Some(view) = self.coerce_at(receiver.value, &this.ty, at, before) {
                    self.pass_view(&mut call, view, &this.ty);
                }
            } else {
                self.pass_place(&mut call, receiver, this, at, before);
            }
        }
        self.pass_all(&mut call, instance, params, args, span);
        self.finish_args(&mut call, span);
        let ty = sig.returns.clone();
        let result = match ty {
            Ty::None | Ty::Error => None,
            // A scalar comes back in a register, not through an address.
            _ if ty.is_scalar() => Some(self.temp(&ty)),
            _ => Some(self.target(&ty, to)),
        };
        let args = call.passed.into_iter().map(|(arg, ..)| arg).collect();
        if matches!(def.head(self.db), Head::Function(head) if head.external.is_some()) {
            self.call_external(instance, result.clone(), args);
        } else {
            self.out.push(Stmt::Call {
                to: result.clone(),
                callee: Callee::Def(instance),
                args,
            });
        }
        let Some(place) = result else {
            return Value {
                ty,
                ..Value::none()
            };
        };
        if ty.is_view() {
            let view = self.new_view(Label::Temp, &ty);
            let load = |ty, place| expr(ty, M::Load(place));
            self.out.push(Stmt::Point {
                to: view.at.local,
                address: load(Scalar::Address, place.clone()),
            });
            let len = Place::local(view.at.local + 1);
            self.out
                .push(Stmt::Assign(len, load(USIZE, place.at(VIEW_LEN))));
            if let (Some(lends), Ty::Slice(ty)) = (sig.lends, &ty) {
                return self.lent_place((**ty).clone(), view.at, &call.from, lends);
            }
            self.hold(view.root, &call.from);
            return Value {
                ty,
                kind: Kind::View(view),
                path: None,
            };
        }
        if ty.is_scalar() {
            return self.read(ty, place, None);
        }
        self.made(ty, place, &call.from, span)
    }

    /// The `ty` that a call lent, which is where `at` points.
    fn lent_place(&mut self, ty: Ty<'db>, at: Place, from: &[u32], lends: Lends) -> Value<'db> {
        let root = self.root(Label::Temp, &ty, RootKind::View);
        self.hold(root, from);
        self.lent.insert(root);
        let size = self.size(&ty).size;
        let to = at.local;
        self.out.push(Stmt::Note(Note::Exclusive { to, size }));
        if lends == Lends::New {
            // Whatever it had is gone.
            let at = at.clone();
            self.out.push(Stmt::Note(Note::Moved { at, size }));
        }
        Value::memory(ty, at, Some(Path::root(root)))
    }

    /// Calls a method of `of` on `receiver`, which is one.
    #[expect(clippy::too_many_arguments, reason = "what a call is made of")]
    pub(super) fn call_method(
        &mut self,
        (mut receiver, at, before): (Loc<'db>, Span, usize),
        of: Instance<'db>,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        match method_of(self.db, of, name) {
            Some(_) if name == "__init__" => {
                self.error(span, "only making a value calls `__init__`")
            }
            Some((def, owner)) if is_static(self.db, def) => {
                let class = owner.def(self.db).name(self.db);
                let message = format!("this has no `self`; write `{class}.{name}(..)`");
                self.error(span, message)
            }
            Some((def, owner)) => {
                self.check_private(owner, name, span);
                // Its base is at its start.
                receiver.value.ty = Ty::Struct(owner);
                let receiver = Some((receiver, at, before));
                self.invoke(def, owner.args(self.db), receiver, args, span, want, to)
            }
            None => self.no_attribute(&receiver.value.ty.clone(), name, span),
        }
    }

    /// Lowers a call's arguments after `self`, evaluating explicit arguments in
    /// call-site source order before arranging them in parameter order.
    fn pass_all(
        &mut self,
        call: &mut Call<'_, 'db>,
        callee: Instance<'db>,
        params: &[Param<'db>],
        args: &[syntax::Arg],
        span: Span,
    ) {
        let slots: Vec<_> = params
            .iter()
            .map(|param| Slot {
                name: &param.name,
                default: param.default.as_ref(),
                positional_only: param.positional_only,
                keyword_only: param.keyword_only,
            })
            .collect();
        let def = callee.def(self.db);
        let (bound, order) = self.bind_ordered(&slots, args, span);
        let mut per_slot: Vec<Vec<(Arg, Mark, Option<Ty<'db>>)>> = vec![Vec::new(); params.len()];
        for (idx, arg) in order {
            let start = call.passed.len();
            self.pass(call, arg, &params[idx]);
            per_slot[idx] = call.passed.drain(start..).collect();
        }
        for (idx, (param, bound)) in params.iter().zip(bound).enumerate() {
            if bound.is_none()
                && let Some(default) = &param.default
            {
                if self.expanding.contains(&def) {
                    self.error(
                        span,
                        format!(
                            "default argument of `{}` calls itself recursively",
                            def.name(self.db)
                        ),
                    );
                    continue;
                }
                let start = call.passed.len();
                self.expand(def, |l| {
                    l.elsewhere(def.file(l.db), |l| {
                        l.generics = callee.names(l.db);
                        l.pass(call, default, param);
                    });
                });
                per_slot[idx] = call.passed.drain(start..).collect();
            }
        }
        for passed in per_slot {
            call.passed.extend(passed);
        }
    }

    /// Settles arguments against each other, then lends out the `mut` ones.
    ///
    /// These are lent last so that `d.skip(d.consumed)` can read `d` first.
    fn finish_args(&mut self, call: &mut Call<'_, 'db>, span: Span) {
        if call.changes {
            // The callee could change what was read or is lent as a copy.
            self.effects += 1;
        }
        let mut passed = std::mem::take(&mut call.passed);
        // Settle in descending `mark.at` order so earlier insertions do not
        // shift the insertion point of later arguments (including reordered
        // keyword arguments).
        let mut order: Vec<usize> = (0..passed.len()).collect();
        order.sort_by(|&a, &b| passed[b].1.at.cmp(&passed[a].1.at).then_with(|| b.cmp(&a)));
        for i in order {
            let (arg, mark, copied) = &mut passed[i];
            match arg {
                Arg::Value(value) => self.settle_expr(*mark, value),
                Arg::Address(place) | Arg::Optional { place, .. } => {
                    if let Some(ty) = copied
                        && self.effects != mark.effects
                    {
                        *place = self.snapshot(*mark, place.clone(), ty);
                    }
                    for index in place.indices.iter_mut().rev() {
                        self.settle_expr(*mark, &mut index.index);
                    }
                }
                Arg::Pointer(_) | Arg::Null | Arg::Site(_) => {}
            }
        }
        call.passed = passed;
        for (holder, path, at) in std::mem::take(&mut call.mutable) {
            self.events.push(Event::Lend {
                holder,
                path,
                mutable: true,
                span: at,
            });
        }
        // Every loan lasts until the call.
        for holder in &call.holders {
            let path = Path::root(*holder);
            self.events.push(Event::Read(path, span));
        }
    }

    /// Lowers an argument as `param` takes it.
    fn pass(&mut self, call: &mut Call<'_, 'db>, arg: &syntax::Expr, param: &Param<'db>) {
        let ty = &param.ty;
        if *ty == Ty::Error {
            self.value(arg, None, None);
            return;
        }
        if ty.is_scalar() {
            let value = self.scalar(arg, ty);
            call.passed.push((Arg::Value(value), self.mark(), None));
            return;
        }
        if ty.is_view() {
            if let Some(view) = self.view(arg, ty) {
                self.pass_view(call, view, ty);
            }
            return;
        }
        if param.mode == Mode::Mut {
            let before = self.events.len();
            let loc = self.loc(arg);
            return self.pass_place(call, loc, param, arg.span, before);
        }
        let took = Moved::Call(call.name.into());
        let outer = std::mem::replace(&mut self.destination, took);
        let before = self.events.len();
        let value = self.value_for(arg, ty);
        if param.mode == Mode::Own {
            self.pass_owned(call, value, ty, arg.span);
        } else {
            self.pass_borrowed(call, value, ty, arg.span, before);
        }
        self.destination = outer;
    }

    fn pass_view(&mut self, call: &mut Call<'_, 'db>, view: View, ty: &Ty<'db>) {
        let at = Arg::Value(expr(Scalar::Address, M::Address(view.at)));
        call.passed.push((at, self.mark(), None));
        call.passed.push((Arg::Value(view.len), self.mark(), None));
        call.holders.push(view.root);
        if call.lends {
            return;
        }
        // It looks at as many of these as an array of any size would have.
        let run = match ty {
            Ty::Slice(element) => element.clone(),
            _ => Box::new(Ty::Int(Int::U8)),
        };
        self.lend_result(call, view.root, &Ty::FixedList(run, Dim::Known(1)));
    }

    /// Lets the result borrow what `holder` does, which looks at a `place`, as
    /// far as their types let it look into that.
    fn lend_result(&mut self, call: &mut Call<'_, 'db>, holder: u32, place: &Ty<'db>) {
        if call.returns.could_view(self.db, place) {
            call.from.push(holder);
        } else if place.borrows(self.db) {
            call.from.push(self.within(holder));
        }
    }

    /// Passes a place to a `mut` parameter, or to any `self`.
    fn pass_place(
        &mut self,
        call: &mut Call<'_, 'db>,
        loc: Loc<'db>,
        param: &Param<'db>,
        span: Span,
        before: usize,
    ) {
        let ty = &param.ty;
        if loc.value.ty != *ty {
            self.mismatch(span, ty, &loc.value.ty);
            return;
        }
        let Kind::Memory { place, owned } = &loc.value.kind else {
            return;
        };
        match param.mode {
            Mode::Own => {
                let took = Moved::Call(call.name.into());
                let outer = std::mem::replace(&mut self.destination, took);
                self.touch(&loc.value, span);
                self.pass_owned(call, loc.value, ty, span);
                self.destination = outer;
                return;
            }
            Mode::Mut if !owned => {
                if let Some(reason) = self.refusal(&loc) {
                    let (name, ty) = (call.name, ty.display(self.db));
                    let reason = reason.split(';').next().unwrap_or_default();
                    let message = format!("`{name}` needs `mut[{ty}]`, but {reason}");
                    self.error(span, message);
                    return;
                }
            }
            _ => {}
        }
        call.passed
            .push((Arg::Address(place.clone()), self.mark(), None));
        self.lend(call, &loc.value, param.mode == Mode::Mut, span, before);
    }

    /// Records that `value` is lent until the call, or for as long as the view
    /// it returns is used.
    fn lend(
        &mut self,
        call: &mut Call<'_, 'db>,
        value: &Value<'db>,
        mutable: bool,
        span: Span,
        before: usize,
    ) {
        let path = match &value.path {
            Some(path) => path.clone(),
            // Only a call that returns a view can borrow for longer than it runs.
            None if call.returns.borrows(self.db) => {
                let root = self.root(Label::Temp, &value.ty, RootKind::Owned);
                let at = before.min(self.events.len());
                self.events.insert(at, Event::Write(root, span));
                Path::root(root)
            }
            None => return,
        };
        // It looks at where the value is, even if that is a view itself.
        let looks = Ty::Slice(Box::new(value.ty.clone()));
        let holder = self.root(Label::Argument, &looks, RootKind::View);
        self.events.push(Event::View(holder));
        if let Some(inner) = self.roots[holder as usize].inner {
            self.hold(inner, &[self.within(path.root)]);
        }
        call.holders.push(holder);
        match (call.lends, mutable) {
            (true, true) => call.from.push(holder),
            (true, false) => {}
            (false, _) => self.lend_result(call, holder, &value.ty),
        }
        if mutable {
            call.mutable.push((holder, path, span));
        } else {
            self.events.push(Event::Lend {
                holder,
                path,
                mutable,
                span,
            });
        }
    }

    /// Hands `value` over. The callee may change it, so a `Copy` one is copied.
    fn pass_owned(
        &mut self,
        call: &mut Call<'_, 'db>,
        value: Value<'db>,
        ty: &Ty<'db>,
        span: Span,
    ) {
        // What it borrows stays lent, though it is gone itself.
        let from = match ty.holds_view(self.db) && value.ty == *ty {
            true => self.loans(&value, span),
            false => None,
        };
        let mut from: Vec<u32> = from.into_iter().collect();
        let place = match &value.kind {
            Kind::Memory { place, owned }
                if value.ty == *ty && (*owned || !ty.is_copy(self.db)) =>
            {
                self.take(&value, span);
                place.clone()
            }
            _ => {
                let place = self.temp(ty);
                from = self.keep(&place, ty, value, span);
                place
            }
        };
        if ty.borrows(self.db) {
            let holder = self.root(Label::Argument, ty, RootKind::Owned);
            self.hold(holder, &from);
            call.holders.push(holder);
            call.from.push(holder);
        }
        call.passed.push((Arg::Address(place), self.mark(), None));
    }

    /// Lends `value` to a read-only parameter.
    fn pass_borrowed(
        &mut self,
        call: &mut Call<'_, 'db>,
        value: Value<'db>,
        ty: &Ty<'db>,
        span: Span,
        before: usize,
    ) {
        let inner = payload(ty);
        let copied = match value.kind {
            Kind::Memory { owned: false, .. } if ty.is_copy(self.db) => Some(value.ty.clone()),
            _ => None,
        };
        let arg = match &value.kind {
            Kind::Nothing if value.ty == Ty::Error => return,
            Kind::Nothing if value.ty == Ty::None && ty != inner => Arg::Null,
            Kind::Nullable(pointer) if value.ty == *ty => Arg::Pointer(*pointer),
            Kind::Memory { place, .. } if value.ty == *inner => Arg::Address(place.clone()),
            Kind::Memory { place, .. } if value.ty == *ty => Arg::Optional {
                tag: self.size(inner).size,
                place: place.clone(),
            },
            // Anything else that converts (e.g., optional scalar or union
            // subtype) is materialized into a stack temporary. Copy without
            // moving so read-only borrows work on non-Copy subtypes, and lend
            // the temporary so returned views cannot escape it.
            _ => {
                let place = self.memory_temp(inner);
                let mut from = Vec::new();
                if let (Ty::Union(all), Kind::Memory { place: at, .. }) = (inner, &value.kind)
                    && all.contains(&value.ty)
                {
                    if let Some(path) = &value.path {
                        self.events.push(Event::Read(path.clone(), span));
                    }
                    self.copy(&place, at.clone(), &value.ty);
                    self.set_union_tag(&place, all, &value.ty);
                    if value.ty.borrows(self.db) {
                        from.extend(self.loans(&value, span));
                    }
                } else {
                    from = self.keep(&place, inner, value, span);
                }
                let temp_val = self.made(inner.clone(), place.clone(), &from, span);
                if !ty.is_copy(self.db) || ty.holds_view(self.db) {
                    self.lend(call, &temp_val, false, span, before);
                }
                call.passed.push((Arg::Address(place), self.mark(), None));
                return;
            }
        };
        if !ty.is_copy(self.db) || ty.holds_view(self.db) {
            self.lend(call, &value, false, span, before);
        }
        call.passed.push((arg, self.mark(), copied));
    }

    /// Makes room for a `ty` in memory, even for a scalar.
    fn memory_temp(&mut self, ty: &Ty<'db>) -> Place {
        let size = self.size(ty);
        Place::local(self.local(Local::Memory {
            size: size.size,
            align: size.align,
        }))
    }

    /// Builds a class in `to`. Returns what has the loans of all in it.
    fn construct(
        &mut self,
        of: Instance<'db>,
        args: &[syntax::Arg],
        span: Span,
        to: &Place,
    ) -> Vec<u32> {
        if init(self.db, of).is_some() && !layout(self.db, of).recursive {
            return self.construct_plain(of, args, span, to);
        }
        if class(self.db, of).kind == ClassKind::Plain {
            let name = of.def(self.db).name(self.db);
            let message = format!(
                "`{name}` has neither `@dataclass` nor an `__init__`, so only a host can make one"
            );
            self.error(span, message);
            return Vec::new();
        }
        self.fill_fields(of, args, span, to)
    }

    /// Builds a class that has no `__init__` in `to`.
    pub(super) fn fill_fields(
        &mut self,
        of: Instance<'db>,
        args: &[syntax::Arg],
        span: Span,
        to: &Place,
    ) -> Vec<u32> {
        let (class, layout) = (class(self.db, of), layout(self.db, of));
        let mut from = Vec::new();
        if layout.recursive {
            return from;
        }
        // `Quat(x=.., y=.., z=.., w=..)` leaves no doubt about where `w` goes.
        let keyword_only = class.keyword_only || is_quat(self.db, of);
        let slots: Vec<_> = class
            .fields
            .iter()
            .map(|field| Slot {
                name: &field.name,
                default: field.default.as_ref(),
                positional_only: false,
                keyword_only,
            })
            .collect();
        let (bound, order) = self.bind_ordered(&slots, args, span);
        for (idx, arg) in order {
            let field = &class.fields[idx];
            self.check_private(field.owner, &field.name, arg.span);
            let to = to.at(layout.offsets[idx]);
            from.extend(self.keep_expr(arg, &field.ty, &to));
        }
        for ((field, bound), offset) in class.fields.iter().zip(bound).zip(&layout.offsets) {
            if bound.is_some() {
                continue;
            }
            self.fill_default(field, &to.at(*offset));
        }
        for &(offset, size) in &layout.padding {
            self.out.push(Stmt::Zero {
                at: to.at(offset),
                size,
            });
        }
        from
    }

    /// Writes a field's default to `to`, if it has one.
    pub(super) fn fill_default(&mut self, field: &Field<'db>, to: &Place) -> bool {
        let Some(default) = &field.default else {
            return false;
        };
        let def = field.owner.def(self.db);
        self.expand(def, |l| {
            l.elsewhere(def.file(l.db), |l| {
                l.generics = field.owner.names(l.db);
                l.lower_into(default, &field.ty, to);
            });
        });
        true
    }

    /// Builds a class by calling its `__init__`.
    fn construct_plain(
        &mut self,
        class: Instance<'db>,
        args: &[syntax::Arg],
        span: Span,
        to: &Place,
    ) -> Vec<u32> {
        let Some(init) = init(self.db, class) else {
            return Vec::new();
        };
        if !init.args(self.db).is_empty() {
            self.instances.push(init);
        }
        let sig = signature(self.db, init);
        let made = Ty::Struct(class);
        let mut call = Call {
            name: class.def(self.db).name(self.db),
            returns: &made,
            lends: false,
            changes: can_change(&sig.params),
            passed: vec![(Arg::Address(to.clone()), self.mark(), None)],
            mutable: Vec::new(),
            holders: Vec::new(),
            from: Vec::new(),
        };
        let params = sig.params.get(1..).unwrap_or_default();
        self.pass_all(&mut call, init, params, args, span);
        self.finish_args(&mut call, span);
        self.out.push(Stmt::Call {
            to: None,
            callee: Callee::Def(init),
            args: call.passed.into_iter().map(|(arg, ..)| arg).collect(),
        });
        for &(offset, size) in &layout(self.db, class).padding {
            self.out.push(Stmt::Zero {
                at: to.at(offset),
                size,
            });
        }
        call.from
    }

    fn builtin(
        &mut self,
        name: &str,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        #[cfg(feature = "repl")]
        if let Some(value) = self.repl_call(name, args, span) {
            return value;
        }
        if let Some(value) = self.math_call(name, args, span, want, to) {
            return value;
        }
        if let Some(ty) = conversion(name) {
            return match args {
                [arg] if arg.name.is_none() => self.convert(&arg.value, ty, span),
                _ => self.error(span, format!("`{name}` takes one value")),
            };
        }
        if let Some(value) = self.array_call(name, args, span, want, to) {
            return value;
        }
        match name {
            "len" => self.length(args, span),
            "copy" => self.copy_of(args, span, want),
            "borrow" => self.error(span, "`borrow` only works as in `name = borrow(x)`"),
            "FixedList" => self.empty_list(args, span, want, to),
            "range" => self.error(span, "`range` only works in a `for`"),
            "vec3" => self.vec3(args, span, to),
            "seconds" | "millis" | "micros" => self.time_of(name, args, span),
            "enumerate" | "zip" => self.error(span, format!("`{name}` only works in a `for`")),
            "export" => self.error(
                span,
                "`export` names a decorator at the top of a module, as in \
                 `task = export(\"task\")`",
            ),
            _ => self.error(span, format!("no function is named `{name}`")),
        }
    }

    /// Lowers `vec3(x, y, z)`, which says that a list is a `Vec3`.
    fn vec3(
        &mut self,
        args: &[syntax::Arg],
        span: Span,
        to: Option<(&Place, &Ty<'db>)>,
    ) -> Value<'db> {
        if args.len() != 3 || args.iter().any(|arg| arg.name.is_some()) {
            return self.error(span, "`vec3` takes 3 unnamed arguments");
        }
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push((self.scalar(&arg.value, &F64), self.mark()));
        }
        for (value, mark) in values.iter_mut().rev() {
            self.settle_expr(*mark, value);
        }
        let ty = Ty::Array(Box::new(F64), vec![Dim::Known(3)]);
        let to = self.target(&ty, to);
        for (i, (value, _)) in (0..).zip(values) {
            self.out.push(Stmt::Assign(to.at(i * 8), value));
        }
        Value::owned(ty, to)
    }
}
