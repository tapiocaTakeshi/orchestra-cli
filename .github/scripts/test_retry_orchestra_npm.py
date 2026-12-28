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

    def run_main(self, *argv: str) -> list[tuple]:
        def fake(*args: str) -> dict:
            calls.append(args)
            if "/workflows/" in args[-1]:
                return {"workflow_runs": [self.run_]}
            return {"jobs": self.jobs}

        calls: list[tuple] = []
        with (
            patch.object(retry, "gh_api", side_effect=fake),
            patch.object(retry, "is_published", return_value=False),
            patch.dict("os.environ", {"GITHUB_REPOSITORY": "o/r"}),
            patch("sys.argv", ["retry", *argv]),
            patch("builtins.print"),
        ):
            retry.main()
        return [call for call in calls if "POST" in call]

    def test_posts_one_rerun_and_none_in_a_dry_run(self) -> None:
        self.assertEqual(
            self.run_main(),
            [("-X", "POST", "repos/o/r/actions/runs/1/rerun-failed-jobs")],
        )
        self.assertEqual(self.run_main("--dry-run"), [])


if __name__ == "__main__":
    unittest.main()
