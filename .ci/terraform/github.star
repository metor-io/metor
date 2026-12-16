# The `github` spec: one job that fetches the pushed commit and creates the jobs in its
# .ci/main.toml. Managed together with the `github` webhook by .ci/terraform/.

def main(
        repository = string(None, description = "owner/name of the repository"),
        sha = string(None, pattern = "[0-9a-f]{40}", description = "the commit to build"),
        ref = string(None, description = "the pushed ref, such as refs/heads/main")):
    # The reporter's status context is `metor-ci/<job name>`, so the name stays fixed.
    return job(
        "github",
        [task(
            "main",
            [
                "git init -q src",
                'git -C src fetch -q --depth 1 "https://github.com/$GITHUB_REPOSITORY.git" "$GITHUB_SHA"',
                "git -C src checkout -q FETCH_HEAD",
                "[ -f src/.ci/main.toml ] || { echo 'no .ci/main.toml at this commit'; exit 0; }",
                "metor-ci job create -f src/.ci/main.toml --env GITHUB_REPOSITORY --env GITHUB_SHA --env GITHUB_REF",
            ],
            # Payload values reach the task only as env, which no shell parses; cmds stay literal.
            env = {"GITHUB_REPOSITORY": repository, "GITHUB_SHA": sha, "GITHUB_REF": ref},
        )],
        runner = runner.contains("tags", "k8s"),
    )
