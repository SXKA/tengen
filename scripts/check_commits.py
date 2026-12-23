"""Check the actual commits in a push or PR, excluding GitHub's test merge."""

import argparse
import os
import re
import subprocess
import sys

TYPES = ("build", "chore", "ci", "docs", "feat", "fix", "perf", "refactor", "style", "test")
SUBJECT = re.compile(r"([a-z]+)\([a-z][a-z0-9]*(?:-[a-z0-9]+)*\)!?: [a-z].*")


def problem(subject):
    match = SUBJECT.fullmatch(subject)
    if not match or match[1] not in TYPES:
        return "expected type(scope): summary, e.g. fix(board): reject occupied cells"
    if not subject.isprintable() or subject != subject.strip():
        return "remove control characters or trailing whitespace"
    if subject.endswith("."):
        return "omit the final period"
    return None


def commits(base, head):
    if not all(re.fullmatch("[0-9a-f]{40}", sha) for sha in (base, head)):
        raise ValueError("expected full base and head commit IDs")
    revision = head if base == "0" * 40 else f"{base}..{head}"
    raw = subprocess.check_output(["git", "log", "-z", "--format=%H%x00%B", revision])
    if raw:
        fields = iter(raw.decode("utf-8").removesuffix("\0").split("\0"))
        for sha, message in zip(fields, fields, strict=True):
            yield sha[:12], message.partition("\n")[0]


def check(label, subject):
    error = problem(subject)
    if error:
        print(f"{label}: {error}. Got {subject!r}", file=sys.stderr)
        return False
    if len(subject) > 72:
        print(f"{label}: consider shortening the {len(subject)}-character subject to 72.")
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base")
    parser.add_argument("head")
    args = parser.parse_args()
    valid = True
    if os.environ.get("PR_TITLE"):
        valid = check("PR title", os.environ["PR_TITLE"])
    count = 0
    for count, (sha, subject) in enumerate(commits(args.base, args.head), 1):
        valid &= check(sha, subject)
    print(f"Checked {count} commits.")
    return 0 if valid else 1


if __name__ == "__main__":
    sys.exit(main())
