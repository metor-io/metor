//! What `adcs.omega_b` means, answered from the component tree.
//!
//! An expression's names are looked up in a snapshot of the db's visible
//! components, taken before compiling, not in the db itself. A compile can then
//! run on any thread without holding the db's state lock, and every name in one
//! compile resolves against the same tree, so a component that appears in the
//! middle of one cannot make two halves of an expression disagree.

use std::collections::BTreeMap;

use metor_db::DB;
use metor_proto::types::ComponentId;

use crate::dynamic::language::Ty;

/// The component tree as it stood when a compile began.
#[derive(PartialEq)]
pub struct DbResolver {
    components: BTreeMap<String, (ComponentId, Ty)>,
}

impl DbResolver {
    pub fn snapshot(db: &DB) -> Self {
        let components = db.with_state(|state| {
            state
                .component_metadata_iter()
                .filter(|(_, meta)| !meta.is_hidden())
                .filter_map(|(id, meta)| {
                    let schema = &state.get_component(*id)?.schema;
                    let ty = Ty::of_component(schema.prim_type, &schema.dim)?;
                    Some((meta.name.clone(), (*id, ty)))
                })
                .collect()
        });
        DbResolver { components }
    }

    /// The component at a full dotted path. Its id is the one it was
    /// registered with: a producer picks its own ids, so hashing the name again
    /// can give another, and the component then looks as if it never published.
    pub fn component(&self, path: &str) -> Option<(ComponentId, &Ty)> {
        self.components.get(path).map(|(id, ty)| (*id, ty))
    }

    /// Every full path that ends in `name`.
    pub fn suffix(&self, name: &str) -> Vec<String> {
        let tail = format!(".{name}");
        self.components
            .keys()
            .filter(|path| path.ends_with(&tail) || *path == name)
            .cloned()
            .collect()
    }

    /// Every component that an expression can read, by its full path.
    pub fn components(&self) -> impl Iterator<Item = (&str, &Ty)> {
        self.components
            .iter()
            .map(|(path, (_, ty))| (path.as_str(), ty))
    }
}

#[cfg(test)]
impl DbResolver {
    pub(crate) fn of(components: &[(&str, Ty)]) -> Self {
        let components = components.iter().map(|(path, ty)| {
            let id = ComponentId::new(path);
            (path.to_string(), (id, ty.clone()))
        });
        DbResolver {
            components: components.collect(),
        }
    }
}
