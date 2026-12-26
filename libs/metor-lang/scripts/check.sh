#!/usr/bin/env bash
# Everything that must hold before metor-lang is merged. Run it in
# `nix develop .#native`, which has LLVM, z3, and the wasm32 target.
#
# `--quick` leaves out the longest tests and the other feature sets.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../../.."
quick=""
[ "${1:-}" != "--quick" ] || quick=1
logs="$(mktemp -d)"
echo "logs are in $logs"
failed=0

# step NAME COMMAND..: runs it, and shows what it said only if it fails.
step() {
    local name="$1" start=$SECONDS
    shift
    if "$@" >"$logs/$name" 2>&1; then
        echo "ok    $name ($((SECONDS - start))s)"
    else
        echo "FAIL  $name"
        tail -n 40 "$logs/$name"
        return 1
    fi
}

# all PID..: waits for steps that run at the same time.
all() {
    for pid in "$@"; do wait "$pid" || failed=1; done
}

# Without z3 the proofs that need it would fail, which looks like a bug.
step z3 z3 --version

lang=(-p metor-lang --features native,verify)
host=(-p metor-fsw-3 --features lang-native)
packs=(--test lang --test dl --test pack_dev --test wasm_alloc)

# Cargo holds a lock while it builds, so these take turns.
step format cargo fmt -p metor-lang -- --check || failed=1
step lint cargo clippy "${lang[@]}" --all-targets --no-deps -- -D warnings || failed=1
step build cargo test "${lang[@]}" --no-run
step build-host cargo test "${host[@]}" --lib "${packs[@]}" --no-run

# What is built can run together. `env` lets tests be interrupted, which a
# shell turns off for what it runs in the background.
tests() {
    env --default-signal=INT cargo test "$@"
}
step test tests "${lang[@]}" & a=$!
step test-host tests "${host[@]}" --lib -- wasm:: cli:: dl:: & b=$!
step test-packs tests "${host[@]}" "${packs[@]}" & c=$!
all $a $b $c

if [ -z "$quick" ]; then
    step kernels libs/metor-lang/scripts/regen-kernels.sh --check || failed=1
    step test-longest cargo test "${lang[@]}" --test limits -- --ignored || failed=1
    step test-default cargo test -p metor-lang || failed=1
    step only-manifest cargo check -p metor-lang --no-default-features || failed=1
    step only-run cargo check -p metor-lang --no-default-features --features run || failed=1
    step repl cargo test -p metor-lang --features repl --test repl || failed=1
    step repl-lint cargo clippy -p metor-lang --features repl --all-targets --no-deps -- -D warnings || failed=1
    step only-host cargo check -p metor-fsw-3 --no-default-features --features host || failed=1
    RUSTDOCFLAGS="-D warnings" step docs cargo doc "${lang[@]}" --no-deps || failed=1
fi

[ "$failed" = 0 ] && echo "all passed" || { echo "some failed"; exit 1; }
