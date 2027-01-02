"""The CI pipeline for this repository: what `just ci` checks, as metor-ci jobs.

.ci/main.toml runs this from the pushed commit; it creates one job per unit that runs in
parallel and reports its own status. Run it anywhere else to print the jobs instead.
"""

from metor_ci import contains, job, submit, task
from steps import checkout, nix_job, nix_task

# The runner's work dir is <work_dir>/jobs/<id>; the cache sits beside the jobs, so it survives
# them and later builds on the same runner are incremental. The target dir is this repository's
# own, so a metor-io/ci build on the same runner never waits on its lock. Tools turn color off
# when their output isn't a terminal, so ask for it. CARGO_BUILD_JOBS caps rustc and linker
# processes, as in metor-io/ci: uncapped, linking the test binaries starves the node.
CACHE = '"$METOR_CI_WORKDIR/../../cache/metor"'
CARGO = f"export CARGO_TERM_COLOR=always CARGO_BUILD_JOBS=8 CARGO_TARGET_DIR={CACHE}/target"


def cargo(id, script, **kw):
    return nix_task(id, f"{CARGO}\n{script}", **kw)


# nextest writes its JUnit report under the workspace's own `target/nextest/<profile>`, not
# CARGO_TARGET_DIR, so it's in the checkout, where the task's `junit` glob finds it and the
# runner uploads it, pass or fail. nextest skips doctests, so `cargo test --doc` runs them.
TEST = """\
cargo nextest run --workspace --exclude adcs-fsw3 --locked --no-fail-fast --profile ci
cargo test --doc --workspace --exclude adcs-fsw3 --locked --no-fail-fast"""

# adcs-fsw3 links two packs, so it is tested apart from the rest of the workspace: building them
# alongside turns on their `export` features, whose C symbols collide under GNU ld (see `just
# test`). Its own target dir keeps the different feature sets from rebuilding each other.
TEST_ADCS = f"""\
export CARGO_TARGET_DIR={CACHE}/target-adcs
cargo nextest run -p adcs-fsw3 --locked --no-fail-fast --profile ci-adcs"""

# The Python dialect's machine code, its proofs, and random programs. They need LLVM, which only
# the `native` shell has, and features the workspace tests leave off, so they get a target dir too.
TEST_LANG = f"""\
export CARGO_TARGET_DIR={CACHE}/target-lang
cargo clippy -p metor-lang --features native,verify --all-targets --locked -- -D warnings
cargo nextest run -p metor-lang --features native,verify --locked --no-fail-fast --profile ci-lang
cargo nextest run -p metor-fsw-3 --features lang-native --test lang --test pack_dev \\
  --locked --no-fail-fast --profile ci-lang-fsw"""

# Applies .ci/terraform/ (this repository's project, `github` spec and webhook) to the server for
# pushes to main, and plans it for other branches. It runs on metor-io/ci's deployer, whose
# environment holds the admin token as TF_VAR_token and whose ServiceAccount may keep the state in
# metor-ci-terraform. Without the token the task says so and succeeds, so the pipeline still runs
# elsewhere. The mci provider comes from the Terraform registry, terraform from the flake
# (nix/terraform.nix).
TERRAFORM = """\
set -euo pipefail
if [ -z "${TF_VAR_token:-}" ]; then
    echo "no TF_VAR_token on this runner: not applying terraform"
    exit 0
fi
cd src
export KUBE_IN_CLUSTER_CONFIG=true TF_IN_AUTOMATION=1 TF_INPUT=0
export TF_VAR_endpoint=http://metor-ci-server.metor-ci.svc:8420
terraform() {
    nix shell .#terraform -c terraform -chdir=.ci/terraform "$@"
}
terraform init
if [ "$GITHUB_REF" = refs/heads/main ]; then
    terraform apply -auto-approve -lock-timeout=10m
else
    terraform plan -lock-timeout=10m
fi
"""

build = nix_job(
    "build",
    [
        cargo("fmt", "cargo fmt --all --check"),
        cargo(
            "clippy",
            "cargo clippy --workspace --all-targets --locked -- -D warnings",
        ),
        cargo(
            "test",
            TEST,
            depends_on=["clippy"],
            junit=["src/target/nextest/ci/junit.xml"],
        ),
        cargo(
            "test-adcs",
            TEST_ADCS,
            depends_on=["test"],
            junit=["src/target/nextest/ci-adcs/junit.xml"],
        ),
        cargo(
            "test-lang",
            TEST_LANG,
            shell="native",
            depends_on=["test-adcs"],
            junit=[
                "src/target/nextest/ci-lang/junit.xml",
                "src/target/nextest/ci-lang-fsw/junit.xml",
            ],
        ),
    ],
)

jobs = [
    build,
    # On the deployer, the only runner that holds the admin token and may reach the state.
    job(
        "terraform",
        [checkout(), task("terraform", [TERRAFORM], depends_on=["checkout"])],
        selector=contains("tags", "deploy"),
        depends_on=[build],
    ),
]

submit(jobs)
