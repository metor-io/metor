//! Makes shared libraries, for a host that loads them while it runs.

use std::path::Path;

use object::Object as _;

use super::{NativeError, Object, Result};

/// `metor-lang-std`, which `build.rs` compiles.
const STD: &[u8] = include_bytes!(env!("METOR_LANG_STD"));

/// Links an object file with what it uses of `metor-lang-std`, and of these other static
/// libraries. Only what is in the object can be found from outside, so another shared
/// library can have the same.
pub(super) fn link(object: Object, libraries: &[&Path]) -> Result<Object> {
    let folder = tempfile::tempdir().map_err(failed)?;
    let paths = ["program.o", "libstd.a", "program.so"].map(|name| folder.path().join(name));
    let [program, std, library] = &paths;
    std::fs::write(program, &object.bytes).map_err(failed)?;
    std::fs::write(std, STD).map_err(failed)?;
    // Ours is last, since one of the others can have `std`.
    run(program, &[libraries, &[std]].concat(), library)?;
    let bytes = std::fs::read(library).map_err(failed)?;
    let file = object::File::parse(&*bytes).map_err(failed)?;
    let missing = file.imports().map_err(failed)?;
    let mut externs = object.externs;
    externs.retain(|name| {
        let mut missing = missing.iter().map(|import| import.name());
        // Mach-O starts each name with a `_`.
        missing.any(|other| other.strip_prefix(b"_").unwrap_or(other) == name.as_bytes())
    });
    Ok(Object {
        bytes,
        externs,
        manifest: object.manifest,
    })
}

fn failed(error: impl ToString) -> NativeError {
    NativeError::Linker(error.to_string())
}

/// Runs the linker that is part of this.
#[cfg(not(target_os = "macos"))]
fn run(program: &Path, libraries: &[&Path], to: &Path) -> Result<()> {
    let flags = [
        "wild",
        "-shared",
        "--gc-sections",
        "--exclude-libs",
        "ALL",
        "-o",
    ];
    let paths = [to, program].into_iter().chain(libraries.iter().copied());
    let paths = paths.map(Path::to_string_lossy);
    let args: Vec<_> = flags.into_iter().map(Into::into).chain(paths).collect();
    let mut parsed = libwild::Args::new(|| args.iter()).map_err(refused)?;
    parsed.parse(|| args.iter()).map_err(refused)?;
    libwild::run(parsed).map_err(refused)
}

#[cfg(not(target_os = "macos"))]
fn refused(error: libwild::error::Error) -> NativeError {
    NativeError::Linker(error.to_string())
}

/// Runs Apple's linker, which comes with its command line tools. `cc` finds the rest that
/// it needs.
#[cfg(target_os = "macos")]
fn run(program: &Path, libraries: &[&Path], to: &Path) -> Result<()> {
    let mut command = std::process::Command::new("cc");
    command.args([
        "-dynamiclib",
        "-Wl,-dead_strip",
        "-Wl,-undefined,dynamic_lookup",
        "-o",
    ]);
    command.args([to, program]);
    for library in libraries {
        command.arg("-Wl,-load_hidden").arg(library);
    }
    let output = command.output().map_err(|error| {
        NativeError::Linker(format!("`cc`, of Xcode's command line tools: {error}"))
    })?;
    match output.status.success() {
        true => Ok(()),
        false => Err(failed(String::from_utf8_lossy(&output.stderr))),
    }
}
