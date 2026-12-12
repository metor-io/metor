"""Helpers for this repository's jobs, on top of `metor_ci`."""

from metor_ci import contains, job, task

CHECKOUT = [
    "git init -q src",
    'git -C src fetch -q --depth 1 "https://github.com/$GITHUB_REPOSITORY.git" "$GITHUB_SHA"',
    "git -C src checkout -q FETCH_HEAD",
]


def checkout():
    """Fetches `$GITHUB_SHA` into `src/`, shallowly."""
    return task("checkout", CHECKOUT)


def nix_task(id, script, depends_on=("checkout",), shell="rust", **kw):
    """Runs `script` with bash inside the flake's `shell` dev shell, from the checkout."""
    heredoc = f"cd src && nix develop .#{shell} -c bash <<'EOF'\nset -euo pipefail\n{script}\nEOF"
    return task(id, [heredoc], depends_on=depends_on, **kw)


def nix_job(name, tasks, **kw):
    """A job on a runner with Nix: a checkout, then `tasks`."""
    return job(name, [checkout(), *tasks], selector=contains("tags", "nix"), **kw)
