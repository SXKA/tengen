"""Validate a stable Tengen release and render its GitHub notes (Python 3.11+)."""
import argparse
import hashlib
import re
import tomllib
from datetime import date
from pathlib import Path

TARGETS = {
    "Windows x64": "x86_64-pc-windows-msvc",
    "macOS, Apple silicon": "aarch64-apple-darwin",
    "macOS, Intel": "x86_64-apple-darwin",
    "Linux x64, glibc": "x86_64-unknown-linux-gnu",
}


def archives(tag):
    return {
        label: f"tengen-{tag}-{target}" + (".zip" if "windows" in target else ".tar.gz")
        for label, target in TARGETS.items()
    }


def notes(tag, changelog, repository):
    if not re.fullmatch(r"v(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", tag):
        raise ValueError(f"Expected a stable vMAJOR.MINOR.PATCH tag, got {tag!r}")
    sections = re.split(r"(?m)^## ", changelog)[1:]
    matching = [s for s in sections if s.partition(" - ")[0] == tag[1:]]
    if len(matching) != 1:
        raise ValueError(f"Expected one dated CHANGELOG.md entry for {tag}")
    heading, _, body = matching[0].partition("\n")
    date.fromisoformat(heading.split(" - ", 1)[1])
    if not body.strip():
        raise ValueError(f"Missing release notes for {tag}")

    url = f"https://github.com/{repository}/releases/download/{tag}"
    links = "\n".join(
        f"| {label} | [`{name}`]({url}/{name}) |" for label, name in archives(tag).items()
    )
    return f"""{body.strip()}

### Downloads

| Platform | Archive |
| --- | --- |
{links}

Extract the archive and add `pbrain-tengen` (`pbrain-tengen.exe` on Windows)
as a brain in [Piskvork](https://gomocup.org/download-gomocup-manager/) or
another Gomocup manager. Run `pbrain-tengen --version` to check the installed version.

Compare your archive's SHA-256 digest with [`SHA256SUMS`]({url}/SHA256SUMS).
Use `Get-FileHash` in PowerShell, `shasum -a 256` on macOS or `sha256sum` on Linux.
"""


def checksums(tag, dist):
    """Require one matching bench signature and one archive per target."""
    names = sorted(archives(tag).values())
    benches = [f"bench-{target}.txt" for target in TARGETS.values()]
    expected = set(names + benches)
    actual = {path.name for path in dist.iterdir()}
    if actual != expected:
        raise ValueError(f"Missing or unexpected artifacts: {sorted(actual ^ expected)}")

    signatures = {(dist / name).read_text().strip() for name in benches}
    if len(signatures) != 1 or not re.fullmatch(r"nodes [1-9][0-9]*", next(iter(signatures))):
        raise ValueError(f"Invalid or inconsistent bench results: {sorted(signatures)}")

    lines = []
    for name in names:
        data = (dist / name).read_bytes()
        if not data:
            raise ValueError(f"Empty archive: {name}")
        lines.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
    (dist / "SHA256SUMS").write_text("".join(lines), encoding="ascii")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag")
    parser.add_argument("--repository", default="SXKA/tengen")
    parser.add_argument("--dist", type=Path, help="verify build artifacts and write SHA256SUMS")
    args = parser.parse_args()
    version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    if args.tag != "v" + version:
        parser.error(f"{args.tag} does not match workspace version {version}")
    try:
        body = notes(args.tag, Path("CHANGELOG.md").read_text(encoding="utf-8"), args.repository)
        if args.dist:
            checksums(args.tag, args.dist)
    except ValueError as error:
        parser.error(str(error))
    print(body, end="")


if __name__ == "__main__":
    main()
