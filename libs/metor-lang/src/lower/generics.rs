//! Lowers calls to generic and extern functions.

use super::*;
use crate::db::{GenericArg, Project, generics};
use crate::mir::{Arg, Callee};
use crate::syntax::FunctionHead;
use crate::types::{
    MAX_WEIGHT, Matcher, ResolveError, bounds, default_arg, misused, misused_args, patterns,
    version, weight,
};
use crate::wasm::{Type, local_type};

/// Generic functions and classes.
impl<'db> Lower<'db> {
    /// Finds which version of `def` a call needs. `class` is what its class
    /// has for type parameters, if that is known, and `skip` how many
    /// parameters are bound already: one for a method, and otherwise none.
    pub(super) fn specialize(
        &mut self,
        def: Def<'db>,
        class: &[GenericArg<'db>],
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
        let params = head.params.get(skip..).unwrap_or_default();
        let patterns = patterns(self.db, def);
        let wanted = |matcher: &mut Matcher<'_, 'db>| {
            if let Some(want) = want {
                matcher.learn(&patterns.returns, payload(want));
            }
        };
        let params = params.iter().zip(patterns.params.iter().skip(skip));
        let params: Vec<_> = params
            .map(|(param, (_, ty))| (param.clone(), ty.clone()))
            .collect();
        let found = self.infer(def, class, &params, args, span, wanted)?;
        let wrong = bounds(self.db, def, &found).err();
        if let Some(message) = wrong.or_else(|| misused_args(self.db, def, &found)) {
            self.error(span, message);
            return None;
        }
        let instance = Instance::new(self.db, def, found);
        let weights = instance.args(self.db).iter();
        if weights.map(|arg| weight(self.db, arg)).sum::<usize>() > MAX_WEIGHT {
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

    /// Finds which version of the class `def` a call makes.
    pub(super) fn specialize_class(
        &mut self,
        def: Def<'db>,
        args: &[syntax::Arg],
        span: Span,
        want: Option<&Ty<'db>>,
    ) -> Option<Instance<'db>> {
        let Head::Class(head) = def.head(self.db) else {
            return None;
        };
        if head.generics.is_empty() {
            return Some(Instance::plain(self.db, def));
        }
        let init = format!("{}.__init__", def.name(self.db));
        let init = resolve(self.db, def.file(self.db), init);
        let types = &patterns(self.db, init.unwrap_or(def)).params;
        let params: Vec<_> = match init.map(|init| init.head(self.db)) {
            Some(Head::Function(init)) => init.params.get(1..).unwrap_or_default().to_vec(),
            _ => {
                let any = checked_as(self.db, def).first()?;
                let class = class(self.db, *any);
                let fields = class.fields.iter().map(|field| syntax::Param {
                    name: field.name.clone(),
                    span: field.span,
                    ty: None,
                    default: field.default.clone(),
                    positional_only: false,
                    keyword_only: class.keyword_only,
                });
                fields.collect()
            }
        };
        let params = params.into_iter().map(|param| {
            let ty = types.iter().find(|(name, _)| *name == param.name);
            (param, ty.map_or(Ty::Error, |(_, ty)| ty.clone()))
        });
        let params: Vec<_> = params.collect();
        let wanted = |matcher: &mut Matcher<'_, 'db>| {
            if let Some(Ty::Struct(of)) = want.map(payload)
                && of.def(self.db) == def
            {
                for ((_, known), arg) in matcher.known.iter_mut().zip(of.args(self.db)) {
                    known.get_or_insert_with(|| arg.clone());
                }
            }
        };
        let found = self.infer(def, &[], &params, args, span, wanted)?;
        match version(self.db, def, found) {
            Ok(found) => match misused(self.db, &Ty::Struct(found)) {
                Some(message) => {
                    self.error(span, message);
                    None
                }
                None => Some(found),
            },
            Err(ResolveError::AlreadyReported) => None,
            Err(ResolveError::Message(message)) => {
                self.error(span, message);
                None
            }
        }
    }

    /// Finds what each type parameter of `def` is, of which the first are
    /// `given`. `wanted` learns from what the result is used as.
    fn infer(
        &mut self,
        def: Def<'db>,
        given: &[GenericArg<'db>],
        params: &[(syntax::Param, Ty<'db>)],
        args: &[syntax::Arg],
        span: Span,
        wanted: impl FnOnce(&mut Matcher<'_, 'db>),
    ) -> Option<Vec<GenericArg<'db>>> {
        let known = generics(def.head(self.db)).iter().enumerate();
        let known = known.map(|(i, param)| (&*param.name, given.get(i).cloned()));
        let mut matcher = Matcher {
            db: self.db,
            known: known.collect(),
        };
        let param_of = |i: usize, arg: &syntax::Arg| match &arg.name {
            Some(name) => params.iter().find(|(param, _)| param.name == *name),
            None => params.get(i),
        };
        let pairs = || {
            let pairs = args.iter().enumerate();
            pairs.filter_map(|(i, arg)| Some((&arg.value, &param_of(i, arg)?.1)))
        };
        // A literal takes the type the others settle on.
        for (arg, ty) in pairs() {
            if !self.is_literal(arg)
                && matcher.needs(ty)
                && let (found, false) = self.probe_all(arg)
            {
                matcher.learn(ty, &found);
            }
        }
        wanted(&mut matcher);
        for (arg, ty) in pairs() {
            if matcher.needs(ty) {
                let (found, defaulted) = self.probe_all(arg);
                self.defaulted |= defaulted || self.is_literal(arg);
                matcher.learn(ty, &found);
            }
        }
        if matches!(def.head(self.db), Head::Class(_)) {
            for (i, (_, arg)) in matcher.known.iter_mut().enumerate() {
                if arg.is_none() {
                    *arg = default_arg(self.db, def, i, &mut Vec::new());
                }
            }
        }
        let known = matcher.known.iter();
        let found: Option<Vec<_>> = known.map(|(_, arg)| arg.clone()).collect();
        if found.is_none() {
            self.explain(def, params, &matcher, args, span);
        }
        found
    }

    /// Reports why a call does not say what each type parameter is.
    fn explain(
        &mut self,
        def: Def<'db>,
        params: &[(syntax::Param, Ty<'db>)],
        matcher: &Matcher<'_, 'db>,
        args: &[syntax::Arg],
        span: Span,
    ) {
        let before = self.errors.len();
        let all: Vec<_> = params.iter().map(|(param, _)| param.clone()).collect();
        let bound = self.bind_params(&all, args, span);
        for ((_, wanted), arg) in params.iter().zip(bound) {
            let Some(arg) = arg else {
                continue;
            };
            let found = self.value(arg, None, None).ty;
            if matcher.needs(wanted) && !matches!(found, Ty::Error | Ty::None) {
                let (wanted, found) = (wanted.display(self.db), found.display(self.db));
                self.error(arg.span, format!("expected `{wanted}`, found `{found}`"));
            }
        }
        if self.errors.len() == before {
            let unknown = matcher.known.iter().find(|(_, arg)| arg.is_none());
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
        let key = Probed {
            at: std::ptr::from_ref(e).addr(),
            span: e.span,
            generics: self.generics.clone(),
            present: self.flow.present.clone(),
        };
        if let Some(found) = self.probed.get(&key) {
            return found.clone();
        }
        let before = std::mem::take(&mut self.defaulted);
        let ty = self.attempt(|l| l.value(e, None, None).ty);
        let found = (ty, std::mem::replace(&mut self.defaulted, before));
        self.probed.insert(key, found.clone());
        found
    }

    /// Runs `f`, then forgets all that it lowered. What it expanded still
    /// counts, because that limits how much work there is.
    pub(super) fn attempt<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let (errors, locals) = (self.errors.len(), self.locals.len());
        let (roots, instances) = (self.roots.len(), self.instances.len());
        let (slots, extent) = (self.slots.len(), self.extent);
        let (effects, circular, hid) = (self.effects, self.circular, self.hid);
        let flow = self.flow.clone();
        let symbolic_dims = self.symbolic_dims.clone();
        let (value, _) = self.aside(f);
        self.symbolic_dims = symbolic_dims;
        self.flow = flow;
        (self.effects, self.circular, self.hid) = (effects, circular, hid);
        self.roots.truncate(roots);
        // Later roots take their numbers.
        self.lent.split_off(&(roots as u32));
        self.instances.truncate(instances);
        self.slots.truncate(slots);
        self.extent = extent;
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
        let found = Project::get(self.db)
            .libraries(self.db)
            .iter()
            .enumerate()
            .find(|(_, found)| found.name == library);
        let (index, found) = found.ok_or_else(|| format!("no library is named `{library}`"))?;
        match found.exports.get(function) {
            Some(function) => Ok((index as u32, *function)),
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
                args.push(Arg::Value(Expr::usize(size.known().unwrap_or(1))));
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
        let tag = place.offset_by(self.size(payload).size);
        let found = Expr::load(Scalar::Bool, found);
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
        if sig.returns.borrows(self.db) {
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
