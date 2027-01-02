//! `Fn[[A, B], R]`, which is what a function can take to call it.
//!
//! `Fn` is a protocol of the prelude with a `__call__`. Its first type is a tuple of all
//! that this takes, which [`Instance::signature`] makes parameters of. A parameter
//! `f: Fn[..]` is a type parameter without a name, which has that protocol. A function
//! that is used as a value has a type of its own: a class without fields, whose
//! definition is the function. So there is nothing to pass, and each call is of a
//! function that is known.

use std::borrow::Cow;

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use salsa::Database;

use super::generic::show_all;
use super::type_args::in_brackets;
use super::{
    Bound, Instance, Mode, Needs, Param, ParamKind, Reader, Signature, Tuple, Ty, TypeParam, class,
    signature,
};
use crate::db::{Def, DefKind, Project, named, prelude};
use crate::syntax::name_of;

/// The method that `f(x)` calls, if `f` is a value.
pub(crate) const CALL: &str = "__call__";

/// The method that runs a function on what is inside a wrapper.
pub(crate) const APPLY: &str = "__apply__";

/// The protocol for what only reads itself, and the one for what can change itself.
const FN: &str = "Fn";
const FN_MUT: &str = "FnMut";

/// A caller only sees the `R` of a `Fn[[T], R]`, so nothing would say what that borrows.
pub(crate) const RETURNS_SLICE: &str =
    "what is called here cannot return a `Slice`, as nothing would say what that borrows";

impl<'db> Reader<'db> {
    /// Whether `expr` is a `Fn[..]` or a `FnMut[..]`.
    pub(super) fn is_function(&self, expr: &ast::Expr) -> bool {
        self.function_protocol(expr).is_some()
    }

    fn function_protocol(&self, expr: &ast::Expr) -> Option<Def<'db>> {
        let name = expr.as_subscript_expr().map_or(expr, |of| &of.value);
        named(self.db, self.file, name).filter(|def| def.is_function_protocol(self.db))
    }

    /// Reads `Fn[[A, B], R]`, as the protocol that it is.
    pub(super) fn function(&mut self, expr: &ast::Expr) -> Option<Instance<'db>> {
        let protocol = self.function_protocol(expr)?;
        let written = expr.as_subscript_expr();
        let parts = written.map_or(&[][..], |of| in_brackets(&of.slice));
        let [ast::Expr::List(params), returns] = parts else {
            self.error(expr.range(), "write this as `Fn[[i32, f64], bool]`");
            return None;
        };
        let mut takes = Vec::with_capacity(params.len());
        for param in params {
            let around = param.as_subscript_expr().and_then(|of| name_of(&of.value));
            takes.push(match around {
                Some("ref" | "mut") => {
                    let message = "leave this out; what is called here only reads its arguments";
                    self.error(param.range(), message)
                }
                _ => match self.ty(param) {
                    Ty::None => self.error(param.range(), "a parameter cannot be only `None`"),
                    Ty::Option(_) => self.error(param.range(), "this cannot be optional yet"),
                    ty => ty,
                },
            });
        }
        let returns = match self.ty(returns) {
            ty if ty.has_slice(self.db) => self.error(returns.range(), RETURNS_SLICE),
            ty => ty,
        };
        if returns == Ty::Error || takes.contains(&Ty::Error) {
            return None;
        }
        let takes = Ty::Tuple(Tuple::new(self.db, takes));
        Some(Instance::new(self.db, protocol, vec![takes, returns]))
    }

    /// Adds a type parameter for each parameter that is a `Fn[..]`. No source can name
    /// one, as its name is how it is written.
    pub(super) fn function_params(&mut self, f: &ast::StmtFunctionDef) {
        for param in f.parameters.iter_non_variadic_params() {
            let written = param.parameter.annotation.as_deref();
            let Some(written) = written.map(inside_mode).filter(|ty| self.is_function(ty)) else {
                continue;
            };
            let mut needs = Needs::default();
            self.add_protocol(written, &mut needs.protocols);
            let name = match &needs.protocols[..] {
                [first, ..] => first.show(self.db),
                [] => "Fn[..]".into(),
            };
            let of = TypeParam::new(
                self.db,
                Name::from(name),
                self.scope.len(),
                Bound::Type(needs),
            );
            let kind = ParamKind::Type;
            self.scope.push(Ty::Param { of, kind });
        }
    }
}

/// What is in a `ref[..]` or a `mut[..]`, or all of it.
pub(super) fn inside_mode(written: &ast::Expr) -> &ast::Expr {
    match written.as_subscript_expr() {
        Some(of) if matches!(name_of(&of.value), Some("ref" | "mut")) => &of.slice,
        _ => written,
    }
}

impl<'db> Ty<'db> {
    /// Whether it is a type parameter that stands for a parameter `f: Fn[..]`.
    pub(crate) fn is_unnamed(self, db: &'db dyn Database) -> bool {
        matches!(self, Ty::Param { of, .. } if of.name(db).contains('['))
    }

    /// The function that this is the type of, if it is one.
    pub(crate) fn function(self, db: &'db dyn Database) -> Option<Instance<'db>> {
        match self {
            Ty::Class(of) => of.is_function(db).then_some(of),
            _ => None,
        }
    }

    /// The `Fn[..]` or `FnMut[..]` that it has.
    pub(crate) fn as_function(self, db: &'db dyn Database) -> Option<Instance<'db>> {
        let is_one = |of: &Instance<'db>| of.def(db).is_function_protocol(db);
        if let Ty::Param { of, .. } = self {
            return of.bound(db).needs()?.protocols.iter().copied().find(is_one);
        }
        let of = self.instance(db)?;
        let all = class(db, of.def(db)).protocols.iter();
        all.map(|named| named.replace(db, of.types(db)))
            .find(is_one)
    }
}

impl<'db> Def<'db> {
    pub(super) fn is_function_protocol(self, db: &'db dyn Database) -> bool {
        self.file(db) == Project::get(db).prelude(db) && [FN, FN_MUT].contains(&&**self.name(db))
    }
}

impl<'db> Instance<'db> {
    /// What a call of this takes and returns, with its types in place of each `T`.
    pub(crate) fn signature(self, db: &'db dyn Database) -> Cow<'db, Signature<'db>> {
        let (def, types) = (self.def(db), self.types(db));
        let sig = signature(db, def);
        if types.is_empty() {
            return Cow::Borrowed(sig);
        }
        let mut sig = sig.replace(db, types);
        let class = def.method(db).map(|(class, _)| class);
        if class.is_some_and(|class| class.is_function_protocol(db)) {
            let takes = types[1].values(db).into_iter().enumerate();
            sig.params.extend(takes.map(|(i, ty)| Param {
                name: Name::from(format!("x{i}")),
                ty,
                mode: Mode::Read,
                has_default: false,
                positional_only: true,
                keyword_only: false,
            }));
        }
        Cow::Owned(sig)
    }

    pub(crate) fn is_function(self, db: &'db dyn Database) -> bool {
        matches!(self.def(db).kind(db), DefKind::Function | DefKind::Method)
    }

    /// The types that a `Fn[..]` or a `FnMut[..]` takes, and what it returns.
    pub(crate) fn as_call(self, db: &'db dyn Database) -> Option<(&'db [Ty<'db>], Ty<'db>)> {
        match self.types(db) {
            [Ty::Tuple(takes), returns] if self.def(db).is_function_protocol(db) => {
                Some((takes.all(db), *returns))
            }
            _ => None,
        }
    }

    /// The `Fn[..]` for a `FnMut[..]`. What has that can be used as this too.
    pub(super) fn read_only(self, db: &'db dyn Database) -> Option<Self> {
        self.as_call(db)
            .filter(|_| self.def(db).name(db) == FN_MUT)?;
        Some(Instance::new(db, prelude(db, FN)?, self.types(db).to_vec()))
    }

    /// How source writes this, if it is a `Fn[..]` or a `FnMut[..]`.
    pub(super) fn show_function(self, db: &'db dyn Database) -> Option<String> {
        let (params, returns) = self.as_call(db)?;
        let (params, returns) = (show_all(db, params), returns.show(db));
        Some(format!("{}[[{params}], {returns}]", self.def(db).name(db)))
    }

    /// Whether this function can be called as a protocol says.
    pub(super) fn meets(self, db: &'db dyn Database, protocol: Instance<'db>) -> bool {
        let Some((params, returns)) = protocol.as_call(db) else {
            return false;
        };
        let sig = self.signature(db);
        // One that the checker made has a `self`.
        let takes = &sig.params[usize::from(sig.has_self)..];
        let mut both = takes.iter().zip(params);
        takes.len() == params.len()
            && sig.returns == returns
            && sig.lends.is_none()
            && both.all(|(param, wanted)| {
                param.ty == *wanted && !param.keyword_only && lends_to(db, *wanted, param.mode)
            })
    }

    /// Why this function is no `protocol`.
    pub(super) fn why_not(self, db: &'db dyn Database, protocol: Instance<'db>) -> String {
        let name = self.def(db).called(db);
        format!(
            "needs a `{}`, and `{name}` is `{}`",
            protocol.show(db),
            self.signature(db).show(db, name)
        )
    }
}

/// Whether a parameter that takes a `ty` in this way can get one that is only lent. It
/// copies what it wants for itself.
pub(super) fn lends_to<'db>(db: &'db dyn Database, ty: Ty<'db>, mode: Mode) -> bool {
    match mode {
        Mode::Read => true,
        Mode::Own => ty.is_copy(db),
        _ => false,
    }
}

/// Says whether a definition can be a value, or why it cannot.
pub(crate) fn as_value<'db>(db: &'db dyn Database, def: Def<'db>) -> Result<(), String> {
    let name = def.called(db);
    if def.version(db).is_some() {
        return Err(format!("`{name}` has versions, so it can only be called"));
    }
    match def.kind(db) {
        DefKind::Function => Ok(()),
        _ => Err("a method can only be called".into()),
    }
}
