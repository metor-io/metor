//! Compiles `metor-lang-std`, for the shared libraries that this crate makes.
//!
//! Cargo's artifact dependencies would do the same, once they are stable.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var_os("CARGO_FEATURE_SHARED").is_none() {
        return;
    }
    for path in ["metor-lang-std-static", "metor-lang-std", "nox"] {
        println!("cargo::rerun-if-changed=../{path}");
    }
    let variable = |name| std::env::var(name).expect("Cargo sets this");
    let target = variable("TARGET");
    // Its own folder, as the Cargo that runs this holds the lock of the usual one.
    let folder = PathBuf::from(variable("OUT_DIR")).join("std");
    let status = Command::new(variable("CARGO"))
        .args(["build", "--release", "--target", &target])
        .args(["--manifest-path", "../metor-lang-std-static/Cargo.toml"])
        .arg("--target-dir")
        .arg(&folder)
        .env("CARGO_PROFILE_RELEASE_PANIC", "abort")
        .env("CARGO_PROFILE_RELEASE_LTO", "true")
        .env("CARGO_PROFILE_RELEASE_CODEGEN_UNITS", "1")
        .env("CARGO_PROFILE_RELEASE_STRIP", "debuginfo")
        // Clippy sets this, and would only check the crate.
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .status();
    assert!(
        status.expect("Cargo runs").success(),
        "`metor-lang-std` has to compile"
    );
    let library = folder
        .join(&target)
        .join("release/libmetor_lang_std_static.a");
    println!("cargo::rustc-env=METOR_LANG_STD={}", library.display());
    // For the test that is a host, as any host of these libraries has to do.
    let flag = match target.contains("apple") {
        true => "-Wl,-exported_symbol,_",
        false => "-Wl,--export-dynamic-symbol=",
    };
    for name in ["metor_log", "metor_log_enabled"] {
        println!("cargo::rustc-link-arg-tests={flag}{name}");
    }
}
