#!/usr/bin/env bash
# Runs terraform on this directory, with terraform from the flake's nixpkgs (unfree there):
#
#   .ci/terraform/tf.sh plan
#   .ci/terraform/tf.sh apply
#
# The `mci` provider comes from the Terraform registry. The state backend needs the cluster:
# KUBE_CONFIG_PATH from a workstation, or KUBE_IN_CLUSTER_CONFIG=true in a pod. The server and
# token come from METOR_CI_API_URL and METOR_CI_TOKEN, or TF_VAR_endpoint and TF_VAR_token.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"

terraform() {
    NIXPKGS_ALLOW_UNFREE=1 nix shell --impure --inputs-from "$root" nixpkgs#terraform -c \
        terraform -chdir="$here" "$@"
}
terraform init -input=false
terraform "$@"
