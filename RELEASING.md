# Releasing Tengen

Each platform archive contains a portable `pbrain-tengen`. Linux x64, Windows x64
and Intel Macs also include `pbrain-tengen-bmi2`. Windows adds `.exe`. Apple
silicon needs only the portable engine. The website deploys separately.

Use `python3 -B scripts/build_native.py` on the target platform to build and
check the same files locally. Both Linux x64 variants use independent PGO
profiles as described in the [README](README.md). For matches, Versus and
parallel SPRT continue to use `scripts/build_pgo.py` to build the CPU-checked
BMI2 variant at `target/pgo/pbrain-tengen`. SPRT uses each revision's own
script and falls back to Cargo for older revisions. Other native targets use
the ordinary Cargo release profile.

Keep the main executable compatible with the platform's baseline CPU.
Ship any optional instructions in a separately named executable and check
both versions on the same positions. Avoid host-specific compiler flags in
release builds.

## Prepare the release pull request

1. Choose a stable `MAJOR.MINOR.PATCH` version. Use a patch for fixes, a minor
   version for compatible features and a major version for breaking changes.
2. Set `workspace.package.version` in `Cargo.toml`. Run `cargo check --workspace`
   and include the updated `Cargo.lock` in the same PR.
3. Move the changes from **Unreleased** in [CHANGELOG.md](CHANGELOG.md) under
   a new heading such as `## 2.2.0 - 2027-01-15`. Keep **Unreleased** at the top.
   Lead with what changes for players. Include rule and protocol changes,
   migration steps and known limitations. Use absolute links in release entries.
   The workflow adds the download table and checksum instructions.
4. For strength claims, link the match runs. Identify both revisions, the rules,
   board size, opening book, clock and thread count. Report the game count and
   uncertainty. Keep self-play SPRT results separate from matches against other engines.
5. Preview the notes from the repository root with Python 3.11 or newer.
   Replace the example tag with the version in the PR.

```sh
python3 -B scripts/test_release.py
python3 -B scripts/test_build_native.py
python3 -B scripts/test_build_pgo.py
python3 -B scripts/release.py v2.2.0
cargo test --workspace --release --locked
```

Check the review and CI results before merging. A development build identifies
itself as `VERSION+dev.COMMIT` in both `--version` and the Piskvork `ABOUT`
response. The commit is omitted when Git metadata is unavailable.

## Publish

Open **Actions → Release → Run workflow** on the reviewed branch. Enter the tag
with a lowercase `v` prefix. The workflow selects the commit at dispatch and
creates the tag only after verification. Alternatively, pushing a new stable
version tag triggers the same checks. Use one trigger per version.

The workflow checks the tag against Cargo and the changelog. Each platform
runs the engine and protocol tests, checks each executable’s version and records
a depth-9 benchmark. Publication requires four archives containing all seven
executables, distinct binaries within each x64 archive and identical node
counts. The publisher verifies the remote tag's commit and attaches the archives
and `SHA256SUMS` to a new release.

After publication, check the four links and the checksum file on GitHub.
To verify the whole set, download all five files to an empty directory.

```sh
sha256sum -c SHA256SUMS
```

## Recover from a failed run

- If a runner was unavailable, retry the failed job on the same commit.
- If a tag exists without a release, confirm it points to the tested commit
  before retrying. Inspect any draft left by an interrupted upload first.
- To correct prose, edit the release description and its changelog entry.
  Keep published tags and assets intact. Ship a new version for any binary change.
