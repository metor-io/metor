//! Compiles programs in the `build.rs` of a crate that links them.

use std::io::Cursor;
use std::path::{Path, PathBuf};

use ar_archive_writer::{
    ArchiveKind, DEFAULT_OBJECT_READER, NewArchiveMember, write_archive_to_stream,
};

use crate::{Compiler, Machine, NativeError};

/// Compiles files for a crate that calls them, in its `build.rs`:
///
/// ```no_run
/// metor_lang_next::Build::new()
///     .file("src/frames.py")
///     .file("src/detumble.py")
///     .existing_type("frames.Imu", "crate::Imu")
///     .compile("control");
/// ```
///
/// The crate then has a function for each that `@export` marks, and the types of those, in
/// a module for each file:
///
/// ```ignore
/// include!(concat!(env!("OUT_DIR"), "/control.rs"));
/// ```
///
/// It also needs `metor-lang-std` as a dependency, with its feature `matrix` if a program
/// multiplies or inverts matrices.
#[derive(Clone, Debug, Default)]
pub struct Build {
    files: Vec<PathBuf>,
    existing: Vec<(String, String)>,
    cpu: Option<String>,
}

impl Build {
    #[must_use]
    pub fn new() -> Self {
        Build::default()
    }

    /// Adds a module, which has the name of its file.
    #[must_use]
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.files.push(path.into());
        self
    }

    /// Uses a type that Rust has already for a class or an enum, instead of a new one.
    /// `name` starts with its module, as in `frames.Imu`, and `path` is one that is good
    /// everywhere, as in `crate::Imu`.
    ///
    /// The crate does not compile if the size, or the place of a field, differs. The fields
    /// need the same names for that, and `path` has to see them. An enum has to have the
    /// same members. **Nothing checks the types of the fields.** For a generic class, the
    /// type takes the same parameters.
    #[must_use]
    pub fn existing_type(mut self, name: impl Into<String>, path: impl Into<String>) -> Self {
        self.existing.push((name.into(), path.into()));
        self
    }

    /// Compiles for this CPU, as LLVM names it, and not for the oldest that the target can
    /// have. A `cortex-m7` has an FPU for `f64`, for one.
    #[must_use]
    pub fn cpu(mut self, name: impl Into<String>) -> Self {
        self.cpu = Some(name.into());
        self
    }

    /// Writes `NAME.rs` to `OUT_DIR`, and has Cargo link the code.
    ///
    /// If something is wrong, this prints that and ends the process.
    pub fn compile(self, name: &str) {
        if let Err(message) = self.try_compile(name) {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }

    fn try_compile(self, name: &str) -> Result<(), String> {
        let variable = |name| std::env::var(name).map_err(|error| format!("`{name}`: {error}"));
        let (out, target) = (PathBuf::from(variable("OUT_DIR")?), variable("TARGET")?);
        let mut compiler = Compiler::default();
        let mut sources = Vec::new();
        for path in &self.files {
            println!("cargo::rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(path);
            let text = text.map_err(|error| format!("{}: {error}", path.display()))?;
            let module = path.file_stem().unwrap_or_default().to_string_lossy();
            compiler.set_file(&module, &*text);
            sources.push((module.into_owned(), path, text));
        }
        let show = |error| match error {
            NativeError::Source(errors) => {
                let lines = errors.into_iter().map(|error| {
                    let mut sources = sources.iter();
                    let source = sources.find(|(module, ..)| *module == error.file);
                    let (_, path, text) = source.expect("nothing else can be wrong");
                    let source = miette::NamedSource::new(path.to_string_lossy(), text.clone());
                    let report = miette::Report::new(error).with_source_code(source);
                    format!("{report:?}")
                });
                lines.collect::<Vec<_>>().join("\n")
            }
            error => error.to_string(),
        };
        let mut machine = Machine::new(&target).map_err(show)?;
        if let Some(cpu) = self.cpu {
            machine.cpu = cpu;
        }
        let module = compiler.rust_module(&self.existing).map_err(show)?;
        let object = compiler.compile_native(&machine).map_err(show)?;
        write(&out.join(format!("{name}.rs")), module.as_bytes())?;
        let archive = archive(&object.bytes, &target).map_err(|error| error.to_string())?;
        write(&out.join(format!("lib{name}.a")), &archive)?;
        println!("cargo::rustc-link-search=native={}", out.display());
        println!("cargo::rustc-link-lib=static={name}");
        Ok(())
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|error| format!("{}: {error}", path.display()))
}

/// Makes a static library, which is what Cargo can link. This needs no `ar`.
fn archive(object: &[u8], target: &str) -> std::io::Result<Vec<u8>> {
    let kind = match target.contains("darwin") {
        true => ArchiveKind::Darwin,
        false => ArchiveKind::Gnu,
    };
    let member = NewArchiveMember::new(object, &DEFAULT_OBJECT_READER, "program.o".into());
    let mut bytes = Cursor::new(Vec::new());
    write_archive_to_stream(&mut bytes, &[member], kind, false, None)?;
    Ok(bytes.into_inner())
}
