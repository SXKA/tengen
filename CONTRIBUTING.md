# Contributing to Tengen

Use a topic branch based on the current `master`. Keep one change per pull
request and include the commands or positions needed to reproduce your results.

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/)
with a scope for commit subjects, pull request titles and merge commits.

```text
fix(arena): adjudicate Renju positions with no legal black move
perf(movegen): scan candidate rows for opposing fours
ci(release): verify native builds before publishing (#206)
```

- Choose `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `ci`, `build`, `style` or `chore`.
- Name the affected component in lowercase. Use hyphens between words.
- Start the English summary with a lowercase imperative verb. Omit the final
  period. Aim for 72 characters including the PR number on merge commits.
- For a breaking change, add `!` after the scope and describe the migration in
  the body. Keep evidence, rationale and attribution in the body.

The **Commit Messages** workflow checks the title and every new commit in a
PR. It checks the actual merge commit on pushes to `master`. It validates the
format and reports long subjects as advice. Reviewers check the wording.

Run the same checks locally with Python 3.10 or later.

```sh
git fetch origin master
python3 -B scripts/test_check_commits.py
PR_TITLE='fix(board): reject occupied cells' python3 -B scripts/check_commits.py \
  "$(git rev-parse origin/master)" "$(git rev-parse HEAD)"
```
