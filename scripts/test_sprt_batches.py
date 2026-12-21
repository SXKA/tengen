"""Tests for the parallel SPRT. Run with python3 scripts/test_sprt_batches.py."""
import unittest
from pathlib import Path
import re

from sprt_batches import BATCH, MAX_BATCHES, concurrency, engine_command, engine_threads, initial, pool, statistics


def options(games=4000, shards=16):
    return dict(games=games, shards=shards, elo0=0, elo1=5,
                turn_ms=100, match_ms=0, rule="freestyle", book="balanced")


def reports(state, outcome=0, threads=1):
    out = {}
    for job in state["work"]:
        n = job["games"]
        wins = n * (1 + outcome) // 2
        hist = [0] * 5
        hist[2 + 2 * outcome] = n // 2
        if outcome == 0:
            # Equal total scores, with a mix of 2-0, 1-1 and 0-2 pairs.
            sweeps = n // 4
            hist = [sweeps, 0, n // 2 - 2 * sweeps, 0, sweeps]
        out[job["id"]] = (f"INFO thread_num: new={threads} base={threads}, concurrent games=1\n"
                          f"| {n} | {wins} | 0 | {n - wins} | ignored | {hist} |")
    return out


class TestBatches(unittest.TestCase):
    def test_thread_budget(self):
        self.assertEqual(engine_threads(options()), 1)
        self.assertEqual(concurrency(1, 4, 100), 4)
        self.assertEqual(concurrency(2, 5, 100), 2)
        self.assertEqual(concurrency(2, 8, 2), 1)
        with self.assertRaises(ValueError):
            concurrency(2, 1, 100)
        for bad in ("", "0", "3", "2.0"):
            with self.assertRaises(ValueError):
                initial(dict(options(), engine_threads=bad))

    def test_require_matching_thread_reports(self):
        opts = dict(options(802, 4), engine_threads="2")
        state = initial(opts)
        good = reports(state, threads=2)
        text, tail = pool(opts, state, good)
        self.assertIn("new=2 base=2", text)
        self.assertIsNone(pool(opts, tail, reports(tail, threads=2))[1])
        old = good[1]
        for bad in (old.replace("new=2", "new=1"), old.replace("base=2", "base=1"),
                    old.splitlines()[1], old + "\n" + old.splitlines()[0],
                    old.replace("games=1", "games=0"), old.replace("games=1", "games=101")):
            with self.assertRaises(ValueError):
                pool(opts, state, {**good, 1: bad})

    def test_optional_engine_args(self):
        opts = options()
        for side in ("new", "base"):
            self.assertEqual(engine_command(opts, side), f"dist/{side}")
        opts.update(new_args="--params lmr_base=80", base_args="")
        self.assertEqual(engine_command(opts, "new"), "dist/new --params lmr_base=80")
        self.assertEqual(engine_command(opts, "base"), "dist/base")
        opts.update(base_args="--params lmr_base=90")
        self.assertEqual(engine_command(opts, "base"), "dist/base --params lmr_base=90")

    def test_split_and_cap(self):
        for shards in (4, 8, 12, 16):
            for cap in (2, 798, 800, 802, 2410, 4000, 16000):
                opts = options(cap, shards)
                state = initial(opts)
                first = 0
                while state:
                    work = state["work"]
                    self.assertEqual(sum(j["games"] for j in work), min(cap - first * 2, BATCH))
                    for job in work:
                        self.assertEqual(job["first"], first)
                        self.assertGreater(job["games"], 0)
                        self.assertEqual(job["games"] % 2, 0)
                        first += job["games"] // 2
                    text, state = pool(opts, state, reports(state))
                self.assertEqual(first * 2, cap)
                self.assertIn("inconclusive", text)

    def test_either_boundary_stops_first_batch(self):
        opts = options()
        for sign, verdict in [(1, "H1"), (-1, "H0")]:
            state = initial(opts)
            text, nxt = pool(opts, state, reports(state, sign))
            self.assertIsNone(nxt)
            self.assertIn(verdict + " accepted", text)
            self.assertIn("800/4000", text)

    def test_cumulative_not_last_batch(self):
        opts = options()
        state = initial(opts)
        text, state = pool(opts, state, reports(state))
        self.assertIn("continue", text)
        text, _ = pool(opts, state, reports(state, 1))
        self.assertIn("| 1600 | 1200 | 0 | 400 |", text)
        self.assertIn("[192, 0, 16, 0, 592]", text)

    def test_reject_incomplete_or_invalid(self):
        opts = options()
        state = initial(opts)
        for bad in ("", "game(s) ended by errors", "x", "duplicate"):
            rows = reports(state)
            if not bad:
                del rows[1]
            elif bad == "duplicate":
                rows[1] += "\n" + rows[1]
            elif bad == "x":
                rows[1] = rows[1].splitlines()[0] + "\n| 50 | 40 | 0 | 10 | example | [0, 0, 25, 0, 0] |"
            else:
                rows[1] += "\n1 " + bad
            with self.assertRaises(ValueError):
                pool(opts, state, rows)
        for cap in (0, 801, 16002):
            with self.assertRaises(ValueError):
                initial(options(cap))

    def test_historical_verdict(self):
        # The 4,000 games of run 50675906837.
        elo, err, llr = statistics([174, 116, 1019, 193, 498], 0, 5)
        self.assertEqual((round(elo, 1), round(err, 1), round(llr, 2)), (63.7, 9.2, 14.66))

    def test_workflow_chain(self):
        path = Path(__file__).resolve().parents[1] / ".github/workflows/sprt-wide.yml"
        jobs = re.findall(r"^  batch(\d+):\n    needs: (\w+)", path.read_text(), re.M)
        self.assertEqual(jobs, [(str(i), f"batch{i-1}" if i > 1 else "build")
                                for i in range(1, MAX_BATCHES + 1)])


if __name__ == "__main__":
    unittest.main()
