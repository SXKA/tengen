"""Exercise the retry decision without issuing real GitHub requests."""

from unittest import TestCase, main
from unittest.mock import patch

import retry_macos as policy


class RetryTests(TestCase):
    def setUp(self):
        self.repo = "owner/project"
        self.head = {"full_name": self.repo}
        self.run = dict(id=10, run_attempt=1, status="completed", conclusion="failure",
                        path=".github/workflows/ci.yml", event="pull_request", head_sha="abc",
                        head_branch="branch", head_repository=self.head, pull_requests=[{"number": 8}])
        self.pr = dict(state="open", base={"ref": "master"},
                       head=dict(repo=self.head, sha="abc", ref="branch"))
        self.job = dict(name=policy.MAC, id=19, run_attempt=1, labels=["macos-latest"],
                        steps=[], runner_id=0, status="completed", conclusion="cancelled")
        self.other = dict(name="Engine (Linux)", conclusion="success")
        self.jobs = [self.job, self.other, dict(name=policy.BENCH, conclusion="skipped")]
        self.notes = [dict(annotation_level="failure", message=policy.NOT_ACQUIRED),
                      dict(annotation_level="notice", message=policy.CAPACITY)]
        self.posts = []

    def api(self, path, method="GET"):
        if method == "POST":
            self.posts.append(path)
            return
        return {
            "actions/runs/10": self.run.copy(),
            "pulls/8": self.pr,
            "git/ref/heads/master": {"object": {"sha": "abc"}},
            f"actions/runs/10/attempts/{self.run['run_attempt']}/jobs?per_page=100":
                {"total_count": len(self.jobs), "jobs": self.jobs},
            "check-runs/19/annotations?per_page=100": self.notes,
        }[path]

    def exercise(self, change=None, expected=False, event=None):
        self.posts.clear()
        with patch.object(policy, "api", self.api), patch("time.sleep", side_effect=change) as sleep:
            policy.retry(event or self.run.copy(), self.repo)
        self.assertEqual(self.posts, ["actions/jobs/19/rerun"] if expected else [])
        return sleep

    def test_per_job_backoff_and_limit(self):
        for attempt, delay in enumerate((60, 120, 240), 1):
            self.run["run_attempt"] = self.job["run_attempt"] = attempt
            self.exercise(expected=True).assert_called_once_with(delay)
        self.run["run_attempt"] = self.job["run_attempt"] = 4
        self.exercise().assert_not_called()

    def test_current_master_only(self):
        self.run.update(event="push", head_branch="master")
        self.exercise(expected=True)
        self.run["head_sha"] = "old"
        self.exercise()

    def test_only_zero_step_unassigned_macos_cancellations(self):
        for change in [dict(runner_id=1), dict(steps=[{}]), dict(conclusion="failure"),
                       dict(status="queued"), dict(labels=["self-hosted"]), dict(run_attempt=2)]:
            with self.subTest(change=change), patch.dict(self.job, change):
                self.exercise()
        self.other["conclusion"] = "failure"
        self.exercise()

    def test_require_both_annotations_and_no_other_errors(self):
        original = self.notes
        for notes in [[], original[:1], original[1:], original + [
                dict(annotation_level="failure", message="Manually cancelled")]]:
            self.notes = notes
            self.exercise()

    def test_ignore_other_workflows_and_untrusted_or_stale_heads(self):
        for change in [dict(path=".github/workflows/versus.yml"), dict(status="in_progress"),
                       dict(conclusion="success"), dict(event="workflow_dispatch"),
                       dict(head_repository=None), dict(head_repository={"full_name": "fork/project"}),
                       dict(pull_requests=[]), dict(head_sha="old")]:
            with self.subTest(change=change), patch.dict(self.run, change):
                self.exercise()
        self.exercise(event=dict(self.run, run_attempt=2))

    def test_stop_if_attempt_or_pr_changes_during_backoff(self):
        self.exercise(lambda _: self.pr.update(state="closed")).assert_called_once()
        self.pr.update(state="open")
        self.exercise(lambda _: self.pr["head"].update(sha="new")).assert_called_once()
        self.pr["head"]["sha"] = "abc"
        self.exercise(lambda _: self.run.update(run_attempt=2)).assert_called_once()


if __name__ == "__main__":
    main()
