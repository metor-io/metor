"""Builders for metor-ci jobs, and `submit` to create them from inside a running job.

The functions return plain dicts in the format `metor-ci job create -f` reads (`CreateJob`
and `CreateTask`). Standard library only, so the pipeline runs with any `python3`.
"""

import json
import os
import subprocess
import sys

# Copied into every task, so each job can check out the commit and the GitHub reporter can
# tell which commit a job belongs to.
GITHUB_VARS = ("GITHUB_REPOSITORY", "GITHUB_SHA", "GITHUB_REF")


def task(
    id,
    cmds,
    depends_on=(),
    env=None,
    name=None,
    timeout_secs=None,
    allow_failure=False,
    artifacts=(),
    junit=(),
):
    """One task: `cmds` run as a single `bash -eo pipefail` script in the job's work dir.

    `artifacts` and `junit` are globs relative to the work dir. When the task ends, however it
    ends, the runner uploads their matches as files and as test reports.
    """
    t = {"id": id, "cmds": list(cmds), "depends_on": list(depends_on), "env_vars": dict(env or {})}
    if name:
        t["name"] = name
    if timeout_secs:
        t["timeout_secs"] = timeout_secs
    if allow_failure:
        t["allow_failure"] = True
    if artifacts:
        t["artifacts"] = list(artifacts)
    if junit:
        t["junit"] = list(junit)
    return t


def exact(key, value):
    """A runner selector: metadata `key` equals `value`."""
    return {"kind": "exact", "key": key, "value": value}


def contains(key, value):
    """A runner selector: metadata `key` (a list or string) contains `value`."""
    return {"kind": "contains", "key": key, "value": value}


def job(name, tasks, selector=None, depends_on=(), allow_failure=False, env=None):
    """A job: a DAG of tasks that one runner runs in one work dir.

    `depends_on` takes other jobs from the same `submit` call, which creates them first and
    passes their ids. `env` is added to every task, after the GitHub variables.
    """
    shared = {k: os.environ[k] for k in GITHUB_VARS if k in os.environ}
    shared.update(env or {})
    j = {"name": name, "tasks": [{**t, "env_vars": {**shared, **t["env_vars"]}} for t in tasks]}
    if selector:
        j["runner_selector"] = selector
    if allow_failure:
        j["allow_failure"] = True
    j["_after"] = list(depends_on)
    return j


def submit(jobs):
    """Creates `jobs` in order as children of the current job, or prints them.

    Outside a metor-ci job (no `METOR_CI_JOB_ID`), or with `--dry-run`, it prints each job as
    JSON instead, which previews the pipeline.
    """
    dry_run = "--dry-run" in sys.argv or "METOR_CI_JOB_ID" not in os.environ
    ids = {}
    for j in jobs:
        spec = {k: v for k, v in j.items() if k != "_after"}
        after = j["_after"]
        missing = [a["name"] for a in after if id(a) not in ids]
        if missing:
            sys.exit(f"job {j['name']!r} depends on {missing}, which must be submitted before it")
        if dry_run:
            if after:
                spec["depends_on"] = [f"<{a['name']}>" for a in after]
            print(json.dumps(spec, indent=2))
            ids[id(j)] = None
            continue
        if after:
            spec["depends_on"] = [ids[id(a)] for a in after]
        out = subprocess.run(
            ["metor-ci", "-o", "raw", "job", "create", "-f", "-", "--format", "json"],
            input=json.dumps(spec),
            capture_output=True,
            text=True,
        )
        if out.returncode != 0:
            sys.stderr.write(out.stderr)
            sys.exit(f"creating job {j['name']!r} failed")
        ids[id(j)] = int(out.stdout.strip())
        print(f"created #{ids[id(j)]} {j['name']}")
