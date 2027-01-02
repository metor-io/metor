//! Makes shared libraries, for a host that loads them while it runs.

use std::ffi::OsStr;
use std::path::Path;

use super::{NativeError, Result};

/// `metor-lang-std`, which `build.rs` compiles.
const STD: &[u8] = include_bytes!(env!("METOR_LANG_STD"));

/// Links an object file with what it uses of `metor-lang-std`. Only what is in the object
/// can be found from outside, so another library can have the same.
pub(super) fn link(object: &[u8]) -> Result<Vec<u8>> {
    let failed = |error: std::io::Error| NativeError::Linker(error.to_string());
    let folder = tempfile::tempdir().map_err(failed)?;
    let paths = ["program.o", "libstd.a", "program.so"].map(|name| folder.path().join(name));
    let [program, std, library] = &paths;
    std::fs::write(program, object).map_err(failed)?;
    std::fs::write(std, STD).map_err(failed)?;
    run(program, std, library)?;
    std::fs::read(library).map_err(failed)
}

/// Runs the linker that is part of this.
#[cfg(not(target_os = "macos"))]
fn run(program: &Path, std: &Path, library: &Path) -> Result<()> {
    let args = [
        "wild".as_ref(),
        "-shared".as_ref(),
        "--gc-sections".as_ref(),
        "--exclude-libs".as_ref(),
        "ALL".as_ref(),
        program.as_os_str(),
        std.as_os_str(),
        "-o".as_ref(),
        library.as_os_str(),
    ];
    let args = args.map(OsStr::to_string_lossy);
    let failed = |error: libwild::error::Error| NativeError::Linker(error.to_string());
    let mut parsed = libwild::Args::new(|| args.iter()).map_err(failed)?;
    parsed.parse(|| args.iter()).map_err(failed)?;
    libwild::run(parsed).map_err(failed)
}

/// Runs Apple's linker, which comes with its command line tools. `cc` finds the rest that
/// it needs.
#[cfg(target_os = "macos")]
fn run(program: &Path, std: &Path, library: &Path) -> Result<()> {
    let output = std::process::Command::new("cc")
        .args(["-dynamiclib", "-Wl,-dead_strip", "-Wl,-load_hidden"])
        .arg(std)
        .arg(program)
        .arg("-o")
        .arg(library)
        .output();
    let output = output.map_err(|error| {
        NativeError::Linker(format!("`cc`, of Xcode's command line tools: {error}"))
    })?;
    match output.status.success() {
        true => Ok(()),
        false => {
            let message = String::from_utf8_lossy(&output.stderr);
            Err(NativeError::Linker(message.into_owned()))
        }
    }
}
