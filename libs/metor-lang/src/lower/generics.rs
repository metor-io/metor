//! Lowers calls to generic and extern functions.

use super::*;
use crate::db::{GenericArg, Project};
use crate::mir::{Arg, Callee};
use crate::syntax::{Bound, FunctionHead};
use crate::types::{Matcher, bound_types, weight};
use crate::wasm::{Type, local_type};

/// The most types one version of a function can be made of. A function that
/// calls itself with ever larger types would have no last version.
const MAX_WEIGHT: usize = 64;

/// Generic functions.
impl<'db> Lower<'db> {
    /// Finds which version of `def` a call needs. `skip` is how many
    /// parameters are bound already: one for a method, and otherwise none.
    pub(super) fn specialize(
        &mut self,
        def: Def<'db>,
        skip: usize,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
    ) -> Option<Instance<'db>> {
        let Head::Function(head) = def.head(self.db) else {
            return None;
        };
        if head.generics.is_empty() {
            return Some(Instance::plain(self.db, def));
        }
        let mut matcher = Matcher {
            known: head
                .generics
                .iter()
                .map(|param| (&*param.name, &param.bound, None))
                .collect(),
        };
        let params = head.params.get(skip..).unwrap_or_default();
        let wanted = |i: usize, arg: &syntax::Arg| match &arg.name {
            Some(name) => params.iter().find(|param| param.name == *name),
            None => params.get(i),
        };
        let pairs = || {
            let pairs = args.iter().enumerate();
            pairs.filter_map(|(i, arg)| Some((&arg.value, wanted(i, arg)?.ty.as_ref()?)))
        };
        // A literal takes the type the others settle on.
        for (arg, ty) in pairs() {
            if !self.is_literal(arg)
                && matcher.needs(ty)
                && let (found, false) = self.probe_all(arg)
            {
                matcher.ty(ty, &found);
            }
        }
        if let (Some(returns), Some(want)) = (&head.returns, want) {
            matcher.ty(returns, payload(want));
        }
        for (arg, ty) in pairs() {
            if matcher.needs(ty) {
                let (found, defaulted) = self.probe_all(arg);
                self.defaulted |= defaulted || self.is_literal(arg);
                matcher.ty(ty, &found);
            }
        }
        let known = matcher.known.iter();
        let found: Option<Vec<_>> = known.map(|(_, _, arg)| arg.clone()).collect();
        let Some(found) = found else {
            self.explain(def, params, &matcher, args, span);
            return None;
        };
        for (param, arg) in head.generics.iter().zip(&found) {
            let GenericArg::Type(ty) = arg else { continue };
            if let Bound::OneOf(_) = &param.bound {
                let all = bound_types(self.db, def, &param.bound, &mut Vec::new());
                if !all.contains(ty) {
                    let all: Vec<_> = all.iter().map(|ty| ty.display(self.db)).collect();
                    let (name, ty) = (def.name(self.db), ty.display(self.db));
                    let all = all.join("` or `");
                    self.error(span, format!("`{name}` works on `{all}`, not on `{ty}`"));
                    return None;
                }
            }
        }
        let instance = Instance::new(self.db, def, found);
        if instance.args(self.db).iter().map(weight).sum::<usize>() > MAX_WEIGHT {
            let message = format!(
                "`{}` calls itself with ever larger types",
                def.name(self.db)
            );
            self.error(span, message);
            return None;
        }
        if let Some(error) = signature(self.db, instance).errors.first() {
            let message = format!("in `{}`: {}", instance.display(self.db), error.message);
            // The definition reports what is wrong with every version.
            let clean = checked_as(self.db, def)
                .iter()
                .all(|check| signature(self.db, *check).errors.is_empty());
            if clean {
                self.error(span, message);
            }
            return None;
        }
        if head.external.is_none() {
            self.instances.push(instance);
        }
        Some(instance)
    }

    /// Reports why a call does not say what each type parameter is.
    fn explain(
        &mut self,
        def: Def<'db>,
        params: &[syntax::Param],
        matcher: &Matcher<'_, 'db>,
        args: &[syntax::Arg],
        span: Span,
    ) {
        let before = self.errors.len();
        let bound = self.bind_params(params, args, span);
        for (param, arg) in params.iter().zip(bound) {
            let (Some(arg), Some(wanted)) = (arg, &param.ty) else {
                continue;
            };
            let found = self.value(arg, None, None).ty;
            if matcher.needs(wanted) && !matches!(found, Ty::Error | Ty::None) {
                let (wanted, found) = (spell(wanted), found.display(self.db));
                self.error(arg.span, format!("expected `{wanted}`, found `{found}`"));
            }
        }
        if self.errors.len() == before {
            let mut known = matcher.known.iter();
            let unknown = known.find(|(_, _, arg)| arg.is_none());
            let unknown = unknown.map_or("", |(name, ..)| name);
            let message = format!(
                "nothing here says what `{unknown}` is in `{}`",
                def.name(self.db)
            );
            self.error(span, message);
        }
    }

    /// The type `e` would have with nothing wanted, or an error's stand-in.
    /// Lowers nothing.
    pub(super) fn probe(&mut self, e: &syntax::Expr) -> Ty<'db> {
        self.probe_all(e).0
    }

    /// As `probe`, with whether that is only the default for a literal, which
    /// gives way to any other type.
    pub(super) fn probe_all(&mut self, e: &syntax::Expr) -> (Ty<'db>, bool) {
        let key = (std::ptr::from_ref(e).addr(), e.span);
        if let Some(found) = self.probed.get(&key) {
            return found.clone();
        }
        let before = std::mem::take(&mut self.defaulted);
        let ty = self.attempt(|l| l.value(e, None, None).ty);
        let found = (ty, std::mem::replace(&mut self.defaulted, before));
        self.probed.insert(key, found.clone());
        found
    }

    /// Runs `f`, then forgets all that it lowered.
    pub(super) fn attempt<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let (errors, locals) = (self.errors.len(), self.locals.len());
        let (roots, instances) = (self.roots.len(), self.instances.len());
        let (effects, circular, hid) = (self.effects, self.circular, self.hid);
        let flow = self.flow.clone();
        let symbolic_dims = self.symbolic_dims.clone();
        let (value, _) = self.aside(f);
        self.symbolic_dims = symbolic_dims;
        self.flow = flow;
        (self.effects, self.circular, self.hid) = (effects, circular, hid);
        self.roots.truncate(roots);
        self.instances.truncate(instances);
        self.locals.truncate(locals);
        self.errors.truncate(errors);
        value
    }
}

/// Extern functions.
impl<'db> Lower<'db> {
    /// The library function that `instance` calls, by index.
    fn external(&self, instance: Instance<'db>) -> Result<(u32, u32), String> {
        let Head::Function(FunctionHead {
            external: Some(name),
            ..
        }) = instance.def(self.db).head(self.db)
        else {
            return Err("it is not extern".into());
        };
        let mut symbol = name.clone();
        for arg in instance.args(self.db) {
            if let GenericArg::Type(ty) = arg {
                symbol = format!("{symbol}_{}", ty.display(self.db));
            }
        }
        self.symbol(&symbol)
    }

    fn symbol(&self, symbol: &str) -> Result<(u32, u32), String> {
        let (library, function) = symbol.split_once('.').unwrap_or_default();
        let mut libraries = (0..).zip(Project::get(self.db).libraries(self.db));
        let found = libraries.find(|(_, found)| found.name == library);
        let (index, found) = found.ok_or_else(|| format!("no library is named `{library}`"))?;
        match found.exports.get(function) {
            Some(function) => Ok((index, *function)),
            None => Err(format!("`{library}` has no function `{function}`")),
        }
    }

    /// The function of nox's that this names.
    pub(super) fn nox(&self, function: &str) -> Callee<'db> {
        let symbol = self.symbol(&format!("nox.{function}"));
        let (library, function) = symbol.expect("the bundled nox library exports this kernel");
        Callee::External { library, function }
    }

    /// Calls an extern function. After its own arguments come its sizes. If it
    /// returns an optional, it writes the payload and returns whether it did.
    pub(super) fn call_external(
        &mut self,
        instance: Instance<'db>,
        to: Option<Place>,
        mut args: Vec<Arg>,
    ) {
        // Its definition reports this.
        let Ok((library, function)) = self.external(instance) else {
            return;
        };
        for arg in instance.args(self.db) {
            if let GenericArg::Size(size) = arg {
                args.push(Arg::Value(sequences::usize_(size.known().unwrap_or(1))));
            }
        }
        let callee = Callee::External { library, function };
        let returns = &signature(self.db, instance).returns;
        let (Ty::Option(payload), Some(place)) = (returns, &to) else {
            return self.out.push(Stmt::Call { to, callee, args });
        };
        args.insert(0, Arg::Address(place.clone()));
        let found = Place::local(self.local(Local::Scalar(Scalar::Bool)));
        self.out.push(Stmt::Call {
            to: Some(found.clone()),
            callee,
            args,
        });
        let tag = place.at(self.size(payload).size);
        let found = expr(Scalar::Bool, M::Load(found));
        self.out.push(Stmt::Assign(tag, found));
    }

    /// Checks that the library has the function an extern one names, and that
    /// it takes what a call passes. The first `params` locals are what it
    /// passes, sizes aside.
    pub(super) fn check_external(&mut self, instance: Instance<'db>, params: usize) {
        let sig = signature(self.db, instance);
        if !sig.errors.is_empty() {
            return;
        }
        if let Ty::Slice(_) = sig.returns {
            self.error(Span::default(), "an extern function cannot return a view");
            return;
        }
        let mut wanted: Vec<_> = self.locals[..params].iter().map(local_type).collect();
        let args = instance.args(self.db).iter();
        let sizes = args.filter(|arg| matches!(arg, GenericArg::Size(_)));
        wanted.extend(sizes.map(|_| Type::I32));
        let result = match &sig.returns {
            Ty::Option(_) => Some(Type::I32),
            ty => self.scalar_of(ty).map(Type::from),
        };
        let (library, function) = match self.external(instance) {
            Ok(found) => found,
            Err(message) => {
                self.error(Span::default(), message);
                return;
            }
        };
        let library = &Project::get(self.db).libraries(self.db)[library as usize];
        let found = &library.functions[function as usize];
        if let Some(reason) = &found.unlinkable_reason {
            let message = format!("this cannot be linked, because it uses {reason}");
            self.error(Span::default(), message);
            return;
        }
        if found.params != wanted || found.result != result {
            let wanted = shape(&wanted, result);
            let found = shape(&found.params, found.result);
            let message = format!("the library's function is `{found}`, and this needs `{wanted}`");
            self.error(Span::default(), message);
        }
    }
}

fn shape(params: &[Type], result: Option<Type>) -> String {
    let name = |ty: &Type| format!("{ty:?}").to_lowercase();
    let params: Vec<_> = params.iter().map(name).collect();
    let result = result.as_ref().map_or("()".into(), name);
    format!("({}) -> {result}", params.join(", "))
}

/// Writes a type as its source does.
fn spell(ty: &syntax::Expr) -> String {
    match &ty.kind {
        ExprKind::Name(name) => name.clone(),
        ExprKind::Int(value) => value.to_string(),
        ExprKind::None => "None".into(),
        ExprKind::Index(base, args) => format!("{}[{}]", spell(base), spell(args)),
        ExprKind::Tuple(all) => all.iter().map(spell).collect::<Vec<_>>().join(", "),
        ExprKind::Binary(_, a, b) => format!("{} | {}", spell(a), spell(b)),
        _ => "?".into(),
    }
}
