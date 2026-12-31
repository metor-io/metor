//! Finds what each type parameter is in a call.

use ruff_python_ast as ast;

use super::{Checker, Expr, Ty};
use crate::db::Def;
use crate::syntax::Span;
use crate::types::{CanBe, Instance, Mode, signature, type_params};

impl<'db> Checker<'db> {
    /// What a call has for each type parameter of `def`, of which the first are
    /// `known`. One is not known yet where the call does not say, or says `_`.
    pub(super) fn type_args(
        &mut self,
        def: Def<'db>,
        known: &[Ty<'db>],
        written: Option<&ast::Expr>,
    ) -> Vec<Ty<'db>> {
        let params = &type_params(self.db, def)[known.len()..];
        let mut types = known.to_vec();
        let args = match written {
            None => vec![None; params.len()],
            Some(written) => {
                let args = self.read(|reader| reader.type_args(def, known.len(), written));
                args.unwrap_or_else(|| vec![Some(Ty::Error); params.len()])
            }
        };
        for (arg, param) in args.into_iter().zip(params) {
            types.push(match (arg, param.constant_ty(self.db)) {
                (Some(arg), _) => arg,
                (None, Some(_)) => self.unknown(CanBe::Const),
                (None, None) => self.unknown(CanBe::Any),
            });
        }
        types
    }

    /// Finds what the `Fn[..]` that each type parameter of `def` needs says of the types of
    /// a call, now that its arguments are known. What does not fit is reported later.
    pub(super) fn connect(&mut self, def: Def<'db>, types: &[Ty<'db>], span: Span) {
        for (param, ty) in type_params(self.db, def).iter().zip(types) {
            let Ty::Param { of, .. } = param else {
                continue;
            };
            let needs = of.bound(self.db).needs().into_iter();
            for wanted in needs.flat_map(|needs| &needs.protocols) {
                let wanted = wanted.replace(self.db, types);
                let Some((params, returns)) = wanted.as_call(self.db) else {
                    continue;
                };
                let ty = self.known_ty(*ty);
                let found: Vec<_> = match ty.function(self.db) {
                    Some(function) => {
                        let sig = signature(self.db, function.def(self.db));
                        let all = sig.params.iter().map(|param| param.ty);
                        let all = all.chain([sig.returns]);
                        all.map(|ty| ty.replace(self.db, function.types(self.db)))
                            .collect()
                    }
                    None => match ty.as_function(self.db, params.len()) {
                        Some(found) => found.types(self.db).to_vec(),
                        None => continue,
                    },
                };
                if found.len() != params.len() + 1 {
                    continue;
                }
                for (wanted, found) in params.iter().chain([&returns]).zip(found) {
                    self.unify(*wanted, found, span);
                }
            }
        }
    }

    /// Finds the types that a call has for the type parameters of what it calls,
    /// now that all is checked, and whether those will do.
    pub(super) fn settle_callee(
        &mut self,
        callee: Instance<'db>,
        args: &[(usize, Expr<'db>)],
        span: Span,
    ) -> Instance<'db> {
        let def = callee.def(self.db);
        // An `__init__` has no argument for its `self`.
        let params = signature(self.db, def).params.iter();
        let params = params.filter(|param| param.mode != Mode::Init);
        self.settle_instance(callee, args, params.count(), span)
    }

    /// The same for a class or a function that needs this many arguments.
    pub(super) fn settle_instance(
        &mut self,
        of: Instance<'db>,
        args: &[(usize, Expr<'db>)],
        needed: usize,
        span: Span,
    ) -> Instance<'db> {
        if of.types(self.db).is_empty() {
            return of;
        }
        let def = of.def(self.db);
        // An argument that is wrong or missing could have said it.
        let has_all = args.len() == needed && args.iter().all(|(_, e)| e.ty != Ty::Error);
        // The class of what a method is called on is checked where it is made.
        let given = match def.method(self.db) {
            Some((class, name)) if name != "__init__" && signature(self.db, def).has_self => {
                type_params(self.db, class).len()
            }
            _ => 0,
        };
        let params = type_params(self.db, def).iter();
        let mut types = Vec::with_capacity(params.len());
        for (i, (param, ty)) in params.zip(of.types(self.db)).enumerate() {
            if let Ty::Unknown {
                id,
                can_be: CanBe::Any | CanBe::Const,
            } = self.known_ty(*ty)
            {
                if has_all {
                    let (param, name) = (param.show(self.db), def.called(self.db));
                    let mut message = format!("nothing here says what `{param}` is in `{name}`");
                    // Not if the function is a value.
                    if needed > 0 || !of.is_function(self.db) {
                        message += &format!("; write it, as in `{name}[..](..)`");
                    }
                    self.error(span, message);
                }
                // Nothing else that depends on it is reported.
                self.unknowns[id] = Some((Ty::Error, span));
            }
            let ty = self.settled(*ty);
            if ty == Ty::Error {
                self.broken = true;
            } else if i >= given
                && let Some(reason) = param.unfit(self.db, ty, &types)
            {
                let name = def.called(self.db);
                self.error(span, format!("`{name}` {reason}"));
            }
            types.push(ty);
        }
        Instance::new(self.db, def, types)
    }
}
