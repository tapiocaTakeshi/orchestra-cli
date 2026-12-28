"""Rerun the failed jobs of the Orchestra npm release when no runner took them.

GitHub cancels a hosted-runner job that waits about 15 minutes without getting a
machine, which happens to the macOS builds when GitHub runs short of Macs. The
publish job needs every platform, so one missing machine blocks the release.
Jobs that did start and then failed are never rerun: those need a person.
"""

import argparse
import base64
import json
import os
import subprocess
import urllib.error
import urllib.request

WORKFLOW = "orchestra-npm.yml"
# GitHub allows 50 reruns of a run; keep some for reruns by hand.
MAX_ATTEMPTS = 40
RELEASE_EVENTS = ("push", "workflow_dispatch")
FAILED = ("failure", "cancelled", "timed_out", "startup_failure")


def never_started(job: dict) -> bool:
    return not job.get("steps") and not job.get("runner_name")


def decide(run: dict | None, jobs: list[dict], published: bool) -> tuple[bool, str]:
    """Return whether to rerun the failed jobs of `run`, and why."""
    if run is None:
        return False, "there is no release run on main"
    if run["status"] != "completed":
        return False, f"attempt {run['run_attempt']} is still {run['status']}"
    # A run that someone cancels by hand concludes as "cancelled", not "failure".
    if run["conclusion"] != "failure":
        return False, f"the run concluded as {run['conclusion']}"
    if published:
        return False, "this version is already on npm"
    failed = [job for job in jobs if job["conclusion"] in FAILED]
    broken = [job["name"] for job in failed if not never_started(job)]
    if broken:
        return False, f"these jobs ran and failed: {', '.join(broken)}"
    if not failed:
        return False, "no failed job was found"
    if run["run_attempt"] >= MAX_ATTEMPTS:
        return False, f"it already had {run['run_attempt']} attempts"
    names = ", ".join(job["name"] for job in failed)
    return True, f"no runner took: {names}"


def gh_api(*args: str) -> dict:
    result = subprocess.run(
        ["gh", "api", *args], check=True, capture_output=True, text=True
    )
    return json.loads(result.stdout or "{}")


def latest_release_run(repo: str) -> dict | None:
    # Pull request runs build but never publish, so they are left alone. Only the
    # newest run counts: an older one would publish an outdated version.
    runs = gh_api(
        f"repos/{repo}/actions/workflows/{WORKFLOW}/runs?branch=main&per_page=30"
    )["workflow_runs"]
    return next((run for run in runs if run["event"] in RELEASE_EVENTS), None)


def is_published(repo: str, sha: str) -> bool:
    content = gh_api(f"repos/{repo}/contents/orchestra-npm/package.json?ref={sha}")
    manifest = json.loads(base64.b64decode(content["content"]))
    url = f"https://registry.npmjs.org/{manifest['name']}/{manifest['version']}"
    try:
        with urllib.request.urlopen(url, timeout=30):
            return True
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return False
        raise


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]

    run = latest_release_run(repo)
    jobs: list[dict] = []
    published = False
    if run and run["status"] == "completed" and run["conclusion"] == "failure":
        jobs = gh_api(f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100")[
            "jobs"
        ]
        published = is_published(repo, run["head_sha"])

    rerun, reason = decide(run, jobs, published)
    action = "Rerunning the failed jobs" if rerun else "Nothing to rerun"
    if rerun and args.dry_run:
        action = "Dry run, would rerun the failed jobs"
    link = f" ({run['html_url']})" if run else ""
    print(f"::notice::{action}: {reason}{link}")
    if rerun and not args.dry_run:
        gh_api("-X", "POST", f"repos/{repo}/actions/runs/{run['id']}/rerun-failed-jobs")


if __name__ == "__main__":
    main()
