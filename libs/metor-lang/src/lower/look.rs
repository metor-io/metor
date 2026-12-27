//! Notes what is known at one place in a function, for an editor.

use std::cell::RefCell;

use super::*;
use crate::complete::MARKER;

/// What is known at a place.
#[derive(Clone, Debug, Default)]
pub(crate) struct Look<'db> {
    /// The variables that have a value there, with their types.
    pub scope: Vec<(String, String)>,
    /// What a system calls its context, and the name of its state.
    pub ctx: Option<String>,
    pub state: Option<String>,
    /// The type of the expression that was asked about.
    pub of: Option<Ty<'db>>,
}

/// What to note, and where.
pub(super) struct Watch<'db> {
    /// Relative to the definition.
    at: u32,
    of: Option<syntax::Expr>,
    seen: RefCell<Look<'db>>,
}

/// Lowers `def` only to see what is known where [`MARKER`] is, which is at `at`, and the type
/// of `of` there.
pub(crate) fn look<'db>(
    db: &'db dyn Database,
    def: Def<'db>,
    at: u32,
    of: Option<syntax::Expr>,
) -> Look<'db> {
    let has_code = matches!(def.head(db), Head::Function(head) if !head.is_declaration());
    // A generic function is much the same for each type.
    let Some(instance) = checked_as(db, def).first().filter(|_| has_code) else {
        return Look::default();
    };
    let returns = signature(db, *instance).returns.clone();
    let mut lower = Lower::new(db, def.file(db), returns);
    let watch = Rc::new(Watch {
        at,
        of,
        seen: RefCell::default(),
    });
    lower.watch = Some(watch.clone());
    function(lower, *instance);
    watch.seen.take()
}

impl<'db> Lower<'db> {
    /// Notes what is known before the statement at `span`, if the place is in it. The innermost
    /// comes last.
    pub(super) fn watch_stmt(&mut self, span: Span) {
        if let Some(watch) = &self.watch
            && (span.start..=span.end).contains(&watch.at)
        {
            self.note();
        }
    }

    /// Notes what is known where the marker is itself, which can be more than its statement
    /// knows, as in `x is not None and x.y`.
    pub(super) fn watch_name(&mut self, name: &str) {
        if name == MARKER && self.watch.is_some() {
            self.note();
        }
    }

    fn note(&mut self) {
        // Typing `of` must not note anything itself.
        let Some(watch) = self.watch.take() else {
            return;
        };
        // What it was before could have been checked for `None` since.
        self.probed.clear();
        let of = watch.of.as_ref().map(|of| self.probe(of));
        self.probed.clear();
        let vars = self.vars.iter().enumerate();
        let known = vars.filter(|(ix, _)| {
            let flow = &self.flow;
            !flow.reachable || flow.assigned.contains(ix)
        });
        let scope = known.map(|(ix, var)| {
            let present = self.flow.present.contains(&ix);
            let ty = if present { payload(&var.ty) } else { &var.ty };
            (var.name.clone(), ty.display(self.db))
        });
        let ctx = self.ctx.as_ref();
        let state = ctx.and_then(|ctx| ctx.state);
        *watch.seen.borrow_mut() = Look {
            scope: scope.collect(),
            ctx: ctx.map(|ctx| ctx.name.clone()),
            state: state.map(|(_, def)| def.name(self.db).to_string()),
            of,
        };
        self.watch = Some(watch);
    }
}
