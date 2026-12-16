terraform {
  required_version = ">= 1.11"

  required_providers {
    mci = {
      source  = "metor-io/mci"
      version = "~> 0.1"
    }
  }

  # State lives in the cluster, in a Secret in metor-io/ci's metor-ci-terraform namespace,
  # beside the ci repository's own (suffix `github`). Point the backend at the cluster with
  # KUBE_CONFIG_PATH from a workstation, or KUBE_IN_CLUSTER_CONFIG=true from the deployer, which
  # is how CI applies it (.ci/pipeline.py). It locks with a Lease.
  backend "kubernetes" {
    namespace     = "metor-ci-terraform"
    secret_suffix = "metor"
  }
}
