//! Builds packs with cargo and reads their `pyproject.toml` settings.
//!
//! A pack builds as a native cdylib, and optionally as a wasm module too.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::pack_dev::PackDevError;
use crate::dl::WASM_TRIPLE;

/// An error building a pack's cdylib or wasm module.
#[derive(Debug, thiserror::Error, miette::Diagnostic)]
pub enum CargoError {
    #[error("running cargo: {0}")]
    #[diagnostic(code(M0410), help("is cargo on your PATH?"))]
    Spawn(#[from] std::io::Error),
    #[error("cargo build failed: {status}")]
    #[diagnostic(code(M0411), help("cargo's errors are above"))]
    Cargo {
        status: ExitStatus,
        /// The compiler's errors as cargo renders them, or cargo's stderr
        /// if it reported none, for the caller to show.
        output: Vec<u8>,
    },
    #[error("cargo built no {0} for `{1}`")]
    #[diagnostic(code(M0412), help("check `crate-type` in the crate's Cargo.toml"))]
    NoArtifact(&'static str, String),
}

/// How a cargo run reports as it goes.
pub struct Watch<'a> {
    /// Pass cargo's stderr through instead of keeping it.
    pub verbose: bool,
    /// Render compiler errors with color.
    pub color: bool,
    /// Called with each crate cargo finishes.
    pub artifact: Box<dyn FnMut(&str) + 'a>,
    /// What went less well than it could, to show once the build is done.
    pub warnings: Vec<String>,
}

impl core::fmt::Debug for Watch<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Watch")
            .field("verbose", &self.verbose)
            .field("color", &self.color)
            .finish()
    }
}

impl Watch<'_> {
    /// Keeps cargo's stderr and reports no progress.
    pub fn quiet() -> Self {
        Self {
            verbose: false,
            color: false,
            artifact: Box::new(|_| {}),
            warnings: Vec::new(),
        }
    }
}

/// The cargo binary from `$CARGO`, falling back to `cargo`.
pub(super) fn cargo_bin() -> std::ffi::OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

/// Builds `package` from `manifest_dir` and returns the path of its cdylib.
pub fn cargo_build(
    package: &str,
    manifest_dir: &Path,
    watch: &mut Watch<'_>,
) -> Result<PathBuf, CargoError> {
    let args = ["build", "-p", package, message_format(watch)];
    cargo(manifest_dir, &args, watch, "cdylib", is_cdylib_file)?
        .ok_or_else(|| CargoError::NoArtifact("cdylib", package.to_string()))
}

/// Builds `package` from `manifest_dir` as a wasm module and returns its path.
///
/// The module imports its memory from the host. This uses `cargo rustc` so
/// the `--import-memory` link flag applies only to the pack crate, and its
/// dependencies stay cached.
pub fn wasm_build(
    package: &str,
    manifest_dir: &Path,
    watch: &mut Watch<'_>,
) -> Result<PathBuf, CargoError> {
    let args = [
        "rustc",
        "-p",
        package,
        "--target",
        WASM_TRIPLE,
        "--release",
        message_format(watch),
        "--",
        "-C",
        "link-arg=--import-memory",
    ];
    cargo(manifest_dir, &args, watch, "cdylib", is_wasm_file)?
        .ok_or_else(|| CargoError::NoArtifact("module", package.to_string()))
}

/// Builds the crate at `dir` as a library that dialect packs call: a module
/// whose functions can be copied out, or, if `native`, machine code to link in.
#[cfg(feature = "lang")]
pub(super) fn library_build(
    dir: &Path,
    native: bool,
    watch: &mut Watch<'_>,
) -> Result<PathBuf, CargoError> {
    let mut args = vec!["rustc", "--lib", "--release", message_format(watch)];
    let (kind, pick): (_, fn(&str) -> bool) = if native {
        args.extend(["--crate-type", "staticlib"]);
        ("staticlib", |name| name.ends_with(".a"))
    } else {
        args.extend(["--crate-type", "cdylib", "--target", WASM_TRIPLE]);
        args.extend(["--", "-C", "link-arg=--emit-relocs"]);
        ("cdylib", is_wasm_file)
    };
    cargo(dir, &args, watch, kind, pick)?
        .ok_or_else(|| CargoError::NoArtifact(kind, dir.display().to_string()))
}

fn is_cdylib_file(name: &str) -> bool {
    !name.ends_with(".rlib") && !name.ends_with(".rmeta")
}

fn is_wasm_file(name: &str) -> bool {
    name.ends_with(".wasm")
}

/// JSON messages on stdout, each diagnostic carrying its rendered text.
/// Verbose, cargo renders diagnostics, warnings too, to its own stderr.
fn message_format(watch: &Watch<'_>) -> &'static str {
    if watch.verbose {
        "--message-format=json-render-diagnostics"
    } else if watch.color {
        "--message-format=json-diagnostic-rendered-ansi"
    } else {
        "--message-format=json"
    }
}

#[derive(Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
enum CargoMessage {
    CompilerArtifact {
        target: CargoTarget,
        #[serde(default)]
        filenames: Vec<String>,
    },
    CompilerMessage {
        message: CargoDiagnostic,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct CargoTarget {
    name: String,
    #[serde(default)]
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct CargoDiagnostic {
    #[serde(default)]
    level: String,
    rendered: Option<String>,
}

impl CargoMessage {
    fn parse(line: &[u8]) -> Option<Self> {
        serde_json::from_slice(line).ok()
    }

    fn artifact_name(&self) -> Option<&str> {
        match self {
            Self::CompilerArtifact { target, .. }
                if !target.kind.iter().any(|k| k == "custom-build") =>
            {
                Some(&target.name)
            }
            _ => None,
        }
    }

    fn rendered_error(&self) -> Option<&str> {
        match self {
            Self::CompilerMessage { message } if message.level == "error" => {
                message.rendered.as_deref()
            }
            _ => None,
        }
    }

    fn library_file(&self, kind: &str, pick: impl Fn(&str) -> bool) -> Option<PathBuf> {
        match self {
            Self::CompilerArtifact { target, filenames }
                if target.kind.iter().any(|k| k == kind) =>
            {
                filenames.iter().find(|n| pick(n)).map(PathBuf::from)
            }
            _ => None,
        }
    }
}

/// Runs cargo with `args` in `dir` and returns the last library of `kind` that
/// matches `pick`.
fn cargo(
    dir: &Path,
    args: &[&str],
    watch: &mut Watch<'_>,
    kind: &str,
    pick: fn(&str) -> bool,
) -> Result<Option<PathBuf>, CargoError> {
    let mut child = Command::new(cargo_bin())
        .current_dir(dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(if watch.verbose {
            Stdio::inherit()
        } else {
            Stdio::piped()
        })
        .spawn()?;
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = pipe.read_to_end(&mut kept);
            kept
        })
    });
    let mut artifact = None;
    let mut errors = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        for line in BufReader::new(pipe).split(b'\n').map_while(Result::ok) {
            let Some(msg) = CargoMessage::parse(&line) else {
                continue;
            };
            if let Some(name) = msg.artifact_name() {
                (watch.artifact)(name);
            }
            if !watch.verbose
                && let Some(rendered) = msg.rendered_error()
            {
                errors.extend_from_slice(rendered.as_bytes());
            }
            if let Some(path) = msg.library_file(kind, pick) {
                artifact = Some(path);
            }
        }
    }
    let status = child.wait()?;
    let stderr = stderr.and_then(|kept| kept.join().ok()).unwrap_or_default();
    if !status.success() {
        let output = if errors.is_empty() { stderr } else { errors };
        return Err(CargoError::Cargo { status, output });
    }
    Ok(artifact)
}

/// A pack's names and build settings, read from its `pyproject.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackConfig {
    /// The pack id. Every system type in the pack starts with it.
    pub id: String,
    /// The cargo package to build.
    pub krate: String,
    /// The cdylib stem, without the platform's prefix and extension.
    pub lib: String,
    /// The Python module the generated code is written to.
    pub module: String,
    /// Whether the pack is also built as a wasm module, from
    /// `[tool.metor.pack] wasm`.
    pub wasm: bool,
    /// The directory of the pack's Python source, from `[tool.metor.pack]
    /// source`. Such a pack has no crate, so `krate` is empty.
    pub source: Option<PathBuf>,
    /// Whether such a pack is also compiled to machine code, from
    /// `[tool.metor.pack] native`. Any other pack always is.
    pub native: bool,
    /// Whether to accept machine code that could not be proven to do what the
    /// Python says, from `[tool.metor.pack] allow-unproven`.
    pub allow_unproven: bool,
    /// What `@extern` functions in the Python name, from
    /// `[tool.metor.pack.libraries]`.
    pub libraries: BTreeMap<String, ExternLibrary>,
}

/// A library that a pack's Python calls.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum ExternLibrary {
    /// A compiled WASM module.
    Module(PathBuf),
    /// The directory of a Rust crate, which is built with the pack.
    Crate {
        #[serde(rename = "crate")]
        dir: PathBuf,
    },
}

impl ExternLibrary {
    fn within(self, root: &Path) -> Self {
        match self {
            Self::Module(path) => Self::Module(root.join(path)),
            Self::Crate { dir } => Self::Crate {
                dir: root.join(dir),
            },
        }
    }
}

impl PackConfig {
    /// Reads `<root>/pyproject.toml`. Fields it leaves out are filled in from
    /// `Cargo.toml` where possible.
    pub fn read(root: &Path) -> Result<PackConfig, PackDevError> {
        let PyProject { project, tool } = read_toml(&root.join("pyproject.toml"))?;
        let pack = tool.metor.pack;
        let module = pack.module.unwrap_or_else(|| identifier(&project.name));
        let (krate, lib) = match (pack.krate, pack.lib) {
            (_, lib) if pack.source.is_some() => {
                (String::new(), lib.unwrap_or_else(|| module.clone()))
            }
            (Some(krate), Some(lib)) => (krate, lib),
            (krate, lib) => cargo_names(root, krate, lib)?,
        };
        Ok(PackConfig {
            id: pack.id.unwrap_or_else(|| module.clone()),
            wasm: pack.wasm,
            native: pack.native,
            allow_unproven: pack.allow_unproven,
            source: pack.source.map(|source| root.join(source)),
            libraries: pack
                .libraries
                .into_iter()
                .map(|(name, library)| (name, library.within(root)))
                .collect(),
            krate,
            lib,
            module,
        })
    }
}

/// The parts of a pack's `pyproject.toml` that [`PackConfig`] reads.
#[derive(Deserialize)]
struct PyProject {
    project: Project,
    #[serde(default)]
    tool: Tool,
}

#[derive(Deserialize)]
struct Project {
    name: String,
}

#[derive(Default, Deserialize)]
struct Tool {
    #[serde(default)]
    metor: MetorTool,
}

#[derive(Default, Deserialize)]
struct MetorTool {
    #[serde(default)]
    pack: PackTable,
}

/// `[tool.metor.pack]`.
#[derive(Default, Deserialize)]
struct PackTable {
    id: Option<String>,
    module: Option<String>,
    #[serde(rename = "crate")]
    krate: Option<String>,
    lib: Option<String>,
    #[serde(default)]
    wasm: bool,
    #[serde(default)]
    native: bool,
    #[serde(default, rename = "allow-unproven")]
    allow_unproven: bool,
    source: Option<PathBuf>,
    #[serde(default)]
    libraries: BTreeMap<String, ExternLibrary>,
}

/// The parts of a pack's `Cargo.toml` that [`PackConfig`] reads.
#[derive(Deserialize)]
struct CargoToml {
    package: Package,
    lib: Option<Lib>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
}

#[derive(Deserialize)]
struct Lib {
    name: Option<String>,
}

/// Returns the cargo package name and cdylib stem.
///
/// Any that are not given come from `<root>/Cargo.toml`: the package from
/// `[package] name`, and the stem from `[lib] name`, falling back to the
/// package name.
fn cargo_names(
    root: &Path,
    krate: Option<String>,
    lib: Option<String>,
) -> Result<(String, String), PackDevError> {
    let cargo: CargoToml = read_toml(&root.join("Cargo.toml"))?;
    let krate = krate.unwrap_or(cargo.package.name);
    let lib = lib
        .or_else(|| cargo.lib.and_then(|lib| lib.name))
        .unwrap_or_else(|| identifier(&krate));
    Ok((krate, lib))
}

/// Reads the TOML file at `path` as a `T`.
pub(super) fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<T, PackDevError> {
    let text = std::fs::read_to_string(path).map_err(|source| PackDevError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| PackDevError::Toml {
        path: path.to_path_buf(),
        source,
    })
}

/// Turns a distribution or crate name into a Python or Rust identifier.
fn identifier(name: &str) -> String {
    name.replace('-', "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last_artifact(stdout: &[u8], pick: fn(&str) -> bool) -> Option<PathBuf> {
        stdout
            .split(|&b| b == b'\n')
            .filter_map(CargoMessage::parse)
            .filter_map(|m| m.library_file("cdylib", pick))
            .next_back()
    }

    #[test]
    fn test_artifact_name_skips_build_scripts_and_other_messages() {
        let lib = br#"{"reason":"compiler-artifact","target":{"name":"nalgebra","kind":["lib"]}}"#;
        let script = br#"{"reason":"compiler-artifact","target":{"name":"build-script-build","kind":["custom-build"]}}"#;
        let note = br#"{"reason":"compiler-message","target":{"name":"nalgebra","kind":["lib"]}}"#;
        assert_eq!(
            CargoMessage::parse(lib)
                .and_then(|m| m.artifact_name().map(str::to_string))
                .as_deref(),
            Some("nalgebra")
        );
        assert_eq!(
            CargoMessage::parse(script).and_then(|m| m.artifact_name().map(str::to_string)),
            None
        );
        assert_eq!(
            CargoMessage::parse(note).and_then(|m| m.artifact_name().map(str::to_string)),
            None
        );
        assert!(CargoMessage::parse(b"not json").is_none());
    }

    #[test]
    fn test_rendered_error_keeps_only_errors() {
        let error =
            br#"{"reason":"compiler-message","message":{"level":"error","rendered":"error: nope\n"}}"#;
        let warning =
            br#"{"reason":"compiler-message","message":{"level":"warning","rendered":"warning: hm\n"}}"#;
        assert_eq!(
            CargoMessage::parse(error)
                .and_then(|m| m.rendered_error().map(str::to_string))
                .as_deref(),
            Some("error: nope\n")
        );
        assert_eq!(
            CargoMessage::parse(warning).and_then(|m| m.rendered_error().map(str::to_string)),
            None
        );
        assert!(CargoMessage::parse(b"{}").is_none());
    }

    const ARTIFACT: &str = r#"{"reason":"compiler-artifact",
        "target":{"name":"echo_pack","kind":["cdylib"]},
        "filenames":["/t/libecho_pack.dylib"]}"#;

    #[test]
    fn test_parse_cdylib_artifact() {
        let stdout = format!(
            "{{\"reason\":\"compiler-message\"}}\n{}\n",
            ARTIFACT.replace('\n', "")
        );
        assert_eq!(
            last_artifact(stdout.as_bytes(), is_cdylib_file),
            Some(PathBuf::from("/t/libecho_pack.dylib"))
        );
    }

    #[test]
    fn test_skip_rlib_artifact() {
        let line = r#"{"reason":"compiler-artifact",
            "target":{"name":"metor_fsw_3","kind":["lib"]},
            "filenames":["/t/libmetor_fsw_3.rlib"]}"#
            .replace('\n', "");
        assert_eq!(last_artifact(line.as_bytes(), is_cdylib_file), None);
    }

    #[test]
    fn test_parse_module_artifact() {
        let line = r#"{"reason":"compiler-artifact",
            "target":{"name":"echo_pack","kind":["cdylib"]},
            "filenames":["/t/wasm32-unknown-unknown/release/echo_pack.wasm"]}"#
            .replace('\n', "");
        let module = PathBuf::from("/t/wasm32-unknown-unknown/release/echo_pack.wasm");
        assert_eq!(last_artifact(line.as_bytes(), is_wasm_file), Some(module));
        assert_eq!(
            last_artifact(ARTIFACT.replace('\n', "").as_bytes(), is_wasm_file),
            None
        );
    }

    #[test]
    fn test_skip_non_json_output() {
        assert_eq!(last_artifact(b"warning: something\n", is_cdylib_file), None);
        assert_eq!(last_artifact(b"", is_cdylib_file), None);
    }

    /// Creates a pack directory with the two manifests `PackConfig::read`
    /// reads.
    fn root(pyproject: &str, cargo: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::write(dir.path().join("pyproject.toml"), pyproject).expect("writes");
        std::fs::write(dir.path().join("Cargo.toml"), cargo).expect("writes");
        dir
    }

    #[test]
    fn test_pyproject_defaults_from_cargo() {
        let dir = root(
            "[project]\nname = \"adcs-pack\"\n",
            "[package]\nname = \"adcs-systems\"\n",
        );
        assert_eq!(
            PackConfig::read(dir.path()).expect("reads"),
            PackConfig {
                id: "adcs_pack".into(),
                krate: "adcs-systems".into(),
                lib: "adcs_systems".into(),
                module: "adcs_pack".into(),
                wasm: false,
                native: false,
                allow_unproven: false,
                source: None,
                libraries: BTreeMap::new(),
            }
        );
    }

    #[test]
    fn test_pyproject_overrides_defaults() {
        let dir = root(
            "[project]\nname = \"adcs-pack\"\n\n[tool.metor.pack]\n\
             id = \"adcs\"\ncrate = \"adcs\"\nlib = \"adcs_dylib\"\nmodule = \"adcs_mod\"\n\
             wasm = true\n",
            "[package]\nname = \"ignored\"\n\n[lib]\nname = \"ignored_too\"\n",
        );
        assert_eq!(
            PackConfig::read(dir.path()).expect("reads"),
            PackConfig {
                id: "adcs".into(),
                krate: "adcs".into(),
                lib: "adcs_dylib".into(),
                module: "adcs_mod".into(),
                wasm: true,
                native: false,
                allow_unproven: false,
                source: None,
                libraries: BTreeMap::new(),
            }
        );
    }

    #[test]
    fn test_cargo_library_override_and_missing_project() {
        let dir = root(
            "[project]\nname = \"adcs-pack\"\n",
            "[package]\nname = \"adcs\"\n\n[lib]\nname = \"adcs_systems\"\n",
        );
        assert_eq!(
            PackConfig::read(dir.path()).expect("reads").lib,
            "adcs_systems"
        );

        let dir = root(
            "[tool.metor.pack]\nid = \"adcs\"\n",
            "[package]\nname = \"adcs\"\n",
        );
        let Err(PackDevError::Toml { source, .. }) = PackConfig::read(dir.path()) else {
            panic!("a pyproject.toml without [project] is an error")
        };
        assert!(source.to_string().contains("project"), "{source}");
    }
}
