//! `metor pack dev` builds a pack and writes its editable Python module.
//!
//! The module is written to `.metor/` next to the pack so a target in the same
//! workspace can import it without installing a wheel. A pack with
//! `wasm = true` is also built as a WebAssembly module and verified against the
//! native library.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use super::cargo::{CargoError, PackConfig, Watch, cargo_build, wasm_build};
use super::doctor::Status;
use super::module::{render, render_wasm_only};
use super::ui::Ui;
use super::ui::caps::Depth;
use super::ui::event::{Event, LogLine, Phase, PhaseState, Source, Verb};
use crate::dl::store::{copy_atomic, write_atomic};
use crate::dl::{DlPack, Pack, PackError, PackKind, PackRef, cdylib_name, triple};
use crate::pack::def::PackDef;
use metor_proto_wkt::LogLevel;

/// Serializes `pack_dev` calls, which would race on the same `.metor` output
/// and on the libraries this process has loaded.
static BUILD: Mutex<()> = Mutex::new(());

/// An error building a pack or writing its editable module.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum PackDevError {
    #[error("reading {path}: {source}")]
    #[diagnostic(code(M0401))]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("writing {path}: {source}")]
    #[diagnostic(code(M0402))]
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("reading {path}: {source}")]
    #[diagnostic(code(M0403))]
    Toml {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("the params schema of `{system}` did not decode: {source}")]
    #[diagnostic(code(M0404))]
    Schema {
        system: String,
        source: serde_json::Error,
    },
    #[error("system `{system}` has an input port and a param both named `{name}`")]
    #[diagnostic(code(M0405), help("rename the param or the port"))]
    NameClash { system: String, name: String },
    #[error("rendering the module: {0}")]
    #[diagnostic(code(M0406))]
    Template(#[from] minijinja::Error),
    #[error(transparent)]
    #[diagnostic(transparent)]
    Cargo(#[from] CargoError),
    #[error(transparent)]
    #[diagnostic(transparent)]
    Pack(#[from] PackError),
    #[error("{0} is already loaded; restart the process before rebuilding this pack")]
    #[diagnostic(code(M0407))]
    AlreadyLoaded(PathBuf),
    #[error("the module describes other systems than the library")]
    #[diagnostic(code(M0408))]
    DescriptorMismatch,
    #[error(
        "system `{system}` has invalid port grouping at `{port}`{}",
        other.as_ref().map(|other| format!(" (clashes with `{other}`)")).unwrap_or_default()
    )]
    #[diagnostic(
        code(M0409),
        help("rename the port or the fields that name the ports under it")
    )]
    PortShape {
        system: String,
        port: String,
        other: Option<String>,
    },
    #[error("the pack builds as wasm, and the wasm32 target is not installed")]
    #[diagnostic(code(M0413), help("rustup target add {}", crate::dl::WASM_TRIPLE))]
    NoWasmTarget,
    #[error("the pack's Python did not compile")]
    #[diagnostic(code(M0414), help("the compiler's errors are above"))]
    Python {
        /// The compiler's errors, for the caller to show.
        output: Vec<u8>,
    },
    #[error("{0} holds no `@system`")]
    #[diagnostic(
        code(M0415),
        help("`source` names the directory of the pack's .py files")
    )]
    NoSystems(PathBuf),
    #[error("the library {} cannot be linked: {reason}", .path.display())]
    #[diagnostic(
        code(M0417),
        help(
            "`[tool.metor.pack.libraries]` names a module built for wasm32-unknown-unknown, or a crate"
        )
    )]
    Library { path: PathBuf, reason: String },
    #[error("this metor was built without the Python compiler")]
    #[diagnostic(code(M0416), help("build metor-fsw-3 with its `lang` feature"))]
    NoCompiler,
    #[error("this metor was built without LLVM, which `native = true` needs")]
    #[diagnostic(
        code(M0418),
        help("build metor-fsw-3 with its `lang-native` feature, or drop `native`")
    )]
    NoNativeCompiler,
    #[error("LLVM did not compile the pack: {0}")]
    #[diagnostic(code(M0418))]
    Llvm(String),
    #[error("the machine code of {} was not proven right: {reason}", functions.join(", "))]
    #[diagnostic(
        code(M0430),
        help(
            "install z3 if it is missing; to accept this code anyway, set `allow-unproven = true` in `[tool.metor.pack]`"
        )
    )]
    Unproven {
        functions: Vec<String>,
        /// Why the first of them was not.
        reason: String,
    },
    #[error("running the linker: {0}")]
    #[diagnostic(code(M0419), help("install a C compiler, or name one in `CC`"))]
    NoLinker(#[source] std::io::Error),
    #[error("the pack's machine code did not link")]
    #[diagnostic(code(M0419), help("the linker's errors are above"))]
    Link {
        /// The linker's errors, for the caller to show.
        output: Vec<u8>,
    },
}

impl PackDevError {
    #[cfg(feature = "lang")]
    pub(super) fn read(path: &Path) -> impl FnOnce(std::io::Error) -> Self + '_ {
        |source| Self::Read {
            path: path.to_path_buf(),
            source,
        }
    }

    /// Returns a closure that turns an IO error into a `Write` error for
    /// `path`.
    pub(super) fn write(path: &Path) -> impl FnOnce(std::io::Error) -> Self + '_ {
        |source| Self::Write {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Builds the pack at `root` and writes its module to
/// `<root>/.metor/<module>/`, reporting the build as a phase on `ui`.
///
/// Only one call runs at a time. A library this process has already loaded
/// cannot be replaced, so rebuilding it requires a new process. With
/// `--verbose`, the written paths follow cargo's output.
pub fn pack_dev(root: &Path, ui: &Ui) -> Result<(), PackDevError> {
    let _build = BUILD.lock().unwrap_or_else(|e| e.into_inner());
    let config = PackConfig::read(root)?;
    let phase = |state: PhaseState<'_>| {
        ui.emit(Event::Phase(Phase {
            verb: Verb::BUILD,
            subject: &config.module,
            state,
        }))
    };
    let started = Instant::now();
    phase(PhaseState::Started);
    let mut done = 0;
    let mut watch = Watch {
        verbose: ui.verbose,
        color: ui.caps.depth != Depth::None,
        artifact: Box::new(|name: &str| {
            done += 1;
            phase(PhaseState::Progress {
                done,
                current: name,
            });
        }),
        warnings: Vec::new(),
    };
    match build(root, &config, &mut watch) {
        Ok(written) => {
            phase(PhaseState::Done(started.elapsed()));
            for warning in &watch.warnings {
                warn(ui, warning);
            }
            if ui.verbose {
                list(&written, ui);
            }
            Ok(())
        }
        Err(error) => {
            phase(PhaseState::Failed);
            if let PackDevError::Cargo(CargoError::Cargo { output, .. })
            | PackDevError::Python { output }
            | PackDevError::Link { output } = &error
            {
                ui.emit(Event::Output(output));
            }
            Err(error)
        }
    }
}

fn warn(ui: &Ui, message: &str) {
    ui.emit(Event::Log(&LogLine {
        elapsed: None,
        level: LogLevel::Warn,
        source: Source {
            target: None,
            system: "pack",
        },
        message,
        fields: &[],
    }));
}

/// Shows each path in `written`, one per line.
fn list(written: &[PathBuf], ui: &Ui) {
    for path in written {
        ui.emit(Event::Output(
            format!("    {}\n", path.display()).as_bytes(),
        ));
    }
}

/// Builds the pack and writes its module. Returns the paths written.
fn build(
    root: &Path,
    config: &PackConfig,
    watch: &mut Watch<'_>,
) -> Result<Vec<PathBuf>, PackDevError> {
    let module = root.join(".metor").join(&config.module);
    let mut reference = PackRef::dylib(config.id.clone(), config.lib.clone(), module.join("_libs"));
    if let Some(source) = &config.source {
        reference.kind = PackKind::Wasm(Default::default());
        let (pack, staged) = super::pack_lang::stage(config, source, &reference, watch)?;
        let text = if config.native {
            render(&reference, pack.descriptor())?
        } else {
            render_wasm_only(&reference, pack.descriptor())?
        };
        return write_module(&module, &text, staged);
    }
    let libs = reference.libs.join(triple());
    let dylib = libs.join(cdylib_name(&config.lib));
    if crate::dl::is_loaded(&dylib) {
        return Err(PackDevError::AlreadyLoaded(dylib));
    }
    let built = cargo_build(&config.krate, root, watch)?;
    std::fs::create_dir_all(&libs).map_err(PackDevError::write(&libs))?;
    copy_atomic(&built, &dylib).map_err(PackDevError::write(&dylib))?;
    // SAFETY: this library was just built from the pack crate, against this
    // pack ABI.
    let pack = Pack::Dl(unsafe { DlPack::open(&dylib) }?);
    let mut staged = vec![dylib];
    if config.wasm {
        reference.kind = PackKind::Wasm(Default::default());
        staged.push(stage_module(
            config,
            root,
            &reference,
            pack.descriptor(),
            watch,
        )?);
    }
    let text = render(&reference, pack.descriptor())?;
    write_module(&module, &text, staged)
}

fn write_module(
    module: &Path,
    text: &str,
    staged: Vec<PathBuf>,
) -> Result<Vec<PathBuf>, PackDevError> {
    let init = module.join("__init__.py");
    write_atomic(&init, text.as_bytes()).map_err(PackDevError::write(&init))?;
    let typed = module.join("py.typed");
    write_atomic(&typed, b"").map_err(PackDevError::write(&typed))?;
    Ok([init, typed].into_iter().chain(staged).collect())
}

/// Checks that cargo can build for wasm in `dir`.
pub(super) fn check_wasm32(dir: &Path) -> Result<(), PackDevError> {
    match super::doctor::wasm32(dir).status {
        Status::Ok => Ok(()),
        _ => Err(PackDevError::NoWasmTarget),
    }
}

/// Builds the pack as a wasm module and copies it to where `reference`
/// expects it.
///
/// Returns an error if the module's descriptor differs from the native
/// library's.
fn stage_module(
    config: &PackConfig,
    root: &Path,
    reference: &PackRef,
    library: &PackDef,
    watch: &mut Watch<'_>,
) -> Result<PathBuf, PackDevError> {
    check_wasm32(root)?;
    let built = wasm_build(&config.krate, root, watch)?;
    let staged = reference.artifact();
    if let Some(dir) = staged.parent() {
        std::fs::create_dir_all(dir).map_err(PackDevError::write(dir))?;
    }
    copy_atomic(&built, &staged).map_err(PackDevError::write(&staged))?;
    let pack = reference.open()?;
    if pack.descriptor() != library {
        return Err(PackDevError::DescriptorMismatch);
    }
    Ok(staged)
}
