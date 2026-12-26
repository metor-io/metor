//! `metor watch` reruns `metor run` when a source changes.
//!
//! Each run is a new process, since a loaded pack library cannot be
//! replaced. The run owns the terminal; the watcher only waits for changes
//! and restarts it.

use core::time::Duration;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};

use notify_debouncer_mini::notify::RecursiveMode;
use notify_debouncer_mini::{DebounceEventResult, new_debouncer};

use super::cargo::{ExternLibrary, PackConfig};
use super::run::{Run, RunError, dev_packs, dir_of, interrupted, target_file, watch_signals};
use super::ui::Ui;
use super::ui::event::{Event, LogLine, Source};
use metor_proto_wkt::LogLevel;

/// How long changes settle before a rerun.
const SETTLE: Duration = Duration::from_millis(300);

/// How often the watcher checks for SIGINT and the run's exit.
const POLL: Duration = Duration::from_millis(100);

/// The arguments to `metor watch`: those of `metor run`.
#[derive(clap::Args, Debug, Default)]
pub struct Watch {
    #[command(flatten)]
    pub run: Run,
}

/// Runs `metor run` with this command's arguments, again on each change,
/// until SIGINT.
pub fn watch(args: Watch, ui: &Ui) -> Result<(), RunError> {
    let target = target_file(args.run.target.as_deref())?;
    let (tx, rx) = channel();
    let mut debouncer = new_debouncer(SETTLE, tx).map_err(watch_error)?;
    let roots = watch_roots(&target);
    for root in &roots {
        if let Err(error) = debouncer.watcher().watch(root, RecursiveMode::Recursive) {
            warn(ui, &format!("cannot watch {}: {error}", root.display()));
        }
    }
    watch_signals();
    let argv = run_argv(std::env::args_os().skip(1));
    loop {
        let child = start(&argv)?;
        let changed = wait_for_change(child, &rx, &roots);
        let Some(changed) = changed.filter(|_| !interrupted()) else {
            return Err(RunError::Interrupted);
        };
        ui.emit(Event::Changed(&display(&changed)));
    }
}

fn warn(ui: &Ui, message: &str) {
    ui.emit(Event::Log(&LogLine {
        elapsed: None,
        level: LogLevel::Warn,
        source: Source {
            target: None,
            system: "watch",
        },
        message,
        fields: &[],
    }));
}

/// The directories to watch for `target`, each recursively: its own, and
/// each local crate or external source its dev packs build from. A root under
/// another is left out. Roots are canonical, as the OS reports changed paths.
pub fn watch_roots(target: &Path) -> Vec<PathBuf> {
    let dir = dir_of(target);
    let packs = dev_packs(dir);
    let mut extra = Vec::new();
    for pack in &packs {
        match PackConfig::read(pack) {
            Ok(config) if config.source.is_some() => {
                // Pure Python packs do not invoke `cargo metadata` on their
                // own directory (which could otherwise pull in an enclosing
                // Rust workspace). Watch their Python source dir, any extern
                // `.wasm` parent dirs, and any extern Rust crates.
                if let Some(source) = config.source {
                    extra.push(source);
                }
                for library in config.libraries.into_values() {
                    match library {
                        ExternLibrary::Crate { dir } => {
                            extra.extend(local_crates(&dir));
                            extra.push(dir);
                        }
                        ExternLibrary::Module(path) => {
                            if let Some(parent) = path.parent() {
                                extra.push(parent.to_path_buf());
                            }
                        }
                    }
                }
            }
            _ => {
                extra.extend(local_crates(pack));
            }
        }
    }
    let mut roots: Vec<PathBuf> = core::iter::once(dir.to_path_buf())
        .chain(packs)
        .chain(extra)
        .map(|root| root.canonicalize().unwrap_or(root))
        .collect();
    roots.sort();
    roots.dedup();
    let covered = |root: &PathBuf| {
        roots
            .iter()
            .any(|other| other != root && root.starts_with(other))
    };
    roots
        .iter()
        .filter(|root| !covered(root))
        .cloned()
        .collect()
}

/// The directories of the local crates `pack` builds from, per
/// `cargo metadata`. Empty if cargo cannot say.
fn local_crates(pack: &Path) -> Vec<PathBuf> {
    let output = Command::new(super::cargo::cargo_bin())
        .current_dir(pack)
        .args(["metadata", "--format-version", "1"])
        .stderr(std::process::Stdio::null())
        .output();
    let Some(output) = output.ok().filter(|output| output.status.success()) else {
        return Vec::new();
    };
    let Ok(metadata) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Vec::new();
    };
    local_crate_dirs(&metadata)
}

/// The directory of each package in `metadata` with no registry or git
/// source.
fn local_crate_dirs(metadata: &serde_json::Value) -> Vec<PathBuf> {
    let Some(packages) = metadata["packages"].as_array() else {
        return Vec::new();
    };
    packages
        .iter()
        .filter(|package| package["source"].is_null())
        .filter_map(|package| {
            Path::new(package["manifest_path"].as_str()?)
                .parent()
                .map(Path::to_path_buf)
        })
        .collect()
}

/// Whether a change to `path` should rerun: a source or manifest, outside
/// build output and hidden directories below the root it is under.
pub fn relevant(path: &Path, roots: &[PathBuf]) -> bool {
    let below = roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok())
        .unwrap_or(path);
    let ignored = below.components().any(|component| match component {
        Component::Normal(name) => {
            let name = name.to_string_lossy();
            name.starts_with('.') || name == "target" || name == "__pycache__"
        }
        _ => false,
    });
    let source = path.extension().is_some_and(|ext| {
        ["py", "rs", "toml", "json", "wasm"]
            .iter()
            .any(|kind| ext == *kind)
    });
    !ignored && source
}

/// This process's arguments with its `watch` command turned into `run`.
pub fn run_argv(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args: Vec<OsString> = args.into_iter().collect();
    if let Some(command) = args.iter_mut().find(|arg| *arg == "watch") {
        *command = "run".into();
    }
    args
}

fn start(argv: &[OsString]) -> Result<Child, RunError> {
    let exe = std::env::current_exe().map_err(RunError::Spawn)?;
    Command::new(exe)
        .args(argv)
        .spawn()
        .map_err(RunError::Spawn)
}

/// Waits for a relevant change and stops the run for it, returning the
/// changed path. Returns `None` once SIGINT has arrived and the run has
/// stopped. A run that ends on its own waits for the next change.
fn wait_for_change(
    mut child: Child,
    rx: &Receiver<DebounceEventResult>,
    roots: &[PathBuf],
) -> Option<PathBuf> {
    loop {
        if interrupted() {
            super::children::stop_gracefully(&mut child);
            return None;
        }
        match rx.recv_timeout(POLL) {
            Ok(Ok(events)) => {
                if let Some(event) = events
                    .into_iter()
                    .find(|event| relevant(&event.path, roots))
                {
                    super::children::stop_gracefully(&mut child);
                    return Some(event.path);
                }
            }
            Ok(Err(_)) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                super::children::stop_gracefully(&mut child);
                return None;
            }
        }
        let _ = child.try_wait();
    }
}

/// `path` relative to the working directory, when it is under it.
fn display(path: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    path.strip_prefix(&cwd)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn watch_error(error: notify_debouncer_mini::notify::Error) -> RunError {
    RunError::Spawn(std::io::Error::other(error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_relevant() {
        let roots = [PathBuf::from("/home/me/.local/proj")];
        let relevant = |path: &str| relevant(Path::new(path), &roots);
        assert!(relevant("/home/me/.local/proj/target.py"));
        assert!(relevant("/home/me/.local/proj/pack/src/lib.rs"));
        assert!(relevant("/home/me/.local/proj/pack/Cargo.toml"));
        assert!(!relevant("/home/me/.local/proj/pack/target/debug/build.rs"));
        assert!(!relevant(
            "/home/me/.local/proj/pack/.metor/mod/__init__.py"
        ));
        assert!(!relevant("/home/me/.local/proj/__pycache__/t.py"));
        assert!(!relevant("/home/me/.local/proj/notes.md"));
        assert!(!relevant("/home/me/.local/proj/.target.py.swp"));
        assert!(
            !relevant("/elsewhere/.hidden/x.py"),
            "outside every root, judged whole"
        );
    }

    #[test]
    fn test_local_crate_dirs_keep_path_packages() {
        let metadata = serde_json::json!({"packages": [
            {"source": null, "manifest_path": "/p/contracts/Cargo.toml"},
            {"source": "registry+https://github.com/rust-lang/crates.io-index", "manifest_path": "/r/serde/Cargo.toml"},
        ]});
        assert_eq!(local_crate_dirs(&metadata), [PathBuf::from("/p/contracts")]);
        assert!(local_crate_dirs(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn test_run_argv_turns_watch_into_run() {
        let argv = |args: &[&str]| run_argv(args.iter().map(OsString::from));
        assert_eq!(
            argv(&["watch", "--sim-dt", "10ms"]),
            ["run", "--sim-dt", "10ms"].map(OsString::from)
        );
        assert_eq!(
            argv(&["--color", "never", "watch", "watch.py"]),
            ["--color", "never", "run", "watch.py"].map(OsString::from)
        );
    }

    #[test]
    fn test_watch_roots_cover_the_target_and_its_dev_packs_once() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/echo-pack");
        let roots = watch_roots(&fixture.join("target.py"));
        let root = fixture.canonicalize().expect("it exists");
        assert!(roots.iter().any(|r| root.starts_with(r)), "{roots:?}");
        let metor = Path::new(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .expect("it exists");
        assert!(
            roots.iter().any(|r| metor.starts_with(r)),
            "the pack's path dependency: {roots:?}"
        );
        assert!(
            !roots.iter().any(|r| r != &metor && r.starts_with(&metor)),
            "nested roots are left out"
        );
    }

    #[test]
    fn test_watch_roots_cover_library_crates() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let root = dir.path().canonicalize().expect("it exists");
        for sub in ["app", "lib/src"] {
            std::fs::create_dir_all(root.join(sub)).expect("creates");
        }
        let write = |path: &str, text: &str| std::fs::write(root.join(path), text).expect("writes");
        write(
            "app/pyproject.toml",
            "[project]\nname = \"p\"\n[tool.metor.pack]\nsource = \"src\"\n\
             [tool.metor.pack.libraries]\nmine = { crate = \"../lib\" }\n\
             [tool.uv.sources]\np = { path = \".\" }\n",
        );
        write(
            "lib/Cargo.toml",
            "[package]\nname = \"mine\"\nedition = \"2024\"\n[workspace]\n",
        );
        write("lib/src/lib.rs", "");
        let roots = watch_roots(&root.join("app/target.py"));
        assert_eq!(roots, [root.join("app"), root.join("lib")]);
    }

    #[test]
    fn test_watch_roots_of_a_bare_target_is_its_directory() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let roots = watch_roots(&dir.path().join("target.py"));
        assert_eq!(roots, [dir.path().canonicalize().expect("it exists")]);
    }
}
