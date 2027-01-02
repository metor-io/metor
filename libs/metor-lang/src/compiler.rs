//! The compiler's interface.

use std::collections::{HashMap, HashSet};

use salsa::{Durability, SalsaValue, Setter};

use crate::db::{
    Def, Instance, Project, SourceFile, defs, export_errors, import_errors, is_exported, items,
};
use crate::library::{Library, NOX};
use crate::link::{self, Linked};
#[cfg(feature = "native")]
use crate::llvm::{self, Jit, Machine, Object};
use crate::manifest::{Manifest, Type};
use crate::syntax::{Error, Head, Span};
use crate::{check, describe, lower, node, types};

/// Incremental compiler backed by Salsa.
#[derive(Clone)]
pub struct Compiler {
    pub(crate) db: Db,
}

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = Project::get(&self.db)
            .files(&self.db)
            .iter()
            .map(|file| file.name(&self.db))
            .collect();
        f.debug_struct("Compiler").field("files", &names).finish()
    }
}

#[salsa::db]
#[derive(Clone, Default)]
pub(crate) struct Db {
    pub(crate) storage: salsa::Storage<Self>,
}

#[salsa::db]
impl salsa::Database for Db {}

impl Default for Compiler {
    fn default() -> Self {
        Compiler::new()
    }
}

/// A compiled WebAssembly module and its host-facing manifest.
#[derive(Clone, Copy, Debug)]
pub struct Module<'a> {
    pub wasm: &'a [u8],
    pub manifest: &'a Manifest,
}

/// A type, as [`Compiler::returned`] finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Returned {
    /// How the source writes it.
    pub name: String,
    pub ty: Type,
}

/// Rejects a linked module if any function's stack frame exceeds the WASM stack.
fn validate_linked(linked: &Linked) -> Result<Module<'_>, Vec<Diagnostic>> {
    if linked.oversized_frames.is_empty() {
        Ok(linked.into())
    } else {
        Err(linked.oversized_frames.clone())
    }
}

impl<'a> From<&'a Linked> for Module<'a> {
    fn from(linked: &'a Linked) -> Self {
        Module {
            wasm: &linked.wasm,
            manifest: &linked.manifest,
        }
    }
}

/// A source-level compilation diagnostic.
#[derive(Clone, Debug, PartialEq, Eq, SalsaValue)]
pub struct Diagnostic {
    pub file: String,
    /// 1-based line number.
    pub line: u32,
    /// 1-based column offset in UTF-8 bytes.
    pub column: u32,
    /// Start byte offset in the source file.
    pub start: u32,
    /// End byte offset in the source file.
    pub end: u32,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Diagnostic {
            file,
            line,
            column,
            message,
            ..
        } = self;
        let file = format_file_name(file);
        write!(f, "{file}:{line}:{column}: {message}")
    }
}

impl std::error::Error for Diagnostic {}

/// Error returned when loading an external WebAssembly library via
/// [`Compiler::set_library`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryError {
    message: String,
}

impl LibraryError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LibraryError {}

/// Error returned when native compilation or JIT compilation fails.
#[cfg(feature = "native")]
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeError {
    /// One or more source-level compilation diagnostics.
    Source(Vec<Diagnostic>),
    /// An LLVM codegen, target, verification, or JIT error.
    Llvm(String),
}

#[cfg(feature = "native")]
impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NativeError::Source(diagnostics) => {
                for (i, diagnostic) in diagnostics.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{diagnostic}")?;
                }
                Ok(())
            }
            NativeError::Llvm(message) => f.write_str(message),
        }
    }
}

#[cfg(feature = "native")]
impl std::error::Error for NativeError {}

#[cfg(feature = "native")]
impl From<Vec<Diagnostic>> for NativeError {
    fn from(errors: Vec<Diagnostic>) -> Self {
        NativeError::Source(errors)
    }
}

/// Runs `f` with room to recurse [`MAX_DEPTH`](crate::syntax::MAX_DEPTH) deep,
/// however small this thread's stack is.
pub(crate) fn deep<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(not(target_family = "wasm"))]
    {
        // Only the pages that are used take memory.
        const STACK: usize = 256 << 20;
        stacker::maybe_grow(STACK / 2, STACK, f)
    }
    #[cfg(target_family = "wasm")]
    f()
}

impl Compiler {
    /// Creates an empty incremental compiler initialized with the built-in
    /// prelude and `nox` kernel library.
    pub fn new() -> Self {
        Compiler::from_db(Db::default())
    }

    pub(crate) fn from_db(db: Db) -> Self {
        let prelude = include_str!("prelude.py").into();
        let prelude = SourceFile::builder("prelude".into(), prelude)
            .durability(Durability::HIGH)
            .new(&db);
        let _ = Project::builder(Vec::new(), prelude, vec![NOX.clone()])
            .prelude_durability(Durability::HIGH)
            .libraries_durability(Durability::HIGH)
            .new(&db);
        Compiler { db }
    }

    fn find_file(&self, name: &str) -> Option<SourceFile> {
        Project::get(&self.db)
            .files(&self.db)
            .iter()
            .copied()
            .find(|file| file.name(&self.db) == name)
    }

    /// Adds the module `name`, or replaces its source.
    pub fn set_file(&mut self, name: &str, text: impl Into<String>) {
        let text = text.into();
        if let Some(file) = self.find_file(name) {
            if file.text(&self.db) != text {
                file.set_text(&mut self.db).to(text);
            }
            return;
        }
        let file = SourceFile::new(&self.db, name.into(), text);
        let project = Project::get(&self.db);
        let mut files = project.files(&self.db).to_vec();
        let pos = files.partition_point(|other| other.name(&self.db) < name);
        files.insert(pos, file);
        project.set_files(&mut self.db).to(files);
    }

    /// Removes the module `name`, if present.
    pub fn remove_file(&mut self, name: &str) {
        let project = Project::get(&self.db);
        let mut files = project.files(&self.db).to_vec();
        let before = files.len();
        files.retain(|file| file.name(&self.db) != name);
        if files.len() != before {
            project.set_files(&mut self.db).to(files);
        }
    }

    /// Adds or replaces the compiled WebAssembly library that
    /// `@extern("name.function")` declarations resolve against.
    ///
    /// # Errors
    ///
    /// Returns a [`LibraryError`] if `name` is reserved (`"nox"`) or `wasm`
    /// cannot be parsed and relocated into a standalone library.
    pub fn set_library(&mut self, name: &str, wasm: &[u8]) -> Result<(), LibraryError> {
        if name == NOX.name {
            return Err(LibraryError::new(
                "`nox` is reserved for the built-in matrix kernels",
            ));
        }
        let library = Library::read(name, wasm).map_err(LibraryError::new)?;
        let project = Project::get(&self.db);
        let mut libraries = project.libraries(&self.db).to_vec();
        libraries.retain(|other| other.name != name);
        libraries.push(library);
        project
            .set_libraries(&mut self.db)
            .with_durability(Durability::HIGH)
            .to(libraries);
        Ok(())
    }

    #[cfg(any(feature = "verify", feature = "repl"))]
    pub(crate) fn file(&self, name: &str) -> Option<SourceFile> {
        self.find_file(name)
    }

    /// Checks every module, returning diagnostics ordered by module and source span.
    pub fn check(&self) -> Vec<Diagnostic> {
        deep(|| self.check_all())
    }

    fn check_all(&self) -> Vec<Diagnostic> {
        let mut errors: Vec<_> = Project::get(&self.db)
            .files(&self.db)
            .iter()
            .flat_map(|file| self.check_file(*file))
            .collect();
        if errors.is_empty() {
            errors = self.check_instances();
        }
        errors
    }

    /// Checks each concrete instantiation of a generic function reached by the project.
    fn check_instances(&self) -> Vec<Diagnostic> {
        let db = &self.db;
        let mut worklist: Vec<Instance<'_>> = Vec::new();
        for file in Project::get(db).files(db) {
            for def in defs(db, *file) {
                worklist.extend(&lower::check_values(db, *def).instances);
                if let (Head::Function(_), [plain]) = (def.head(db), types::checked_as(db, *def))
                    && plain.args(db).is_empty()
                {
                    worklist.extend(&lower::lower(db, *plain).instances);
                    if is_exported(db, *def) {
                        if node::takes_memory(db, *def) && !node::is_endless(db, *def) {
                            worklist.extend(&lower::default_memory(db, *plain).instances);
                        }
                        // A host makes the classes that it passes.
                        let param_inits =
                            types::signature(db, *plain)
                                .params
                                .iter()
                                .filter_map(|param| match param.ty {
                                    types::Ty::Struct(class) => types::init(db, class),
                                    _ => None,
                                });
                        worklist.extend(param_inits.filter(|init| !init.args(db).is_empty()));
                    }
                }
            }
        }
        let mut seen = HashSet::new();
        let mut errors = Vec::new();
        while let Some(instance) = worklist.pop() {
            if !seen.insert(instance) {
                continue;
            }
            let sig = types::signature(db, instance);
            let lowered = lower::lower(db, instance);
            worklist.extend(&lowered.instances);
            let (def, name) = (instance.def(db), instance.display(db));
            let file = def.file(db);
            for error in sig.errors.iter().chain(&lowered.errors) {
                let mut error = Error {
                    span: error.span,
                    message: format!("in `{name}`: {}", error.message),
                };
                if error.span == Span::default() {
                    error.span = def.name_span(db);
                }
                errors.push(locate(file.name(db), file.text(db), def.start(db), &error));
            }
        }
        if errors.is_empty() {
            errors = self.check_lowered(seen);
        }
        errors.sort_by(|a, b| (&a.file, a.start, &a.message).cmp(&(&b.file, b.start, &b.message)));
        errors.dedup();
        errors
    }

    /// Checks the MIR of everything that can be compiled, given each instance
    /// of a generic function. Whatever is wrong is a bug in the compiler.
    fn check_lowered<'db>(&'db self, generic: HashSet<Instance<'db>>) -> Vec<Diagnostic> {
        let db = &self.db;
        let mut faults: Vec<_> = generic
            .into_iter()
            .filter(|instance| !is_extern(db, instance.def(db)))
            .map(|instance| (instance.def(db), check::fault(db, instance)))
            .collect();
        for file in Project::get(db).files(db) {
            for def in defs(db, *file) {
                if let Head::Function(head) = def.head(db)
                    && head.generics.is_empty()
                    && head.external.is_none()
                {
                    faults.push((*def, check::fault(db, Instance::plain(db, *def))));
                    if is_exported(db, *def) {
                        faults.push((*def, check::export_fault(db, *def)));
                    }
                }
            }
        }
        let errors = faults.into_iter().filter_map(|(def, fault)| {
            let error = Error {
                span: def.name_span(db),
                message: format!(
                    "the compiler has a bug, and made no code: {}",
                    fault.as_ref()?
                ),
            };
            let file = def.file(db);
            Some(locate(file.name(db), file.text(db), def.start(db), &error))
        });
        errors.collect()
    }

    pub(crate) fn check_file(&self, file: SourceFile) -> Vec<Diagnostic> {
        let db = &self.db;
        let file_items = items(db, file);
        let mut errors: Vec<(u32, &Error)> = Vec::new();
        errors.extend(file_items.errors.iter().map(|error| (0, error)));
        errors.extend(import_errors(db, file).iter().map(|error| (0, error)));
        let checked: Vec<_> = file_items
            .defs
            .iter()
            .map(|def| (def, def_errors(db, *def)))
            .collect();
        for (def, def_errs) in &checked {
            errors.extend(def_errs.iter().map(|error| (def.start(db), error)));
        }
        let text = file.text(db);
        let mut diagnostics: Vec<_> = errors
            .into_iter()
            .map(|(base, error)| locate(file.name(db), text, base, error))
            .collect();
        diagnostics.sort_by(|a, b| (a.start, a.end, &a.message).cmp(&(b.start, b.end, &b.message)));
        diagnostics.dedup();
        diagnostics
    }

    fn check_module(&self, name: &str) -> Result<SourceFile, Vec<Diagnostic>> {
        let Some(file) = self.find_file(name) else {
            let missing = Error {
                span: Span::default(),
                message: format!("no module is named `{name}`"),
            };
            return Err(vec![locate(name, "", 0, &missing)]);
        };
        let errors = self.check();
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(file)
    }

    fn check_project(&self) -> Result<(), Vec<Diagnostic>> {
        let mut errors = self.check();
        if errors.is_empty() {
            errors = self.duplicate_export_errors();
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(())
    }

    /// Compiles all `@export` functions in `name` and their transitive
    /// dependencies to WebAssembly.
    ///
    /// # Errors
    ///
    /// Returns diagnostics for any project error, or a single [`Diagnostic`]
    /// if no module named `name` exists.
    pub fn compile(&self, name: &str) -> Result<Module<'_>, Vec<Diagnostic>> {
        let file = self.check_module(name)?;
        validate_linked(deep(|| link::link(&self.db, file)))
    }

    /// The type of what the last `return` in `function` gives, whatever the
    /// function says it returns. A host that wraps an expression in a function
    /// needs this to write that function's head.
    ///
    /// Returns `None` if there is no such function, or no type because of an
    /// error, which [`check`](Self::check) reports.
    pub fn returned(&self, module: &str, function: &str) -> Option<Returned> {
        let db = &self.db;
        let file = self.find_file(module)?;
        let def = *defs(db, file).iter().find(|def| def.name(db) == function)?;
        if !matches!(def.head(db), Head::Function(head) if head.generics.is_empty()) {
            return None;
        }
        let ty = deep(|| lower::returned(db, Instance::plain(db, def)));
        (*ty != types::Ty::Error).then(|| Returned {
            name: ty.display(db),
            ty: describe::ty(db, ty),
        })
    }

    /// Compiles all `@export` functions across every module into one WebAssembly
    /// module.
    ///
    /// # Errors
    ///
    /// Returns diagnostics for any project error or duplicate export names.
    pub fn compile_project(&self) -> Result<Module<'_>, Vec<Diagnostic>> {
        self.check_project()?;
        validate_linked(deep(|| {
            link::link_project(&self.db, Project::get(&self.db))
        }))
    }

    /// Compiles what `@export` marks in the module `name`, and all that calls, to native machine code.
    /// See [`native`](crate::native) for the calling convention.
    ///
    /// # Errors
    ///
    /// Returns source diagnostics or an LLVM backend error.
    #[cfg(feature = "native")]
    pub fn compile_native(&self, name: &str, machine: &Machine) -> Result<Object, NativeError> {
        let file = self.check_module(name)?;
        deep(|| llvm::object(&self.db, Some(file), machine)).map_err(NativeError::Llvm)
    }

    /// Compiles what `@export` marks in every module to native machine code.
    ///
    /// # Errors
    ///
    /// Returns source diagnostics, repeated names, or an LLVM error.
    #[cfg(feature = "native")]
    pub fn compile_project_native(&self, machine: &Machine) -> Result<Object, NativeError> {
        self.check_project()?;
        deep(|| llvm::object(&self.db, None, machine)).map_err(NativeError::Llvm)
    }

    /// JIT-compiles the module `name` into the current process. `externs`
    /// resolves addresses of external library symbols.
    ///
    /// # Errors
    ///
    /// Returns source diagnostics or an LLVM JIT error.
    #[cfg(feature = "native")]
    pub fn jit(
        &self,
        name: &str,
        optimize: bool,
        externs: &dyn Fn(&str) -> Option<usize>,
    ) -> Result<Jit, NativeError> {
        let file = self.check_module(name)?;
        deep(|| llvm::jit(&self.db, Some(file), optimize, externs)).map_err(NativeError::Llvm)
    }

    /// Finds functions exported under the same name across different modules.
    fn duplicate_export_errors(&self) -> Vec<Diagnostic> {
        let db = &self.db;
        let mut seen = HashMap::new();
        let mut errors = Vec::new();
        for file in Project::get(db).files(db) {
            for def in defs(db, *file).iter().filter(|def| is_exported(db, **def)) {
                let first_file = *seen.entry(def.name(db)).or_insert(*file);
                if first_file != *file {
                    let error = Error {
                        span: def.name_span(db),
                        message: format!(
                            "`{}` already exports `{}`",
                            first_file.name(db),
                            def.name(db)
                        ),
                    };
                    errors.push(locate(file.name(db), file.text(db), def.start(db), &error));
                }
            }
        }
        errors
    }
}

fn is_extern(db: &Db, def: Def<'_>) -> bool {
    matches!(def.head(db), Head::Function(head) if head.external.is_some())
}

fn def_errors<'db>(db: &'db Db, def: Def<'db>) -> Vec<Error> {
    let mut errors = def.syntax_errors(db).to_vec();
    match def.head(db) {
        Head::Function(_) => {
            errors.extend(export_errors(db, def));
            errors.extend(node::errors(db, def));
            errors.extend(types::generics_errors(db, def));
            for instance in types::checked_as(db, def) {
                let mut instance_errs = types::signature(db, *instance).errors.clone();
                instance_errs.extend_from_slice(&lower::lower(db, *instance).errors);
                if instance_errs.is_empty() {
                    continue;
                }
                errors.append(&mut instance_errs);
                // Remaining type instantiations would mostly repeat these errors.
                break;
            }
        }
        Head::Class(_) => {
            errors.extend(types::generics_errors(db, def));
            let class_errs = types::checked_as(db, def)
                .iter()
                .map(|instance| types::class_errors(db, *instance))
                .find(|errs| !errs.is_empty());
            if let Some(class_errs) = class_errs {
                errors.extend(class_errs);
            }
        }
        Head::Alias(_) => errors.extend(types::alias_errors(db, def)),
        Head::Const { .. } => {}
    }
    errors.extend_from_slice(&lower::check_values(db, def).errors);
    for error in &mut errors {
        if error.span == Span::default() {
            error.span = def.name_span(db);
        }
    }
    errors
}

/// Ensures a module name has a `.py` extension for display in diagnostics and
/// manifests.
pub(crate) fn format_file_name(name: &str) -> String {
    if name.ends_with(".py") {
        name.into()
    } else {
        format!("{name}.py")
    }
}

/// Computes 1-based `(line, column)` (column in UTF-8 bytes) for `offset` in `text`.
pub(crate) fn line_col(text: &str, offset: u32) -> (u32, u32) {
    let clamped = (offset as usize).min(text.len());
    let boundary = text.floor_char_boundary(clamped);
    let before = &text[..boundary];
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let line = before.matches('\n').count() as u32 + 1;
    let column = (before.len() - line_start) as u32 + 1;
    (line, column)
}

pub(crate) fn locate(file: &str, text: &str, base: u32, error: &Error) -> Diagnostic {
    let start = base.saturating_add(error.span.start);
    let end = base.saturating_add(error.span.end);
    let (line, column) = line_col(text, start);
    Diagnostic {
        file: file.into(),
        line,
        column,
        start,
        end,
        message: error.message.clone(),
    }
}
