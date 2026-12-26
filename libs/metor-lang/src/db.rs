//! The Salsa inputs, and the definitions tracked from them.

use std::collections::HashSet;

use salsa::{Database, SalsaValue};

use crate::library::Library;
use crate::syntax::{self, Error, Head, Import, Span, Stmt};
use crate::types::Ty;

/// One module's source.
#[salsa::input(debug)]
pub struct SourceFile {
    /// The module's name, as in `from name import x`.
    #[returns(deref)]
    pub name: String,
    #[returns(deref)]
    pub text: String,
}

/// Every module an import can name.
#[salsa::input(singleton)]
pub struct Project {
    #[returns(deref)]
    pub files: Vec<SourceFile>,
    /// What every module sees without importing it.
    #[returns(copy)]
    pub prelude: SourceFile,
    /// What `@extern` can name.
    #[returns(deref)]
    pub libraries: Vec<Library>,
}

/// A top-level definition, identified by its file and name.
///
/// Each tracked field invalidates its own readers, so editing a body reruns
/// nothing that only read the head, and moving a definition reruns only what
/// reports positions.
#[salsa::tracked(debug)]
pub struct Def<'db> {
    #[returns(copy)]
    pub file: SourceFile,
    #[returns(deref)]
    pub name: String,
    #[tracked]
    #[returns(copy)]
    pub start: u32,
    /// Where errors about the whole definition go.
    #[tracked]
    #[returns(copy)]
    pub name_span: Span,
    #[tracked]
    #[returns(deref)]
    pub doc: String,
    #[tracked]
    pub head: Head,
    #[tracked]
    #[returns(deref)]
    pub body: Vec<Stmt>,
    #[tracked]
    #[returns(deref)]
    pub syntax_errors: Vec<Error>,
}

/// A function, with something for each of its type parameters.
#[salsa::interned(debug)]
pub struct Instance<'db> {
    #[returns(copy)]
    pub def: Def<'db>,
    /// Empty if the function is not generic.
    #[returns(deref)]
    pub args: Vec<GenericArg<'db>>,
}

/// What a type parameter stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub enum GenericArg<'db> {
    Type(Ty<'db>),
    Size(u32),
}

impl<'db> Instance<'db> {
    /// A function that is not generic.
    pub fn plain(db: &'db dyn Database, def: Def<'db>) -> Self {
        Instance::new(db, def, Vec::new())
    }

    /// What each type parameter is, by name.
    pub fn names(self, db: &'db dyn Database) -> Vec<(String, GenericArg<'db>)> {
        let Head::Function(head) = self.def(db).head(db) else {
            return Vec::new();
        };
        let names = head.generics.iter().map(|param| param.name.clone());
        names.zip(self.args(db).iter().cloned()).collect()
    }

    /// Names it, as in `inverse[T=f64, N=6]`.
    pub fn display(self, db: &'db dyn Database) -> String {
        let args = self.names(db).into_iter().map(|(name, arg)| match arg {
            GenericArg::Type(ty) => format!("{name}={}", ty.display(db)),
            GenericArg::Size(size) => format!("{name}={size}"),
        });
        let args: Vec<_> = args.collect();
        format!("{}[{}]", self.def(db).name(db), args.join(", "))
    }
}

/// The top level of a file.
#[derive(Debug, PartialEq, SalsaValue)]
pub struct Items<'db> {
    pub defs: Vec<Def<'db>>,
    pub imports: Vec<Import>,
    /// Positions are absolute.
    pub errors: Vec<Error>,
}

#[salsa::tracked]
pub fn items<'db>(db: &'db dyn Database, file: SourceFile) -> Items<'db> {
    let parsed = syntax::parse(file.text(db));
    let mut errors = parsed.errors;
    let mut defs: Vec<Def<'db>> = Vec::new();
    let mut names = HashSet::new();
    for d in parsed.definitions {
        if !names.insert(d.name.clone()) {
            errors.push(Error {
                span: Span {
                    start: d.start,
                    end: d.start,
                },
                message: format!("`{}` is defined twice", d.name),
            });
            continue;
        }
        defs.push(Def::new(
            db,
            file,
            d.name,
            d.start,
            d.name_span,
            d.doc,
            d.head,
            d.body,
            d.errors,
        ));
    }
    Items {
        defs,
        imports: parsed.imports,
        errors,
    }
}

/// A file's definitions, without the positions that `items` also holds.
#[salsa::tracked]
pub fn defs<'db>(db: &'db dyn Database, file: SourceFile) -> Vec<Def<'db>> {
    items(db, file).defs.clone()
}

/// Modules whose names the compiler already knows.
fn is_known_module(module: &str) -> bool {
    matches!(module, "dataclasses" | "enum" | "typing")
}

/// Finds the definition `name` refers to in `file`, following imports, or else
/// in the prelude.
#[salsa::tracked(returns(copy))]
pub fn resolve<'db>(db: &'db dyn Database, file: SourceFile, name: String) -> Option<Def<'db>> {
    let prelude = Project::get(db).prelude(db);
    let known = items(db, file);
    if !name.starts_with('_')
        && !known.defs.iter().any(|def| def.name(db) == name)
        && !known.imports.iter().any(|import| import.local == name)
    {
        let mut defs = defs(db, prelude).iter();
        return defs.find(|def| def.name(db) == name).copied();
    }
    let (mut file, mut name) = (file, name);
    // An import can name another import. A chain longer than the project has
    // files goes in a circle.
    for _ in 0..=Project::get(db).files(db).len() {
        let items = items(db, file);
        if let Some(def) = items.defs.iter().find(|def| def.name(db) == name) {
            return Some(*def);
        }
        let import = items.imports.iter().find(|import| import.local == name)?;
        file = find_file(db, &import.module)?;
        name = import.name.clone();
    }
    None
}

fn find_file(db: &dyn Database, module: &str) -> Option<SourceFile> {
    let files = Project::get(db).files(db);
    files.iter().copied().find(|file| file.name(db) == module)
}

/// Errors in a file's imports. Positions are absolute.
#[salsa::tracked]
pub fn import_errors(db: &dyn Database, file: SourceFile) -> Vec<Error> {
    let imports = items(db, file).imports.iter();
    let unknown = imports.filter(|import| !is_known_module(&import.module));
    unknown
        .filter_map(|import| {
            let message = if find_file(db, &import.module).is_none() {
                format!("no module is named `{}`", import.module)
            } else if resolve(db, file, import.local.clone()).is_none() {
                format!("`{}` has no `{}`", import.module, import.name)
            } else {
                return None;
            };
            Some(Error {
                span: import.span,
                message,
            })
        })
        .collect()
}
