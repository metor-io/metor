#!/usr/bin/env bash
# Rebuilds src/kernels.wasm and tests/library.wasm. Run this after modifying
# kernels/, tests/library/, or nox.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$here/kernels/target}"
case "$target" in
    /*) ;;
    *) target="$(pwd)/$target" ;;
esac

# build DIR NAME OUT
build() {
    # `--emit-relocs` preserves relocation tables required by `src/library.rs`.
    (cd "$here/$1" && CARGO_TARGET_DIR="$target" RUSTFLAGS="-C link-arg=--emit-relocs" \
        cargo build --release --target wasm32-unknown-unknown)
    (cd "$here" && cargo run -q --example trim_library -- \
        "$target/wasm32-unknown-unknown/release/$2.wasm" "$3")
    wc -c "$here/$3"
}

build kernels metor_lang_kernels src/kernels.wasm
build tests/library metor_lang_test_library tests/library.wasm
