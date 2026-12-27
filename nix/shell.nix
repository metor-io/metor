{
  pkgs,
  lib,
  rustToolchain,
  terraform,
}:
{
  ops = pkgs.mkShell {
    name = "metor-ops-shell";
    packages = with pkgs; [
      skopeo
      gettext
      just
      docker
      kubectl
      terraform
      jq
      yq
      git-filter-repo
      (google-cloud-sdk.withExtraComponents (with google-cloud-sdk.components; [gke-gcloud-auth-plugin]))
      azure-cli
    ];
  };
  python = pkgs.mkShell {
    name = "metor-py-shell";
    packages = with pkgs; [ruff uv python3 python3Packages.pytest];
  };
  nix-tools = pkgs.mkShell {
    name = "metor-nix-shell";
    packages = [pkgs.alejandra];
  };
  writing = pkgs.mkShell {
    name = "metor-writing-shell";
    packages = [pkgs.typos];
  };
}
// lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (let
  # Loaded with dlopen, so the linker doesn't record where they are.
  runtimeLibs = with pkgs; [vulkan-loader wayland libxkbcommon];
  # Must match the `wasm-bindgen` crate in Cargo.lock exactly.
  wasm-bindgen-cli = pkgs.buildWasmBindgenCli rec {
    src = pkgs.fetchCrate {
      pname = "wasm-bindgen-cli";
      version = "0.2.130";
      hash = "sha256-9Og1O/6/VC3sc5hBjoIWBErmLW2UHGMsTQO+6+m/dng=";
    };
    cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
      inherit src;
      inherit (src) pname version;
      hash = "sha256-j81sUf1m5yXU4FJfGj7GV+hdqVCV8mRmNb0QIsMCjqw=";
    };
  };
in rec {
  # Everything the workspace builds and tests with.
  rust = pkgs.mkShell {
    name = "metor-rust-shell";
    nativeBuildInputs = with pkgs; [
      (rustToolchain pkgs)
      rustPlatform.bindgenHook
      pkg-config
      cmake
      just
      cargo-nextest
      git
      # `metor` builds packs and evaluates targets with these.
      python3
      uv
      # The typing tests run pyright.
      nodejs
      wasm-bindgen-cli
    ];
    buildInputs = with pkgs;
      runtimeLibs
      ++ [
        openssl
        alsa-lib
        udev
        fontconfig
        freetype
        libx11
        libxcb
        libxcursor
        libxi
        libxrandr
        ffmpeg_7
        gst_all_1.gstreamer
        gst_all_1.gst-plugins-base
      ];
    LD_LIBRARY_PATH = lib.makeLibraryPath runtimeLibs;
    # For the browser: syntax highlighting's tree-sitter grammars are C. Unwrapped, since the
    # wrapper adds hardening flags that clang rejects for wasm32.
    CC_wasm32_unknown_unknown = "${pkgs.llvmPackages.clang-unwrapped}/bin/clang";
    AR_wasm32_unknown_unknown = "${pkgs.llvmPackages.bintools-unwrapped}/bin/llvm-ar";
  };
  # For the `native` feature of metor-lang, which links LLVM.
  native = pkgs.mkShell {
    name = "metor-native-shell";
    inputsFrom = [rust];
    buildInputs = with pkgs; [
      libffi
      libxml2
      zlib
      # Decides what the proofs of machine code cannot see by themselves.
      z3
      cargo-fuzz
      cargo-mutants
    ];
    LLVM_SYS_211_PREFIX = "${pkgs.llvmPackages_21.llvm.dev}";
    LD_LIBRARY_PATH = lib.makeLibraryPath (runtimeLibs ++ [pkgs.llvmPackages_21.llvm.lib]);
  };
})
