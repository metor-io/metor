//! The Salsa inputs, and what each name means.

use std::collections::{HashMap, HashSet};

use ruff_python_ast as ast;
use ruff_python_ast::name::Name;
use ruff_text_size::Ranged;
use salsa::{Database, SalsaValue};
use smallvec::{SmallVec, smallvec};

use crate::syntax::{self, Error, Span, name_of};
use crate::tree::Made;
use crate::types::signature;

/// One module's source.
#[salsa::input(debug)]
pub(crate) struct SourceFile {
    /// The module's name, as in `from name import x`.
    #[returns(deref)]
    pub(crate) name: String,
    #[returns(deref)]
    pub(crate) text: String,
}

/// Every module, in the order of their names.
#[salsa::input(singleton)]
pub(crate) struct Project {
    #[returns(deref)]
    pub(crate) files: Vec<SourceFile>,
    /// What every module can use without an import.
    #[returns(copy)]
    pub(crate) prelude: SourceFile,
    /// The modules that come with the compiler, of which the prelude is one.
    #[returns(deref)]
    pub(crate) library: Vec<SourceFile>,
}

impl Project {
    /// Finds what `file` means by `from module`. A project's own module comes before
    /// one of the library, but not in the library itself.
    fn find(db: &dyn Database, file: SourceFile, module: &str) -> Option<SourceFile> {
        let project = Project::get(db);
        let own = match project.library(db).contains(&file) {
            true => &[],
            false => project.files(db),
        };
        let mut all = own.iter().chain(project.library(db)).copied();
        all.find(|file| file.name(db) == module)
    }
}

/// A definition, identified by its file and name, and by which version it is.
///
/// What reads one tracked field does not run again when another changes.
#[salsa::tracked(debug)]
pub(crate) struct Def<'db> {
    #[returns(copy)]
    pub(crate) file: SourceFile,
    /// A method's is `Class.name`.
    #[returns(ref)]
    pub(crate) name: Name,
    /// Another kind makes it another definition. So using it to find out what a
    /// name means does not depend on the rest of the definition.
    #[returns(copy)]
    pub(crate) kind: DefKind,
    /// How many of this name are before it, if `@overload` marks it.
    #[returns(copy)]
    pub(crate) version: Option<u32>,
    #[tracked]
    #[returns(copy)]
    pub(crate) name_span: Span,
    /// Its part of ruff's tree. This changes with anything in it or before it in
    /// the file, so only what is about this definition should read it. A class's
    /// does not have its methods, which are definitions of their own.
    #[tracked]
    #[returns(ref)]
    pub(crate) tree: ast::Stmt,
    /// What it is, if the checker made it, and no source.
    #[tracked]
    #[returns(as_ref)]
    pub(crate) made: Option<Made<'db>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, SalsaValue)]
pub(crate) enum DefKind {
    Function,
    /// A function in a class, perhaps a static one.
    Method,
    Class,
    /// `def name(..) -> Signal[..]`, which is a class with an `__init__` and a `__call__`.
    Signal,
    Enum,
    /// `class Name(Protocol)`, which declares methods that other classes have.
    Protocol,
    /// `@impl class Name(Impl[P, X])`, which holds the methods that give an `X` the
    /// protocol `P`.
    Impl,
    /// `name = value`, or `name: ty = value`.
    Const,
    /// `type name = ty`
    Alias,
    /// `name = export("tag")`, which makes `@name` mean `@export("tag")`.
    Export,
}

impl<'db> Def<'db> {
    /// A function that the checker made for what is at `span`.
    pub(crate) fn of_made(
        db: &'db dyn Database,
        file: SourceFile,
        name: Name,
        span: Span,
        made: Made<'db>,
    ) -> Self {
        let tree = ast::StmtPass {
            range: span,
            node_index: ast::AtomicNodeIndex::NONE,
        };
        let kind = DefKind::Function;
        Def::new(db, file, name, kind, None, span, tree.into(), Some(made))
    }

    /// The syntax of a function or a method.
    pub(crate) fn function(self, db: &'db dyn Database) -> Option<&'db ast::StmtFunctionDef> {
        self.tree(db).as_function_def_stmt()
    }

    /// Whether this is a function of the library that `@intrinsic` marks, so that
    /// lowering makes its body. All else goes by its signature, as for any function.
    pub(crate) fn is_intrinsic(self, db: &'db dyn Database) -> bool {
        Project::get(db).library(db).contains(&self.file(db))
            && self.function(db).is_some_and(|f| {
                let mut names = f.decorator_list.iter().map(|d| name_of(&d.expression));
                names.any(|name| name == Some("intrinsic"))
            })
    }

    /// All that `@overload` marks as versions of this, or only this. What a name
    /// means is the first of them.
    pub(crate) fn versions(self, db: &'db dyn Database) -> SmallVec<[Def<'db>; 1]> {
        match self.version(db) {
            Some(_) => versions(db, self.file(db), self.name(db).clone()).into(),
            None => smallvec![self],
        }
    }

    /// Whether source says what it does, rather than the compiler, the host, or each
    /// class that has a protocol.
    pub(crate) fn has_body(self, db: &'db dyn Database) -> bool {
        let class = self.method(db).map(|(class, _)| class.kind(db));
        let is_external = signature(db, self).external.is_some();
        !self.is_intrinsic(db) && !is_external && class != Some(DefKind::Protocol)
    }

    /// What a call names it: a method without its class, and an `__init__` as the
    /// class.
    pub(crate) fn called(self, db: &'db dyn Database) -> &'db str {
        match self.name(db).split_once('.') {
            Some((class, "__init__")) => class,
            Some((_, method)) => method,
            None => self.name(db),
        }
    }

    /// The class that a method is in, and its name there.
    pub(crate) fn method(self, db: &'db dyn Database) -> Option<(Def<'db>, &'db str)> {
        let (class, name) = self.name(db).split_once('.')?;
        Some((resolve(db, self.file(db), class.into())?, name))
    }
}

/// `from module import name as local`, or `import module as local`, which has no name
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Import {
    pub local: Name,
    pub module: Name,
    pub name: Option<Name>,
    pub span: Span,
}

/// The top level of a file.
#[derive(Debug, Default, PartialEq, SalsaValue)]
pub(crate) struct Items<'db> {
    pub defs: Vec<Def<'db>>,
    pub imports: Vec<Import>,
    pub errors: Vec<Error>,
}

#[salsa::tracked]
pub fn items<'db>(db: &'db dyn Database, file: SourceFile) -> Items<'db> {
    let mut items = Items::default();
    let stmts = match syntax::parse(file.text(db)) {
        Ok(stmts) => stmts,
        // What is left of a broken file would only repeat these in other words.
        Err(errors) => {
            items.errors = errors;
            return items;
        }
    };
    let mut found = Vec::new();
    for stmt in stmts {
        match stmt {
            ast::Stmt::ImportFrom(import) => items.import(&import),
            ast::Stmt::Import(import) => items.import_modules(&import),
            ast::Stmt::ClassDef(mut class) => {
                let bases = class.arguments.as_deref();
                let base = bases.and_then(|args| args.args.first());
                let (name, at) = (class.name.id.clone(), class.name.range());
                if base.and_then(name_of) == Some("Enum") {
                    found.push((name, DefKind::Enum, at, class.into()));
                    continue;
                }
                let body = std::mem::take(&mut class.body).into_iter();
                let (methods, rest) = body.partition::<Vec<_>, _>(ast::Stmt::is_function_def_stmt);
                class.body = rest.into();
                for method in methods.into_iter().filter_map(ast::Stmt::function_def_stmt) {
                    let (name, at) = (method_name(&name, &method.name), method.name.range());
                    found.push((name, DefKind::Method, at, method.into()));
                }
                let mut bases = class.arguments.iter().flat_map(|args| &args.args);
                let kind = match bases.any(|base| name_of(base) == Some("Protocol")) {
                    true => DefKind::Protocol,
                    false if is_impl(&class) => DefKind::Impl,
                    false => DefKind::Class,
                };
                found.push((name, kind, at, class.into()));
            }
            ast::Stmt::FunctionDef(f) if f.returns.as_deref().is_some_and(is_signal) => {
                let (name, at) = (f.name.id.clone(), f.name.range());
                let (signal, methods) = split_signal(f);
                for method in methods {
                    let name = method_name(&name, &method.name);
                    found.push((name, DefKind::Method, at, method.into()));
                }
                found.push((name, DefKind::Signal, at, signal.into()));
            }
            _ if syntax::is_empty(&stmt) => {}
            _ => match top_level(&stmt) {
                Ok((name, kind, at)) => found.push((name.clone(), kind, at, stmt)),
                Err(message) => items.errors.push(Error::new(stmt.range(), message)),
            },
        }
    }
    let mut last = HashMap::new();
    for (name, kind, at, tree) in found {
        let is_version = tree.as_function_def_stmt().is_some_and(is_overload);
        let version = match last.get(&name) {
            None => is_version.then_some(0),
            Some(Some(version)) if is_version => Some(version + 1),
            Some(version) => {
                let hint = match is_version || version.is_some() {
                    true => "; mark each version with `@overload`",
                    false => "",
                };
                let message = format!("`{name}` is defined twice{hint}");
                items.errors.push(Error::new(at, message));
                continue;
            }
        };
        last.insert(name.clone(), version);
        let def = Def::new(db, file, name, kind, version, at, tree, None);
        items.defs.push(def);
    }
    let defs = items.defs.iter();
    let alone = defs.filter(|def| last[def.name(db)] == Some(0));
    // One that does not say that it is another version is reported already.
    if items.errors.is_empty() {
        items.errors.extend(alone.map(|def| {
            let message = "this is the only version, so it needs no `@overload`";
            Error::new(def.name_span(db), message)
        }));
    }
    items
}

/// Whether a type is a `Signal[..]`.
pub(crate) fn is_signal(ty: &ast::Expr) -> bool {
    let of = ty.as_subscript_expr();
    of.is_some_and(|of| name_of(&of.value) == Some("Signal"))
}

/// Splits a signal into its head, an `__init__` that takes what is fixed, and a
/// `__call__` that has its body and takes the signals.
fn split_signal(mut f: ast::StmtFunctionDef) -> (ast::StmtFunctionDef, [ast::StmtFunctionDef; 2]) {
    let body = std::mem::take(&mut f.body);
    let method = |name: &str, takes_signals: bool| {
        let mut method = f.clone();
        method.name.id = name.into();
        method.type_params = None;
        method.decorator_list.clear();
        let params = &mut *method.parameters;
        for some in [
            &mut params.posonlyargs,
            &mut params.args,
            &mut params.kwonlyargs,
        ] {
            some.retain(|param| {
                let ty = param.parameter.annotation.as_deref();
                ty.is_some_and(is_signal) == takes_signals
            });
        }
        (params.vararg, params.kwarg) = (None, None);
        let own = ast::ParameterWithDefault {
            range: f.name.range,
            node_index: ast::AtomicNodeIndex::NONE,
            parameter: ast::Parameter {
                range: f.name.range,
                node_index: ast::AtomicNodeIndex::NONE,
                name: ast::Identifier::new("self", f.name.range),
                annotation: None,
            },
            default: None,
        };
        // It has to come first, and nothing passes it by its name.
        match params.posonlyargs.is_empty() {
            true => params.args.insert(0, own),
            false => params.posonlyargs.insert(0, own),
        }
        method
    };
    let mut init = method("__init__", false);
    init.returns = None;
    let mut call = method("__call__", true);
    call.body = body;
    (f, [init, call])
}

/// Whether a class is marked as an `@impl`, or has an `Impl[..]`. It needs both.
fn is_impl(class: &ast::StmtClassDef) -> bool {
    let mut names = class.decorator_list.iter().map(|d| name_of(&d.expression));
    let mut bases = class.arguments.iter().flat_map(|args| &args.args);
    names.any(|name| name == Some("impl")) || bases.any(|base| in_impl(base).is_some())
}

/// What is in the brackets of an `Impl[..]`.
pub(crate) fn in_impl(base: &ast::Expr) -> Option<&ast::Expr> {
    let of = base.as_subscript_expr()?;
    (name_of(&of.value) == Some("Impl")).then_some(&*of.slice)
}

fn is_overload(f: &ast::StmtFunctionDef) -> bool {
    let mut names = f.decorator_list.iter().map(|d| name_of(&d.expression));
    names.any(|name| name == Some("overload"))
}

/// The definitions of this name in a file.
#[salsa::tracked(returns(deref))]
fn versions<'db>(db: &'db dyn Database, file: SourceFile, name: Name) -> Vec<Def<'db>> {
    let all = defs(db, file).iter().copied();
    all.filter(|def| *def.name(db) == name).collect()
}

/// What a method is called at the top level.
pub(crate) fn method_name(class: &str, method: &str) -> Name {
    Name::concat(&[class, ".", method])
}

/// The name of a definition, what it is, and where the name is.
fn top_level(stmt: &ast::Stmt) -> Result<(&Name, DefKind, Span), &'static str> {
    let (target, kind) = match stmt {
        ast::Stmt::FunctionDef(f) => return Ok((&f.name.id, DefKind::Function, f.name.range())),
        ast::Stmt::Assign(a) if a.targets.len() == 1 => match export_tag(&a.value) {
            Some(_) => (&a.targets[0], DefKind::Export),
            None => (&a.targets[0], DefKind::Const),
        },
        ast::Stmt::AnnAssign(a) if a.target.is_name_expr() => match a.value {
            Some(_) => (&*a.target, DefKind::Const),
            None => return Err("a constant needs a value"),
        },
        ast::Stmt::TypeAlias(alias) => (&*alias.name, DefKind::Alias),
        _ => return Err(NOT_TOP_LEVEL),
    };
    match target {
        ast::Expr::Name(name) => Ok((&name.id, kind, stmt.range())),
        _ => Err(NOT_TOP_LEVEL),
    }
}

const NOT_TOP_LEVEL: &str =
    "only imports, constants, types, classes, and functions can be at the top level";

impl Items<'_> {
    fn import_modules(&mut self, import: &ast::StmtImport) {
        for alias in &import.names {
            let local = alias.asname.as_ref().unwrap_or(&alias.name);
            if local.contains('.') {
                let message = format!("give this a name, as in `import {local} as name`");
                self.errors.push(Error::new(alias.range, message));
                continue;
            }
            self.imports.push(Import {
                local: local.id.clone(),
                module: alias.name.id.clone(),
                name: None,
                span: alias.range,
            });
        }
    }

    fn import(&mut self, import: &ast::StmtImportFrom) {
        let Some(module) = import.module.as_ref().filter(|_| import.level == 0) else {
            let message = "relative imports are not supported";
            return self.errors.push(Error::new(import.range, message));
        };
        // The compiler knows what these have.
        if matches!(module.as_str(), "dataclasses" | "enum" | "typing") {
            return;
        }
        for alias in &import.names {
            if alias.name.as_str() == "*" {
                let message = "wildcard imports (`*`) are not supported";
                self.errors.push(Error::new(alias.range, message));
                continue;
            }
            self.imports.push(Import {
                local: alias.asname.as_ref().unwrap_or(&alias.name).id.clone(),
                module: module.id.clone(),
                name: Some(alias.name.id.clone()),
                span: alias.range,
            });
        }
    }
}

/// Where each line of a file starts.
#[salsa::tracked(returns(deref))]
fn lines(db: &dyn Database, file: SourceFile) -> Vec<u32> {
    let newlines = file
        .text(db)
        .bytes()
        .zip(1..)
        .filter(|(byte, _)| *byte == b'\n');
    std::iter::once(0)
        .chain(newlines.map(|(_, next)| next))
        .collect()
}

/// The line and column at `offset` in a file, both from 1.
pub(crate) fn line_column(db: &dyn Database, file: SourceFile, offset: u32) -> (u32, u32) {
    let lines = lines(db, file);
    let line = lines.partition_point(|start| *start <= offset);
    (line as u32, offset - lines[line - 1] + 1)
}

/// The line of `offset`, which does not change when other lines do.
#[salsa::tracked(returns(copy))]
pub fn line(db: &dyn Database, file: SourceFile, offset: u32) -> u32 {
    line_column(db, file, offset).0
}

/// The definitions of a file, which do not change when they move.
#[salsa::tracked(returns(deref))]
pub fn defs<'db>(db: &'db dyn Database, file: SourceFile) -> Vec<Def<'db>> {
    items(db, file).defs.clone()
}

/// Each `@impl` of a file.
#[salsa::tracked(returns(deref))]
pub fn impls<'db>(db: &'db dyn Database, file: SourceFile) -> Vec<Def<'db>> {
    let all = defs(db, file).iter().copied();
    all.filter(|def| def.kind(db) == DefKind::Impl).collect()
}

/// The module and name that `name` is imported from, which has no name if it is the
/// module. This does not change when the import moves.
#[salsa::tracked]
fn imported(db: &dyn Database, file: SourceFile, name: Name) -> Option<(Name, Option<Name>)> {
    let mut imports = items(db, file).imports.iter();
    let import = imports.find(|import| import.local == name)?;
    Some((import.module.clone(), import.name.clone()))
}

/// Finds what `name` means in `file`, which can be something of the prelude.
#[salsa::tracked(returns(copy))]
pub fn resolve<'db>(db: &'db dyn Database, file: SourceFile, name: Name) -> Option<Def<'db>> {
    let is_public = !name.starts_with('_');
    find(db, file, name.clone()).or_else(|| prelude(db, &name).filter(|_| is_public))
}

/// Finds what the prelude calls `name`.
pub(crate) fn prelude<'db>(db: &'db dyn Database, name: &str) -> Option<Def<'db>> {
    let mut all = defs(db, Project::get(db).prelude(db)).iter().copied();
    all.find(|def| def.name(db) == name)
}

/// Finds the module that `file` imports as `name`.
pub(crate) fn module(db: &dyn Database, file: SourceFile, name: &str) -> Option<SourceFile> {
    match imported(db, file, name.into()) {
        Some((module, None)) => Project::find(db, file, module),
        _ => None,
    }
}

/// Finds the `name` in `module.name`.
#[salsa::tracked(returns(copy))]
pub fn member<'db>(db: &'db dyn Database, module: SourceFile, name: Name) -> Option<Def<'db>> {
    let is_public = !name.starts_with('_');
    find(db, module, name).filter(|_| is_public)
}

/// Finds what `name` or `module.name` means in `file`, if `expr` is one of these.
pub(crate) fn named<'db>(
    db: &'db dyn Database,
    file: SourceFile,
    expr: &ast::Expr,
) -> Option<Def<'db>> {
    match expr {
        ast::Expr::Attribute(e) => {
            let module = module(db, file, name_of(&e.value)?)?;
            member(db, module, e.attr.id.clone())
        }
        expr => resolve(db, file, name_of(expr)?.into()),
    }
}

/// Finds what `file` defines or imports as `name`.
fn find<'db>(db: &'db dyn Database, file: SourceFile, name: Name) -> Option<Def<'db>> {
    let (mut file, mut name) = (file, name);
    // A chain of imports that is longer than this goes in a circle.
    let project = Project::get(db);
    for _ in 0..project.files(db).len() + project.library(db).len() {
        if let Some(def) = defs(db, file).iter().find(|def| *def.name(db) == name) {
            return Some(*def);
        }
        let (module, original) = imported(db, file, name).as_ref()?;
        file = Project::find(db, file, module)?;
        name = original.clone()?;
    }
    None
}

/// Finds what is wrong with a file's imports.
#[salsa::tracked(returns(deref))]
pub fn import_errors(db: &dyn Database, file: SourceFile) -> Vec<Error> {
    let Items { defs, imports, .. } = items(db, file);
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    for Import {
        local,
        module,
        name,
        span,
    } in imports
    {
        let message = if !seen.insert(local) {
            format!("`{local}` is imported twice")
        } else if defs.iter().any(|def| def.name(db) == local) {
            format!("`{local}` is both imported and defined here")
        } else if let Some(target) = Project::find(db, file, module) {
            // If it does not parse, that is reported there.
            let Some(name) = name
                .as_ref()
                .filter(|_| items(db, target).errors.is_empty())
            else {
                continue;
            };
            if find(db, target, name.clone()).is_some() {
                continue;
            }
            format!("`{module}` has no `{name}`")
        } else {
            format!("no module is named `{module}`")
        };
        errors.push(Error::new(*span, message));
    }
    errors
}

/// What marks a function for the host.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub(crate) struct Export {
    pub tag: Option<String>,
}

/// Finds how `def` is exported, if it is.
#[salsa::tracked]
pub fn export<'db>(db: &'db dyn Database, def: Def<'db>) -> Option<Export> {
    if def.kind(db) != DefKind::Function {
        return None;
    }
    let mut decorators = def.function(db)?.decorator_list.iter();
    decorators.find_map(|decorator| exported_by(db, def.file(db), decorator))
}

/// Finds how a decorator in `file` exports a function, if it does.
pub(crate) fn exported_by(
    db: &dyn Database,
    file: SourceFile,
    decorator: &ast::Decorator,
) -> Option<Export> {
    let expr = &decorator.expression;
    if let Some(tag) = export_tag(expr) {
        let is_ours = resolve(db, file, "export".into()).is_none();
        return is_ours.then_some(Export { tag: Some(tag) });
    }
    match named(db, file, expr) {
        Some(def) if def.kind(db) == DefKind::Export => {
            let tag = def.tree(db).as_assign_stmt()?;
            let tag = export_tag(&tag.value);
            Some(Export { tag })
        }
        None if name_of(expr) == Some("export") => Some(Export { tag: None }),
        _ => None,
    }
}

/// The tag in `export("tag")`.
fn export_tag(expr: &ast::Expr) -> Option<String> {
    let call = expr.as_call_expr()?;
    match (&call.arguments.args[..], &call.arguments.keywords[..]) {
        ([ast::Expr::StringLiteral(tag)], []) if name_of(&call.func) == Some("export") => {
            Some(tag.value.to_str().into())
        }
        _ => None,
    }
}
