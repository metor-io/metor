#! /usr/bin/env nix
#! nix develop .#ops --command just --justfile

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

# Check that the panel builds for the browser.
check-panel-wasm:
  cargo check -p metor-panel --target wasm32-unknown-unknown

# Build the panel for the browser into target/panel_web.
# Needs wasm-bindgen-cli at the version in Cargo.lock.
panel-web:
  cargo build -p metor-panel --bin metor-panel --target wasm32-unknown-unknown --profile wasm-release
  wasm-bindgen --target web --out-dir target/panel_web target/wasm32-unknown-unknown/wasm-release/metor-panel.wasm
  # wasm-bindgen's glue writes values returned to Rust through a return
  # slot it reads as a signed i32: past 2 GiB of wasm memory the slot is
  # negative and the write throws, killing the page. Read it unsigned.
  sed -i.bak -E 's/getDataViewMemory0\(\)\.(set[A-Za-z0-9]+)\(arg0 \+/getDataViewMemory0().\1((arg0 >>> 0) +/g' target/panel_web/metor-panel.js
  rm target/panel_web/metor-panel.js.bak
  ! grep -qE 'getDataViewMemory0\(\)\.set[A-Za-z0-9]+\(arg0 \+' target/panel_web/metor-panel.js
  cp libs/metor-panel/web/index.html target/panel_web/

# Serve the browser panel and its TCP tunnel at http://127.0.0.1:2280/.
# Extra args go to panel-tunnel, e.g. `--allow 10.0.0.5` to reach a remote db.
panel-web-serve *args: panel-web
  cargo run -p panel-tunnel -- --serve target/panel_web {{args}}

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
