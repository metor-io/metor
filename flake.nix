{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";
    crane.url = "github:ipetkov/crane";
    systems.url = "github:nix-systems/default";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils = {
      url = "github:numtide/flake-utils";
      inputs.systems.follows = "systems";
    };
  };

  outputs = {
    nixpkgs,
    crane,
    rust-overlay,
    flake-utils,
    ...
  }:
    flake-utils.lib.eachDefaultSystem (
      system: let
        pkgs = nixpkgs.legacyPackages.${system}.extend rust-overlay.overlays.default;
        rustToolchain = p: p.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
        package = args: pkgs.callPackage ./nix/package.nix ({inherit crane rustToolchain;} // args);
        terraform = pkgs.callPackage ./nix/terraform.nix {};
        k8sExample = pkgs.callPackage ./nix/k8s-example.nix {inherit crane rustToolchain;};
      in {
        packages = {
          # The `metor` CLI.
          metor = package {
            crate = "metor-fsw-3";
            bin = "metor";
          };
          metor-db = package {
            crate = "metor-db";
            bin = "metor-db";
          };
          # The images of examples/k8s-fsw3.
          k8s-example-telemetry = k8sExample.telemetry-image;
          k8s-example-panel = k8sExample.panel-image;
          k8s-example-target = k8sExample.target;
          k8s-example-page = k8sExample.page;
          # CI's .ci/terraform/ applies with it.
          inherit terraform;
        };
        devShells = import ./nix/shell.nix {
          inherit pkgs rustToolchain terraform;
          inherit (pkgs) lib;
        };
      }
    );
}
