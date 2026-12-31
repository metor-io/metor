//! Protocols, which say what methods a class has. A class only has the ones that
//! it names, as in `class LowPass(Filter)`.
//!
//! The first type parameter of a protocol is `Self`, which is the class. So the
//! `f.step(x)` in the body of a `def run[T: Filter](f: T)` calls `Filter.step[T]`,
//! and an instance of that body calls the method that its class has.

use std::borrow::Cow;

use ruff_python_ast as ast;
use ruff_text_size::Ranged;
use salsa::Database;
use smallvec::SmallVec;

use super::generic::show_all;
use super::read::{Param, Reader, Signature, signature};
use super::{Array, Instance, Mode, Slice, Ty, class, type_params};
use crate::db::{Def, DefKind, Project, defs, method_name, resolve};
use crate::syntax::{Error, Span, name_of};

impl<'db> Reader<'db> {
    /// Reads `Filter` or `Seq[f64]`, as an instance that has every type but the
    /// `Self`. Reports an error and returns nothing if it is no protocol.
    pub(super) fn protocol(&mut self, expr: &ast::Expr) -> Option<Instance<'db>> {
        let (name, written) = match expr {
            ast::Expr::Subscript(of) => (name_of(&of.value), Some(&*of.slice)),
            expr => (name_of(expr), None),
        };
        let def = name.and_then(|name| resolve(self.db, self.file, name.into()));
        let Some(def) = def.filter(|def| def.kind(self.db) == DefKind::Protocol) else {
            let name = name.unwrap_or("this");
            self.error(expr.range(), format!("`{name}` is not a protocol"));
            return None;
        };
        let params = &type_params(self.db, def)[1..];
        let types = match written {
            Some(written) => self.type_args(def, 1, written)?,
            None => vec![None; params.len()],
        };
        let types: Option<Vec<_>> = types.into_iter().collect();
        let Some(types) = types else {
            let (name, params) = (def.name(self.db), show_all(self.db, params));
            let message = format!("`{name}` needs types, as in `{name}[{params}]`");
            self.error(expr.range(), message);
            return None;
        };
        (!types.contains(&Ty::Error)).then(|| Instance::new(self.db, def, types))
    }

    /// Reads a protocol, and adds it and all that it extends.
    pub(super) fn add_protocol(&mut self, expr: &ast::Expr, all: &mut Vec<Instance<'db>>) {
        let Some(protocol) = self.protocol(expr) else {
            return;
        };
        if all
            .iter()
            .any(|other| other.def(self.db) == protocol.def(self.db))
        {
            self.error(expr.range(), "this protocol is named twice");
            return;
        }
        all.push(protocol);
        // The types of a parent are in terms of those of this one.
        let types = protocol.of_class(self.db, Ty::Error).types(self.db);
        for parent in &class(self.db, protocol.def(self.db)).protocols {
            let parent = parent.replace(self.db, types);
            if !all.contains(&parent) {
                all.push(parent);
            }
        }
    }
}

impl<'db> Instance<'db> {
    /// What `x.name(..)` calls, where `x` is a `ty`. For a `T: Filter`, that is a
    /// method of the protocol, with the `T` as its `Self`. There can be more than one
    /// if the `T` needs many.
    pub(crate) fn methods(db: &'db dyn Database, ty: Ty<'db>, name: &str) -> SmallVec<[Self; 1]> {
        let classes: SmallVec<[Self; 1]> = match ty {
            Ty::Class(_) | Ty::Array(_) | Ty::Slice(_) => ty.instance(db).into_iter().collect(),
            Ty::Param { of, .. } if let Some(needs) = of.bound(db).needs() => {
                let protocols = needs.protocols.iter();
                protocols
                    .map(|protocol| protocol.of_class(db, ty))
                    .collect()
            }
            _ => SmallVec::new(),
        };
        let found = classes.into_iter().filter_map(|of| {
            let class = of.def(db);
            let method = resolve(db, class.file(db), method_name(class.name(db), name))?;
            Some(Instance::new(db, method, of.types(db).to_vec()))
        });
        found.collect()
    }

    /// This protocol, with `class` as its `Self`.
    fn of_class(self, db: &'db dyn Database, class: Ty<'db>) -> Self {
        let types = std::iter::once(class).chain(self.types(db).iter().copied());
        Instance::new(db, self.def(db), types.collect::<Vec<_>>())
    }

    /// The method that a class has for this one, if this is a protocol's and its
    /// class is known.
    pub(crate) fn concrete(self, db: &'db dyn Database) -> Self {
        let Some((protocol, name)) = self.def(db).method(db) else {
            return self;
        };
        let class = self.types(db).first().and_then(|ty| ty.instance(db));
        match class {
            Some(of) if protocol.kind(db) == DefKind::Protocol => {
                let class = of.def(db);
                let found = resolve(db, class.file(db), method_name(class.name(db), name));
                match found.filter(|_| conforms(db, class)) {
                    Some(found) => Instance::new(db, found, of.types(db).to_vec()),
                    // Something else reports what is wrong.
                    None => self,
                }
            }
            _ => self,
        }
    }

    /// The type that this class is. The prelude declares the two that are built in.
    pub(crate) fn ty(self, db: &'db dyn Database) -> Ty<'db> {
        let def = self.def(db);
        if def.file(db) == Project::get(db).prelude(db) {
            match (def.name(db).as_str(), self.types(db)) {
                ("Array", [of, len]) => return Ty::Array(Array::new(db, *of, *len)),
                ("Slice", [of]) => return Ty::Slice(Slice::new(db, *of)),
                _ => {}
            }
        }
        Ty::Class(self)
    }

    /// The name of this method, if it is one of `Array` or `Slice`.
    pub(crate) fn built_in(self, db: &'db dyn Database) -> Option<&'db str> {
        let def = self.def(db);
        let (class, name) = def.name(db).split_once('.')?;
        let is_built_in = matches!(class, "Array" | "Slice") && def.is_intrinsic(db);
        is_built_in.then_some(name)
    }

    /// Whether this class names a protocol.
    pub(crate) fn is_a(self, db: &'db dyn Database, protocol: Instance<'db>) -> bool {
        let mut all = class(db, self.def(db)).protocols.iter();
        all.any(|named| named.replace(db, self.types(db)) == protocol)
    }
}

impl<'db> Ty<'db> {
    /// The class that this is, if it is one.
    pub(crate) fn instance(self, db: &'db dyn Database) -> Option<Instance<'db>> {
        let name = match self {
            Ty::Class(of) => return Some(of),
            Ty::Array(_) => "Array",
            Ty::Slice(_) => "Slice",
            _ => return None,
        };
        let def = resolve(db, Project::get(db).prelude(db), name.into())?;
        Some(Instance::new(db, def, self.inside(db).to_vec()))
    }
}

/// The signature that a call goes by to find what its result borrows. For a
/// protocol's method, that has every type but the `Self`.
pub(crate) fn declared<'db>(
    db: &'db dyn Database,
    callee: Instance<'db>,
) -> Cow<'db, Signature<'db>> {
    let (def, mut types) = (callee.def(db), callee.types(db).to_vec());
    let sig = signature(db, def);
    match def.method(db) {
        Some((class, _)) if class.kind(db) == DefKind::Protocol => {
            types[0] = type_params(db, class)[0];
            Cow::Owned(sig.replace(db, &types))
        }
        _ => Cow::Borrowed(sig),
    }
}

/// Whether a class has all that its protocols declare, and what its operators call is
/// as the prelude says. Of a protocol, only the latter.
#[salsa::tracked(returns(copy))]
pub(crate) fn conforms<'db>(db: &'db dyn Database, class: Def<'db>) -> bool {
    protocol_errors(db, class).is_empty()
}

/// Finds which methods a class does not have as its protocols declare them.
pub(super) fn protocol_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = operator_errors(db, def);
    if def.kind(db) == DefKind::Protocol {
        return errors;
    }
    let own = Instance::own(db, def).ty(db);
    for protocol in &class(db, def).protocols {
        let of = protocol.of_class(db, own);
        for (declared, name) in methods_in(db, protocol.def(db)) {
            let found = resolve(db, def.file(db), method_name(def.name(db), name));
            let declared = signature(db, declared);
            let is_made = declared.lends.is_none() && declared.returns.has_self(db);
            if is_made && own.has_slice(db) {
                // Whoever calls it by the protocol could not know what that views.
                let message = format!(
                    "`{}` has a slice in it, so its `{name}` cannot return a `Self` yet",
                    def.name(db)
                );
                errors.push(Error::new(found.unwrap_or(def).name_span(db), message));
                continue;
            }
            let wanted = declared.replace(db, of.types(db));
            if found.is_some_and(|found| wanted.is_met_by(db, found, def)) {
                continue;
            }
            let message = format!(
                "a `{}` has a `{}`",
                protocol.show(db),
                wanted.show(db, name)
            );
            let at = found.unwrap_or(def).name_span(db);
            errors.push(Error::new(at, message));
        }
    }
    errors
}

/// The methods that are written in a class or a protocol.
fn methods_in<'db>(
    db: &'db dyn Database,
    of: Def<'db>,
) -> impl Iterator<Item = (Def<'db>, &'db str)> {
    let all = defs(db, of.file(db)).iter();
    all.filter_map(move |def| {
        let (class, name) = def.method(db)?;
        (class == of).then_some((*def, name))
    })
}

fn declares(db: &dyn Database, of: Def<'_>, name: &str) -> bool {
    methods_in(db, of).any(|(_, other)| other == name)
}

/// Finds methods that are named as if an operator called them, but that no protocol
/// of the class declares. Only the prelude has such protocols, as the compiler relies
/// on how the methods look.
fn operator_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let prelude = Project::get(db).prelude(db);
    if def.file(db) == prelude && def.kind(db) == DefKind::Protocol {
        return Vec::new();
    }
    let named = &class(db, def).protocols;
    let own = methods_in(db, def).filter(|(_, name)| name.starts_with("__") && *name != "__init__");
    let unnamed = own.filter(|(_, name)| {
        let mut named = named.iter().map(|of| of.def(db));
        !named.any(|of| of.file(db) == prelude && declares(db, of, name))
    });
    let errors = unnamed.map(|(method, name)| {
        let mut all = defs(db, prelude).iter().copied();
        let of = all.find(|of| of.kind(db) == DefKind::Protocol && declares(db, *of, name));
        let message = match of {
            None => format!("no operator calls a `{name}` yet"),
            Some(of) if def.kind(db) == DefKind::Protocol => {
                format!("`{}` has this already; extend that", of.name(db))
            }
            Some(of) => {
                let (class, of) = (def.name(db), of.name(db));
                format!("only a class that names `{of}` has this, as in `class {class}({of}[..])`")
            }
        };
        Error::new(method.name_span(db), message)
    });
    errors.collect()
}

impl<'db> Signature<'db> {
    fn replace(&self, db: &'db dyn Database, types: &[Ty<'db>]) -> Self {
        let params = self.params.iter().map(|param| Param {
            ty: param.ty.replace(db, types),
            ..param.clone()
        });
        Signature {
            params: params.collect(),
            returns: self.returns.replace(db, types),
            ..self.clone()
        }
    }

    /// Whether a method of `class` can be called as this says.
    fn is_met_by(&self, db: &'db dyn Database, method: Def<'db>, class: Def<'db>) -> bool {
        let found = signature(db, method);
        let mut params = self.params.iter().zip(&found.params);
        let is_same = params.all(|(wanted, found)| {
            // A caller cannot use the name of one that is only positional, nor know
            // of a default.
            // A `ref` to a scalar is that scalar.
            let is_value =
                wanted.ty.is_scalar() && ![wanted.mode, found.mode].contains(&Mode::Change);
            let is_named = wanted.name == found.name || wanted.positional_only;
            is_named
                && wanted.ty == found.ty
                && (wanted.mode == found.mode || is_value)
                && (wanted.positional_only || !found.positional_only)
                && wanted.keyword_only == found.keyword_only
        });
        is_same
            && self.params.len() == found.params.len()
            && (self.returns, self.lends) == (found.returns, found.lends)
            && found.has_self
            && type_params(db, method).len() == type_params(db, class).len()
    }

    /// How source writes it.
    fn show(&self, db: &'db dyn Database, name: &str) -> String {
        let mut all = Vec::new();
        for (i, param) in self.params.iter().enumerate() {
            if param.keyword_only && !self.params[i - 1].keyword_only {
                all.push("*".into());
            }
            let ty = moded(db, param.ty, Some(param.mode));
            all.push(match (i, param.mode) {
                (0, Mode::Read) => "self".into(),
                (0, Mode::Change) => "self: mut[Self]".into(),
                (0, _) => "self: Self".into(),
                _ => format!("{}: {ty}", param.name),
            });
            let next = self.params.get(i + 1);
            if param.positional_only && next.is_none_or(|next| !next.positional_only) {
                all.push("/".into());
            }
        }
        let returns = moded(db, self.returns, self.lends);
        format!("def {name}({}) -> {returns}", all.join(", "))
    }
}

/// How source writes a type that is lent in this way.
fn moded<'db>(db: &'db dyn Database, ty: Ty<'db>, mode: Option<Mode>) -> String {
    let around = match mode {
        Some(Mode::Read) => "ref",
        Some(Mode::Change) => "mut",
        _ => return ty.show(db),
    };
    let inside = ty.payload(db).show(db);
    match ty {
        Ty::Option(_) => format!("{around}[{inside}] | None"),
        _ => format!("{around}[{inside}]"),
    }
}

/// Finds what a protocol's method has that only a class's can.
pub(super) fn declared_errors(
    f: &ast::StmtFunctionDef,
    is_static: bool,
) -> impl Iterator<Item = (Span, &'static str)> {
    let at = f.name.range;
    let body = f.body.iter().find(|stmt| !crate::syntax::is_empty(stmt));
    let mut params = f.parameters.iter_non_variadic_params();
    let default = params.find_map(|param| param.default.as_ref());
    let is_init = f.name.as_str() == "__init__";
    let all = [
        body.map(|stmt| (stmt.range(), "a protocol only declares this; write `...`")),
        default.map(|e| (e.range(), "a protocol's method cannot have a default yet")),
        (f.type_params.as_ref()).map(|p| (p.range, "a protocol's method cannot be generic yet")),
        is_static.then_some((at, "a protocol's method cannot be static yet")),
        is_init.then_some((at, "a protocol does not say how a class is made")),
    ];
    all.into_iter().flatten()
}
