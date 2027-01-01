"""Check native release assembly without a platform toolchain."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import build_native as native


class NativeTests(unittest.TestCase):
    def test_every_target_builds_and_tests_its_own_engines(self):
        for target in native.TARGETS.values():
            with (
                self.subTest(target=target),
                tempfile.TemporaryDirectory() as tmp,
                patch.object(native, "ROOT", Path(tmp)),
                patch("sys.argv", ["build_native.py", target]),
                patch.object(native.subprocess, "check_output", return_value=f"host: {target}"),
                patch.object(native, "build") as build,
                patch.object(native, "verify", return_value=("tengen 1.2.3", "nodes 123")) as verify,
            ):
                def stage(_, binary, *, bmi2):
                    binary.write_text(str(bmi2))

                build.side_effect = stage
                native.main()
                output = Path(tmp) / "target/native" / target
                expected = list(native.executables(target).items())
                for name, flag in expected:
                    self.assertEqual((output / name).read_text(), str(flag))
                self.assertEqual([c.args[0].name for c in verify.call_args_list], [n for n, _ in expected])
                self.assertEqual((output / f"bench-{target}.txt").read_text(), "nodes 123\n")

    def test_version_about_and_bench_must_be_valid(self):
        binary = Path("pbrain-tengen")
        replies = ["tengen 1.2.3", 'name="Tengen", version="1.2.3"', "nodes 3\nnps 100"]
        with patch.dict(native.os.environ, TENGEN_RELEASE_TAG="v1.2.3"):
            with patch.object(native.subprocess, "check_output", side_effect=replies):
                self.assertEqual(native.verify(binary), ("tengen 1.2.3", "nodes 3"))
            for i, bad in enumerate(["tengen 1.2.4", 'version="1.2.4"', "nodes 0"]):
                row = replies.copy()
                row[i] = bad
                with patch.object(native.subprocess, "check_output", side_effect=row):
                    with self.assertRaises(RuntimeError):
                        native.verify(binary)

    def test_variants_must_agree(self):
        for second in [("tengen 1.2.3", "nodes 1"), ("tengen 1.2.4", "nodes 123")]:
            with (
                tempfile.TemporaryDirectory() as tmp,
                patch.object(native, "ROOT", Path(tmp)),
                patch("sys.argv", ["build_native.py"]),
                patch.object(native.subprocess, "check_output", return_value="host: x86_64-unknown-linux-gnu"),
                patch.object(native, "build"),
                patch.object(native, "verify", side_effect=[("tengen 1.2.3", "nodes 123"), second]),
            ):
                with self.assertRaisesRegex(RuntimeError, "differ"):
                    native.main()
                self.assertFalse(list(Path(tmp).rglob("bench-*.txt")))


if __name__ == "__main__":
    unittest.main()
