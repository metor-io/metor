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
    use crate::wasm::system::{Refusal, systems};

    pub(super) fn compile(
        config: &PackConfig,
        source: &Path,
        module: &PackRef,
        library: &PackRef,
        watch: &mut Watch<'_>,
    ) -> Result<Vec<PathBuf>, PackDevError> {
        let mut compiler = Compiler::default();
        compiler.set_file("metor.fsw", include_str!("../wasm/lang/fsw.py"));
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
            added.map_err(|err| PackDevError::Library {
                path,
                reason: err.to_string(),
            })?;
        }
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(source).map_err(PackDevError::read(source))? {
            let path = entry.map_err(PackDevError::read(source))?.path();
            if path.extension().is_some_and(|extension| extension == "py") {
                paths.push(path);
            }
        }
        paths.sort();
        for path in paths {
            let text = std::fs::read_to_string(&path).map_err(PackDevError::read(&path))?;
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            compiler.set_file(&name, text);
        }
        let compiled = compiler
            .compile_project()
            .map_err(|errors| format_python_errors(source, &errors))?;
        let systems = systems(compiled.manifest).map_err(|refusal| {
            let Refusal { at, message } = refusal;
            let output = error_text(source, &at.file, (at.line, at.column), &message);
            PackDevError::Python {
                output: output.into_bytes(),
            }
        })?;
        if systems.is_empty() {
            return Err(PackDevError::NoSystems(source.to_path_buf()));
        }
        let mut staged = vec![module.artifact()];
        if config.native {
            // Compile and link the native library before installing the WASM
            // module so a failed native build does not leave mismatched
            // artifacts behind.
            let lib_path = library.artifact();
            native::compile(config, &compiler, &lib_path, watch)?;
            write(&staged[0], compiled.wasm)?;
            staged.push(lib_path);
        } else {
            write(&staged[0], compiled.wasm)?;
        }
        Ok(staged)
    }

    fn write(to: &Path, bytes: &[u8]) -> Result<(), PackDevError> {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir).map_err(PackDevError::write(dir))?;
        }
        write_atomic(to, bytes).map_err(PackDevError::write(to))
    }

    fn error_text(source: &Path, file: &str, place: (u32, u32), message: &str) -> String {
        let path = source.join(file);
        let (line, column) = place;
        format!(
            "error: {message}\n  --> {}:{line}:{column}\n",
            path.display()
        )
    }

    fn format_python_errors(source: &Path, errors: &[Diagnostic]) -> PackDevError {
        let lines = errors.iter().map(|error| {
            let place = (error.line, error.column);
            error_text(source, &format!("{}.py", error.file), place, &error.message)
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
            Compiler, ExternLibrary, PackConfig, PackDevError, Path, PathBuf, Watch,
            format_python_errors, library_build, write,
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
            let proven = compiler.compile_project_proven(&machine);
            let (object, proof) = proven.map_err(|error| match error {
                NativeError::Source(errors) => {
                    format_python_errors(config.source.as_deref().unwrap_or(to), &errors)
                }
                NativeError::Llvm(reason) => PackDevError::Llvm(reason),
                other => PackDevError::Llvm(other.to_string()),
            })?;
            accept(proof.unproven, config.allow_unproven, &mut watch.warnings)?;
            let used: BTreeSet<_> = object.externs.values().collect();
            let archives = used
                .into_iter()
                .map(|name| match config.libraries.get(name) {
                    Some(ExternLibrary::Crate { dir }) => Ok(library_build(dir, true, watch)?),
                    Some(ExternLibrary::Module(path)) => Err(PackDevError::Library {
                        path: path.clone(),
                        reason: format!(
                            "it has no machine code; name its crate, as in \
                         `{name} = {{ crate = \"..\" }}`"
                        ),
                    }),
                    None => Err(PackDevError::Library {
                        path: to.to_path_buf(),
                        reason: format!("unknown extern library `{name}`"),
                    }),
                });
            let archives = archives.collect::<Result<Vec<_>, _>>()?;
            let work = work_dir(to)?;
            let linked = link(&work.0, &object.bytes, &archives)?;
            copy_atomic(&linked, to).map_err(PackDevError::write(to))
        }

        /// Refuses functions that were not proven, given why, unless the pack
        /// allows them. Then each is a warning.
        fn accept(
            unproven: Vec<(String, String)>,
            allowed: bool,
            warnings: &mut Vec<String>,
        ) -> Result<(), PackDevError> {
            match unproven.first() {
                Some((_, reason)) if !allowed => {
                    return Err(PackDevError::Unproven {
                        reason: reason.clone(),
                        functions: unproven
                            .iter()
                            .map(|(name, _)| format!("`{name}`"))
                            .collect(),
                    });
                }
                _ => {}
            }
            warnings.extend(unproven.into_iter().map(|(name, why)| {
                format!("the machine code of `{name}` was not proven right: {why}")
            }));
            Ok(())
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn test_unproven_code_is_refused_unless_allowed() {
                let unproven = || vec![("f".to_string(), "z3 is missing".to_string())];
                let mut warnings = Vec::new();
                let refused = accept(unproven(), false, &mut warnings);
                let message = refused.expect_err("no proof").to_string();
                assert!(message.contains("`f`") && message.contains("z3 is missing"));
                assert!(warnings.is_empty());

                accept(unproven(), true, &mut warnings).expect("it is allowed");
                assert!(warnings[0].contains("`f`"), "{warnings:?}");
                accept(Vec::new(), false, &mut Vec::new()).expect("all is proven");
            }
        }

        /// A directory beside `to`, removed when this is dropped.
        struct Work(PathBuf);

        impl Drop for Work {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn work_dir(to: &Path) -> Result<Work, PackDevError> {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let mut name = to.as_os_str().to_owned();
            name.push(format!(".link{}.{id}", std::process::id()));
            let dir = PathBuf::from(name);
            std::fs::create_dir_all(&dir).map_err(PackDevError::write(&dir))?;
            Ok(Work(dir))
        }

        fn link(dir: &Path, object: &[u8], archives: &[PathBuf]) -> Result<PathBuf, PackDevError> {
            let (from, to) = (dir.join("pack.o"), dir.join("pack"));
            write(&from, object)?;
            let mut command = linker_command();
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
                let mut combined = output.stderr;
                if !output.stdout.is_empty() {
                    if !combined.is_empty() && !combined.ends_with(b"\n") {
                        combined.push(b'\n');
                    }
                    combined.extend_from_slice(&output.stdout);
                }
                return Err(PackDevError::Link { output: combined });
            }
            Ok(to)
        }

        /// Builds a [`Command`] from `$CC` (defaulting to `cc`), supporting
        /// values that include flags such as `CC="gcc -O2"`.
        fn linker_command() -> Command {
            let Some(cc) = std::env::var_os("CC") else {
                return Command::new("cc");
            };
            if Path::new(&cc).exists() {
                return Command::new(cc);
            }
            if let Some(text) = cc.to_str() {
                let mut parts = text.split_whitespace();
                if let Some(program) = parts.next() {
                    let mut command = Command::new(program);
                    command.args(parts);
                    return command;
                }
            }
            Command::new(cc)
        }
    }
}
