#! /usr/bin/env nix
#! nix develop .#ops --command just --justfile

# GNSS-SDR 0.0.21, from nixos-unstable: 26.11's does not build, and 0.0.19
# stops reading a FIFO.
gnss_sdr := "github:NixOS/nixpkgs/a349d4b3ce421fa2a68b233bf13609665ebf0884#gnss-sdr"

install:
  @echo "🚧 Installing metor and metor-db to ~/.local/bin"
  cargo build --release --package metor --package metor-db
  cp target/release/metor target/release/metor-db ~/.local/bin

# Run the adcs-fsw3 star-tracker sim and open metor-panel on it.
star-demo:
  examples/adcs-fsw3/run-star-demo.sh

# Build the two images of examples/k8s-fsw3 with nix, into target/k8s-example.
k8s-example-images:
  mkdir -p target/k8s-example
  nix build .#k8s-example-telemetry -o target/k8s-example/telemetry.tar.gz
  nix build .#k8s-example-panel -o target/k8s-example/panel.tar.gz

# Load those images into k3s on this machine. Needs root.
k8s-example-load:
  sudo k3s ctr images import target/k8s-example/telemetry.tar.gz
  sudo k3s ctr images import target/k8s-example/panel.tar.gz

# Check that metor-gpui builds for the browser: single-threaded, on stable.
check-gpui-wasm:
  cargo check -p metor-gpui --target wasm32-unknown-unknown

# Check that the panel builds for the browser.
check-panel-wasm:
  cargo check -p metor-panel --target wasm32-unknown-unknown

# Build the panel for the browser into target/panel_web.
# Needs wasm-bindgen-cli at the version in Cargo.lock. Every browser with
# WebGPU has SIMD.
panel-web:
  CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="-C target-feature=+simd128" cargo build -p metor-panel --bin metor-panel --target wasm32-unknown-unknown --profile wasm-release
  wasm-bindgen --target web --out-dir target/panel_web target/wasm32-unknown-unknown/wasm-release/metor-panel.wasm
  cp libs/metor-panel/web/index.html target/panel_web/

# Serve the browser panel and its TCP tunnel at http://127.0.0.1:2280/.
# Extra args go to panel-tunnel, e.g. `--allow 10.0.0.5` to reach a remote db.
panel-web-serve *args: panel-web
  cargo run -p panel-tunnel -- --serve target/panel_web {{args}}

# Build the notebook for the browser into target/notebook_web, as `panel-web` does the panel.
# The `wasm-dev` profile builds much faster and makes a bigger, slower page. panel-tunnel sends
# the gzipped module.
notebook-web profile="wasm-release":
  CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="-C target-feature=+simd128" cargo build -p metor-notebook --bin metor-notebook --target wasm32-unknown-unknown --profile {{profile}}
  wasm-bindgen --target web --out-dir target/notebook_web target/wasm32-unknown-unknown/{{profile}}/metor-notebook.wasm
  cp apps/notebook/web/index.html target/notebook_web/
  gzip -kf target/notebook_web/metor-notebook_bg.wasm

# Serve the browser notebook and its TCP tunnel at http://127.0.0.1:2280/?connect=ip:port, where
# the address is a metor-db's. To try it from another machine, forward the port with
# `ssh -L 2280:127.0.0.1:2280 <this machine>`: plots need WebGPU, which browsers only offer on
# localhost and over https.
notebook-web-serve *args: (notebook-web "wasm-dev")
  cargo run -p panel-tunnel -- --serve target/notebook_web {{args}}

# Build the metor-gpui web gallery into target/web_gallery; serve that directory to try it.
# Needs wasm-bindgen-cli at the version in Cargo.lock.
gpui-gallery:
  cargo build -p metor-gpui --example web_gallery --target wasm32-unknown-unknown --profile wasm-release
  wasm-bindgen --target web --out-dir target/web_gallery target/wasm32-unknown-unknown/wasm-release/examples/web_gallery.wasm
  cp libs/metor-gpui/examples/web_gallery/index.html target/web_gallery/

# Everything CI checks.
ci: lint test

lint:
  cargo fmt --all --check
  cargo clippy --workspace --all-targets -- -D warnings

# adcs-fsw3 links two packs, so it is tested apart from the rest of the workspace: building them
# alongside turns on their `export` features, whose C symbols collide.
test:
  cargo test --workspace --exclude adcs-fsw3 --no-fail-fast
  cargo test -p adcs-fsw3 --no-fail-fast

# The Python dialect's machine code and proofs, which CI also checks. Needs `nix develop .#native`.
test-lang:
  cargo test -p metor-lang --features native,verify --no-fail-fast
  cargo test -p metor-fsw-3 --features lang-native --test lang --test pack_dev --no-fail-fast

# Run every check that metor-lang has: tests, proofs, lints, and whether its kernels are stale. `--quick` leaves out the longest.
lang-check *ARGS:
  nix develop .#native --command libs/metor-lang/scripts/check.sh {{ARGS}}

# Decode the GPS simulator's signal with GNSS-SDR. Takes a few GB of disk while it runs.
gps-check:
  nix shell {{ gnss_sdr }} -c \
    cargo test --release -p metor-gps-sim --test gnss_sdr -- --ignored --test-threads 3

# Run GNSS-SDR as the `gnss_sdr` system, fed the simulator's signal live. Takes two and a half minutes.
gps-gnss-sdr:
  nix shell {{ gnss_sdr }} -c \
    cargo test --release -p metor-gnss-sdr --test pack -- --ignored --nocapture

# Check that a B200 can stream. It sends only zeros, with no gain, for a minute.
gps-b200:
  METOR_UHD_LIB="$(nix build --no-link --print-out-paths --inputs-from . 'nixpkgs#uhd^out')/lib/libuhd.so" \
    cargo test --release -p metor-sdr-uhd --test b200 -- --ignored --nocapture --test-threads 1

# Hear a B200's own signal and decode it. TRANSMITS for 90 s: first fit ATTENUATION dB, at least 30, from its TX/RX port to its RX2 port.
gps-loopback ATTENUATION:
  METOR_GPS_ATTENUATION="{{ATTENUATION}}" \
  METOR_UHD_LIB="$(nix build --no-link --print-out-paths --inputs-from . 'nixpkgs#uhd^out')/lib/libuhd.so" \
    nix shell {{ gnss_sdr }} -c \
    cargo test --release -p metor-sdr-uhd --test loopback -- --ignored --exact --nocapture test_loopback_is_decoded

# Check that a B200 can send and hear at once. It sends only zeros, with no gain.
gps-loopback-silent:
  METOR_UHD_LIB="$(nix build --no-link --print-out-paths --inputs-from . 'nixpkgs#uhd^out')/lib/libuhd.so" \
    cargo test --release -p metor-sdr-uhd --test loopback -- --ignored --exact --nocapture test_silent_loopback_keeps_up

# Run the GPS bench. It sends nothing until a panel starts the `gps` channel. With METOR_GPS_BENCH=loopback, the B200 hears itself, through GNSS-SDR. See examples/gps-bench.
gps-bench *ARGS:
  METOR_UHD_LIB="$(nix build --no-link --print-out-paths --inputs-from . 'nixpkgs#uhd^out')/lib/libuhd.so" \
    nix shell {{ gnss_sdr }} -c \
    cargo run --release -p metor-fsw-3 --bin metor -- run examples/gps-bench/bench.py {{ARGS}}
