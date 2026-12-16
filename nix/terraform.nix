# Terraform from HashiCorp's release binaries (releases.hashicorp.com; its GitHub releases carry
# none), so it isn't built from source and needs no unfree opt-in. The hashes are the release's
# SHA256SUMS. To bump: set `version`, then take the four lines of
# https://releases.hashicorp.com/terraform/<version>/terraform_<version>_SHA256SUMS and convert
# each with `nix hash convert --hash-algo sha256 --to sri <hex>`.
{
  lib,
  stdenvNoCC,
  fetchurl,
  unzip,
}: let
  version = "1.17.3";
  platforms = {
    x86_64-linux = {
      arch = "linux_amd64";
      hash = "sha256-wCDaPiuearFIQRkDS/5CM6orFmn8EOJFXt3tAgzNBRA=";
    };
    aarch64-linux = {
      arch = "linux_arm64";
      hash = "sha256-93bHm/2KucLd7zaiosJ7i0T5zQq1b35s4eOeWISphds=";
    };
    x86_64-darwin = {
      arch = "darwin_amd64";
      hash = "sha256-9dxBX/k2iwhW88l8kBkb9HFfn5z8vW6cmSZRXNH58sQ=";
    };
    aarch64-darwin = {
      arch = "darwin_arm64";
      hash = "sha256-HsgYaU9JBaAW802vEx6m6KBY0cj7Ax7KO2OhnR8i0YQ=";
    };
  };
  platform =
    platforms.${stdenvNoCC.hostPlatform.system}
    or (throw "terraform: no release binary for ${stdenvNoCC.hostPlatform.system}");
in
  stdenvNoCC.mkDerivation {
    pname = "terraform";
    inherit version;

    src = fetchurl {
      url = "https://releases.hashicorp.com/terraform/${version}/terraform_${version}_${platform.arch}.zip";
      inherit (platform) hash;
    };

    nativeBuildInputs = [unzip];
    sourceRoot = ".";
    dontConfigure = true;
    dontBuild = true;
    # A static Go binary: nothing to patch on Linux, and stripping would break its signature on macOS.
    dontStrip = true;
    dontPatchELF = true;

    installPhase = ''
      runHook preInstall
      install -Dm755 terraform $out/bin/terraform
      runHook postInstall
    '';

    doInstallCheck = true;
    installCheckPhase = ''
      $out/bin/terraform version | grep -q "Terraform v${version}"
    '';

    meta = {
      description = "Infrastructure as code (HashiCorp release binary)";
      homepage = "https://www.terraform.io";
      platforms = builtins.attrNames platforms;
      mainProgram = "terraform";
    };
  }
