//! Lowers what nodes remember.

use super::calls::{Call, PassedArg};
use super::*;
use crate::mir::Arg;

impl<'db> Lower<'db> {
    /// Passes the memory that `callee` keeps its own calls' in, if it has one.
    pub(super) fn pass_memory(
        &mut self,
        call: &mut Call<'_, 'db>,
        callee: Instance<'db>,
        span: Span,
    ) {
        if node::takes_memory(self.db, callee.def(self.db))
            && let Some(place) = self.slot(call, callee, None, span)
        {
            call.passed.push(PassedArg::direct(Arg::Address(place)));
        }
    }

    /// Finds room in this function's memory for what `callee` remembers in the
    /// parameter `param`, or in all of its calls.
    pub(super) fn slot(
        &mut self,
        call: &Call<'_, 'db>,
        callee: Instance<'db>,
        param: Option<usize>,
        span: Span,
    ) -> Option<Place> {
        let sig = signature(self.db, callee);
        let name = call.name;
        let pass = param.map(|param| &sig.params[param].name);
        // A constant or a default reports this where it is defined.
        let memory = match self.expanding.is_empty() {
            true => self.memory,
            false => Memory::Value,
        };
        let local = match (memory, pass) {
            (Memory::Param(local), _) => local,
            (Memory::Value, _) => {
                let message = format!("`{name}` remembers, so only a function can call it");
                self.error(span, message);
                return None;
            }
            (Memory::None, Some(pass)) => {
                let message =
                    format!("`{name}` remembers, so mark this function `@node` or pass `{pass}`");
                self.error(span, message);
                return None;
            }
            (Memory::None, None) => {
                let message = format!("`{name}` remembers, so mark this function `@node`");
                self.error(span, message);
                return None;
            }
            (Memory::Declared, _) => {
                let hint = pass.map_or(String::new(), |pass| format!("; pass `{pass}`"));
                let message = format!(
                    "this node has a parameter for what it remembers, which has no room for \
                     `{name}`{hint}"
                );
                self.error(span, message);
                return None;
            }
        };
        if !self.loops.is_empty() {
            let message = format!("each call of `{name}` in a loop would share one memory");
            self.error(span, message);
            return None;
        }
        if sig.lends.is_some() || sig.returns.borrows(self.db) {
            let hint = pass.map_or(String::new(), |pass| format!("; pass `{pass}`"));
            let message = format!("what `{name}` returns could borrow what it remembers{hint}");
            self.error(span, message);
            return None;
        }
        let extent = match param {
            Some(param) => Extent {
                size: self.size(&sig.params[param].ty),
                parts: 1,
            },
            None if node::is_endless(self.db, callee.def(self.db)) => {
                // It reports that itself.
                self.hid = true;
                return None;
            }
            None => {
                let extent = node::extent(self.db, callee);
                Extent {
                    parts: extent.parts + 1,
                    ..extent
                }
            }
        };
        let Some(offset) = self.extent.push(extent) else {
            self.error(span, "this function has too much to remember");
            return None;
        };
        self.slots.push(Slot {
            callee,
            param,
            offset,
            size: extent.size,
            span,
        });
        Some(Place::local(local).offset_by(offset))
    }

    /// Fills in the memory of `instance`, which starts at `base`.
    pub(super) fn fill_memory(&mut self, instance: Instance<'db>, base: u32) {
        let mut end = 0;
        for slot in &lower(self.db, instance).slots {
            self.zero_gap(base, end, slot.offset);
            end = slot.offset + slot.size.size;
            let Some(param) = slot.param else {
                self.fill_memory(slot.callee, base + slot.offset);
                continue;
            };
            let param = &signature(self.db, slot.callee).params[param];
            if let Some(default) = &param.default {
                self.file = slot.callee.def(self.db).file(self.db);
                self.generics = slot.callee.generic_bindings(self.db);
                let to = Place::local(0).offset_by(base + slot.offset);
                self.lower_into(default, &param.ty, &to);
            }
        }
        self.zero_gap(base, end, node::extent(self.db, instance).size.size);
    }

    fn zero_gap(&mut self, base: u32, from: u32, to: u32) {
        if from < to {
            let at = Place::local(0).offset_by(base + from);
            self.out.push(Stmt::Zero {
                at,
                size: to - from,
            });
        }
    }
}
