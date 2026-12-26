//! Builds packs written in Python for `metor pack dev`.
//!
//! A pack compiles to a WASM module, and if it asks to, also to machine code
//! in a shared library. Making that needs a C linker, and cargo for each
//! [`ExternLibrary::Crate`]. nox is in the host.

use std::path::{Path, PathBuf};

use super::cargo::{PackConfig, Watch};
use super::pack_dev::PackDevError;
use crate::dl::{Pack, PackKind, PackRef};

/// Compiles the pack to the artifacts `reference` names, and opens it. The
/// returned pack is the module.
pub(super) fn stage(
    config: &PackConfig,
    source: &Path,
    reference: &PackRef,
    watch: &mut Watch<'_>,
) -> Result<(Pack, Vec<PathBuf>), PackDevError> {
    let library = PackRef {
        kind: PackKind::Dylib,
        ..reference.clone()
    };
    if config.native && crate::dl::is_loaded(&library.artifact()) {
        return Err(PackDevError::AlreadyLoaded(library.artifact()));
    }
    let staged = compile(config, source, reference, &library, watch)?;
    let pack = reference.open()?;
    if config.native && library.open()?.descriptor() != pack.descriptor() {
        return Err(PackDevError::DescriptorMismatch);
    }
    Ok((pack, staged))
}

#[cfg(not(feature = "lang"))]
fn compile(
    _config: &PackConfig,
    _source: &Path,
    _module: &PackRef,
    _library: &PackRef,
    _watch: &mut Watch<'_>,
) -> Result<Vec<PathBuf>, PackDevError> {
    Err(PackDevError::NoCompiler)
}

#[cfg(feature = "lang")]
use lang::compile;

#[cfg(feature = "lang")]
mod lang {
    use metor_lang::{Compiler, Diagnostic};

    use super::super::cargo::{ExternLibrary, library_build};
    use super::super::pack_dev::check_wasm32;
    use super::{PackConfig, PackDevError, PackRef, Path, PathBuf, Watch};
    use crate::dl::store::write_atomic;

    pub(super) fn compile(
        config: &PackConfig,
        source: &Path,
        module: &PackRef,
        library: &PackRef,
        watch: &mut Watch<'_>,
    ) -> Result<Vec<PathBuf>, PackDevError> {
        let mut compiler = Compiler::default();
        for (name, library) in &config.libraries {
            let path = match library {
                ExternLibrary::Module(path) => path.clone(),
                ExternLibrary::Crate { dir } => {
                    check_wasm32(dir)?;
                    library_build(dir, false, watch)?
                }
            };
            let wasm = std::fs::read(&path).map_err(PackDevError::read(&path))?;
            let added = compiler.set_library(name, &wasm);
            added.map_err(|reason| PackDevError::Library { path, reason })?;
        }
        for entry in std::fs::read_dir(source).map_err(PackDevError::read(source))? {
            let path = entry.map_err(PackDevError::read(source))?.path();
            if path.extension().is_none_or(|extension| extension != "py") {
                continue;
            }
            let text = std::fs::read_to_string(&path).map_err(PackDevError::read(&path))?;
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            compiler.set_file(&name, text);
        }
        let compiled = compiler
            .compile_systems()
            .map_err(|errors| python(source, &errors))?;
        if compiled.manifest.systems.is_empty() {
            return Err(PackDevError::NoSystems(source.to_path_buf()));
        }
        let mut staged = vec![module.artifact()];
        write(&staged[0], compiled.wasm)?;
        if config.native {
            staged.push(library.artifact());
            native::compile(config, &compiler, &staged[1], watch)?;
        }
        Ok(staged)
    }

    fn write(to: &Path, bytes: &[u8]) -> Result<(), PackDevError> {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(PackDevError::write(dir))?;
        }
        write_atomic(to, bytes).map_err(PackDevError::write(to))
    }

    fn python(source: &Path, errors: &[Diagnostic]) -> PackDevError {
        let lines = errors.iter().map(|error| {
            let path = source.join(format!("{}.py", error.file));
            let place = format!("{}:{}:{}", path.display(), error.line, error.column);
            format!("error: {}\n  --> {place}\n", error.message)
        });
        PackDevError::Python {
            output: lines.collect::<String>().into_bytes(),
        }
    }

    #[cfg(not(feature = "lang-native"))]
    mod native {
        use super::{Compiler, PackConfig, PackDevError, Path, Watch};

        pub(super) fn compile(
            _config: &PackConfig,
            _compiler: &Compiler,
            _to: &Path,
            _watch: &mut Watch<'_>,
        ) -> Result<(), PackDevError> {
            Err(PackDevError::NoNativeCompiler)
        }
    }

    #[cfg(feature = "lang-native")]
    mod native {
        use std::collections::BTreeSet;
        use std::process::Command;

        use metor_lang::{Machine, NativeError};

        use super::{
            Compiler, ExternLibrary, PackConfig, PackDevError, Path, PathBuf, Watch, library_build,
            python, write,
        };
        use crate::dl::store::copy_atomic;
        use crate::dl::triple;

        /// Compiles to machine code, and links it into the library `to`.
        pub(super) fn compile(
            config: &PackConfig,
            compiler: &Compiler,
            to: &Path,
            watch: &mut Watch<'_>,
        ) -> Result<(), PackDevError> {
            let machine = Machine {
                triple: triple(),
                optimize: true,
            };
            let proven = compiler.compile_systems_proven(&machine);
            let (object, proof) = proven.map_err(|error| match error {
                NativeError::Source(errors) => {
                    python(config.source.as_deref().unwrap_or(to), &errors)
                }
                NativeError::Llvm(reason) => PackDevError::Llvm(reason),
            })?;
            for (name, why) in &proof.unproven {
                let warning = format!("the machine code of `{name}` was not proven right: {why}");
                watch.warnings.push(warning);
            }
            let used: BTreeSet<_> = object.externs.values().collect();
            let archives = used.into_iter().map(|name| match &config.libraries[name] {
                ExternLibrary::Crate { dir } => Ok(library_build(dir, true, watch)?),
                ExternLibrary::Module(path) => Err(PackDevError::Library {
                    path: path.clone(),
                    reason: format!(
                        "it has no machine code; name its crate, as in \
                         `{name} = {{ crate = \"..\" }}`"
                    ),
                }),
            });
            let archives = archives.collect::<Result<Vec<_>, _>>()?;
            let work = work_dir(to)?;
            let linked = link(&work.0, &object.bytes, &archives)?;
            copy_atomic(&linked, to).map_err(PackDevError::write(to))
        }

        /// A directory beside `to`, removed when this is dropped.
        struct Work(PathBuf);

        impl Drop for Work {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn work_dir(to: &Path) -> Result<Work, PackDevError> {
            let mut name = to.as_os_str().to_owned();
            name.push(format!(".link{}", std::process::id()));
            let dir = PathBuf::from(name);
            std::fs::create_dir_all(&dir).map_err(PackDevError::write(&dir))?;
            Ok(Work(dir))
        }

        fn link(dir: &Path, object: &[u8], archives: &[PathBuf]) -> Result<PathBuf, PackDevError> {
            let (from, to) = (dir.join("pack.o"), dir.join("pack"));
            write(&from, object)?;
            let linker = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
            let mut command = Command::new(linker);
            command.arg("-o").arg(&to).arg(&from).args(archives);
            if cfg!(target_os = "macos") {
                command.args(["-dynamiclib", "-Wl,-dead_strip"]);
            } else {
                // Keeps the archives' copy of `std` apart from the host's, and
                // fails now if anything is missing.
                command.args(["-shared", "-Wl,--exclude-libs,ALL", "-Wl,-Bsymbolic"]);
                // `-S` drops debug information, which is most of `std`.
                command.args(["-Wl,--gc-sections", "-Wl,-z,defs", "-Wl,-S"]);
                if !archives.is_empty() {
                    command.args(["-lgcc_s", "-lpthread", "-ldl", "-lm", "-lc"]);
                }
            }
            let output = command.output().map_err(PackDevError::NoLinker)?;
            if !output.status.success() {
                return Err(PackDevError::Link {
                    output: output.stderr,
                });
            }
            Ok(to)
        }
    }
}
