#!/usr/bin/env bash
# Rebuilds src/kernels.wasm and tests/library.wasm. Run it after changing
# kernels/, tests/library/, or nox. Compiling a program needs no toolchain, only
# the first file.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$here/kernels/target}"

# build DIR NAME OUT
build() {
    # `docs/design.md` says what the flag is for.
    (cd "$here/$1" && CARGO_TARGET_DIR="$target" RUSTFLAGS="-C link-arg=--emit-relocs" \
        cargo build --release --target wasm32-unknown-unknown)
    (cd "$here" && cargo run -q --example trim_library -- \
        "$target/wasm32-unknown-unknown/release/$2.wasm" "$3")
    wc -c "$here/$3"
}

build kernels metor_lang_kernels src/kernels.wasm
build tests/library metor_lang_test_library tests/library.wasm
