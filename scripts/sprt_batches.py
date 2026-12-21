"""Plan paired games and pool complete GitHub Actions batches."""
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys

BATCH = 800
MAX_BATCHES = 20  # Explicit job dependencies in sprt-wide.yml.
BOUND = math.log(0.95 / 0.05)
ROW = re.compile(r"^\| (\d+) \| (\d+) \| (\d+) \| (\d+) \| [^|]+\| \[([\d, ]+)\] \|$", re.M)


def engine_threads(options):
    threads = str(options.get("engine_threads", "1"))
    if threads not in ("1", "2"):
        raise ValueError("expected one or two search threads per engine")
    return int(threads)


def concurrency(threads, cpus, games):
    # Only the side to move searches.
    if cpus < threads:
        raise ValueError("not enough CPUs for the requested search threads")
    return min(cpus // threads, games // 2)


def check_threads(report, threads, games):
    settings = re.findall(r"^INFO thread_num: (.*)$", report, re.M)
    if len(settings) != 1:
        raise ValueError("missing or duplicate thread settings")
    match = re.fullmatch(rf"new={threads} base={threads}, concurrent games=([1-9][0-9]*)", settings[0])
    if not match or int(match[1]) > games // 2:
        raise ValueError("wrong thread settings")
    return int(match[1])


def initial(options):
    engine_threads(options)
    games, shards = int(options["games"]), int(options["shards"])
    e0, e1 = float(options["elo0"]), float(options["elo1"])
    if games % 2 or not 2 <= games <= MAX_BATCHES * BATCH:
        raise ValueError("games must be even and between 2 and 16000")
    if shards not in (4, 8, 12, 16) or not -1000 <= e0 < e1 <= 1000:
        raise ValueError("invalid shard count or Elo bounds")
    if int(options["turn_ms"]) <= 0 or int(options["match_ms"]) < 0:
        raise ValueError("invalid time control")
    return plan(games, shards, [0] * 8)


def plan(limit, shards, totals):
    """A fixed global pair index makes the openings independent of job order."""
    done = sum(totals[:3])
    pairs = min(BATCH, limit - done) // 2
    count = min(pairs, shards)
    work = []
    for i in range(count):
        start, end = pairs * i // count, pairs * (i + 1) // count
        work.append(dict(id=i + 1, first=done // 2 + start, games=2 * (end - start)))
    return dict(batch=done // BATCH + 1, work=work, totals=totals)


def read_result(report, games):
    rows = ROW.findall(report)
    if len(rows) != 1 or "game(s) ended by errors" in report:
        raise ValueError("missing, duplicate or errored arena result")
    n, w, d, l, hist = rows[0]
    n, w, d, l = map(int, (n, w, d, l))
    counts = [int(x) for x in hist.split(",")]
    if (n != games or n != w + d + l or len(counts) != 5 or 2 * sum(counts) != n
            or sum(i * num for i, num in enumerate(counts)) != 2 * w + d):
        raise ValueError("inconsistent game or pair counts")
    return [w, d, l, *counts]


def statistics(counts, e0, e1):
    # Same pentanomial normal approximation as crates/arena/src/sprt.rs.
    c = [x + 1e-3 for x in counts]
    n = sum(c)
    mean = sum(x * i / 4 for i, x in enumerate(c)) / n
    var = sum(x * (i / 4 - mean) ** 2 for i, x in enumerate(c)) / n
    margin = 1.96 * math.sqrt(var / n)

    def elo(s):
        return -400 * math.log10(1 / min(max(s, 1e-6), 1 - 1e-6) - 1)

    s0, s1 = (1 / (1 + 10 ** (-e / 400)) for e in (e0, e1))
    llr = n * (s1 - s0) * (2 * mean - s0 - s1) / (2 * var)
    return elo(mean), (elo(mean + margin) - elo(mean - margin)) / 2, llr


def pool(options, state, reports):
    threads = engine_threads(options)
    limit, shards = int(options["games"]), int(options["shards"])
    e0, e1 = float(options["elo0"]), float(options["elo1"])
    totals = state["totals"]
    if state != plan(limit, shards, totals) or set(reports) != {j["id"] for j in state["work"]}:
        raise ValueError("incomplete batch or invalid shard plan")
    for job in state["work"]:
        check_threads(reports[job["id"]], threads, job["games"])
        row = read_result(reports[job["id"]], job["games"])
        totals = [a + b for a, b in zip(totals, row, strict=True)]
    w, d, l, *counts = totals
    games = w + d + l
    elo, err, llr = statistics(counts, e0, e1)
    status = "inconclusive"
    # The arena also requires at least 50 pairs for a decision.
    if games >= 100 and llr >= BOUND:
        status = "H1 accepted: the new version is stronger"
    elif games >= 100 and llr <= -BOUND:
        status = "H0 accepted: no improvement"
    more = games < limit and status == "inconclusive"
    if more:
        status = "continue"
    summary = f"""## SPRT batch {state['batch']} — cumulative {games}/{limit}

{len(reports)} shards, turn {options['turn_ms']} ms, match {options['match_ms']} ms, rule {options['rule']}, book {options['book']}
Search threads per engine: new={threads} base={threads}

| games | wins | draws | losses | Elo (95%) | pentanomial |
|---|---|---|---|---|---|
| {games} | {w} | {d} | {l} | {elo:+.1f} ± {err:.1f} | {counts} |

SPRT [{e0:g}, {e1:g}]: LLR {llr:.2f} (bounds {-BOUND:.2f}, {BOUND:.2f}), {status}"""
    return summary, plan(limit, shards, totals) if more else None


def engine_command(options, side):
    # workflow_dispatch can omit optional inputs with empty defaults.
    args = options.get(f"{side}_args", "")
    return f"dist/{side} {args}".rstrip()


def play(options, job):
    threads = engine_threads(options)
    cpus = len(os.sched_getaffinity(0))
    parallel = concurrency(threads, cpus, job["games"])
    print(f"Runner CPUs={cpus}, engine threads={threads}, concurrent games={parallel}", flush=True)
    cmd = ["dist/arena", "--new", engine_command(options, "new"),
           "--base", engine_command(options, "base"), "--games", str(job["games"]),
           "--first-pair", str(job["first"]), "--seed", os.environ["GITHUB_RUN_ID"],
           "--rule", options["rule"], "--turn-ms", options["turn_ms"],
           "--match-ms", options["match_ms"], "--engine-threads", str(threads),
           "--concurrency", str(parallel)]
    if Path("dist/openings.txt").exists():
        cmd.extend(["--openings", "dist/openings.txt"])
    result = subprocess.run(cmd, text=True, stdout=subprocess.PIPE, check=True).stdout
    print(result)
    if check_threads(result, threads, job["games"]) != parallel:
        raise ValueError("wrong game concurrency")
    read_result(result, job["games"])
    Path(f"{job['id']}.md").write_text(result)


def main():
    options = json.loads(Path("dist/options.json").read_text())
    mode = sys.argv[1]
    if mode == "play":
        play(options, json.loads(os.environ["JOB"]))
        return
    if mode == "plan":
        state = initial(options)
    elif mode == "pool":
        reports = {int(p.stem): p.read_text() for p in Path("results").glob("*.md")}
        summary, state = pool(options, json.loads(os.environ["STATE"]), reports)
        print(summary)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            print(summary, file=f)
    else:
        raise ValueError(mode)
    with open(os.environ["GITHUB_OUTPUT"], "a") as f:
        print("next=" + (json.dumps(state, separators=(",", ":")) if state else ""), file=f)


if __name__ == "__main__":
    main()
