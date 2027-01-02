#!/usr/bin/env bash
# Fuzzes every target at once, for SECONDS each: `scripts/fuzz.sh [SECONDS]`,
# 60 if left out. Run it in `nix develop .#native`.
#
# What it finds interesting goes to fuzz/corpus, which is not checked in, and
# what fails to fuzz/artifacts. fuzz/seeds is where it starts.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
seconds="${1:-60}"
# Coverage and the sanitizer are unstable flags, which our pinned Rust takes
# only if asked.
export RUSTC_BOOTSTRAP=1
# Naming functions as they are found needs a symbolizer that fits this shell.
export ASAN_OPTIONS=symbolize=0
targets=(compiler library manifest)
cargo fuzz build
pids=()
for target in "${targets[@]}"; do
    mkdir -p "fuzz/corpus/$target" "fuzz/artifacts/$target"
    # The binary itself, because cargo would make them take turns.
    bin="$(find fuzz/target/*/release -maxdepth 1 -name "$target" -type f)"
    # Not every target has seeds.
    dirs=("fuzz/corpus/$target")
    [ ! -d "fuzz/seeds/$target" ] || dirs+=("fuzz/seeds/$target")
    "$bin" "${dirs[@]}" \
        -artifact_prefix="fuzz/artifacts/$target/" -max_total_time="$seconds" \
        -print_funcs=0 -rss_limit_mb=2048 -timeout=20 -max_len=65536 \
        >"fuzz/artifacts/$target.log" 2>&1 &
    pids+=($!)
done
failed=0
for i in "${!pids[@]}"; do
    target="${targets[$i]}"
    if wait "${pids[$i]}"; then
        echo "ok    $target: $(tail -n 1 "fuzz/artifacts/$target.log")"
    else
        echo "FAIL  $target"
        grep -aE "panicked|ERROR|SUMMARY|Test unit" -A2 "fuzz/artifacts/$target.log" | head -n 20 || true
        failed=1
    fi
done
exit "$failed"
