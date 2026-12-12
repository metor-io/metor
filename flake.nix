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
