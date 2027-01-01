"""Check the self-play protocol and failure paths without building an engine."""

from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase, main
from unittest.mock import MagicMock, patch

import build_pgo as pgo


def player(lines):
    process = MagicMock()
    process.__enter__.return_value = process
    process.stdin = StringIO()
    process.stdout = StringIO("OK\n" + lines)
    process.wait.return_value = 0
    return process


class ProfileTests(TestCase):
    def test_stops_at_five_in_either_direction(self):
        for dx, dy in ((0, 1), (1, 0), (1, 1), (1, -1)):
            moves = []
            for k in (-2, -1, 2, 1, 0):
                if moves:
                    moves.append((len(moves), 0))
                moves.append((7 + dx * k, 7 + dy * k))
                self.assertEqual(pgo.five(moves), k == 0)
        self.assertFalse(pgo.five([(i, 1) for i in range(5)]))

    def test_players_receive_only_the_other_players_moves(self):
        report = "MESSAGE depth 1-1 ev 9 n 3 nps 123 tm 4 pv a1\n"
        black = player(report + "".join(f"{i},0\n" for i in range(5)))
        white = player("".join(f"{i},1\n" for i in range(4)))
        with patch.object(pgo.subprocess, "Popen", side_effect=[black, white]) as spawn:
            trace = pgo.play("engine", 4, Path("raw"))
        self.assertIn("ev 9 n 3 pv a1", trace)
        self.assertNotIn("nps", trace)
        self.assertEqual(len(spawn.call_args_list), 2)
        for side, p in enumerate((black, white)):
            header = pgo.SETTINGS.format(4) + ("" if side else "BEGIN\n")
            replies = "".join(f"TURN {i},{1-side}\n" for i in range(4))
            self.assertEqual(p.stdin.getvalue(), header + replies + "END\n")
            env = spawn.call_args_list[side].kwargs["env"]
            self.assertEqual(env["LLVM_PROFILE_FILE"], f"raw/4-{side}.profraw")

    def test_invalid_games_fail_and_close_both_players(self):
        for reply in ("", "ERROR invalid\n", "15,0\n", "3,3\n"):
            pair = [player("3,3\n"), player(reply)]
            with patch.object(pgo.subprocess, "Popen", side_effect=pair):
                with self.assertRaises(RuntimeError):
                    pgo.play("engine", 0, None)
            for p in pair:
                p.kill.assert_called_once()

    def test_bmi2_is_an_explicit_engine_feature(self):
        for bmi2 in (False, True):
            with patch.object(pgo.subprocess, "run") as run:
                pgo.compile_engine(Path("target"), "-Cprofile-use=x", bmi2=bmi2)
            command = run.call_args.args[0]
            self.assertEqual("--features" in command, bmi2)
            if bmi2:
                self.assertEqual(command[command.index("--features") + 1], "bmi2")

    def test_changed_trace_never_replaces_binary(self):
        with TemporaryDirectory() as path, patch.object(pgo, "ROOT", Path(path)):
            output = Path(path) / "target/pgo/pbrain-tengen"
            output.parent.mkdir(parents=True)
            output.write_bytes(b"previous build")
            with (
                patch.object(pgo, "profdata", return_value="llvm-profdata"),
                patch.object(pgo, "compile_engine", return_value=Path("engine")),
                patch.object(pgo, "exercise", side_effect=[["one"], ["two"]]),
                patch.object(pgo.subprocess, "run") as run,
            ):
                with self.assertRaisesRegex(RuntimeError, "changed"):
                    pgo.main()
            paths = run.call_args.args[0][4:]
            self.assertEqual({p.name for p in paths},
                             {f"{r}-{s}.profraw" for r in (0, 1, 4, 8, 9) for s in range(2)})
            self.assertEqual(list(output.parent.iterdir()), [output])
            self.assertEqual(output.read_bytes(), b"previous build")


if __name__ == "__main__":
    main()
