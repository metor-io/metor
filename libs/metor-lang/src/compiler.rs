//! The compiler's interface.

use std::collections::{BTreeMap, HashMap, HashSet};

use salsa::{Durability, Setter};

use crate::db::{Def, Instance, Project, SourceFile, defs, import_errors, items};
use crate::library::{Library, NOX};
use crate::link::{self, Linked};
#[cfg(feature = "native")]
use crate::llvm::{self, Jit, Machine, Object};
use crate::manifest::Manifest;
use crate::syntax::{Bound, Error, Head, Span};
#[cfg(all(feature = "native", feature = "verify"))]
use crate::verify::prove::{Origin, Proof, prove, text};
use crate::{lower, types};

/// A compiler that keeps its work between calls, and redoes only what a
/// change affects.
#[derive(Clone)]
pub struct Compiler {
    pub(crate) db: Db,
    files: BTreeMap<String, SourceFile>,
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
        Compiler::with(Db::default())
    }
}

/// A compiled module.
#[derive(Clone, Copy, Debug)]
pub struct Module<'a> {
    pub wasm: &'a [u8],
    pub manifest: &'a Manifest,
}

impl<'a> From<&'a Linked> for Module<'a> {
    fn from(linked: &'a Linked) -> Self {
        Module {
            wasm: &linked.wasm,
            manifest: &linked.manifest,
        }
    }
}

/// One reason the project was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    /// From 1.
    pub line: u32,
    /// From 1, in bytes.
    pub column: u32,
    /// The byte range in the file.
    pub start: u32,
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
        write!(f, "{file}.py:{line}:{column}: {message}")
    }
}

/// Why there is no machine code.
#[cfg(feature = "native")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NativeError {
    /// The project was refused.
    Source(Vec<Diagnostic>),
    /// LLVM failed.
    Llvm(String),
}

#[cfg(feature = "native")]
impl From<Vec<Diagnostic>> for NativeError {
    fn from(errors: Vec<Diagnostic>) -> Self {
        NativeError::Source(errors)
    }
}

#[cfg(feature = "native")]
impl From<String> for NativeError {
    fn from(error: String) -> Self {
        NativeError::Llvm(error)
    }
}

impl Compiler {
    pub(crate) fn with(db: Db) -> Self {
        let prelude = include_str!("prelude.py").into();
        let prelude = SourceFile::builder("prelude".into(), prelude)
            .durability(Durability::HIGH)
            .new(&db);
        let _ = Project::builder(Vec::new(), prelude, vec![NOX.clone()])
            .prelude_durability(Durability::HIGH)
            .libraries_durability(Durability::HIGH)
            .new(&db);
        Compiler {
            db,
            files: BTreeMap::new(),
        }
    }

    /// Adds the module `name`, or replaces its source.
    pub fn set_file(&mut self, name: &str, text: impl Into<String>) {
        let text = text.into();
        if let Some(file) = self.files.get(name) {
            if file.text(&self.db) != text {
                file.set_text(&mut self.db).to(text);
            }
            return;
        }
        let file = SourceFile::new(&self.db, name.into(), text);
        self.files.insert(name.into(), file);
        self.sync();
    }

    /// Removes the module `name`, if there is one.
    pub fn remove_file(&mut self, name: &str) {
        if self.files.remove(name).is_some() {
            self.sync();
        }
    }

    /// Adds the compiled WASM module that `@extern("name.function")` calls
    /// into, or replaces it.
    ///
    /// # Errors
    ///
    /// Returns why functions cannot be copied out of it.
    pub fn set_library(&mut self, name: &str, wasm: &[u8]) -> Result<(), String> {
        let library = Library::read(name, wasm)?;
        let project = Project::get(&self.db);
        let mut libraries = project.libraries(&self.db).to_vec();
        libraries.retain(|other| other.name != name);
        libraries.push(library);
        project.set_libraries(&mut self.db).to(libraries);
        Ok(())
    }

    fn sync(&mut self) {
        let files = self.files.values().copied().collect();
        Project::get(&self.db).set_files(&mut self.db).to(files);
    }

    #[cfg(feature = "verify")]
    pub(crate) fn file(&self, name: &str) -> Option<SourceFile> {
        self.files.get(name).copied()
    }

    /// Checks every module, returning what is wrong in source order.
    pub fn check(&self) -> Vec<Diagnostic> {
        let files = self.files.values();
        let mut errors: Vec<_> = files.flat_map(|file| self.check_file(*file)).collect();
        if errors.is_empty() {
            errors = self.check_instances();
        }
        errors
    }

    /// Checks each version of a generic function that the project uses. Little
    /// can be wrong that checking the function itself did not find.
    fn check_instances(&self) -> Vec<Diagnostic> {
        let db = &self.db;
        let mut waiting: Vec<Instance<'_>> = Vec::new();
        for file in self.files.values() {
            for def in defs(db, *file) {
                waiting.extend(&lower::check_values(db, *def).instances);
                if let [plain] = &types::checked_as(db, *def)[..]
                    && plain.args(db).is_empty()
                {
                    waiting.extend(&lower::lower(db, *plain).instances);
                }
            }
        }
        let mut seen = HashSet::new();
        let mut errors = Vec::new();
        while let Some(instance) = waiting.pop() {
            if !seen.insert(instance) {
                continue;
            }
            let lowered = lower::lower(db, instance);
            waiting.extend(&lowered.instances);
            let (def, name) = (instance.def(db), instance.display(db));
            let file = def.file(db);
            for error in &lowered.errors {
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
        errors.sort_by(|a, b| (&a.file, a.start, &a.message).cmp(&(&b.file, b.start, &b.message)));
        errors
    }

    pub(crate) fn check_file(&self, file: SourceFile) -> Vec<Diagnostic> {
        let db = &self.db;
        let items = items(db, file);
        let mut errors: Vec<(u32, &Error)> = Vec::new();
        errors.extend(items.errors.iter().map(|error| (0, error)));
        errors.extend(import_errors(db, file).iter().map(|error| (0, error)));
        let checked: Vec<_> = items
            .defs
            .iter()
            .map(|def| (def, def_errors(db, *def)))
            .collect();
        for (def, found) in &checked {
            errors.extend(found.iter().map(|error| (def.start(db), error)));
        }
        let text = file.text(db);
        let mut diagnostics: Vec<_> = errors
            .into_iter()
            .map(|(base, error)| locate(file.name(db), text, base, error))
            .collect();
        diagnostics.sort_by_key(|d| (d.start, d.end));
        diagnostics.dedup();
        diagnostics
    }

    /// Compiles the module `name` and everything it calls.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with any module, or one [`Diagnostic`] if there
    /// is no module `name`.
    pub fn compile(&self, name: &str) -> Result<Module<'_>, Vec<Diagnostic>> {
        let Some(file) = self.files.get(name) else {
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
        Ok(link::link(&self.db, *file).into())
    }

    /// Compiles every system in the project into one module, which exports
    /// only them.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with any module, or each system whose name
    /// another module's system has.
    pub fn compile_systems(&self) -> Result<Module<'_>, Vec<Diagnostic>> {
        let mut errors = self.check();
        if errors.is_empty() {
            errors = self.repeated_systems();
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(link::link_systems(&self.db, Project::get(&self.db)).into())
    }

    /// Compiles the module `name`, and everything it calls, to machine code.
    /// [`native`](crate::native) says how to call it.
    ///
    /// # Errors
    ///
    /// Returns what is wrong with any module, or what LLVM cannot do.
    #[cfg(feature = "native")]
    pub fn compile_native(&self, name: &str, machine: &Machine) -> Result<Object, NativeError> {
        self.compile(name)?;
        let file = self.files.get(name).copied();
        Ok(llvm::object(&self.db, file, machine, |_| Ok(()))?)
    }

    /// Compiles every system in the project to machine code.
    ///
    /// # Errors
    ///
    /// As for [`compile_native`](Self::compile_native) and
    /// [`compile_systems`](Self::compile_systems).
    #[cfg(feature = "native")]
    pub fn compile_systems_native(&self, machine: &Machine) -> Result<Object, NativeError> {
        self.compile_systems()?;
        Ok(llvm::object(&self.db, None, machine, |_| Ok(()))?)
    }

    /// As [`compile_native`](Self::compile_native), but also proves that what
    /// LLVM is given does what the program says. See
    /// [`prove`](crate::verify::prove).
    ///
    /// # Errors
    ///
    /// Also returns what LLVM was told to do differently.
    #[cfg(all(feature = "native", feature = "verify"))]
    pub fn compile_proven(
        &self,
        name: &str,
        machine: &Machine,
    ) -> Result<(Object, Proof), NativeError> {
        self.compile(name)?;
        self.proven(self.files.get(name).copied(), machine)
    }

    /// The same for [`compile_systems_native`](Self::compile_systems_native).
    ///
    /// # Errors
    ///
    /// As for [`compile_proven`](Self::compile_proven).
    #[cfg(all(feature = "native", feature = "verify"))]
    pub fn compile_systems_proven(
        &self,
        machine: &Machine,
    ) -> Result<(Object, Proof), NativeError> {
        self.compile_systems()?;
        self.proven(None, machine)
    }

    #[cfg(all(feature = "native", feature = "verify"))]
    fn proven(
        &self,
        file: Option<SourceFile>,
        machine: &Machine,
    ) -> Result<(Object, Proof), NativeError> {
        let mut proof = Proof::default();
        let object = llvm::object(&self.db, file, machine, |built| {
            proof = prove(&Origin::new(&self.db, built), &text(built))?;
            Ok(())
        })?;
        Ok((object, proof))
    }

    /// Compiles the module `name` into this process. `externs` gives the
    /// address of each library function it calls.
    ///
    /// # Errors
    ///
    /// As for [`compile_native`](Self::compile_native).
    #[cfg(feature = "native")]
    pub fn jit(
        &self,
        name: &str,
        optimize: bool,
        externs: &dyn Fn(&str) -> Option<usize>,
    ) -> Result<Jit, NativeError> {
        self.compile(name)?;
        let file = self.files.get(name).copied();
        Ok(llvm::jit(&self.db, file, optimize, externs)?)
    }

    fn repeated_systems(&self) -> Vec<Diagnostic> {
        let db = &self.db;
        let mut names = HashMap::new();
        let mut errors = Vec::new();
        for file in self.files.values() {
            for def in defs(db, *file)
                .iter()
                .filter(|def| link::is_system(db, **def))
            {
                let first = *names.entry(def.name(db)).or_insert(*file);
                if first != *file {
                    let (name, first) = (def.name(db), first.name(db));
                    let error = Error {
                        span: def.name_span(db),
                        message: format!("`{first}` already has a system named `{name}`"),
                    };
                    errors.push(locate(file.name(db), file.text(db), def.start(db), &error));
                }
            }
        }
        errors
    }
}

fn def_errors<'db>(db: &'db Db, def: Def<'db>) -> Vec<Error> {
    let mut errors = def.syntax_errors(db).to_vec();
    match def.head(db) {
        Head::Function(head) => {
            errors.extend(types::generics_errors(db, def));
            for instance in types::checked_as(db, def) {
                let mut found = types::signature(db, *instance).errors.clone();
                found.extend_from_slice(&lower::lower(db, *instance).errors);
                if found.is_empty() {
                    continue;
                }
                for (i, param) in (0..).zip(&head.generics) {
                    if param.bound == Bound::Size {
                        let size = (types::STAND_IN + i).to_string();
                        for error in &mut found {
                            let message = error
                                .message
                                .replace(&format!("Literal[{size}]"), &param.name);
                            error.message = message.replace(&size, &param.name);
                        }
                    }
                }
                errors.append(&mut found);
                // The rest would mostly repeat these for other types.
                break;
            }
        }
        Head::Class(_) => errors.extend(types::class_errors(db, def)),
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

fn locate(file: &str, text: &str, base: u32, error: &Error) -> Diagnostic {
    let (start, end) = (base + error.span.start, base + error.span.end);
    let before = text.get(..start as usize).unwrap_or(text);
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    Diagnostic {
        file: file.into(),
        line: before.matches('\n').count() as u32 + 1,
        column: (before.len() - line_start) as u32 + 1,
        start,
        end,
        message: error.message.clone(),
    }
}
