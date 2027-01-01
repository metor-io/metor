//! Links object files with a program in C, and runs that, here and for other machines.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use metor_lang_next::Machine;

/// A machine that a test can run programs for.
pub struct Runner {
    pub machine: Machine,
    /// The C compiler, and what it needs to link for this.
    cc: Vec<&'static str>,
    /// What runs it, unless it runs by itself.
    emulator: Option<&'static str>,
}

/// This machine, and the others for which `zig` and QEMU are on the path. Code for a
/// Cortex-M runs as a program for Linux, which has the same calling convention.
pub fn runners() -> Vec<Runner> {
    let here = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
    let cases: [(&str, &[&str], _); 3] = [
        (&here, &["cc"], None),
        (
            "aarch64-unknown-linux-gnu",
            &["zig", "cc", "-target", "aarch64-linux-musl"],
            Some("qemu-aarch64"),
        ),
        (
            "thumbv7em-none-eabihf",
            &["zig", "cc", "-target", "arm-linux-musleabihf"],
            Some("qemu-arm"),
        ),
    ];
    let has = |program: &str| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path).any(|dir| dir.join(program).exists())
    };
    let mut runners = Vec::new();
    for (triple, cc, emulator) in cases {
        if !has(cc[0]) || emulator.is_some_and(|emulator| !has(emulator)) {
            println!("nothing here can run `{triple}`");
            continue;
        }
        runners.push(Runner {
            machine: Machine::new(triple).expect("there is such a machine"),
            cc: cc.to_vec(),
            emulator,
        });
    }
    runners
}

/// A folder that is gone with this.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let id = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("c-{}-{}", id.0, id.1));
        std::fs::create_dir_all(&path).expect("it can be made");
        Folder(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Runner {
    /// Links these objects to `main`, which is C, and returns what that prints.
    pub fn run(&self, objects: &[Vec<u8>], main: &str) -> String {
        let folder = Folder::new();
        let (source, program) = (folder.0.join("main.c"), folder.0.join("main"));
        std::fs::write(&source, main).expect("it can be written");
        let mut link = Command::new(self.cc[0]);
        link.args(&self.cc[1..]).args(["-O1", "-Wall", "-Werror"]);
        link.arg("-o").arg(&program).arg(&source);
        for (i, object) in objects.iter().enumerate() {
            let path = folder.0.join(format!("{i}.o"));
            std::fs::write(&path, object).expect("it can be written");
            link.arg(path);
        }
        finish(&mut link);
        finish(&mut match self.emulator {
            None => Command::new(&program),
            Some(emulator) => {
                let mut run = Command::new(emulator);
                run.arg(&program);
                run
            }
        })
    }
}

/// Runs a command, and returns what it prints.
fn finish(command: &mut Command) -> String {
    let output = command.output().expect("it is installed");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command:?}\n{errors}");
    String::from_utf8(output.stdout).expect("it prints text")
}
