import unittest
from unittest.mock import patch

import retry_orchestra_npm as retry


def job(name: str, conclusion: str, started: bool) -> dict:
    return {
        "name": name,
        "conclusion": conclusion,
        "steps": [{"name": "Set up job"}] if started else [],
        "runner_name": "GitHub Actions 1" if started else "",
    }


class RetryOrchestraNpmTest(unittest.TestCase):
    def setUp(self) -> None:
        self.run_ = {
            "id": 1,
            "event": "push",
            "status": "completed",
            "conclusion": "failure",
            "run_attempt": 2,
            "head_sha": "a" * 40,
            "html_url": "https://example.com/run",
        }
        self.jobs = [
            job("pack (linux)", "success", True),
            job("pack (mac)", "cancelled", False),
            job("publish", "skipped", False),
        ]

    def decide(self, published: bool = False, **run: object) -> bool:
        return retry.decide({**self.run_, **run}, self.jobs, published)[0]

    def test_reruns_when_no_runner_took_a_job(self) -> None:
        self.assertTrue(self.decide())

    def test_leaves_a_job_that_ran_and_failed(self) -> None:
        for conclusion in ("failure", "cancelled", "timed_out"):
            self.jobs[0] = job("pack (linux)", conclusion, True)
            self.assertFalse(self.decide())

    def test_leaves_other_runs(self) -> None:
        self.assertFalse(retry.decide(None, [], False)[0])
        self.assertFalse(self.decide(status="queued", conclusion=None))
        self.assertFalse(self.decide(status="in_progress", conclusion=None))
        self.assertFalse(self.decide(conclusion="success"))
        self.assertFalse(self.decide(conclusion="cancelled"))
        self.assertFalse(self.decide(published=True))

    def test_stops_at_the_attempt_limit(self) -> None:
        self.assertTrue(self.decide(run_attempt=retry.MAX_ATTEMPTS - 1))
        self.assertFalse(self.decide(run_attempt=retry.MAX_ATTEMPTS))

    def test_picks_the_newest_release_run(self) -> None:
        runs = [{**self.run_, "event": "pull_request"}, {**self.run_, "id": 7}]
        with patch.object(retry, "gh_api", return_value={"workflow_runs": runs}):
            self.assertEqual(retry.latest_release_run("o/r")["id"], 7)

    def watch(self, *states: object) -> tuple[list[int], float]:
        """Watch runs that go through `states`, one per check, on a fake clock."""
        clock = [0.0]
        reruns: list[int] = []
        remaining = list(states)

        def check(repo: str) -> tuple:
            state = remaining.pop(0) if len(remaining) > 1 else remaining[0]
            if isinstance(state, Exception):
                raise state
            run, jobs, age = state
            self.age = age
            return run, *retry.decide(run, jobs, False)

        def sleep(seconds: float) -> None:
            clock[0] += seconds

        with (
            patch.object(retry, "check", side_effect=check),
            patch.object(retry, "seconds_since_update", lambda run: self.age),
            patch.object(
                retry,
                "rerun_failed_jobs",
                side_effect=lambda repo, run: reruns.append(run["run_attempt"]),
            ),
            patch.object(retry.time, "sleep", side_effect=sleep),
            patch.object(retry.time, "monotonic", side_effect=lambda: clock[0]),
            patch("builtins.print"),
        ):
            retry.watch("o/r")
        return reruns, clock[0]

    def test_watch_retries_with_a_gap_until_success(self) -> None:
        gap = retry.RETRY_GAP_SECONDS
        waiting = {**self.run_, "status": "queued", "conclusion": None}
        third = {**self.run_, "run_attempt": 3}
        success = {**self.run_, "conclusion": "success", "run_attempt": 4}
        reruns, _ = self.watch(
            (self.run_, self.jobs, 0),
            (self.run_, self.jobs, gap),
            (waiting, [], 0),
            (third, self.jobs, 0),
            (third, self.jobs, gap),
            (waiting, [], 0),
            (success, [], 0),
        )
        self.assertEqual(reruns, [2, 3])

    def test_watch_stops_for_a_real_failure(self) -> None:
        jobs = [job("pack (mac)", "failure", True)]
        self.assertEqual(self.watch((self.run_, jobs, 10**6)), ([], 0))

    def test_watch_stops_at_its_deadline(self) -> None:
        waiting = {**self.run_, "status": "in_progress", "conclusion": None}
        reruns, elapsed = self.watch((waiting, [], 0))
        self.assertEqual(reruns, [])
        self.assertEqual(elapsed, retry.WATCH_SECONDS)

    def test_watch_survives_a_few_errors_only(self) -> None:
        success = ({**self.run_, "conclusion": "success"}, [], 0)
        self.assertEqual(self.watch(OSError("x"), OSError("x"), success)[0], [])
        with self.assertRaises(OSError):
            self.watch(OSError("x"))

    def test_reruns_only_failed_jobs_and_reads_github_times(self) -> None:
        with patch.object(retry, "gh_api") as gh_api:
            retry.rerun_failed_jobs("o/r", self.run_)
        gh_api.assert_called_once_with(
            "-X", "POST", "repos/o/r/actions/runs/1/rerun-failed-jobs"
        )
        with patch.object(retry.time, "time", return_value=1798461577.0):
            run = {"updated_at": "2026-12-28T12:39:07Z"}
            self.assertEqual(retry.seconds_since_update(run), 30)


if __name__ == "__main__":
    unittest.main()
