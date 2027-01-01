"""Build the Linux x64 Piskvork engine with a fresh LLVM execution profile."""

from contextlib import ExitStack
from hashlib import sha256
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"
RULES = (0, 1, 4, 8, 9)
SETTINGS = """START 15
INFO rule {}
INFO thread_num 1
INFO timeout_turn 300000
INFO timeout_match 0
INFO max_memory 167772160
INFO max_depth 13
"""


def profdata():
    version = subprocess.check_output(["rustc", "-vV"], text=True, cwd=ROOT)
    if f"host: {TARGET}" not in version.splitlines():
        raise SystemExit(f"This build requires a native {TARGET} toolchain")
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True, cwd=ROOT)
    tool = Path(sysroot.strip()) / "lib/rustlib" / TARGET / "bin/llvm-profdata"
    if not tool.is_file():
        raise SystemExit("Install the matching tool with `rustup component add llvm-tools-preview`")
    return tool


def compile_engine(target_dir, flag, *, bmi2=True):
    # An explicit host target keeps profiling flags off Cargo's build scripts.
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS=flag, CARGO_INCREMENTAL="0")
    args = ["cargo", "build", "--release", "--locked", "--target", TARGET,
            "--target-dir", target_dir, "-p", "tengen-piskvork"]
    if bmi2:
        args.extend(["--features", "bmi2"])
    subprocess.run(args, cwd=ROOT, env=env, check=True)
    return target_dir / TARGET / "release/pbrain-tengen"


def five(moves):
    """Stop sampling at any five, even if a rule would allow further play."""
    x, y = moves[-1]
    own = set(moves[::-2])
    for dx, dy in ((1, 0), (0, 1), (1, 1), (1, -1)):
        count = 1
        for step in (-1, 1):
            k = step
            while (x + k * dx, y + k * dy) in own:
                count += 1
                k += step
        if count >= 5:
            return True
    return False


def play(binary, rule, raw):
    """Play both sides from empty. Retain the search reports without timing."""
    moves, reports = [], []
    with ExitStack() as stack:
        players = []
        for side in range(2):
            env = os.environ.copy()
            if raw is not None:
                env["LLVM_PROFILE_FILE"] = str(raw / f"{rule}-{side}.profraw")
            p = stack.enter_context(subprocess.Popen(
                [binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env
            ))
            stack.callback(p.kill)
            players.append(p)
            p.stdin.write(SETTINGS.format(rule))
            p.stdin.flush()
            if p.stdout.readline().strip() != "OK":
                raise RuntimeError(f"Failed to start {binary} under rule {rule}")
        for i in range(32):
            p = players[i % 2]
            p.stdin.write("BEGIN\n" if i == 0 else "TURN %d,%d\n" % moves[-1])
            p.stdin.flush()
            for line in p.stdout:
                reports.append(re.sub(r" nps \d+ tm \d+ ", " ", line))
                if re.fullmatch(r"\d+,\d+\n", line):
                    break
                if not line.startswith("MESSAGE depth "):
                    raise RuntimeError(f"Unexpected engine output {line!r}")
            else:
                raise RuntimeError(f"No move from {binary} under rule {rule}")
            pos = tuple(map(int, line.split(",")))
            if pos in moves or max(pos) >= 15:
                raise RuntimeError(f"Invalid move {pos} under rule {rule}")
            moves.append(pos)
            if five(moves):
                break
        for p in players:
            p.stdin.write("END\n")
            p.stdin.flush()
            if p.wait(timeout=10) != 0:
                raise RuntimeError(f"Engine failure under rule {rule}")
    return "".join(reports)


def exercise(binary, raw=None):
    def timeout(*_):
        raise TimeoutError("Profile games did not finish within five minutes")

    previous = signal.signal(signal.SIGALRM, timeout)
    signal.alarm(300)
    try:
        return [play(binary, rule, raw) for rule in RULES]
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


def build(destination, *, bmi2):
    """Train and verify the selected variant before installing it."""
    tool = profdata()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
        work = Path(tmp)
        raw = work / "raw"
        raw.mkdir()
        counter = compile_engine(work / "instrumented", f"-Cprofile-generate={raw}", bmi2=bmi2)
        reference = exercise(counter, raw)
        # Include exactly two fresh process profiles per rule.
        files = [raw / f"{rule}-{side}.profraw" for rule in RULES for side in range(2)]
        profile = work / "branches.profdata"
        subprocess.run([tool, "merge", "-o", profile, *files], check=True)
        optimized = compile_engine(work / "optimized", f"-Cprofile-use={profile}", bmi2=bmi2)
        if exercise(optimized) != reference:
            raise RuntimeError("The PGO build changed a fixed-depth search report")
        print(f"PGO verified {len(files)} profiles, engine SHA-256 {sha256(optimized.read_bytes()).hexdigest()}")
        optimized.replace(destination)


def main():
    # Keep the existing match build and path for SPRT and Versus.
    build(ROOT / "target/pgo/pbrain-tengen", bmi2=True)


if __name__ == "__main__":
    main()
