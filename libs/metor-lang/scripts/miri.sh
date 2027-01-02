#!/usr/bin/env bash
# Runs the unsafe code that ships beside compiled packs in Miri: the kernels,
# their allocator, and the context that native code is passed.
#
# Miri needs a nightly Rust, which this builds with Nix and nothing else uses.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
root="$(git rev-parse --show-toplevel)"
toolchain="$(nix build --impure --no-link --print-out-paths --expr "
  let
    inputs = (builtins.getFlake \"git+file://$root\").inputs;
    pkgs = import inputs.nixpkgs { overlays = [ inputs.rust-overlay.overlays.default ]; };
  in pkgs.rust-bin.selectLatestNightlyWith (toolchain:
    toolchain.minimal.override { extensions = [ \"miri\" \"rust-src\" ]; })
")"
export PATH="$toolchain/bin:$PATH"
export CARGO_TARGET_DIR="$root/target/miri"
# faer asks an x86 processor what it can do, in assembly that Miri cannot run.
# This target has no such question. It only interprets, so any host will do.
test=(cargo miri test --target riscv64gc-unknown-linux-gnu -p metor-lang
    --no-default-features --features run --lib --)
"${test[@]}" --list >/dev/null
pids=()
for module in arena kernels native; do
    "${test[@]}" "$module::" &
    pids+=($!)
done
failed=0
for pid in "${pids[@]}"; do
    wait "$pid" || failed=1
done
exit "$failed"
