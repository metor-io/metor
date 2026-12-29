//! The Salsa inputs, and the definitions tracked from them.

use std::collections::HashSet;

use salsa::{Database, SalsaValue};

use crate::library::Library;
use crate::node::is_node_decorator;
use crate::syntax::{self, Arg, Decorator, Error, ExprKind, Head, Import, Span, Stmt, TypeParam};
use crate::types::{Dim, Ty};

/// One module's source.
#[salsa::input(debug)]
pub(crate) struct SourceFile {
    /// The module's name, as in `from name import x`.
    #[returns(deref)]
    pub(crate) name: String,
    #[returns(deref)]
    pub(crate) text: String,
}

/// Every module an import can name.
#[salsa::input(singleton)]
pub(crate) struct Project {
    #[returns(deref)]
    pub(crate) files: Vec<SourceFile>,
    /// What every module sees without importing it.
    #[returns(copy)]
    pub(crate) prelude: SourceFile,
    /// What `@extern` can name.
    #[returns(deref)]
    pub(crate) libraries: Vec<Library>,
}

/// A top-level definition, identified by its file and name.
///
/// Each tracked field invalidates its own readers, so editing a body reruns
/// nothing that only read the head, and moving a definition reruns only what
/// reports positions.
#[salsa::tracked(debug)]
pub(crate) struct Def<'db> {
    #[returns(copy)]
    pub(crate) file: SourceFile,
    #[returns(deref)]
    pub(crate) name: String,
    #[tracked]
    #[returns(copy)]
    pub(crate) start: u32,
    /// Where errors about the whole definition go.
    #[tracked]
    #[returns(copy)]
    pub(crate) name_span: Span,
    #[tracked]
    #[returns(deref)]
    pub(crate) doc: String,
    #[tracked]
    pub(crate) head: Head,
    #[tracked]
    #[returns(deref)]
    pub(crate) body: Vec<Stmt>,
    #[tracked]
    #[returns(deref)]
    pub(crate) syntax_errors: Vec<Error>,
}

/// A function or class, with something for each of its type parameters.
#[salsa::interned(debug)]
pub(crate) struct Instance<'db> {
    #[returns(copy)]
    pub(crate) def: Def<'db>,
    /// Empty if it is not generic.
    #[returns(deref)]
    pub(crate) args: Vec<GenericArg<'db>>,
}

/// What a type parameter stands for.
#[derive(Clone, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum GenericArg<'db> {
    Type(Ty<'db>),
    Size(Dim),
}

impl<'db> Instance<'db> {
    /// A definition that is not generic.
    pub(crate) fn plain(db: &'db dyn Database, def: Def<'db>) -> Self {
        Instance::new(db, def, Vec::new())
    }

    /// Pairs each generic parameter name with its concrete argument.
    pub(crate) fn generic_bindings(self, db: &'db dyn Database) -> Vec<(String, GenericArg<'db>)> {
        generics(self.def(db).head(db))
            .iter()
            .map(|param| param.name.clone())
            .zip(self.args(db).iter().cloned())
            .collect()
    }

    /// Formats the instantiated definition name, e.g. `inverse[T=f64, N=6]`
    /// (or just `inverse` when non-generic).
    pub(crate) fn display(self, db: &'db dyn Database) -> String {
        let name = self.def(db).name(db);
        let bindings = self.generic_bindings(db);
        if bindings.is_empty() {
            return name.into();
        }
        let args: Vec<_> = bindings
            .into_iter()
            .map(|(param, arg)| match arg {
                GenericArg::Type(ty) => format!("{param}={}", ty.display(db)),
                GenericArg::Size(Dim::Known(size)) => format!("{param}={size}"),
                GenericArg::Size(Dim::Param(sym)) => format!("{param}={sym}"),
            })
            .collect();
        format!("{name}[{}]", args.join(", "))
    }
}

/// The type parameters of a function or class.
pub(crate) fn generics(head: &Head) -> &[TypeParam] {
    match head {
        Head::Function(head) => &head.generics,
        Head::Class(head) => &head.generics,
        _ => &[],
    }
}

/// The top level of a file.
#[derive(Debug, PartialEq, SalsaValue)]
pub(crate) struct Items<'db> {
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
                    start: d.start + d.name_span.start,
                    end: d.start + d.name_span.end,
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

/// A file's definitions, without the source positions held by [`Items`].
#[salsa::tracked(returns(deref))]
pub fn defs<'db>(db: &'db dyn Database, file: SourceFile) -> Vec<Def<'db>> {
    items(db, file).defs.clone()
}

/// Position-free import binding so moving imports does not invalidate name
/// resolution queries.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct ImportBinding {
    pub local: String,
    pub module: String,
    pub name: String,
}

/// Position-free import bindings for `file`.
#[salsa::tracked(returns(deref))]
pub fn imports(db: &dyn Database, file: SourceFile) -> Vec<ImportBinding> {
    items(db, file)
        .imports
        .iter()
        .map(|i| ImportBinding {
            local: i.local.clone(),
            module: i.module.clone(),
            name: i.name.clone(),
        })
        .collect()
}

/// Modules whose names the compiler already knows.
fn is_known_module(module: &str) -> bool {
    matches!(module, "dataclasses" | "enum" | "typing")
}

/// What `math` has, beside its [`MATH_CONSTANTS`]. The compiler knows these
/// rather than the prelude, because they also work on arrays of any shape.
pub(crate) const MATH_FUNCTIONS: [&str; 23] = [
    "sqrt", "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "radians", "degrees", "exp",
    "log", "log2", "log10", "pow", "hypot", "floor", "ceil", "trunc", "isnan", "isinf", "isfinite",
    "copysign",
];

pub(crate) const MATH_CONSTANTS: [(&str, f64); 5] = [
    ("pi", std::f64::consts::PI),
    ("tau", std::f64::consts::TAU),
    ("e", std::f64::consts::E),
    ("inf", f64::INFINITY),
    ("nan", f64::NAN),
];

/// Whether `module` is the compiler's `math`, rather than a file of that name.
fn is_math(db: &dyn Database, module: &str) -> bool {
    module == "math" && find_file(db, module).is_none()
}

/// Returns the original symbol name in `math` if `file` imports `name` from `math`.
#[salsa::tracked(returns(as_deref))]
pub fn math_name(db: &dyn Database, file: SourceFile, name: String) -> Option<String> {
    let binding = imports(db, file).iter().find(|b| b.local == name)?;
    is_math(db, &binding.module).then(|| binding.name.clone())
}

/// Resolves `name` in `file` through local definitions and imports (not prelude).
fn resolve_local<'db>(
    db: &'db dyn Database,
    mut file: SourceFile,
    mut name: String,
) -> Option<Def<'db>> {
    // An import chain longer than the number of project files is cyclic.
    for _ in 0..=Project::get(db).files(db).len() {
        if let Some(def) = defs(db, file).iter().find(|def| def.name(db) == name) {
            return Some(*def);
        }
        let binding = imports(db, file).iter().find(|b| b.local == name)?;
        file = find_file(db, &binding.module)?;
        name = binding.name.clone();
    }
    None
}

/// Resolves `name` in `file`, checking local definitions, imports, and then
/// the prelude.
#[salsa::tracked(returns(copy))]
pub fn resolve<'db>(db: &'db dyn Database, file: SourceFile, name: String) -> Option<Def<'db>> {
    let prelude = Project::get(db).prelude(db);
    let local_defs = defs(db, file);
    let local_imports = imports(db, file);
    if !name.starts_with('_')
        && !local_defs.iter().any(|def| def.name(db) == name)
        && !local_imports.iter().any(|b| b.local == name)
    {
        return defs(db, prelude)
            .iter()
            .find(|def| def.name(db) == name)
            .copied();
    }
    resolve_local(db, file, name)
}

/// What `name = export("tag")` says, by which a host's module names its own
/// `@export`. With `node=True`, what it marks is a `@node` too.
pub(crate) fn host_decorator(head: &Head) -> Option<Export> {
    let Head::Const { value, .. } = head else {
        return None;
    };
    let ExprKind::Call(func, args) = &value.kind else {
        return None;
    };
    if func.kind != ExprKind::Name("export".into()) {
        return None;
    }
    let (tag, node) = match &args[..] {
        [tag] => (tag, false),
        [tag, Arg { name, value }] if name.as_deref() == Some("node") => match value.kind {
            ExprKind::Bool(node) => (tag, node),
            _ => return None,
        },
        _ => return None,
    };
    match (&tag.name, &tag.value.kind) {
        (None, ExprKind::Str(tag)) => Some(Export {
            tag: Some(tag.clone()),
            node,
        }),
        _ => None,
    }
}

/// Export metadata attached to a function via `@export` or a custom export decorator.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Export {
    pub tag: Option<String>,
    /// Whether it makes the function a node.
    pub node: bool,
}

/// Resolves export metadata for `decorator`, or `None` if it is not an export decorator.
fn exported_with(db: &dyn Database, file: SourceFile, decorator: &Decorator) -> Option<Export> {
    match resolve(db, file, decorator.name.clone()) {
        Some(def) => host_decorator(def.head(db)),
        None => (decorator.name == "export").then(|| Export {
            tag: decorator.tag.clone(),
            node: false,
        }),
    }
}

/// Returns export metadata if `def` is an exported function.
#[salsa::tracked]
pub fn export<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Export> {
    let Head::Function(head) = def.head(db) else {
        return None;
    };
    head.decorators
        .iter()
        .find_map(|decorator| exported_with(db, def.file(db), decorator))
}

pub(crate) fn is_exported<'db>(db: &'db dyn Database, def: Def<'db>) -> bool {
    export(db, def).is_some()
}

/// Validates export decorators and constraints on `def`.
pub(crate) fn export_errors<'db>(db: &'db dyn Database, def: Def<'db>) -> Vec<Error> {
    let Head::Function(head) = def.head(db) else {
        return Vec::new();
    };
    let mut errors = Vec::new();
    let mut error = |span, message: &str| {
        errors.push(Error {
            span,
            message: message.into(),
        });
    };
    let (mut exported, mut node) = (false, false);
    for decorator in &head.decorators {
        if is_node_decorator(db, def.file(db), decorator) {
            if std::mem::replace(&mut node, true) {
                error(decorator.span, "this is a node already");
            }
        } else if exported_with(db, def.file(db), decorator).is_none() {
            error(decorator.span, "unknown decorator");
        } else if std::mem::replace(&mut exported, true) {
            error(decorator.span, "this is exported already");
        }
    }
    if !is_exported(db, def) {
        return errors;
    }
    let name_span = def.name_span(db);
    if !head.generics.is_empty() {
        error(name_span, "a generic function cannot be exported");
    }
    if head.external.is_some() {
        error(name_span, "an extern function cannot be exported");
    }
    if def.name(db) == "heap_base" {
        error(name_span, "`heap_base` is a reserved export name");
    }
    errors
}

fn find_file(db: &dyn Database, module: &str) -> Option<SourceFile> {
    let files = Project::get(db).files(db);
    files.iter().copied().find(|file| file.name(db) == module)
}

/// Validates a file's imports (missing modules/symbols, duplicates, and
/// collisions with local definitions). Positions are absolute.
#[salsa::tracked(returns(deref))]
pub fn import_errors(db: &dyn Database, file: SourceFile) -> Vec<Error> {
    let file_items = items(db, file);
    let local_names: HashSet<&str> = file_items.defs.iter().map(|def| def.name(db)).collect();
    let mut seen_imports: HashSet<&str> = HashSet::new();
    let mut errors = Vec::new();
    for import in &file_items.imports {
        if !seen_imports.insert(import.local.as_str()) {
            errors.push(Error {
                span: import.span,
                message: format!("`{}` is imported twice", import.local),
            });
            continue;
        }
        if !is_known_module(&import.module) && local_names.contains(import.local.as_str()) {
            errors.push(Error {
                span: import.span,
                message: format!("`{}` is both imported and defined here", import.local),
            });
            continue;
        }
        if is_known_module(&import.module) {
            continue;
        }
        if is_math(db, &import.module) {
            let name = import.name.as_str();
            if !MATH_FUNCTIONS.contains(&name) && MATH_CONSTANTS.iter().all(|(n, _)| *n != name) {
                errors.push(Error {
                    span: import.span,
                    message: format!("`math` has no `{name}`"),
                });
            }
            continue;
        }
        let Some(target) = find_file(db, &import.module) else {
            errors.push(Error {
                span: import.span,
                message: format!("no module is named `{}`", import.module),
            });
            continue;
        };
        if !items(db, target).errors.is_empty() {
            // Avoid cascading "`a` has no `k`" errors when `a` failed to parse.
            continue;
        }
        if resolve_local(db, target, import.name.clone()).is_none() {
            errors.push(Error {
                span: import.span,
                message: format!("`{}` has no `{}`", import.module, import.name),
            });
        }
    }
    errors
}
