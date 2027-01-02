//! What a host can call, what the compiler adds for it, and what a host provides.

use ruff_text_size::Ranged;
use salsa::Database;

use crate::check::default;
use crate::db::{Def, DefKind, export};
use crate::syntax::{Error, Span, is_empty};
use crate::tree::{Expr, ExprKind};
use crate::types::{
    Instance, Mode, Param, ParamKind, Tuple, Ty, class, init, signature, type_params,
};

/// A function that a module exports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry<'db> {
    pub name: String,
    pub role: Role,
    pub runs: Runs<'db>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// What `@export` marks.
    Function,
    /// Makes a class that such a function takes.
    Constructor,
    /// Gives the defaults of either.
    Defaults,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Runs<'db> {
    Body(Instance<'db>),
    /// A function that returns what [`default_values`] says.
    Defaults(Def<'db>),
}

impl<'db> Entry<'db> {
    /// The function or class that source has for it.
    pub(crate) fn def(&self, db: &'db dyn Database) -> Def<'db> {
        match self.runs {
            Runs::Body(instance) => instance.def(db),
            Runs::Defaults(def) => def,
        }
    }
}

/// What there is to call for a function that `@export` marks.
pub(crate) fn entries<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Entry<'db>> {
    let mut entries = with_defaults(db, def.name(db).to_string(), Role::Function, def);
    let mut made = Vec::new();
    for param in &signature(db, def).params {
        let Ty::Class(of) = param.ty.payload(db) else {
            continue;
        };
        let of = of.def(db);
        let name = format!("{}_init", of.name(db));
        match init(db, of) {
            _ if !type_params(db, of).is_empty() || param.ty.has_slice(db) => {}
            // Only one could have the name.
            Some(init) if init.version(db).is_some() => {}
            Some(init) if takes_errors(db, init).is_empty() => {
                entries.extend(with_defaults(db, name, Role::Constructor, init));
            }
            None if defaults_type(db, of).is_some() => made.push(Entry {
                name,
                role: Role::Constructor,
                runs: Runs::Defaults(of),
            }),
            _ => {}
        }
    }
    entries.append(&mut made);
    entries
}

/// A function, after the one that gives its defaults if it has any.
fn with_defaults<'db>(
    db: &'db dyn Database,
    name: String,
    role: Role,
    function: Def<'db>,
) -> Vec<Entry<'db>> {
    let mut entries = Vec::new();
    if defaults_type(db, function).is_some() {
        entries.push(Entry {
            name: format!("{name}_defaults"),
            role: Role::Defaults,
            runs: Runs::Defaults(function),
        });
    }
    entries.push(Entry {
        name,
        role,
        runs: Runs::Body(Instance::new(db, function, Vec::new())),
    });
    entries
}

/// What [`default_values`] is: a tuple with each parameter that has a default, or a
/// class that has one for every field.
pub(crate) fn defaults_type<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Ty<'db>> {
    if def.function(db).is_some() {
        let with_default = signature(db, def).params.iter();
        let with_default = with_default.filter(|param| param.has_default);
        let types: Vec<_> = with_default.map(|param| param.ty).collect();
        return (!types.is_empty()).then(|| Ty::Tuple(Tuple::new(db, types)));
    }
    let ty = Instance::new(db, def, Vec::new()).ty(db);
    let has_all = class(db, def).fields.iter().all(|field| field.has_default);
    has_all.then_some(ty)
}

/// The defaults of a function's parameters, or of a class's fields, unless one of
/// them is wrong, or views something.
pub(crate) fn default_values<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Expr<'db>> {
    let has_defaults = matches!(
        def.kind(db),
        DefKind::Function | DefKind::Method | DefKind::Class
    );
    if !has_defaults || !type_params(db, def).is_empty() {
        return None;
    }
    let ty = defaults_type(db, def).filter(|ty| !ty.can_borrow(db))?;
    let slots: Vec<_> = match def.function(db) {
        Some(_) => {
            let params = signature(db, def).params.iter().enumerate();
            params
                .filter(|(_, param)| param.has_default)
                .map(|(slot, _)| slot)
                .collect()
        }
        None => (0..class(db, def).fields.len()).collect(),
    };
    let values = slots.into_iter().enumerate();
    let values = values.map(|(at, slot)| Some((at, default(db, def, slot).found.clone()?)));
    let make = ExprKind::Make(values.collect::<Option<_>>()?);
    Some(Expr::new(ty, def.name_span(db), make))
}

/// Finds why a host cannot call an exported function.
pub(crate) fn errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    if def.name(db) == "heap_base" {
        let message = "`heap_base` is a reserved export name";
        return vec![Error::new(def.name_span(db), message)];
    }
    if def.version(db).is_some() {
        let message = "a host calls this by its name, so it cannot have other versions";
        return vec![Error::new(def.name_span(db), message)];
    }
    if !type_params(db, def).is_empty() {
        let message = "a generic function cannot be exported";
        return vec![Error::new(def.name_span(db), message)];
    }
    let mut errors = takes_errors(db, def);
    let sig = signature(db, def);
    if sig.returns.has_slice(db) {
        let returns = def.function(db).and_then(|f| f.returns.as_deref());
        let at = returns.map_or(def.name_span(db), Ranged::range);
        let message = "a host cannot get a `Slice`, as nothing says how long that can be used";
        errors.push(Error::new(at, message));
    }
    errors
}

/// Finds why a function cannot be an extern.
pub(crate) fn extern_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let Some(f) = def.function(db) else {
        return Vec::new();
    };
    let sig = signature(db, def);
    let mut errors = Vec::new();
    if export(db, def).is_some() {
        let message = "a host provides this, so it has no need to call it";
        errors.push(Error::new(def.name_span(db), message));
    }
    if let Some(stmt) = f.body.iter().find(|stmt| !is_empty(stmt)) {
        errors.push(Error::new(
            stmt.range(),
            "an extern has no body; write `...`",
        ));
    }
    let own = type_params(db, def);
    let message = if own.iter().any(|ty| ty.is_unnamed(db)) {
        Some("an extern cannot take a function")
    } else if own.iter().any(|ty| {
        matches!(
            ty,
            Ty::Param {
                kind: ParamKind::Type,
                ..
            }
        )
    }) {
        Some("an extern has to list its types, as in `T: (f32, f64)`")
    } else {
        None
    };
    errors.extend(message.map(|message| Error::new(def.name_span(db), message)));
    for (param, span) in host_params(db, def) {
        // Its address and length are all that such a function gets.
        let is_view = matches!(param.ty, Ty::Slice(of) if !of.of(db).has_slice(db));
        if param.ty.has_slice(db) && !is_view {
            let message = "an extern can take a `Slice`, but nothing that has one in it";
            errors.push(Error::new(span, message));
        }
    }
    if sig.lends.is_some() || sig.returns.has_slice(db) {
        let at = f
            .returns
            .as_ref()
            .map_or(def.name_span(db), |ty| ty.range());
        let message = "an extern cannot lend its result, as nothing says how long that can be used";
        errors.push(Error::new(at, message));
    }
    errors
}

/// Finds what a function takes that a host cannot pass.
fn takes_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let takes = host_params(db, def);
    let mut errors: Vec<_> = takes
        .filter_map(|(param, span)| {
            let message = match param.mode {
                Mode::Own if !param.ty.is_copy(db) => {
                    let ty = param.ty.payload(db);
                    let or_none = if ty == param.ty { "" } else { " | None" };
                    let ty = ty.show(db);
                    format!("each call would use this up; write `ref[{ty}]{or_none}`")
                }
                Mode::Change if param.has_default => {
                    "a host keeps what a `mut` changes, so this cannot have a default yet".into()
                }
                _ if param.has_default && param.ty.has_slice(db) => {
                    "a host cannot get a default that has a `Slice` in it".into()
                }
                _ => return None,
            };
            Some(Error::new(span, message))
        })
        .collect();
    let misfit = defaults_type(db, def).and_then(|ty| ty.misfit(db));
    errors.extend(misfit.map(|reason| Error::new(def.name_span(db), reason)));
    errors
}

/// The parameters that a host passes something for, and where each is.
pub(crate) fn host_params<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
) -> impl Iterator<Item = (&'db Param<'db>, Span)> {
    let written = def.function(db).into_iter();
    let written = written.flat_map(|f| f.parameters.iter_non_variadic_params());
    let sig = signature(db, def);
    let all = sig.params.iter();
    let all = all.zip(written.map(|written| written.parameter.range));
    all.skip(usize::from(sig.has_self))
}
