"""Build and verify the native executables for one release platform."""

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import build_pgo
from release import TARGETS, executables

ROOT = Path(__file__).resolve().parents[1]


def build(target, destination, *, bmi2):
    if target == build_pgo.TARGET:
        build_pgo.build(destination, bmi2=bmi2)
        return

    args = ["cargo", "build", "--release", "--locked", "--target", target,
            "--target-dir", ROOT / "target", "-p", "tengen-piskvork"]
    if bmi2:
        args.extend(["--features", "bmi2"])
    subprocess.run(args, cwd=ROOT, check=True)
    # Cargo uses the same file name for both feature sets. Copy each build
    # before building the next one.
    source = ROOT / "target" / target / "release" / ("pbrain-tengen" + destination.suffix)
    shutil.copy2(source, destination)


def verify(binary):
    def run(*args, text=""):
        return subprocess.check_output([binary, *args], input=text, text=True, timeout=120)

    version = run("--version").strip()
    tag = os.getenv("TENGEN_RELEASE_TAG")
    if tag and version != f"tengen {tag.removeprefix('v')}":
        raise RuntimeError(f"{binary.name} reported {version!r} for {tag}")
    number = version.removeprefix("tengen ")
    if not number or number == version or f'version="{number}"' not in run(text="ABOUT\nEND\n"):
        raise RuntimeError(f"Invalid engine identity for {binary.name}")
    signature = run("bench", "9").partition("\n")[0]
    if not re.fullmatch(r"nodes [1-9][0-9]*", signature):
        raise RuntimeError(f"Invalid bench result for {binary.name}")
    print(binary.name, version, signature)
    return version, signature


def main():
    host = subprocess.check_output(["rustc", "-vV"], text=True, cwd=ROOT)
    host = next(line.removeprefix("host: ") for line in host.splitlines() if line.startswith("host: "))
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", nargs="?", choices=TARGETS.values(), default=host)
    target = parser.parse_args().target
    if host != target or target not in TARGETS.values():
        parser.error(f"Use a native toolchain for a supported release target (host {host})")

    output = ROOT / "target/native" / target
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        reports = set()
        for name, bmi2 in executables(target).items():
            binary = Path(tmp) / name
            build(target, binary, bmi2=bmi2)
            reports.add(verify(binary))
        if len(reports) != 1:
            raise RuntimeError(f"Engine versions or bench results differ on {target}")
        for name in executables(target):
            (Path(tmp) / name).replace(output / name)
        _, signature = reports.pop()
        (output / f"bench-{target}.txt").write_text(signature + "\n", encoding="ascii")


if __name__ == "__main__":
    main()
