//! Checks what is in memory already: variables, their fields, and who can
//! change or move them.

use ruff_python_ast as ast;
use ruff_text_size::Ranged;

use super::index::READ;
use super::{Checker, Expr, ExprKind, Mode, Ty, VarId, VarKind, class};
use crate::db::{Def, DefKind, SourceFile, member, module, named, resolve};
use crate::syntax::{Span, name_of, signed_int};
use crate::types::{Instance, as_value, signature};

impl<'db> Checker<'db> {
    pub(super) fn var(&self, name: &str) -> Option<VarId> {
        self.vars
            .iter()
            .position(|var| var.name.as_deref() == Some(name))
    }

    /// A use of a variable, which is what is in it if it is known not to be
    /// `None`.
    pub(super) fn variable(&mut self, var: VarId, span: Span) -> Expr<'db> {
        let whole = self.whole_variable(var, span);
        if self.known.present.contains(&var) && matches!(whole.ty, Ty::Option(_)) {
            return self.inside(whole);
        }
        whole
    }

    /// A use of a variable as it is declared.
    pub(super) fn whole_variable(&mut self, var: VarId, span: Span) -> Expr<'db> {
        if let Some((_, value)) = self.captures.iter().find(|(id, _)| *id == var) {
            return Expr {
                span,
                ..value.clone()
            };
        }
        let ty = self.known_ty(self.vars[var].ty);
        match self.remembered(var) {
            _ if ty == Ty::Error => self.already_reported(span),
            Some(field) => self.memory_place(field, ty, span),
            None => Expr::new(ty, span, ExprKind::Var(var)),
        }
    }

    /// What is in an optional that is not `None`.
    pub(super) fn inside(&self, whole: Expr<'db>) -> Expr<'db> {
        let ty = whole.ty.payload(self.db);
        Expr::new(ty, whole.span, ExprKind::Inside(Box::new(whole)))
    }

    /// The module that `expr` is the name of.
    pub(super) fn module(&self, expr: &ast::Expr) -> Option<SourceFile> {
        let name = name_of(expr).filter(|name| self.var(name).is_none())?;
        module(self.db, self.file, name)
    }

    /// What `expr` is the name of, which can be a `module.name`.
    pub(super) fn named(&self, expr: &ast::Expr) -> Option<Def<'db>> {
        let first = match expr {
            ast::Expr::Attribute(e) => &e.value,
            expr => expr,
        };
        name_of(first).filter(|name| self.var(name).is_none())?;
        named(self.db, self.file, expr)
    }

    /// The enum that `expr` is the name of.
    pub(super) fn enum_named(&self, expr: &ast::Expr) -> Option<Def<'db>> {
        let def = self.named(expr)?;
        (def.kind(self.db) == DefKind::Enum).then_some(def)
    }

    /// Checks `base.name`.
    pub(super) fn attribute(&mut self, base: &ast::Expr, name: &str, span: Span) -> Expr<'db> {
        if let Some(def) = self.enum_named(base) {
            let members = &class(self.db, def).members;
            return match members.iter().find(|(member, _)| member == name) {
                Some((_, value)) => Expr::new(Ty::Enum(def), span, ExprKind::Int(*value)),
                None => self.no_attribute(Ty::Enum(def), name, span),
            };
        }
        if let Some(module) = self.module(base) {
            return match member(self.db, module, name.into()) {
                Some(def) => self.constant(def, span),
                None => self.not_in(module, name, span),
            };
        }
        let base = self.expr(base);
        self.field(base, name, span)
    }

    /// The field `name` of a value.
    pub(super) fn field(&mut self, base: Expr<'db>, name: &str, span: Span) -> Expr<'db> {
        let Ty::Class(of) = self.known_ty(base.ty) else {
            return self.no_attribute(base.ty, name, span);
        };
        let def = of.def(self.db);
        if def.kind(self.db) == DefKind::Signal {
            return self.no_attribute(base.ty, name, span);
        }
        let class = class(self.db, def);
        if class.field(name).is_none() && self.is_wrapper(base.ty) {
            let before = self.holes.len();
            let base = self.lift(base);
            let result = self.field(base, name, span);
            return self.applied(before, name, result);
        }
        let Some(field) = class.field(name) else {
            return self.no_attribute(base.ty, name, span);
        };
        self.check_private(def, name, span);
        match self.known_ty(of.field_ty(self.db, field)) {
            Ty::Error => self.already_reported(span),
            ty => Expr::new(ty, span, ExprKind::Field(Box::new(base), field)),
        }
    }

    /// Checks `base[index]`.
    pub(super) fn index(&mut self, base: &ast::Expr, index: &ast::Expr, span: Span) -> Expr<'db> {
        let base = self.expr(base);
        self.index_of(base, index, span)
    }

    fn index_of(&mut self, base: Expr<'db>, index: &ast::Expr, span: Span) -> Expr<'db> {
        let ty = self.known_ty(base.ty);
        if self.is_wrapper(ty) && !self.has_member(ty, READ) {
            let before = self.holes.len();
            let base = self.lift(base);
            let result = self.index_of(base, index, span);
            return self.applied(before, "[]", result);
        }
        let of = match ty {
            Ty::Tuple(of) => of,
            Ty::Error => return self.already_reported(span),
            ty => {
                if ty.has_methods(self.db) {
                    return self.index_class(base, index, span);
                }
                let ty = ty.show(self.db);
                return self.error(span, format!("a `{ty}` cannot be indexed"));
            }
        };
        let all = of.all(self.db);
        let Some(part) = literal_index(index, all.len()) else {
            let len = all.len();
            let message = format!("a tuple's index is a literal, and this one has {len} parts");
            return self.error(index.range(), message);
        };
        Expr::new(all[part], span, ExprKind::Field(Box::new(base), part))
    }

    pub(super) fn no_attribute(&mut self, ty: Ty<'db>, name: &str, span: Span) -> Expr<'db> {
        let shown = ty.show(self.db);
        match ty {
            Ty::Error => self.already_reported(span),
            Ty::Option(_) => {
                let message = format!("this is a `{shown}`; check that it is not `None` first");
                self.error(span, message)
            }
            _ => self.error(span, format!("`{shown}` has no `{name}`")),
        }
    }

    /// Reports the use of a name that starts with `_` outside the module that
    /// has its class.
    pub(super) fn check_private(&mut self, class: Def<'db>, name: &str, span: Span) {
        let file = class.file(self.db);
        if name.starts_with('_') && !name.ends_with("__") && file != self.file {
            let (class, module) = (class.name(self.db), file.name(self.db));
            self.error(span, format!("`{class}.{name}` is private to `{module}`"));
        }
    }

    /// Uses `e` as a value of its own: copies it, or moves it, if it is in
    /// something else.
    pub(super) fn take(&mut self, e: Expr<'db>) -> Expr<'db> {
        let in_memory = matches!(e.kind, ExprKind::Field(..) | ExprKind::Inside(_));
        let is_place = e.is_place(self.db);
        if e.ty.is_scalar() || !(in_memory || is_place) {
            return e;
        }
        let (ty, span) = (e.ty, e.span);
        // Nothing else can use a part of what has no name.
        if !is_place || ty.is_copy(self.db) {
            return Expr::new(ty, span, ExprKind::Copy(Box::new(e)));
        }
        let owned = match e.root().kind {
            ExprKind::Var(var) => matches!(
                self.vars[var].kind,
                VarKind::Local | VarKind::Param(Mode::Own)
            ),
            _ => false,
        };
        if !owned {
            return self.error(
                span,
                "cannot move out of a borrow; write `copy(..)` for a value of its own",
            );
        }
        if has_field(&e) {
            let message = "cannot move a part out; move the whole value, or write `copy(..)`";
            return self.error(span, message);
        }
        Expr::new(ty, span, ExprKind::Move(Box::new(e)))
    }

    /// Says why a place cannot be changed, if it cannot.
    pub(super) fn refusal(&self, place: &Expr<'db>) -> Option<String> {
        let var = match place.root().kind {
            ExprKind::Var(var) => var,
            ExprKind::Call(callee, _) if place.is_place(self.db) => {
                let callee = callee.def(self.db);
                return (signature(self.db, callee).lends == Some(Mode::Read)).then(|| {
                    let name = callee.called(self.db);
                    format!("`{name}` returns a `ref`, which is read-only")
                });
            }
            _ => return Some("this cannot be assigned".into()),
        };
        if self.is_inside(var) {
            return Some("what is in a wrapper is read-only".into());
        }
        let name = self.vars[var].name.as_deref().unwrap_or("this");
        if self.known.copied.contains(&var) {
            if let VarKind::Param(_) = self.vars[var].kind {
                let ty = match name {
                    "self" if self.is_method => "Self".into(),
                    _ => self.vars[var].ty.payload(self.db).show(self.db),
                };
                return Some(format!(
                    "`{name}` is a copy, so this would not change what the caller has; \
                     declare it `mut[{ty}]`, or change a `copy({name})`"
                ));
            }
            return Some(format!(
                "`{name}` is a copy that a `case` or a `for` made, so this would not change the original; \
                 change a `copy({name})`"
            ));
        }
        match self.vars[var].kind {
            VarKind::Param(Mode::Read) => {}
            VarKind::Element => {
                let message = "is a read-only borrow of an element; change it by its index";
                return Some(format!("`{name}` {message}"));
            }
            VarKind::Borrow(Mode::Read) => {
                return Some(format!(
                    "`{name}` is a read-only borrow; make it with `borrow_mut` to change it"
                ));
            }
            _ => return None,
        }
        if self.is_method && name == "self" {
            return Some("`self` is a read-only borrow; declare it `self: mut[Self]`".into());
        }
        let ty = self.vars[var].ty.show(self.db);
        Some(format!(
            "`{name}` is a read-only borrow; declare it `mut[{ty}]`"
        ))
    }

    /// Finds the type parameter or the constant `name`, or says why there is no
    /// value of that name.
    pub(super) fn global(&mut self, name: &str, span: Span) -> Expr<'db> {
        let mut scope = self.scope.iter();
        if let Some(param) = scope.find(|ty| ty.show(self.db) == name) {
            return match param.constant_ty(self.db) {
                Some(ty) => Expr::new(ty, span, ExprKind::Const(*param)),
                None => self.error(span, format!("`{name}` is a type, not a value")),
            };
        }
        let Some(def) = resolve(self.db, self.file, name.into()) else {
            let message = match module(self.db, self.file, name) {
                Some(_) => format!("`{name}` is a module; name what is in it, as in `{name}.x`"),
                None if Ty::number(name).is_some() => format!("`{name}` is a type, not a value"),
                None => format!("nothing is named `{name}`"),
            };
            return self.error(span, message);
        };
        self.constant(def, span)
    }

    /// Reports that a module does not have this name.
    pub(super) fn not_in(&mut self, module: SourceFile, name: &str, span: Span) -> Expr<'db> {
        let module = module.name(self.db);
        self.error(span, format!("`{module}` has no `{name}`"))
    }

    /// The value of a constant, or an error if this is none.
    fn constant(&mut self, def: Def<'db>, span: Span) -> Expr<'db> {
        let name = def.name(self.db);
        match def.kind(self.db) {
            DefKind::Const => match &super::constant(self.db, def).found {
                // An error about it is about where it is used.
                Some(value) => Expr {
                    span,
                    ..value.clone()
                },
                None => self.already_reported(span),
            },
            DefKind::Function | DefKind::Method => {
                if let Err(message) = as_value(self.db, def) {
                    return self.error(span, message);
                }
                let types = self.type_args(def, &[], None);
                let of = Instance::new(self.db, def, types);
                Expr::new(Ty::Class(of), span, ExprKind::Make(Vec::new()))
            }
            DefKind::Signal => {
                let message = format!("a signal is no value; `start({name}, ..)` makes one");
                self.error(span, message)
            }
            DefKind::Alias | DefKind::Class | DefKind::Enum | DefKind::Protocol => {
                self.error(span, format!("`{name}` is a type, not a value"))
            }
            DefKind::Impl => self.error(span, format!("`{name}` only holds methods")),
            DefKind::Export => self.error(span, format!("`{name}` is a decorator, not a value")),
        }
    }
}

/// The index that `e` is, in something of this length. A negative one counts from
/// the end.
fn literal_index(e: &ast::Expr, len: usize) -> Option<usize> {
    let index = match signed_int(e)? {
        back @ ..0 => len as i128 + back,
        index => index,
    };
    usize::try_from(index).ok().filter(|index| *index < len)
}

/// Whether a place is only a part of its variable.
fn has_field(place: &Expr<'_>) -> bool {
    match &place.kind {
        ExprKind::Field(..) => true,
        ExprKind::Inside(whole) => has_field(whole),
        _ => false,
    }
}
