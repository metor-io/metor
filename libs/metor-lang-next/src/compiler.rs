//! The compiler's interface.

use std::collections::HashMap;
use std::ops::Range;

use miette::LabeledSpan;
use salsa::{Durability, Setter};

use crate::check;
use crate::db::{Def, Project, SourceFile, defs, export, import_errors, items, line_column};
use crate::flow::flow_errors;
use crate::host::{Entry, entries};
use crate::instances::{function_grows, stack_errors};
use crate::link::link;
use crate::lower::{lower, lower_defaults};
use crate::manifest::Manifest;
use crate::syntax::Error;
use crate::types::{Instance, type_params};

/// Compiles a project, which is a set of modules, and does only what a change
/// makes necessary when it compiles it again.
#[derive(Clone)]
pub struct Compiler {
    pub(crate) db: Db,
}

#[salsa::db]
#[derive(Clone, Default)]
pub(crate) struct Db {
    pub(crate) storage: salsa::Storage<Self>,
}

#[salsa::db]
impl salsa::Database for Db {}

/// A compiled WebAssembly module, and what a host needs to know to call it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub wasm: Vec<u8>,
    pub manifest: Manifest,
}

/// Something that is wrong with the source.
///
/// [`miette`] can show it in the source, which whoever set the file has:
///
/// ```
/// let source = "@export\ndef twice(x: f64) -> f64:\n    return y * 2.0\n";
/// let mut compiler = metor_lang_next::Compiler::default();
/// compiler.set_file("twice", source);
/// for error in compiler.check() {
///     let source = miette::NamedSource::new(&error.file, source);
///     println!("{:?}", miette::Report::new(error).with_source_code(source));
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Diagnostic {
    /// The module's name.
    pub file: String,
    /// Where it starts and ends in the file, in bytes.
    pub start: u32,
    pub end: u32,
    /// From 1.
    pub line: u32,
    /// From 1, in bytes.
    pub column: u32,
    pub message: String,
    /// Other places in the file that it is about.
    pub labels: Vec<Label>,
}

/// What a place has to do with a [`Diagnostic`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Label {
    /// Where it starts and ends in the file, in bytes.
    pub start: u32,
    pub end: u32,
    pub message: String,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Diagnostic {}

/// A range as miette has it.
fn range(start: u32, end: u32) -> Range<usize> {
    start as usize..end as usize
}

impl miette::Diagnostic for Diagnostic {
    fn labels(&self) -> Option<Box<dyn Iterator<Item = LabeledSpan> + '_>> {
        let here = LabeledSpan::new_primary_with_span(None, range(self.start, self.end));
        let others = self.labels.iter().map(|label| {
            LabeledSpan::new_with_span(Some(label.message.clone()), range(label.start, label.end))
        });
        Some(Box::new(std::iter::once(here).chain(others)))
    }
}

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = self.files().iter().map(|file| file.name(&self.db));
        f.debug_struct("Compiler")
            .field("files", &names.collect::<Vec<_>>())
            .finish()
    }
}

impl Default for Compiler {
    fn default() -> Self {
        Compiler::from_db(Db::default())
    }
}

impl Compiler {
    pub(crate) fn from_db(db: Db) -> Self {
        let library = [
            ("prelude", include_str!("prelude.py")),
            ("log", include_str!("log.py")),
            ("math", include_str!("math.py")),
        ];
        let library = library.map(|(name, text)| {
            let file = SourceFile::builder(name.into(), text.into());
            file.durability(Durability::HIGH).new(&db)
        });
        let _ = Project::builder(Vec::new(), library[0], library.into())
            .prelude_durability(Durability::HIGH)
            .library_durability(Durability::HIGH)
            .new(&db);
        Compiler { db }
    }

    fn files(&self) -> &[SourceFile] {
        Project::get(&self.db).files(&self.db)
    }

    /// Adds the module `name`, or replaces its source.
    pub fn set_file(&mut self, name: &str, text: impl Into<String>) {
        let text = text.into();
        let mut files = self.files().iter().copied();
        if let Some(file) = files.find(|file| file.name(&self.db) == name) {
            if file.text(&self.db) != text {
                file.set_text(&mut self.db).to(text);
            }
            return;
        }
        let mut files = self.files().to_vec();
        let at = files.partition_point(|other| other.name(&self.db) < name);
        files.insert(at, SourceFile::new(&self.db, name.into(), text));
        Project::get(&self.db).set_files(&mut self.db).to(files);
    }

    /// Removes the module `name`, if there is one.
    pub fn remove_file(&mut self, name: &str) {
        let mut files = self.files().to_vec();
        files.retain(|file| file.name(&self.db) != name);
        if files.len() != self.files().len() {
            Project::get(&self.db).set_files(&mut self.db).to(files);
        }
    }

    /// Finds all that is wrong, in the order of modules and then positions.
    pub fn check(&self) -> Vec<Diagnostic> {
        self.exported().err().unwrap_or_default()
    }

    /// Compiles all that `@export` marks, in every module.
    ///
    /// # Errors
    ///
    /// Returns what [`check`](Self::check) does, if that is not empty.
    pub fn compile(&self) -> Result<Module, Vec<Diagnostic>> {
        let exported = self.exported()?;
        Ok(deep(|| link(&self.db, &exported)))
    }

    /// Compiles the same to machine code, as an object file to link.
    ///
    /// # Errors
    ///
    /// Returns what [`check`](Self::check) does, if that is not empty, or what is wrong
    /// with the machine.
    #[cfg(feature = "native")]
    pub fn compile_native(
        &self,
        machine: &crate::Machine,
    ) -> Result<crate::Object, crate::NativeError> {
        let exported = self.exported().map_err(crate::NativeError::Source)?;
        deep(|| crate::llvm::object(&self.db, &exported, machine, false))
    }

    /// Compiles the same to a shared library for the machine that this runs on, which a host
    /// can load. It has all it needs of `metor-lang-std`, and of `libraries`, which are static.
    /// The host has to have any other extern. For each export `NAME` it has `NAME_call` too,
    /// which takes what [`Jit::call`](crate::Jit::call) does.
    ///
    /// # Errors
    ///
    /// Returns what [`check`](Self::check) does, if that is not empty, or what the
    /// linker says.
    #[cfg(feature = "shared")]
    pub fn shared_library(
        &self,
        libraries: &[&std::path::Path],
    ) -> Result<crate::Object, crate::NativeError> {
        let exported = self.exported().map_err(crate::NativeError::Source)?;
        deep(|| crate::llvm::shared_library(&self.db, &exported, libraries))
    }

    /// Writes a Rust module that calls an [`Object`](crate::Object) of this. Each of
    /// `existing` is the full name of a class or an enum, such as `frames.Imu`, and the
    /// path of the Rust type to use for it.
    ///
    /// # Errors
    ///
    /// Returns what [`check`](Self::check) does, if that is not empty, or what Rust
    /// cannot have.
    #[cfg(feature = "native")]
    pub fn rust_module(&self, existing: &[(String, String)]) -> Result<String, crate::NativeError> {
        use crate::{NativeError, rust};
        let exported = self.exported().map_err(NativeError::Source)?;
        let module = deep(|| rust::rust(&self.db, &exported, existing));
        module.map_err(|mistake| match mistake {
            rust::Mistake::Source(file, error) => {
                NativeError::Source(vec![locate(&self.db, file, &error)])
            }
            rust::Mistake::Unused(name) => NativeError::Unused(name),
        })
    }

    /// Compiles the same to machine code, and loads it here. `externs` finds the address of
    /// each C function that the program declares.
    ///
    /// # Errors
    ///
    /// Returns what [`check`](Self::check) does, if that is not empty, or what is missing.
    #[cfg(feature = "native")]
    pub fn jit(
        &self,
        optimize: bool,
        externs: &dyn Fn(&str) -> Option<usize>,
    ) -> Result<crate::Jit, crate::NativeError> {
        let exported = self.exported().map_err(crate::NativeError::Source)?;
        deep(|| crate::llvm::jit(&self.db, &exported, optimize, externs))
    }

    #[cfg(feature = "verify")]
    pub(crate) fn db(&self) -> &dyn salsa::Database {
        &self.db
    }

    /// Finds what the module exports, if nothing is wrong.
    pub(crate) fn exported(&self) -> Result<Vec<Entry<'_>>, Vec<Diagnostic>> {
        deep(|| self.check_all())
    }

    /// Finds what is wrong with the definitions of a file.
    pub(crate) fn file_errors(&self, file: SourceFile) -> impl Iterator<Item = Diagnostic> {
        let db = &self.db;
        let errors = defs(db, file)
            .iter()
            .flat_map(move |def| definition_errors(db, *def));
        errors.map(move |error| locate(db, file, error))
    }

    fn check_all(&self) -> Result<Vec<Entry<'_>>, Vec<Diagnostic>> {
        let db = &self.db;
        let mut found = Vec::new();
        for &file in self.files() {
            let absolute = items(db, file).errors.iter().chain(import_errors(db, file));
            found.extend(absolute.map(|error| locate(db, file, error)));
            found.extend(self.file_errors(file));
        }
        let all = self.files().iter().flat_map(|file| defs(db, *file));
        let mut exported: Vec<Entry<'_>> = Vec::new();
        let mut names = HashMap::new();
        // One with other versions cannot be exported, which is reported already.
        let marked = all.filter(|def| export(db, **def).is_some() && def.version(db).is_none());
        for &def in marked {
            for entry in entries(db, def) {
                let Some((runs, by)) = names.insert(entry.name.clone(), (entry.runs, def)) else {
                    exported.push(entry);
                    continue;
                };
                // Two functions can take a class, which has one constructor.
                if runs != entry.runs {
                    let (name, other) = (&entry.name, by.file(db).name(db));
                    let message = format!("`{other}` already exports `{name}`");
                    let error = Error::new(def.name_span(db), message);
                    found.push(locate(db, def.file(db), &error));
                }
            }
        }
        if found.is_empty() {
            return Ok(exported);
        }
        found.sort();
        found.dedup();
        Err(found)
    }
}

/// Finds what is wrong with one definition.
#[salsa::tracked(returns(ref))]
fn definition_errors<'db>(db: &'db dyn salsa::Database, def: Def<'db>) -> Vec<Error> {
    let mut errors = check::type_errors(db, def);
    let Some(function) = lower(db, Instance::generic(db, def)) else {
        return errors;
    };
    if def.has_body(db) {
        errors.extend(flow_errors(db, def, function));
    }
    if type_params(db, def).is_empty() {
        if let Some(function) = lower_defaults(db, def) {
            errors.extend(flow_errors(db, def, function));
        }
        errors.extend(stack_errors(db, def));
    } else if function_grows(db, def) {
        let name = def.name(db);
        let message = format!("`{name}` calls itself with ever larger types");
        errors.push(Error::new(def.name_span(db), message));
    }
    errors
}

/// Runs `f` with room to recurse as deep as the parser lets source nest,
/// however small this thread's stack is.
pub(crate) fn deep<R>(f: impl FnOnce() -> R) -> R {
    // Only the pages that are used take memory.
    #[cfg(not(target_family = "wasm"))]
    const STACK: usize = 256 << 20;
    #[cfg(not(target_family = "wasm"))]
    return stacker::maybe_grow(STACK / 2, STACK, f);
    #[cfg(target_family = "wasm")]
    f()
}

fn locate(db: &Db, file: SourceFile, error: &Error) -> Diagnostic {
    let start = error.span.start().into();
    let (line, column) = line_column(db, file, start);
    let labels = error.labels.iter().map(|(span, message)| Label {
        start: span.start().into(),
        end: span.end().into(),
        message: message.clone(),
    });
    Diagnostic {
        file: file.name(db).into(),
        start,
        end: error.span.end().into(),
        line,
        column,
        message: error.message.clone(),
        labels: labels.collect(),
    }
}
