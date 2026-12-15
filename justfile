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

# Check that metor-gpui builds for the browser: single-threaded, on stable.
check-gpui-wasm:
  cargo check -p metor-gpui --target wasm32-unknown-unknown

# Build the metor-gpui web gallery into target/web_gallery; serve that directory to try it.
# Needs wasm-bindgen-cli at the version in Cargo.lock.
gpui-gallery:
  cargo build -p metor-gpui --example web_gallery --target wasm32-unknown-unknown --profile wasm-release
  wasm-bindgen --target web --out-dir target/web_gallery target/wasm32-unknown-unknown/wasm-release/examples/web_gallery.wasm
  cp libs/metor-gpui/examples/web_gallery/index.html target/web_gallery/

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
