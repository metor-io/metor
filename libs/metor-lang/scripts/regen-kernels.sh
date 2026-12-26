#!/usr/bin/env bash
# Rebuilds src/kernels.wasm and tests/library.wasm. Run this after modifying
# kernels/, tests/library/, or nox. With --check, fails if they are stale.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${CARGO_TARGET_DIR:-$here/kernels/target}"
case "$target" in
    /*) ;;
    *) target="$(pwd)/$target" ;;
esac

# Panics name the files they are in. Leave out where this machine keeps them, so
# that the same sources give the same bytes anywhere.
repo="$(cd "$here/../.." && pwd)"
flags="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=/registry"
flags="$flags --remap-path-prefix=$(rustc --print sysroot)=/rust --remap-path-prefix=$repo=/metor"

# With `--check`, compares with the files that are checked in instead.
check=""
if [ "${1:-}" = "--check" ]; then
    check="$(mktemp -d)"
    trap 'find "$check" -name "*.wasm" -delete; rmdir "$check"' EXIT
fi

# build DIR NAME OUT
build() {
    # `--emit-relocs` preserves relocation tables required by `src/library.rs`.
    (cd "$here/$1" && CARGO_TARGET_DIR="$target" RUSTFLAGS="-C link-arg=--emit-relocs $flags" \
        cargo build --locked --release --target wasm32-unknown-unknown)
    local out="$here/$3"
    [ -z "$check" ] || out="$check/$2.wasm"
    (cd "$here" && cargo run -q --example trim_library -- \
        "$target/wasm32-unknown-unknown/release/$2.wasm" "$out")
    if [ -n "$check" ]; then
        cmp "$out" "$here/$3" || {
            echo "$3 is stale; run scripts/regen-kernels.sh" >&2
            exit 1
        }
    fi
    wc -c "$out"
}

build kernels metor_lang_kernels src/kernels.wasm
build tests/library metor_lang_test_library tests/library.wasm
