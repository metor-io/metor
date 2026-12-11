//! UHD is under the GPL, so only the crates that are too may use it.

use std::process::Command;

use serde_json::Value;

const GPL: [&str; 3] = ["metor-sdr-uhd", "metor-sdr-pack", "metor-gps-sim-pack"];

fn packages() -> Vec<Value> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--offline", "--format-version=1"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    let mut metadata: Value = serde_json::from_slice(&output.stdout).unwrap();
    serde_json::from_value(metadata["packages"].take()).unwrap()
}

fn name(value: &Value) -> &str {
    value["name"].as_str().unwrap()
}

fn is_gpl(package: &Value) -> bool {
    GPL.contains(&name(package))
}

#[test]
fn test_only_gpl_crates_depend_on_gpl_crates() {
    let packages = packages();
    assert!(packages.iter().any(is_gpl));
    for package in packages.iter().filter(|package| !is_gpl(package)) {
        let dependencies = package["dependencies"].as_array().unwrap();
        let gpl = dependencies.iter().find(|d| is_gpl(d));
        assert!(gpl.is_none(), "{} uses {gpl:?}", name(package));
    }
}

#[test]
fn test_gpl_crates_say_so() {
    for package in packages().iter().filter(|package| is_gpl(package)) {
        assert_eq!(package["license"], "GPL-3.0-or-later", "{}", name(package));
    }
}
