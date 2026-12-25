# The images of examples/k8s-fsw3: the telemetry target, and the browser
# panel with the tunnel that serves it.
{
  pkgs,
  lib,
  crane,
  rustToolchain,
}: let
  example = ../examples/k8s-fsw3;
  craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
  # Leaves out what no build reads, so changing it rebuilds nothing.
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.difference ../. (lib.fileset.unions [
      ./.
      ../flake.nix
      ../justfile
      (example + "/deploy")
      (example + "/presets")
      (example + "/README.md")
      (example + "/DESIGN.md")
    ]);
  };
  common = {
    inherit src;
    version = (lib.importTOML ../Cargo.toml).workspace.package.version;
    strictDeps = true;
    doCheck = false;
    cargoArtifacts = null;
  };

  # `metor`, the resolved target, and its pack. `metor build` builds packs in
  # the dev profile, which these settings turn into an optimized one.
  target = craneLib.mkCargoDerivation (common
    // {
      pname = "k8s-example-target";
      # The hooks keep the toolchain and crate sources out of the image.
      nativeBuildInputs = [
        pkgs.pkg-config
        pkgs.python3
        craneLib.removeReferencesToRustToolchainHook
        craneLib.removeReferencesToVendoredSourcesHook
      ];
      CARGO_PROFILE_DEV_OPT_LEVEL = "3";
      CARGO_PROFILE_DEV_DEBUG = "0";
      CARGO_PROFILE_DEV_DEBUG_ASSERTIONS = "false";
      CARGO_PROFILE_DEV_OVERFLOW_CHECKS = "false";
      METOR_K8S_DB_PATH = "/data/db";
      doInstallCargoArtifacts = false;
      buildPhaseCargoCommand = ''
        cargo build --release --locked -p metor-fsw-3 --bin metor
        target/release/metor build examples/k8s-fsw3/sim.py -o deploy.json
      '';
      installPhaseCommand = ''
        libs=$PWD/examples/k8s-fsw3/systems/k8s/.metor/k8s_pack/_libs
        install -Dm755 target/release/metor $out/bin/metor
        mkdir -p $out/app
        cp -r $libs $out/app/packs
        substitute deploy.json $out/app/deploy.json --replace-fail $libs /app/packs
      '';
    });

  tunnel = craneLib.buildPackage (common
    // {
      pname = "panel-tunnel";
      cargoExtraArgs = "--locked --package panel-tunnel";
    });

  # As `just panel-web` builds it.
  page = craneLib.mkCargoDerivation (common
    // {
      pname = "metor-panel-web";
      nativeBuildInputs = [pkgs.wasm-bindgen-cli_0_2_130];
      CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS = "-C target-feature=+simd128";
      doInstallCargoArtifacts = false;
      buildPhaseCargoCommand = ''
        cargo build --locked -p metor-panel --bin metor-panel \
          --target wasm32-unknown-unknown --profile wasm-release
      '';
      installPhaseCommand = ''
        wasm-bindgen --target web --out-dir $out \
          target/wasm32-unknown-unknown/wasm-release/metor-panel.wasm
        cp libs/metor-panel/web/index.html $out/
      '';
    });

  # The page names crate sources in its panic messages. Clearing those store
  # paths keeps the sources out of the image.
  site = pkgs.runCommand "k8s-example-site" {nativeBuildInputs = [pkgs.nukeReferences pkgs.brotli];} ''
    install -Dm644 -t $out ${page}/*
    install -Dm644 ${example + "/presets/k8s.json"} $out/presets/k8s.json
    nuke-refs $out/metor-panel_bg.wasm
    # The wasm is over 80 MB, and about 13 MB with brotli. Browsers accept
    # brotli only over https.
    brotli -q 9 $out/metor-panel_bg.wasm $out/metor-panel.js
    gzip -k -9 $out/metor-panel_bg.wasm $out/metor-panel.js
  '';

  image = args: pkgs.dockerTools.buildLayeredImage ({tag = "dev";} // args);
in {
  inherit target page;
  telemetry-image = image {
    name = "metor-k8s-telemetry";
    contents = [target pkgs.cacert];
    config = {
      Entrypoint = ["/bin/metor" "run" "/app/deploy.json"];
      ExposedPorts."2250/tcp" = {};
      User = "1000:1000";
    };
  };
  panel-image = image {
    name = "metor-k8s-panel";
    config = {
      Entrypoint = [(lib.getExe' tunnel "panel-tunnel") "--listen" "0.0.0.0:2280" "--serve" "${site}"];
      ExposedPorts."2280/tcp" = {};
      User = "1000:1000";
    };
  };
}
