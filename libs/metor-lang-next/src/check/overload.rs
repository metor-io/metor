//! Finds which version of a function a call is for, where `@overload` marks more
//! than one, and what an operator calls. Only the types of the arguments decide, and
//! never the order that the versions are in. If a call could be for two, one of them has
//! to be more specific, as one for an array is than one for a slice.

use ruff_python_ast as ast;
use salsa::Database;

use super::call::{args, parameter};
use super::{Checker, Expr, Ty};
use crate::db::{Def, DefKind};
use crate::syntax::{Error, Span};
use crate::types::{APPLY, BINARY, CanBe, Instance, Mode, Param, UNARY, signature, type_params};

/// A version, and which of its parameters each argument is for.
type Candidate<'db> = (Def<'db>, Vec<usize>);

impl<'db> Checker<'db> {
    /// Finds the version of `def` that a call is for, or reports that it is for none.
    /// If that depends on the types of the arguments, this returns those, checked, in
    /// the order of the source. `known` is what the class of a method has for its type
    /// parameters, and `first` is the first parameter that an argument is for.
    pub(super) fn version(
        &mut self,
        def: Def<'db>,
        known: &[Ty<'db>],
        first: usize,
        call: &ast::ExprCall,
    ) -> Option<(Def<'db>, Vec<Expr<'db>>)> {
        let all = def.versions(self.db);
        if let [only] = all[..] {
            return Some((only, Vec::new()));
        }
        let mut found = Vec::new();
        for version in &all {
            let params = &signature(self.db, *version).params;
            found.extend(places(params, first, call).map(|places| (*version, places)));
        }
        // An f-string only goes where there is room for its text.
        for (i, _) in args(call)
            .enumerate()
            .filter(|(_, arg)| arg.value.is_f_string_expr())
        {
            found.retain(|(version, places)| {
                let param = &signature(self.db, *version).params[places[i]];
                self.stored_text(param.ty).is_some()
            });
        }
        let mut given = Vec::new();
        if found.len() > 1 {
            let (version, places) = &found[0];
            let params = &signature(self.db, *version).params;
            for (arg, place) in args(call).zip(places) {
                given.push(match arg.value.is_f_string_expr() {
                    true => self.wanted(arg.value, params[*place].ty),
                    false => self.expr(arg.value),
                });
            }
            let types: Vec<_> = given.iter().map(|arg| arg.ty).collect();
            if types.contains(&Ty::Error) {
                return None;
            }
            let all = std::mem::take(&mut found);
            found = self.pick(all.clone(), known, types);
            while found.is_empty() && given.iter().any(|arg| self.is_wrapper(arg.ty)) {
                given = given.into_iter().map(|arg| self.lift(arg)).collect();
                found = self.pick(all.clone(), known, given.iter().map(|arg| arg.ty).collect());
            }
        }
        let name = def.called(self.db);
        let message = match &found[..] {
            [(version, _)] => return Some((*version, given)),
            [] => {
                let heads = self.heads(name, all.iter().copied());
                format!("no version of `{name}` takes this; there are {heads}")
            }
            found => {
                let heads = self.heads(name, found.iter().map(|(version, _)| *version));
                format!("this fits more than one version, {heads}; say what type each argument is")
            }
        };
        self.error(call.range, message);
        None
    }

    /// How source writes the heads of some versions.
    fn heads(&self, name: &str, versions: impl Iterator<Item = Def<'db>>) -> String {
        let heads = versions.map(|version| signature(self.db, version).show(self.db, name));
        let heads: Vec<_> = heads.map(|head| format!("`{head}`")).collect();
        heads.join(" and ")
    }

    /// Keeps the candidates that take arguments of these types, which is one unless a
    /// literal could be for more. That is an integer rather than a float if it can be,
    /// and then an `i64` or an `f64`.
    pub(super) fn pick(
        &mut self,
        from: Vec<Candidate<'db>>,
        known: &[Ty<'db>],
        mut types: Vec<Ty<'db>>,
    ) -> Vec<Candidate<'db>> {
        let mut found = self.fitting(&from, known, &types);
        // One that is more specific than another comes before that.
        if found.len() > 1 {
            let all = found.clone();
            found.retain(|other| !all.iter().any(|one| self.is_narrower(one, other, known)));
        }
        for i in 0..types.len() {
            for can_be in [CanBe::Int, CanBe::Float] {
                let ty = self.literals_as(types[i], can_be);
                if found.len() > 1 && self.narrow(&mut found, known, &mut types, i, ty) {
                    break;
                }
            }
            let ty = self.settled(types[i]);
            if found.len() > 1 {
                self.narrow(&mut found, known, &mut types, i, ty);
            }
        }
        found
    }

    /// Whether all that `one` takes for these arguments could go to `other` too, but not
    /// the other way around. Only a conversion makes such a difference, as from an array
    /// to a slice. A `T` that can be an `i32` makes none.
    fn is_narrower(
        &mut self,
        one: &Candidate<'db>,
        other: &Candidate<'db>,
        known: &[Ty<'db>],
    ) -> bool {
        self.attempt(|checker| {
            let own = &type_params(checker.db, one.0)[known.len()..];
            let types = checker.types_at(one, &[known, own].concat());
            if !checker.accepts(other.0, &other.1, known, &types) {
                return false;
            }
            let any = checker.type_args(other.0, known, None);
            let types = checker.types_at(other, &any);
            !checker.accepts(one.0, &one.1, known, &types)
        })
    }

    /// What a candidate takes for each argument, with these for its type parameters.
    fn types_at(&self, (version, places): &Candidate<'db>, types: &[Ty<'db>]) -> Vec<Ty<'db>> {
        let params = self.replaced(&signature(self.db, *version).params, types);
        places.iter().map(|place| params[*place].ty).collect()
    }

    /// Makes the argument at `i` a `ty`, unless no candidate takes that.
    fn narrow(
        &mut self,
        found: &mut Vec<Candidate<'db>>,
        known: &[Ty<'db>],
        types: &mut [Ty<'db>],
        i: usize,
        ty: Ty<'db>,
    ) -> bool {
        let before = std::mem::replace(&mut types[i], ty);
        let fewer = self.fitting(found, known, types);
        if fewer.is_empty() {
            types[i] = before;
            return false;
        }
        *found = fewer;
        true
    }

    /// A type with each literal in it, as the `1` in `[1]`, as one of these numbers.
    fn literals_as(&mut self, ty: Ty<'db>, can_be: CanBe) -> Ty<'db> {
        match self.known_ty(ty) {
            Ty::Unknown {
                can_be: CanBe::Number,
                ..
            } => self.unknown(can_be),
            ty => {
                let parts = ty.inside(self.db).into_iter();
                let parts: Vec<_> = parts.map(|ty| self.literals_as(ty, can_be)).collect();
                ty.with_inside(self.db, &parts)
            }
        }
    }

    fn fitting(
        &mut self,
        from: &[Candidate<'db>],
        known: &[Ty<'db>],
        types: &[Ty<'db>],
    ) -> Vec<Candidate<'db>> {
        let all = from.iter();
        all.filter(|(version, places)| self.accepts(*version, places, known, types))
            .cloned()
            .collect()
    }

    /// Whether a version takes arguments of these types. This leaves no trace.
    fn accepts(
        &mut self,
        version: Def<'db>,
        places: &[usize],
        known: &[Ty<'db>],
        types: &[Ty<'db>],
    ) -> bool {
        self.attempt(|checker| {
            let own = checker.type_args(version, known, None);
            let params = checker.replaced(&signature(checker.db, version).params, &own);
            let mut both = places.iter().map(|place| &params[*place]).zip(types);
            both.all(|(param, ty)| match param.mode {
                Mode::Change => checker.unify(param.ty, *ty, Span::default()).is_some(),
                _ => checker.fits(param.ty, *ty),
            }) && checker.in_bounds(
                &type_params(checker.db, version)[known.len()..],
                &own[known.len()..],
            )
        })
    }

    /// Whether [`fit`](Self::fit) makes a `from` a `to`.
    pub(super) fn fits(&mut self, to: Ty<'db>, from: Ty<'db>) -> bool {
        let (to, from) = (self.known_ty(to), self.known_ty(from));
        if self.unify(to, from, Span::default()).is_some() {
            return true;
        }
        match (to, from) {
            (Ty::Slice(_), Ty::Array(_)) => {
                let [to, from] = [to, from].map(|of| of.inside(self.db)[0]);
                self.unify(to, from, Span::default()).is_some()
            }
            (to, from) if self.has_view(to, from) => true,
            (Ty::Option(_), Ty::None) => true,
            (Ty::Option(of), _) => self.fits(of.of(self.db), from),
            (Ty::Union(of), _) => {
                let mut all = of.all(self.db).iter();
                all.any(|ty| self.unify(*ty, from, Span::default()).is_some())
            }
            _ => false,
        }
    }

    /// Whether what is known of these types allows them for these type parameters.
    fn in_bounds(&self, params: &[Ty<'db>], types: &[Ty<'db>]) -> bool {
        let mut both = params.iter().zip(types);
        both.all(|(param, ty)| match self.known_ty(*ty) {
            Ty::Unknown { .. } => true,
            ty => param.unfit(self.db, self.settled(ty), types).is_none(),
        })
    }

    /// Runs `f`, and forgets what that found out about types.
    pub(super) fn attempt<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (made, set) = (self.unknowns.len(), self.set.len());
        let result = f(self);
        for id in self.set.drain(set..) {
            self.unknowns[id] = None;
        }
        self.unknowns.truncate(made);
        result
    }

    /// Checks an operator that a class has a method for: the class on the left, or else
    /// the one on the right. Returns nothing if neither has one.
    pub(super) fn call_binary(
        &mut self,
        symbol: &str,
        left: &Expr<'db>,
        right: &Expr<'db>,
        span: Span,
    ) -> Option<Expr<'db>> {
        let (_, of_left, of_right) = BINARY.iter().find(|(op, ..)| *op == symbol)?;
        let mut takes = Vec::new();
        for (name, own, other) in [(of_left, left, right), (of_right, right, left)] {
            let Some((of, all)) = self.operators(own, name, 2, span) else {
                continue;
            };
            let found = self.pick(all.clone(), of.types(self.db), vec![own.ty, other.ty]);
            match found[..] {
                [] => takes.push((own.ty, self.right_types(&all, of, own.ty))),
                [(method, _)] => {
                    let types = self.type_args(method, of.types(self.db), None);
                    let method = Instance::new(self.db, method, types);
                    let mut args = [(0, own.clone()), (1, other.clone())];
                    // The left side runs first.
                    if name == of_right {
                        args.reverse();
                    }
                    return Some(self.operate(method, args, span));
                }
                _ => {
                    let types = self.right_types(&found, of, own.ty);
                    let message = format!("this could be {types}; write which type it is");
                    return Some(self.error(other.span, message));
                }
            }
        }
        // An array of anything but numbers has none.
        takes.retain(|(_, takes)| !takes.is_empty());
        if takes.is_empty() {
            return None;
        }
        let [a, b] = [left, right].map(|side| self.known_ty(side.ty).show(self.db));
        let mut message = format!("`{symbol}` does not work on `{a}` and `{b}`");
        for (ty, takes) in takes {
            let ty = self.known_ty(ty).show(self.db);
            message += &format!("; the other side of `{ty}` can be {takes}");
        }
        Some(self.error(span, message))
    }

    /// Whether a class on one of the sides has a method for this operator and these types.
    pub(super) fn has_binary(
        &mut self,
        symbol: &str,
        left: &Expr<'db>,
        right: &Expr<'db>,
        span: Span,
    ) -> bool {
        let mut all = BINARY.iter();
        let Some((_, of_left, of_right)) = all.find(|(op, ..)| *op == symbol) else {
            return false;
        };
        let sides = [(of_left, left, right), (of_right, right, left)];
        sides.into_iter().any(|(name, own, other)| {
            let found = self.operators(own, name, 2, span);
            found.is_some_and(|(of, all)| {
                let types = vec![own.ty, other.ty];
                !self.pick(all, of.types(self.db), types).is_empty()
            })
        })
    }

    /// Whether a class has a method for `-x` and the like.
    pub(super) fn has_unary(&mut self, symbol: &str, x: &Expr<'db>, span: Span) -> bool {
        let found = UNARY.iter().find(|(op, _)| *op == symbol);
        found.is_some_and(|(_, name)| self.operators(x, name, 1, span).is_some())
    }

    /// The versions of what the class of `own` has for an operator on this many `sides`.
    fn operators(
        &mut self,
        own: &Expr<'db>,
        name: &str,
        sides: usize,
        span: Span,
    ) -> Option<(Instance<'db>, Vec<Candidate<'db>>)> {
        let ty = self.known_ty(own.ty);
        if !ty.has_methods(self.db) {
            return None;
        }
        let of = self.method_of(ty, name, span)?;
        let all = of.def(self.db).versions(self.db).into_iter();
        // The rest are errors where they are defined.
        let all = all.filter(|method| signature(self.db, *method).params.len() == sides);
        Some((
            of,
            all.map(|method| (method, (0..sides).collect())).collect(),
        ))
    }

    /// What each of these methods of `of` takes besides a `self` that is an `own`.
    fn right_types(&mut self, all: &[Candidate<'db>], of: Instance<'db>, own: Ty<'db>) -> String {
        let mut shown = Vec::with_capacity(all.len());
        for (method, _) in all {
            shown.extend(self.attempt(|checker| {
                let db = checker.db;
                let params = &signature(db, *method).params;
                let mut types = checker.type_args(*method, of.types(db), None);
                checker.unify(params[0].ty.replace(db, &types), own, Span::default())?;
                let own = type_params(db, *method);
                if !checker.in_bounds(own, &types) {
                    return None;
                }
                for (ty, param) in types.iter_mut().zip(own) {
                    *ty = match checker.known_ty(*ty) {
                        Ty::Unknown { .. } => *param,
                        ty => ty,
                    };
                }
                Some(format!("`{}`", params[1].ty.replace(db, &types).show(db)))
            }));
        }
        shown.join(" or ")
    }

    /// Checks `-x` and the like, if `x` has a method for that.
    pub(super) fn call_unary(
        &mut self,
        symbol: &str,
        x: &Expr<'db>,
        span: Span,
    ) -> Option<Expr<'db>> {
        let (_, name) = UNARY.iter().find(|(op, _)| *op == symbol)?;
        let (of, all) = self.operators(x, name, 1, span)?;
        let found = self.pick(all, of.types(self.db), vec![x.ty]);
        let (method, _) = found.first()?;
        let types = self.type_args(*method, of.types(self.db), None);
        let method = Instance::new(self.db, *method, types);
        Some(self.operate(method, [(0, x.clone())], span))
    }

    /// Whether a call could be for either of two versions, and neither is more specific.
    /// If so, one that leaves out all that has a default is.
    fn overlap(&mut self, a: Def<'db>, b: Def<'db>) -> bool {
        let class = a.method(self.db).map(|(class, _)| class);
        // Both are for one class, whatever its types are. The `Self` of a protocol is always
        // some `T`, and so never what a version has there.
        let of = class.map_or_else(Vec::new, |class| {
            let known = match class.kind(self.db) {
                DefKind::Protocol => &type_params(self.db, class)[..1],
                _ => &[],
            };
            self.type_args(class, known, None)
        });
        let sigs = [a, b].map(|def| signature(self.db, def));
        let needs = sigs.map(|sig| sig.params.iter().filter(|param| !param.has_default).count());
        let needs = needs[0].max(needs[1]);
        if sigs.iter().any(|sig| needs > sig.params.len()) {
            return false;
        }
        let [a, b] = [a, b].map(|def| {
            let params = &signature(self.db, def).params;
            let mut places: Vec<_> = (0..params.len()).collect();
            places.sort_by_key(|place| params[*place].has_default);
            places.truncate(needs);
            (def, places)
        });
        let [a_types, b_types] = [&a, &b].map(|(def, _)| self.type_args(*def, &of, None));
        let mut both = self
            .types_at(&a, &a_types)
            .into_iter()
            .zip(self.types_at(&b, &b_types));
        if !both.all(|(a, b)| self.share(a, b)) {
            return false;
        }
        let [a_own, b_own] = [&a, &b].map(|(def, _)| type_params(self.db, *def));
        if !self.in_bounds(a_own, &a_types) || !self.in_bounds(b_own, &b_types) {
            return false;
        }
        // Two that are the same number have to be one that both allow.
        for (a, a_ty) in a_own.iter().zip(&a_types).filter(|(a, _)| a.is_number()) {
            for (b, b_ty) in b_own.iter().zip(&b_types).filter(|(b, _)| b.is_number()) {
                let allowed = b.each(self.db);
                if self.known_ty(*a_ty) == self.known_ty(*b_ty)
                    && !a.each(self.db).iter().any(|ty| allowed.contains(ty))
                {
                    return false;
                }
            }
        }
        let known = class.map_or(&[][..], |class| type_params(self.db, class));
        !self.is_narrower(&a, &b, known) && !self.is_narrower(&b, &a, known)
    }

    /// Whether something fits both types.
    fn share(&mut self, a: Ty<'db>, b: Ty<'db>) -> bool {
        let (a, b) = (self.known_ty(a), self.known_ty(b));
        match (a, b) {
            _ if self.fits(a, b) || self.fits(b, a) => true,
            (Ty::Option(_), Ty::Option(_)) => true,
            (Ty::Option(of), other) | (other, Ty::Option(of)) => self.share(of.of(self.db), other),
            (Ty::Union(of), other) | (other, Ty::Union(of)) => {
                let mut all = of.all(self.db).iter();
                all.any(|ty| self.share(*ty, other))
            }
            _ => false,
        }
    }
}

/// Which parameter each argument of a call is for, if the call has all that these need
/// and nothing else.
fn places(params: &[Param<'_>], first: usize, call: &ast::ExprCall) -> Option<Vec<usize>> {
    let mut places = Vec::new();
    for (i, arg) in args(call).enumerate() {
        let place = parameter(params, first, first + i, &arg).ok()?;
        if places.contains(&place) {
            return None;
        }
        places.push(place);
    }
    let mut rest = params.iter().enumerate().skip(first);
    let has_all = rest.all(|(i, param)| param.has_default || places.contains(&i));
    has_all.then_some(places)
}

/// Finds what is wrong with one version, given those that are before it.
pub(super) fn errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    // How many values an `__apply__` is for says which it is, see `apply::errors`.
    if def.version(db).is_none() || def.called(db) == APPLY {
        return Vec::new();
    }
    let at = def.name_span(db);
    let name = def.called(db);
    let all = def.versions(db);
    let mut binary = BINARY.iter();
    let is_arithmetic = binary.any(|(_, left, right)| [*left, *right].contains(&name))
        || UNARY.iter().any(|(_, own)| *own == name);
    let message = if name.starts_with("__") && !is_arithmetic {
        format!("`{name}` cannot have versions yet")
    } else if signature(db, all[0]).has_self != signature(db, def).has_self {
        "either all versions have a `self`, or none has".into()
    } else if type_params(db, def).iter().any(|ty| ty.is_unnamed(db)) {
        "one that takes a function cannot have versions yet".into()
    } else {
        let mut before = all.into_iter().take_while(|other| *other != def);
        let other = before.find(|other| Checker::new(db, def.file(db)).overlap(*other, def));
        let Some(other) = other else {
            return Vec::new();
        };
        let message = "a call could be for this version or for another";
        let mut error = Error::new(at, message);
        error
            .labels
            .push((other.name_span(db), "the other one".into()));
        return vec![error];
    };
    vec![Error::new(at, message)]
}
