"""Rerun the failed jobs of the Orchestra npm release when no runner took them.

GitHub cancels a hosted-runner job that waits about 15 minutes without getting a
machine, which happens to the macOS builds when GitHub runs short of Macs. The
publish job needs every platform, so one missing machine blocks the release.
Jobs that did start and then failed are never rerun: those need a person.

With --watch it keeps going for a few hours, because GitHub starts scheduled
workflows of this repository hours late.
"""

import argparse
import base64
import json
import os
import subprocess
import time
import urllib.error
import urllib.request
from datetime import datetime

WORKFLOW = "orchestra-npm.yml"
# GitHub allows 50 reruns of a run; keep some for reruns by hand.
MAX_ATTEMPTS = 40
RELEASE_EVENTS = ("push", "workflow_dispatch")
POLL_SECONDS = 2 * 60
# Pause between a failed attempt and the next one.
RETRY_GAP_SECONDS = 30 * 60
# Hosted jobs are stopped after six hours.
WATCH_SECONDS = 5 * 60 * 60
MAX_ERRORS_IN_A_ROW = 5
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


def check(repo: str) -> tuple[dict | None, bool, str]:
    """Return the newest release run, whether to rerun it, and why."""
    run = latest_release_run(repo)
    jobs: list[dict] = []
    published = False
    if run and run["status"] == "completed" and run["conclusion"] == "failure":
        url = f"repos/{repo}/actions/runs/{run['id']}/jobs?per_page=100"
        jobs = gh_api(url)["jobs"]
        published = is_published(repo, run["head_sha"])
    rerun, reason = decide(run, jobs, published)
    return run, rerun, reason


def rerun_failed_jobs(repo: str, run: dict) -> None:
    gh_api("-X", "POST", f"repos/{repo}/actions/runs/{run['id']}/rerun-failed-jobs")


def seconds_since_update(run: dict) -> float:
    return time.time() - datetime.fromisoformat(run["updated_at"]).timestamp()


def watch(repo: str) -> None:
    deadline = time.monotonic() + WATCH_SECONDS
    errors = 0
    last_reason = ""
    while time.monotonic() < deadline:
        try:
            run, rerun, reason = check(repo)
            if reason != last_reason:
                print(reason, flush=True)
                last_reason = reason
            if rerun and seconds_since_update(run) >= RETRY_GAP_SECONDS:
                rerun_failed_jobs(repo, run)
                print(f"::notice::Rerunning attempt {run['run_attempt']}: {reason}")
            elif not rerun and (run is None or run["status"] == "completed"):
                print(f"::notice::Done: {reason}")
                return
            errors = 0
        except (subprocess.CalledProcessError, OSError) as error:
            errors += 1
            print(f"::warning::{error} {getattr(error, 'stderr', '')}", flush=True)
            if errors >= MAX_ERRORS_IN_A_ROW:
                raise
        time.sleep(POLL_SECONDS)
    print("::notice::Stopped watching; the next start goes on from here.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--watch", action="store_true")
    args = parser.parse_args()
    repo = os.environ["GITHUB_REPOSITORY"]
    if args.watch:
        watch(repo)
        return
    # Without --watch, only show what would happen.
    _, rerun, reason = check(repo)
    print(f"::notice::{'Would rerun' if rerun else 'Nothing to rerun'}: {reason}")


if __name__ == "__main__":
    main()
