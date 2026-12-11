# One binary of the workspace.
{
  pkgs,
  lib,
  crane,
  rustToolchain,
  crate,
  bin,
}: let
  craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
in
  craneLib.buildPackage {
    pname = bin;
    version = (lib.importTOML ../Cargo.toml).workspace.package.version;
    src = ../.;
    strictDeps = true;
    doCheck = false;
    cargoArtifacts = null;
    cargoExtraArgs = "--locked --package ${crate} --bin ${bin}";
    nativeBuildInputs = [pkgs.pkg-config];
    meta.mainProgram = bin;
  }
