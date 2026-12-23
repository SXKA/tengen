"""Regression tests for the commit message workflow."""

import unittest
from unittest.mock import patch

from check_commits import commits, problem


class SubjectTests(unittest.TestCase):
    def test_project_subjects(self):
        for subject in (
            "feat(openings): add 15×15 positions (#152)",
            "perf(movegen): scan candidate rows",
            "fix(web-ui): keep the board visible",
            "ci(actions)!: retire the old runner",
        ):
            with self.subTest(subject=subject):
                self.assertIsNone(problem(subject))

    def test_invalid_subjects(self):
        for subject in (
            "Update file", "feat: add a button", "other(tt): test",
            "fix(TT): stop", "fix(): stop", "fix(tt):  stop", "fix(tt): ",
            "fix(tt): Stop", "fix(tt): stop.", "fix(tt): stop ",
            "fix(tt): stop\t", "fix(tt): stop\nnow",
        ):
            with self.subTest(subject=subject):
                self.assertIsNotNone(problem(subject))

    @patch("check_commits.subprocess.check_output")
    def test_range_checks_each_first_line_including_merges(self, git):
        base, head = "a" * 40, "b" * 40
        git.return_value = (
            f"{head}\0feat(web): show moves (#5)\n\nBody.\n\0"
            f"{'c' * 40}\0Update file\0"
        ).encode()
        self.assertEqual(list(commits(base, head)), [
            (head[:12], "feat(web): show moves (#5)"), ("c" * 12, "Update file")
        ])
        self.assertEqual(git.call_args.args[0][-1], f"{base}..{head}")

    @patch("check_commits.subprocess.check_output", return_value=b"")
    def test_first_push_and_empty_range(self, git):
        self.assertEqual(list(commits("0" * 40, "d" * 40)), [])
        self.assertEqual(git.call_args.args[0][-1], "d" * 40)


if __name__ == "__main__":
    unittest.main()
