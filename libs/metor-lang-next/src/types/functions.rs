//! `Fn[[A, B], R]`, which is what a function can take to call it.
//!
//! The prelude has a protocol for each number of arguments, with a `__call__`. A
//! parameter `f: Fn[..]` is a type parameter without a name, which has that protocol. A
//! function that is used as a value has a type of its own: a class without fields, whose
//! definition is the function. So there is nothing to pass, and each call is of a
//! function that is known.

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use salsa::Database;

use super::generic::show_all;
use super::type_args::in_brackets;
use super::{Bound, Instance, Mode, Needs, ParamKind, Reader, Signature, Ty, TypeParam, signature};
use crate::db::{Def, DefKind, Project, named, prelude};
use crate::syntax::name_of;

/// The method that `f(x)` calls, if `f` is a value.
pub(crate) const CALL: &str = "__call__";

/// What source calls these, and what the protocols in the prelude start with. One that
/// can change itself comes last.
const KINDS: [(&str, &str); 2] = [("Fn", "_Fn"), ("FnMut", "_FnMut")];

/// A caller only sees the `R` of a `Fn[[T], R]`, so nothing would say what that borrows.
pub(super) const RETURNS_SLICE: &str =
    "what is called here cannot return a `Slice`, as nothing would say what that borrows";

impl<'db> Reader<'db> {
    /// Whether `expr` is a `Fn[..]` or a `FnMut[..]`.
    pub(super) fn is_function(&self, expr: &ast::Expr) -> bool {
        let name = match expr {
            ast::Expr::Subscript(of) => name_of(&of.value),
            expr => name_of(expr),
        };
        let is_one = |name| KINDS.iter().any(|(kind, _)| *kind == name);
        name.is_some_and(is_one) && named(self.db, self.file, expr).is_none()
    }

    /// Reads `Fn[[A, B], R]`, as the protocol that it is.
    pub(super) fn function(&mut self, expr: &ast::Expr) -> Option<Instance<'db>> {
        let subscript = expr.as_subscript_expr();
        let parts = subscript.map_or(&[][..], |of| in_brackets(&of.slice));
        let [ast::Expr::List(params), returns] = parts else {
            self.error(expr.range(), "write this as `Fn[[i32, f64], bool]`");
            return None;
        };
        let of = subscript.and_then(|of| name_of(&of.value));
        let (_, start) = KINDS.iter().find(|(kind, _)| of == Some(*kind))?;
        let Some(protocol) = prelude(self.db, &format!("{start}{}", params.len())) else {
            self.error(expr.range(), "this takes too many values; at most 4 work");
            return None;
        };
        let mut types = Vec::with_capacity(params.len() + 1);
        for param in params {
            let around = param.as_subscript_expr().and_then(|of| name_of(&of.value));
            types.push(match around {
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
        types.push(match self.ty(returns) {
            ty if ty.has_slice(self.db) => self.error(returns.range(), RETURNS_SLICE),
            ty => ty,
        });
        (!types.contains(&Ty::Error)).then(|| Instance::new(self.db, protocol, types))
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

    /// The `Fn[..]` or `FnMut[..]` that it has, for this many arguments.
    pub(crate) fn as_function(self, db: &'db dyn Database, count: usize) -> Option<Instance<'db>> {
        let protocols = match self {
            Ty::Param { of, .. } => of.bound(db).needs()?.protocols.clone(),
            _ => {
                let of = self.instance(db)?;
                let all = super::class(db, of.def(db)).protocols.iter();
                all.map(|named| named.replace(db, of.types(db))).collect()
            }
        };
        let mut all = protocols.into_iter();
        all.find(|of| of.kind(db).is_some() && of.types(db).len() == count + 1)
    }
}

impl<'db> Instance<'db> {
    pub(crate) fn is_function(self, db: &'db dyn Database) -> bool {
        matches!(self.def(db).kind(db), DefKind::Function | DefKind::Method)
    }

    /// Which of [`KINDS`] this protocol is, if it is one.
    fn kind(self, db: &'db dyn Database) -> Option<usize> {
        let def = self.def(db);
        if def.kind(db) != DefKind::Protocol || def.file(db) != Project::get(db).prelude(db) {
            return None;
        }
        let name = def.name(db).trim_end_matches(|c: char| c.is_ascii_digit());
        KINDS.iter().position(|(_, start)| *start == name)
    }

    /// The types that a `Fn[..]` or a `FnMut[..]` takes, and what it returns.
    pub(crate) fn as_call(self, db: &'db dyn Database) -> Option<(&'db [Ty<'db>], Ty<'db>)> {
        self.kind(db)?;
        let (returns, params) = self.types(db).split_last()?;
        Some((params, *returns))
    }

    /// The `Fn[..]` for a `FnMut[..]`. What has that can be used as this too.
    pub(super) fn read_only(self, db: &'db dyn Database) -> Option<Self> {
        let can_change = self.kind(db) == Some(1);
        let (params, _) = self.as_call(db).filter(|_| can_change)?;
        let (_, start) = KINDS[0];
        let of = prelude(db, &format!("{start}{}", params.len()))?;
        Some(Instance::new(db, of, self.types(db).to_vec()))
    }

    /// How source writes this, if it is a `Fn[..]` or a `FnMut[..]`.
    pub(super) fn show_function(self, db: &'db dyn Database) -> Option<String> {
        let (name, _) = KINDS[self.kind(db)?];
        let (params, returns) = self.as_call(db)?;
        let (params, returns) = (show_all(db, params), returns.show(db));
        Some(format!("{name}[[{params}], {returns}]"))
    }

    /// Whether this function can be called as a protocol says.
    pub(super) fn meets(self, db: &'db dyn Database, protocol: Instance<'db>) -> bool {
        let Some((params, returns)) = protocol.as_call(db) else {
            return false;
        };
        let sig = signature(db, self.def(db));
        let mut both = sig.params.iter().zip(params);
        sig.params.len() == params.len()
            && sig.returns.replace(db, self.types(db)) == returns
            && sig.lends.is_none()
            && both.all(|(param, wanted)| {
                param.ty.replace(db, self.types(db)) == *wanted
                    && !param.keyword_only
                    && lends_to(db, *wanted, param.mode)
            })
    }

    /// Why this function is no `protocol`.
    pub(super) fn why_not(self, db: &'db dyn Database, protocol: Instance<'db>) -> String {
        let def = self.def(db);
        let sig: Signature = signature(db, def).replace(db, self.types(db));
        let name = def.called(db);
        format!(
            "needs a `{}`, and `{name}` is `{}`",
            protocol.show(db),
            sig.show(db, name)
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
