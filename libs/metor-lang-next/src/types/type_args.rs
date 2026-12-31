//! Reads type parameters, and the constants that can stand for one.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::generic::show_all;
use super::{Bound, Const, Needs, ParamKind, Reader, Ty, TypeParam, class, type_params};
use crate::db::{Def, DefKind, named};
use crate::syntax::{literal_int, name_of};

impl<'db> Reader<'db> {
    /// Reads what is in the brackets of `f[T, _]` or `Pair[A, B]`, for the type
    /// parameters of `def` that come after those that are `known`. That is nothing
    /// for a `_`.
    pub(crate) fn type_args(
        &mut self,
        def: Def<'db>,
        known: usize,
        written: &ast::Expr,
    ) -> Option<Vec<Option<Ty<'db>>>> {
        let params = &type_params(self.db, def)[known..];
        // Those that an argument `f: Fn[..]` has come last, and nothing can name them.
        let count = params.iter().filter(|ty| !ty.is_unnamed(self.db)).count();
        let (params, unnamed) = params.split_at(count);
        let args = in_brackets(written);
        if args.len() != params.len() {
            let name = def.called(self.db);
            let message = match params.len() {
                0 => format!("`{name}` has no type parameters"),
                len => format!(
                    "`{name}[{}]` has {len} type parameters, and this gives {}; write `_` for what the call says",
                    show_all(self.db, params),
                    args.len()
                ),
            };
            self.error(written.range(), message);
            return None;
        }
        let mut all = Vec::with_capacity(args.len());
        for (arg, param) in args.iter().zip(params) {
            all.push(match param.constant_ty(self.db) {
                _ if name_of(arg) == Some("_") => None,
                Some(of) => Some(self.constant(arg, of)),
                None => Some(self.ty(arg)),
            });
        }
        all.extend(unnamed.iter().map(|_| None));
        Some(all)
    }

    /// Reads the type parameters in `def f[T, N: u32](..)`.
    pub(super) fn type_params(&mut self, params: &ast::TypeParams) {
        for param in &params.type_params {
            let ast::TypeParam::TypeVar(param) = param else {
                self.error(param.range(), "a type parameter is one type, as in `T`");
                continue;
            };
            if let Some(default) = &param.default {
                self.error(default.range(), "a type parameter cannot have a default");
            }
            let bound = match param.bound.as_deref() {
                Some(bound) => self.bound(bound),
                None => Bound::Type(Needs::default()),
            };
            let name = &param.name.id;
            if self.type_param(name).is_some() {
                self.error(param.name.range, format!("`{name}` is declared twice"));
                continue;
            }
            let kind = match bound {
                Bound::OneOf(_) => ParamKind::Number,
                Bound::Const(_) => ParamKind::Const,
                Bound::Type(_) => ParamKind::Type,
            };
            let of = TypeParam::new(self.db, name.clone(), self.scope.len(), bound);
            self.scope.push(Ty::Param { of, kind });
        }
    }

    fn bound(&mut self, expr: &ast::Expr) -> Bound<'db> {
        let message = match expr {
            _ if self.is_need(expr) => {
                let mut needs = Needs::default();
                self.needs(expr, &mut needs);
                return Bound::Type(needs);
            }
            _ if name_of(expr) == Some("int") => "a constant has a width, as in `N: u32`",
            ast::Expr::Name(name)
                if let Ok(ty @ (Ty::Int(_) | Ty::Bool | Ty::Enum(_))) = self.named(expr) =>
            {
                return Bound::Const(ty);
            }
            ast::Expr::Tuple(all) if !all.is_empty() => {
                let all: Vec<_> = all.elts.iter().map(|ty| self.ty(ty)).collect();
                if all.iter().all(|ty| matches!(ty, Ty::Int(_) | Ty::Float(_))) {
                    return Bound::OneOf(all);
                }
                if all.contains(&Ty::Error) {
                    return Bound::Type(Needs::default());
                }
                "a type parameter can only list numbers"
            }
            _ => {
                "a type parameter is a `T`, a `T: Copy`, a `T: Eq`, a `T: P` for a protocol `P`, \
                 more of these as in `T: P & Copy`, or lists numbers, as in `T: (f32, f64)`; \
                 a constant is an integer, a `bool`, or an enum, as in `N: u32`"
            }
        };
        self.error(expr.range(), message);
        Bound::Type(Needs::default())
    }

    /// Whether `expr` is one that [`Self::needs`] reads.
    fn is_need(&self, expr: &ast::Expr) -> bool {
        matches!(expr, ast::Expr::BinOp(both) if both.op == ast::Operator::BitAnd)
            || matches!(name_of(expr), Some("Copy" | "Eq"))
            || self.is_protocol(expr)
    }

    /// Reads `Copy`, `Eq`, a protocol, or more of them with a `&` between.
    fn needs(&mut self, expr: &ast::Expr, needs: &mut Needs<'db>) {
        let is_new = match expr {
            ast::Expr::BinOp(both) if both.op == ast::Operator::BitAnd => {
                self.needs(&both.left, needs);
                return self.needs(&both.right, needs);
            }
            _ if name_of(expr) == Some("Copy") => !std::mem::replace(&mut needs.copy, true),
            _ if name_of(expr) == Some("Eq") => !std::mem::replace(&mut needs.eq, true),
            _ => {
                let before = needs.protocols.len();
                self.add_protocol(expr, &mut needs.protocols);
                let mut types = needs.protocols[before..]
                    .iter()
                    .flat_map(|of| of.types(self.db));
                if types.any(|ty| self.scope.iter().any(|param| ty.mentions(self.db, *param))) {
                    // ty says so too.
                    self.error(
                        expr.range(),
                        match self.is_function(expr) {
                            true => "write this for the parameter itself, as in `f: Fn[[T], T]`",
                            false => "a bound cannot have a type parameter in it",
                        },
                    );
                }
                return;
            }
        };
        if !is_new {
            self.error(expr.range(), "this is named twice");
        }
    }

    /// Whether `expr` names a protocol, perhaps with types in brackets.
    pub(super) fn is_protocol(&self, expr: &ast::Expr) -> bool {
        let def = match expr {
            ast::Expr::Subscript(of) => named(self.db, self.file, &of.value),
            expr => named(self.db, self.file, expr),
        };
        def.is_some_and(|def| def.kind(self.db) == DefKind::Protocol) || self.is_function(expr)
    }

    /// The type parameter of this name, if there is one.
    pub(super) fn type_param(&self, name: &str) -> Option<Ty<'db>> {
        let mut scope = self.scope.iter().copied();
        scope.find(|ty| matches!(ty, Ty::Param { of, .. } if of.name(self.db) == name))
    }

    /// Reads the length of an array, such as `Literal[3]` or `N`.
    pub(super) fn len(&mut self, expr: &ast::Expr) -> Ty<'db> {
        let written = literal(expr).and_then(literal_int);
        let len = written.and_then(|len| u32::try_from(len).ok());
        match len {
            Some(len) if len > 0 => Ty::length(self.db, len),
            _ if self.is_constant(expr) => self.constant(expr, Ty::U32),
            _ => {
                let message = "a length is written as `Literal[3]`, and is at least 1";
                self.error(expr.range(), message)
            }
        }
    }

    /// Whether `expr` names a type parameter that is a constant.
    fn is_constant(&self, expr: &ast::Expr) -> bool {
        let param = name_of(expr).and_then(|name| self.type_param(name));
        param.is_some_and(|param| param.constant_ty(self.db).is_some())
    }

    /// Reads what a type parameter that is a constant of type `ty` stands for.
    fn constant(&mut self, expr: &ast::Expr, ty: Ty<'db>) -> Ty<'db> {
        let shown = ty.show(self.db);
        if let Some(param) = name_of(expr).and_then(|name| self.type_param(name))
            && let Some(found) = param.constant_ty(self.db)
        {
            if found == ty {
                return param;
            }
            let (name, found) = (param.show(self.db), found.show(self.db));
            let message = format!("this has to be a `{shown}`, and `{name}` is a `{found}`");
            return self.error(expr.range(), message);
        }
        let value = literal(expr).and_then(|value| self.literal(value, ty));
        match (value, ty) {
            (Some(value), Ty::Int(int)) if !int.contains(value) => {
                self.error(expr.range(), format!("{value} does not fit `{shown}`"))
            }
            (Some(value), _) => Ty::Const(Const::new(self.db, ty, value)),
            (None, _) => {
                let example = match ty {
                    Ty::Bool => "True".into(),
                    Ty::Enum(def) => match class(self.db, def).members.first() {
                        Some((member, _)) => format!("{shown}.{member}"),
                        None => shown.clone(),
                    },
                    _ => "3".into(),
                };
                let message = format!("this has to be a `{shown}`, as in `Literal[{example}]`");
                self.error(expr.range(), message)
            }
        }
    }

    /// The number of a literal, if it is a `ty`.
    fn literal(&self, value: &ast::Expr, ty: Ty<'db>) -> Option<i128> {
        match (value, ty) {
            (ast::Expr::BooleanLiteral(value), Ty::Bool) => Some(value.value.into()),
            (ast::Expr::Attribute(member), Ty::Enum(def)) => {
                let of = named(self.db, self.file, &member.value)?;
                let is_it = of.kind(self.db) == DefKind::Enum && of == def;
                let mut members = class(self.db, def).members.iter().filter(|_| is_it);
                let found = members.find(|(name, _)| *name == member.attr.id)?;
                Some(found.1)
            }
            (ast::Expr::UnaryOp(minus), Ty::Int(_)) if minus.op == ast::UnaryOp::USub => {
                Some(-literal_int(&minus.operand)?)
            }
            (value, Ty::Int(_)) => literal_int(value),
            _ => None,
        }
    }
}

/// What is in the brackets of a type.
pub(super) fn in_brackets(args: &ast::Expr) -> &[ast::Expr] {
    match args {
        ast::Expr::Tuple(args) => &args.elts,
        only => std::slice::from_ref(only),
    }
}

/// What is in the brackets of a `Literal[3]`.
fn literal(expr: &ast::Expr) -> Option<&ast::Expr> {
    let expr = expr.as_subscript_expr()?;
    (name_of(&expr.value) == Some("Literal")).then_some(&*expr.slice)
}
