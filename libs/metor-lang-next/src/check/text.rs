//! Checks text. The prelude has the types for it, and most of what they do. What is
//! here is only what source writes in a way of its own.

use ruff_python_ast as ast;

use super::call::method;
use super::{Checker, Expr, ExprKind, Ty};
use crate::db::{Def, line, prelude};
use crate::syntax::Span;
use crate::tree::Stmt;
use crate::types::{Instance, Int, Slice, init};

const STR: &str = "str";
const FIXED: &str = "FixedStr";

impl<'db> Checker<'db> {
    /// The class of the prelude that is called `name`, if that is what a `ty` is.
    fn library_class(&self, ty: Ty<'db>, name: &str) -> Option<Instance<'db>> {
        match ty {
            Ty::Class(of) => (Some(of.def(self.db)) == prelude(self.db, name)).then_some(of),
            _ => None,
        }
    }

    /// Whether it is a `str` or a `FixedStr`.
    pub(super) fn is_text(&self, ty: Ty<'db>) -> bool {
        self.library_class(ty, STR).is_some() || self.is_stored_text(ty)
    }

    pub(super) fn is_text_class(&self, class: Def<'db>) -> bool {
        [STR, FIXED]
            .map(|name| prelude(self.db, name))
            .contains(&Some(class))
    }

    /// Whether it is a `FixedStr`.
    pub(super) fn is_stored_text(&self, ty: Ty<'db>) -> bool {
        self.library_class(self.known_ty(ty), FIXED).is_some()
    }

    /// The class that it is, if it is a `FixedStr`, perhaps in an optional.
    pub(super) fn stored_text(&self, ty: Ty<'db>) -> Option<Instance<'db>> {
        self.library_class(self.known_ty(ty).payload(self.db), FIXED)
    }

    /// Checks text in quotes, which is a `str` unless a `FixedStr` is wanted.
    pub(super) fn text(
        &mut self,
        e: &ast::ExprStringLiteral,
        wanted: Option<Ty<'db>>,
    ) -> Expr<'db> {
        let (text, span) = (e.value.to_str(), e.range);
        let value = self.text_of(text, span);
        let Some(of) = wanted.and_then(|ty| self.stored_text(ty)) else {
            return value;
        };
        let error = self.no_room(of, text.len(), span);
        error.unwrap_or_else(|| self.store_text(of, value))
    }

    /// A `str` of this text.
    pub(super) fn text_of(&self, text: &str, span: Span) -> Expr<'db> {
        let bytes = Ty::Slice(Slice::new(self.db, Ty::Int(Int::U8)));
        let bytes = Expr::new(bytes, span, ExprKind::Bytes(text.as_bytes().to_vec()));
        Expr::new(self.text_ty(), span, ExprKind::Make(vec![(0, bytes)]))
    }

    /// The type `str`.
    pub(super) fn text_ty(&self) -> Ty<'db> {
        let class = prelude(self.db, STR).expect("the prelude has it");
        Instance::new(self.db, class, Vec::new()).ty(self.db)
    }

    /// The `Location` of `span`.
    pub(super) fn location(&self, span: Span) -> Expr<'db> {
        let class = prelude(self.db, "Location").expect("the prelude has it");
        let ty = Instance::new(self.db, class, Vec::new()).ty(self.db);
        let line = line(self.db, self.file, span.start().into());
        let line = Expr::new(Ty::Int(Int::U32), span, ExprKind::Int(line.into()));
        let file = self.text_of(self.file.name(self.db), span);
        Expr::new(ty, span, ExprKind::Make(vec![(0, file), (1, line)]))
    }

    /// Makes a `FixedStr` of a `str`.
    pub(super) fn store_text(&self, of: Instance<'db>, text: Expr<'db>) -> Expr<'db> {
        let init = init(self.db, of.def(self.db)).expect("it has one");
        let init = Instance::new(self.db, init, of.types(self.db).to_vec());
        let span = text.span;
        Expr::new(of.ty(self.db), span, ExprKind::Call(init, vec![(1, text)]))
    }

    /// Reports it if a `FixedStr` has no room for text of this length.
    pub(super) fn no_room(
        &mut self,
        of: Instance<'db>,
        len: usize,
        span: Span,
    ) -> Option<Expr<'db>> {
        let Ty::Const(room) = of.types(self.db)[0] else {
            return None;
        };
        let room = room.value(self.db);
        (room < len as i128).then(|| {
            let message = format!("this has {len} bytes, and there is room for {room}");
            self.error(span, message)
        })
    }

    /// Whether a `from` can be used as a `to` because it stores text that a `str` views.
    pub(super) fn has_view(&self, to: Ty<'db>, from: Ty<'db>) -> bool {
        self.library_class(to, STR).is_some() && self.is_stored_text(from)
    }

    /// Views the text in a `FixedStr` as a `str`. Leaves all else as it is.
    pub(super) fn as_str(&mut self, text: Expr<'db>) -> Expr<'db> {
        let Some(of) = self.library_class(self.known_ty(text.ty), FIXED) else {
            return text;
        };
        let span = text.span;
        self.operate(self.text_method(of, "as_str"), [(0, text)], span)
    }

    /// Checks `to += more`, where `to` is a `FixedStr`. That adds to it where it is.
    pub(super) fn add_text(&mut self, to: Expr<'db>, more: Expr<'db>, span: Span) -> Stmt<'db> {
        let of = self.library_class(self.known_ty(to.ty), FIXED);
        let append = self.text_method(of.expect("the caller looked"), "append");
        Stmt::Eval(self.operate(append, [(0, to), (1, more)], span))
    }

    pub(super) fn text_method(&self, of: Instance<'db>, name: &str) -> Instance<'db> {
        let method = method(self.db, of.def(self.db), name).expect("the prelude has it");
        Instance::new(self.db, method, of.types(self.db).to_vec())
    }
}
