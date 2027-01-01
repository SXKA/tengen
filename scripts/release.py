"""Validate a stable Tengen release and render its GitHub notes (Python 3.11+)."""
import argparse
import hashlib
import re
import tarfile
import tomllib
import zipfile
from datetime import date
from pathlib import Path

TARGETS = {
    "Windows x64": "x86_64-pc-windows-msvc",
    "macOS, Apple silicon": "aarch64-apple-darwin",
    "macOS, Intel": "x86_64-apple-darwin",
    "Linux x64, glibc": "x86_64-unknown-linux-gnu",
}


def executables(target):
    """Map packaged engine names to the Cargo BMI2 feature setting."""
    suffix = ".exe" if "windows" in target else ""
    binaries = {"pbrain-tengen" + suffix: False}
    if target.startswith("x86_64-"):
        binaries["pbrain-tengen-bmi2" + suffix] = True
    return binaries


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

Extract the archive and add one engine to [Piskvork](https://gomocup.org/download-gomocup-manager/)
or another Gomocup manager. Use `pbrain-tengen` for the portable build.
On x64 CPUs with fast BMI2, you can choose `pbrain-tengen-bmi2` instead.
Windows adds `.exe` to both names. Apple silicon uses only the portable build.
Run the selected engine with `--version` to check the installed version.

Compare your archive's SHA-256 digest with [`SHA256SUMS`]({url}/SHA256SUMS).
Use `Get-FileHash` in PowerShell, `shasum -a 256` on macOS or `sha256sum` on Linux.
"""


def check_engines(path, tag, target):
    """Check the actual archive before publishing the release."""
    expected = {f"tengen-{tag}-{target}/{name}" for name in executables(target)}
    engines = {}
    try:
        if path.suffix == ".zip":
            with zipfile.ZipFile(path) as archive:
                for entry in archive.infolist():
                    name = entry.filename
                    if Path(name).name.startswith("pbrain-"):
                        engines.setdefault(name, []).append(archive.read(entry))
        else:
            with tarfile.open(path, "r:gz") as archive:
                for item in archive:
                    if Path(item.name).name.startswith("pbrain-"):
                        if not item.isfile() or not item.mode & 0o111:
                            raise ValueError(f"Not an executable file: {item.name}")
                        engines.setdefault(item.name, []).append(archive.extractfile(item).read())
    except (tarfile.TarError, zipfile.BadZipFile, EOFError) as error:
        raise ValueError(f"Unreadable archive: {path.name}") from error
    if engines.keys() != expected or any(len(v) != 1 or not v[0] for v in engines.values()):
        raise ValueError(f"Missing, duplicate, empty or unexpected engine in {path.name}")
    if len({v[0] for v in engines.values()}) != len(expected):
        raise ValueError(f"Identical engine variants in {path.name}")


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

    for label, name in archives(tag).items():
        check_engines(dist / name, tag, TARGETS[label])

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
