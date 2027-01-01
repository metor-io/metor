//! `@impl class Name(Impl[P, X])`, which gives an `X` the protocol `P` where the
//! definition of that type cannot, as for an `f64`.
//!
//! One is in the file of the protocol or of the type, so that nothing else has to be
//! searched, and there is one for each protocol and type. What has a `T: P` calls its
//! methods. Nothing else does, so they are no methods of an `X` itself.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;
use salsa::Database;

use super::protocols::methods_in;
use super::type_args::in_brackets;
use super::{Instance, ParamKind, Reader, Ty, class, type_params};
use crate::db::{Def, DefKind, Project, SourceFile, impls, in_impl};
use crate::syntax::{Error, is_empty, name_of};

impl<'db> Reader<'db> {
    /// Reads an `@impl`, and returns the `X` of its `Impl[P, X]`. This adds the `P`, and
    /// what that extends, to `protocols`.
    pub(super) fn target(
        &mut self,
        written: &ast::StmtClassDef,
        protocols: &mut Vec<Instance<'db>>,
    ) -> Option<Ty<'db>> {
        let decorators = &written.decorator_list[..];
        let is_marked = matches!(decorators, [only] if name_of(&only.expression) == Some("impl"));
        let bases = written.arguments.as_ref().map(|args| &args.args[..]);
        let parts = match bases {
            Some([base]) => in_impl(base).map(in_brackets),
            _ => None,
        };
        let Some([protocol, target]) = parts.filter(|_| is_marked) else {
            let message = "write this as `@impl` and `class Name(Impl[P, X])`, \
                           for a protocol `P` and a type `X`";
            self.error(written.name.range, message);
            return None;
        };
        if let Some(stmt) = written.body.iter().find(|stmt| !is_empty(stmt)) {
            self.error(stmt.range(), "an `@impl` only holds methods");
        }
        self.add_protocol(protocol, protocols);
        let message = match self.ty(target) {
            Ty::Error => return None,
            _ if protocols.iter().any(|of| of.as_call(self.db).is_some()) => {
                "give the class a `__call__` for this"
            }
            Ty::Param { kind, .. } if kind != ParamKind::Number => {
                "an `@impl` cannot be for every type yet; a `T` can only list numbers here"
            }
            Ty::None | Ty::Option(_) | Ty::Union(_) => "this can have no protocol",
            ty => {
                let mut scope = self.scope.iter();
                match scope.all(|param| ty.mentions(self.db, *param)) {
                    true => return Some(ty),
                    false => "each type parameter has to be in this type",
                }
            }
        };
        self.error(target.range(), message);
        None
    }
}

impl<'db> Def<'db> {
    /// What a `Self` in this class is.
    pub(crate) fn self_ty(self, db: &'db dyn Database) -> Ty<'db> {
        match self.kind(db) {
            DefKind::Protocol => type_params(db, self)[0],
            DefKind::Impl => class(db, self).target.unwrap_or(Ty::Error),
            _ => Instance::own(db, self).ty(db),
        }
    }

    /// Whether this names a protocol, or one that extends it.
    fn names(self, db: &'db dyn Database, protocol: Def<'db>) -> bool {
        let mut all = class(db, self).protocols.iter();
        all.any(|named| named.def(db) == protocol)
    }

    /// The `P` of an `Impl[P, X]`.
    fn gives(self, db: &'db dyn Database) -> Option<Def<'db>> {
        let first = class(db, self).protocols.first()?;
        Some(first.def(db))
    }

    /// Whether what this `@impl` gives extends what another does.
    fn extends(self, db: &'db dyn Database, other: Def<'db>) -> bool {
        let of = other.gives(db);
        self.gives(db) != of && of.is_some_and(|of| self.names(db, of))
    }
}

impl<'db> Ty<'db> {
    /// What has the methods of a protocol for this type: the type itself if it is a class
    /// that names it, or else an `@impl`.
    pub(super) fn given_by(
        self,
        db: &'db dyn Database,
        protocol: Def<'db>,
    ) -> Option<Instance<'db>> {
        let own = self
            .instance(db)
            .filter(|of| protocol.is_function_protocol(db) || of.def(db).names(db, protocol));
        own.or_else(|| {
            let all = candidates(db, self, protocol).filter_map(|def| self.fits(db, def));
            // One for a protocol comes before one for what extends that.
            all.min_by_key(|of| class(db, of.def(db)).protocols.len())
        })
    }

    /// An `@impl` with its type parameters known, if it is for this type.
    fn fits(self, db: &'db dyn Database, def: Def<'db>) -> Option<Instance<'db>> {
        let params = type_params(db, def);
        let mut types = vec![None; params.len()];
        if !class(db, def).target?.is_like(db, self, &mut types) {
            return None;
        }
        let types = types.into_iter().collect::<Option<Vec<_>>>()?;
        let mut both = params.iter().zip(&types);
        both.all(|(param, ty)| param.unfit(db, *ty, &types).is_none())
            .then(|| Instance::new(db, def, types))
    }

    /// Whether this is `other` once each type parameter in it is one of `types`, which
    /// this finds.
    fn is_like(self, db: &'db dyn Database, other: Ty<'db>, types: &mut [Option<Ty<'db>>]) -> bool {
        if let Ty::Param { of, .. } = self {
            let found = types[of.index(db)].get_or_insert(other);
            return *found == other && self.constant_ty(db) == other.constant_ty(db);
        }
        let (own, others) = (self.inside(db), other.inside(db));
        own.len() == others.len()
            && self.with_inside(db, &others) == other
            && own
                .iter()
                .zip(others)
                .all(|(own, other)| own.is_like(db, other, types))
    }

    /// Whether some type could be both, whatever the type parameters in them are.
    fn overlaps(self, db: &'db dyn Database, other: Ty<'db>) -> bool {
        let others = other.each(db);
        self.each(db).into_iter().any(|own| {
            others.iter().any(|other| match (own, *other) {
                (Ty::Param { .. }, _) | (_, Ty::Param { .. }) => true,
                (own, other) => {
                    let (parts, others) = (own.inside(db), other.inside(db));
                    parts.len() == others.len()
                        && own.with_inside(db, &others) == other
                        && parts
                            .iter()
                            .zip(others)
                            .all(|(own, other)| own.overlaps(db, other))
                }
            })
        })
    }

    /// Where this type is defined, which is the prelude for what is built in.
    fn file(self, db: &'db dyn Database) -> SourceFile {
        match self {
            Ty::Class(of) => of.def(db).file(db),
            Ty::Enum(def) => def.file(db),
            _ => Project::get(db).prelude(db),
        }
    }
}

/// Each `@impl` that could give a type this protocol.
fn candidates<'db>(
    db: &'db dyn Database,
    ty: Ty<'db>,
    protocol: Def<'db>,
) -> impl Iterator<Item = Def<'db>> {
    let (first, second) = (protocol.file(db), ty.file(db));
    let second = Some(second).filter(|file| *file != first);
    let files = std::iter::once(first).chain(second);
    let all = files.flat_map(|file| impls(db, file)).copied();
    all.filter(move |def| def.names(db, protocol))
}

/// Finds what is wrong with an `@impl`, other than how its methods look.
pub(super) fn impl_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = Vec::new();
    let Some(target) = class(db, def).target else {
        return errors;
    };
    let shown = target.show(db);
    let protocols = &class(db, def).protocols;
    for protocol in protocols {
        let (of, name) = (protocol.def(db), protocol.show(db));
        let own = target.instance(db).filter(|own| own.def(db).names(db, of));
        // The later of two is wrong.
        let before = candidates(db, target, of).take_while(|other| *other != def);
        let mut others = before.filter(|other| {
            let other_target = class(db, *other).target;
            !def.extends(db, *other)
                && !other.extends(db, def)
                && other_target.is_some_and(|other| other.overlaps(db, target))
        });
        let message = if own.is_some() {
            // What only comes with the `P` can be there already.
            if def.gives(db) != Some(of) {
                continue;
            }
            format!("`{shown}` names `{name}` itself")
        } else if let Some(other) = others.next() {
            let mut error = Error::new(
                def.name_span(db),
                format!("another `@impl` gives `{name}` to the same type"),
            );
            if other.file(db) == def.file(db) {
                error
                    .labels
                    .push((other.name_span(db), "the other one".into()));
            }
            errors.push(error);
            continue;
        } else if target.given_by(db, of).is_none() {
            format!("this has to be in the file of `{name}`, or in that of `{shown}`")
        } else {
            continue;
        };
        errors.push(Error::new(def.name_span(db), message));
    }
    if !errors.is_empty() {
        return errors;
    }
    for (method, name) in methods_in(db, def) {
        let mut given = protocols.iter().map(|of| of.def(db));
        let is_used = given.any(|of| {
            let by = target.given_by(db, of);
            by.is_none_or(|by| by.def(db) == def)
                && methods_in(db, of).any(|(_, declared)| declared == name)
        });
        if !is_used && let Some(first) = protocols.first() {
            let message = format!(
                "nothing calls this, as `{}` does not have it",
                first.show(db)
            );
            errors.push(Error::new(method.name_span(db), message));
        }
    }
    errors
}
