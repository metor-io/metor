//! Tests `pack dev` on the fixture pack: the rendered module and the files it
//! writes.

mod common;

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Command;

use common::fixture_dir;
use metor_fsw_3::DlPack;
use metor_fsw_3::cli::cargo::{PackConfig, Watch, cargo_build};
use metor_fsw_3::cli::pack_dev::{PackDevError, pack_dev};
use metor_fsw_3::cli::ui::Ui;
use metor_fsw_3::dl::{WASM_TRIPLE, cdylib_name, triple, wasm_name};

const GOLDEN: &str = include_str!("golden/echo_pack.py");
const LANG_GOLDEN: &str = include_str!("golden/lang_pack.py");

#[test]
fn test_golden_module_type_checks() {
    let Some(pyright) = pyright() else {
        assert!(
            std::env::var_os("CI").is_none(),
            "neither `pyright` nor `uvx` is on PATH"
        );
        println!("skipped: neither `pyright` nor `uvx` is on PATH");
        return;
    };
    let dir = tempfile::tempdir().expect("a temp dir");
    let goldens = [("echo_pack.py", GOLDEN), ("lang_pack.py", LANG_GOLDEN)];
    for (name, golden) in goldens {
        std::fs::write(dir.path().join(name), golden).expect("writes");
    }
    let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("python/metor-config");
    std::fs::write(
        dir.path().join("pyrightconfig.json"),
        format!(
            "{{\"extraPaths\": [\"{}\"], \"typeCheckingMode\": \"standard\"}}",
            config.display()
        ),
    )
    .expect("writes");

    let output = Command::new(&pyright[0])
        .args(&pyright[1..])
        .args(goldens.map(|(name, _)| name))
        .current_dir(dir.path())
        .output()
        .expect("pyright runs");
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Returns the command that runs pyright, or `None` if it is not available.
fn pyright() -> Option<Vec<String>> {
    for command in [vec!["pyright"], vec!["uvx", "pyright"]] {
        let Ok(status) = Command::new(command[0]).arg("--version").output() else {
            continue;
        };
        if status.status.success() {
            return Some(command.iter().map(|part| (*part).to_string()).collect());
        }
    }
    None
}

#[test]
fn test_pack_dev_installs_module_and_library() {
    let root = fixture_dir();
    let config = PackConfig::read(&root).expect("the fixture names its pack");
    assert_eq!(config.id, "echo");
    assert_eq!(
        (config.krate.as_str(), config.lib.as_str()),
        ("echo-pack", "echo_pack")
    );

    run_pack_dev(&root);
    let module = root.join(".metor").join(&config.module);
    let dylib = module
        .join("_libs")
        .join(triple())
        .join(cdylib_name(&config.lib));
    for path in [
        &module.join("__init__.py"),
        &module.join("py.typed"),
        &dylib,
    ] {
        assert!(path.is_file(), "{} is missing", path.display());
    }
    assert_eq!(
        std::fs::read_to_string(module.join("__init__.py")).expect("reads"),
        GOLDEN
    );
    let inode = dylib.metadata().expect("stats").ino();

    run_pack_dev(&root);
    assert_ne!(
        dylib.metadata().expect("stats").ino(),
        inode,
        "a replaced dylib lands at a new inode"
    );
    // Neither run leaves a temp file behind.
    let left: Vec<_> = std::fs::read_dir(dylib.parent().expect("a directory"))
        .expect("lists")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
}

fn run_pack_dev(root: &Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_metor"))
        .args(["pack", "dev"])
        .current_dir(root)
        .output()
        .expect("metor runs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn test_pack_dev_rejects_loaded_destination() {
    let built =
        cargo_build("echo-pack", &fixture_dir(), &mut Watch::quiet()).expect("fixture builds");
    let temp = tempfile::tempdir().expect("temporary staging root");
    for name in ["pyproject.toml", "Cargo.toml"] {
        std::fs::copy(fixture_dir().join(name), temp.path().join(name)).expect("copy config");
    }
    let config = PackConfig::read(temp.path()).expect("read copied config");
    let module = temp.path().join(".metor").join(&config.module);
    let libs = module.join("_libs").join(triple());
    std::fs::create_dir_all(&libs).expect("create staging directory");
    let dylib = libs.join(cdylib_name(&config.lib));
    std::fs::copy(built, &dylib).expect("stage fixture");
    let init = module.join("__init__.py");
    std::fs::write(&init, "existing module\n").expect("write sentinel module");
    let before = dylib.metadata().expect("library metadata");
    // SAFETY: this is a copy of the fixture built against this workspace's ABI.
    drop(unsafe { DlPack::open(&dylib) }.expect("load staged fixture"));

    assert!(matches!(
        pack_dev(temp.path(), &Ui::silent()),
        Err(PackDevError::AlreadyLoaded(path)) if path == dylib
    ));
    let after = dylib.metadata().expect("library remains present");
    assert_eq!(after.ino(), before.ino());
    assert_eq!(after.len(), before.len());
    assert_eq!(
        after.modified().expect("mtime"),
        before.modified().expect("mtime")
    );
    assert_eq!(
        std::fs::read_to_string(init).expect("module remains"),
        "existing module\n"
    );
    assert!(!module.join("py.typed").exists());
}

/// Returns a `pyproject.toml` for a wasm pack. It names the crate and lib
/// itself, so no `Cargo.toml` is read.
fn wasm_pyproject(krate: &str) -> String {
    let lib = krate.replace('-', "_");
    format!(
        "[project]\nname = \"{krate}\"\n\n[tool.metor.pack]\n\
         id = \"echo\"\ncrate = \"{krate}\"\nlib = \"{lib}\"\nwasm = true\n"
    )
}

/// Creates a pack root under the target dir, so cargo finds this workspace
/// and its config.
fn root_in_target() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("a temp dir")
}

/// A wasm pack with an async system stages. The module refuses that system
/// only where a build places it.
#[test]
fn test_wasm_pack_dev_stages_async_pack() {
    let root = root_in_target();
    let pyproject = wasm_pyproject("echo-pack");
    std::fs::write(root.path().join("pyproject.toml"), pyproject).expect("writes");
    pack_dev(root.path(), &Ui::silent()).expect("pack dev lays out both");
    let module = root.path().join(".metor/echo_pack");
    assert!(module.join("__init__.py").is_file());
    let staged = module
        .join("_libs")
        .join(WASM_TRIPLE)
        .join(wasm_name("echo_pack"));
    assert!(staged.is_file(), "{} is missing", staged.display());
}

#[test]
fn test_wasm_pack_dev_stages_module() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sync-pack");
    pack_dev(&root, &Ui::silent()).expect("pack dev lays out both");
    let module = root.join(".metor/sync_pack");
    let staged = module
        .join("_libs")
        .join(WASM_TRIPLE)
        .join(wasm_name("sync_pack"));
    assert!(staged.is_file(), "{} is missing", staged.display());
    let init = std::fs::read_to_string(module.join("__init__.py")).expect("reads");
    assert!(init.contains("    wasm=True,\n)"), "{init}");
}
