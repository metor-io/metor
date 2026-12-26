# CI on metor-ci

This repository's CI runs on the metor-ci cluster that runs metor-io/ci's
(`example/k8s/github` there, served at `https://ci.metor.io`), in a project of its own, `metor`.

- **[`terraform/`](terraform/main.tf)** creates the `metor` project, its `github` spec
  ([`github.star`](terraform/github.star)) and its `github` webhook
  ([`webhook_when.star`](terraform/webhook_when.star), [`webhook_args.star`](terraform/webhook_args.star)).
  It has its own secret, and its own Terraform state (`secret_suffix = "metor"`) beside metor-io/ci's. The `mci` provider comes from the Terraform registry.
- A push to any branch of metor-io/metor runs the spec's job, which creates
  [`main.toml`](main.toml) from the pushed commit. That job runs [`pipeline.py`](pipeline.py), which
  creates the jobs. Jobs land in `metor` because the runner sets `METOR_CI_PROJECT` in every task.
- **`build`** (runners tagged `nix`, in the flake's `.#rust` shell) runs what `just ci` does: `fmt`,
  `clippy -D warnings`, the workspace tests under nextest plus doctests, then adcs-fsw3's tests on
  their own, then metor-lang's machine code and proofs in the `.#native` shell. The nextest runs upload JUnit reports (`.config/nextest.toml`).
- **`terraform`** runs on the deployer once `build` passes. It applies `terraform/` for pushes to
  `main` and plans it for other branches, as metor-io/ci's own `terraform` job does.

Preview the jobs without a cluster: `cd .ci && python3 pipeline.py`.

## Setup

Run these once, from a machine that can reach the cluster.

1. **Apply `terraform/` by hand.** CI only applies it from a pipeline, and nothing runs a pipeline
   until the webhook exists. Copy `terraform.tfvars.example` to `terraform.tfvars` and set a
   random `github_webhook_secret` with `github_webhook_secret_version = 1`. Then:

   ```sh
   export KUBE_CONFIG_PATH=~/.kube/config   # the backend keeps state in metor-ci-terraform
   export METOR_CI_API_URL=https://ci.metor.io METOR_CI_TOKEN=<admin token>
   nix develop .#ops   # has terraform (nix/terraform.nix)
   terraform -chdir=.ci/terraform init
   terraform -chdir=.ci/terraform apply
   terraform -chdir=.ci/terraform output -raw webhook_url  # https://ci.metor.io/hooks/metor/github
   ```

2. **Add the GitHub webhook** in metor-io/metor's Settings → Webhooks: Payload URL from the
   output above, content type `application/json`, the secret from `terraform.tfvars`, and
   **Just the push event**.

3. **Report statuses.** The reporter in metor-io/ci (`example/k8s/github/reporter/`) watches
   one project, `default`, and its GitHub token covers metor-io/ci only. Give metor-io/metor
   its own reporter: a second Deployment with `METOR_CI_PROJECT=metor` and a fine-grained token
   that has **Commit statuses: Read and write** on metor-io/metor. Then the `metor-ci` context is
   the push's whole result, and that's the one to require in branch protection.

## Notes

- **The deployer's admin token is exposed to this repository.** `terraform` runs on the
  deployer, whose `TF_VAR_token` every task there can read. So anyone who can push a branch to
  metor-io/metor can use it from their own `.ci/`, the same trust metor-io/ci places in its
  own pushers.
- **Caches are per runner.** The target dirs live in the runner's `cache/metor/`, apart from
  metor-io/ci's `cache/target`, so neither repository's build waits on the other's lock.
