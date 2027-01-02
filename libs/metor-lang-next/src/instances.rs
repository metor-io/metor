//! Follows the calls of generic functions, to find what is wrong only with some of
//! the types that they are called with.

use std::collections::HashSet;

use salsa::Database;

use crate::db::{Def, export};
use crate::host::{self, Runs};
use crate::link::STACK_SIZE;
use crate::lower::{lower, lower_defaults};
use crate::mir::calls;
use crate::syntax::{Error, Span};
use crate::types::{Instance, grows};
use crate::wasm::{frame_size, largest_frame};

/// Whether a generic function calls itself with a type that has its own in it, as
/// in `f((x, x))`. There would be no end to its instances.
#[salsa::tracked(returns(copy))]
pub fn function_grows<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    grows(db, def, |caller| {
        let function = lower(db, Instance::generic(db, caller)).as_ref();
        let calls = function.map_or_else(Vec::new, |function| calls(&function.body));
        calls.into_iter().map(|(callee, _)| callee).collect()
    })
}

/// The most types that the name of an instance can have in it.
const MAX_NODES: usize = 200;

/// Finds which of a function and the instances that it needs have too much on the
/// stack.
pub(crate) fn stack_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut seen = HashSet::new();
    let instance = Instance::new(db, def, Vec::new());
    let body = lower(db, instance).as_ref();
    let mut waiting: Vec<_> = body
        .map(|body| (instance.show(db), body, None))
        .into_iter()
        .collect();
    if export(db, def).is_some() {
        waiting.extend(host::entries(db, def).into_iter().filter_map(|entry| {
            let Runs::Defaults(of) = entry.runs else {
                return None;
            };
            let function = lower_defaults(db, of).as_ref()?;
            Some((entry.name, function, Some(def.name_span(db))))
        }));
    }
    while let Some((name, function, called_at)) = waiting.pop() {
        let size = frame_size(function);
        if size > largest_frame(STACK_SIZE) {
            let message = format!(
                "`{name}` needs {} KiB of stack for its values, and WebAssembly has {}",
                size.div_ceil(1024),
                STACK_SIZE / 1024
            );
            let at: Span = called_at.unwrap_or_else(|| def.name_span(db));
            errors.push(Error::new(at, message));
        }
        for (callee, span) in calls(&function.body) {
            let is_generic = !callee.types(db).is_empty();
            // A protocol's method can lead back to where it is called from.
            if is_generic && callee.node_count(db) > MAX_NODES {
                let at = called_at.unwrap_or(span);
                errors.push(Error::new(at, "this needs ever larger types"));
                return errors;
            }
            if is_generic && !function_grows(db, callee.def(db)) && seen.insert(callee) {
                let function = lower(db, callee).as_ref();
                let at = Some(called_at.unwrap_or(span));
                waiting.extend(function.map(|function| (callee.show(db), function, at)));
            }
        }
    }
    errors
}
