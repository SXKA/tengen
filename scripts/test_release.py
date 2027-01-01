"""Offline checks for the release workflow. Run from the repository root."""
import hashlib
import io
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

from release import TARGETS, archives, checksums, executables, notes


class NotesTest(unittest.TestCase):
    def test_each_tag_has_its_own_rules_and_downloads(self):
        log = Path("CHANGELOG.md").read_text(encoding="utf-8")
        old, new = (notes(tag, log, "SXKA/tengen") for tag in ("v2.0.0", "v2.1.0"))
        self.assertIn("Qt-Gomoku", old)
        self.assertNotIn("SWAP2BOARD", old)
        self.assertIn("SWAP2BOARD", new)
        self.assertNotIn("Qt-Gomoku", new)
        for tag, body in (("v2.0.0", old), ("v2.1.0", new)):
            self.assertEqual(body.count(f"/releases/download/{tag}/"), 5)
            self.assertNotIn("## Unreleased", body)

    def test_reject_invalid_versions_and_notes(self):
        entry = "## 1.2.3 - 2026-01-01\nNew behavior.\n"
        for tag in ("v1", "v1.2", "v01.2.3", "v1.2.3-rc1", "1.2.3", "v1.2.3/other"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                notes(tag, entry, "SXKA/tengen")
        for log in ("", entry * 2, entry.splitlines()[0], entry.replace("01-01", "02-30")):
            with self.subTest(log=log), self.assertRaises(ValueError):
                notes("v1.2.3", log, "SXKA/tengen")

    def test_reject_version_mismatch(self):
        result = subprocess.run(
            [sys.executable, "scripts/release.py", "v999.0.0"], capture_output=True, text=True
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("does not match workspace version", result.stderr)


class ArtifactTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dist = Path(tmp.name)
        self.tag = "v1.2.3"
        for target in TARGETS.values():
            (self.dist / f"bench-{target}.txt").write_text("nodes 123\n")
        for label, target in TARGETS.items():
            self.pack(label, {name: name.encode() for name in executables(target)})

    def pack(self, label, files):
        root = f"tengen-{self.tag}-{TARGETS[label]}"
        path = self.dist / archives(self.tag)[label]
        if path.suffix == ".zip":
            with zipfile.ZipFile(path, "w") as z:
                for name, data in files.items():
                    z.writestr(f"{root}/{name}", data)
        else:
            with tarfile.open(path, "w:gz") as tar:
                for name, data in files.items():
                    entry = tarfile.TarInfo(f"{root}/{name}")
                    entry.size = len(data)
                    entry.mode = 0o755
                    tar.addfile(entry, io.BytesIO(data))

    def test_packages_contain_the_expected_variants(self):
        posix = {"pbrain-tengen": False, "pbrain-tengen-bmi2": True}
        self.assertEqual(executables("x86_64-unknown-linux-gnu"), posix)
        self.assertEqual(executables("x86_64-apple-darwin"), posix)
        self.assertEqual(executables("x86_64-pc-windows-msvc"),
                         {f"{name}.exe": v for name, v in posix.items()})
        self.assertEqual(executables("aarch64-apple-darwin"), {"pbrain-tengen": False})

    def test_reject_incomplete_or_duplicated_variants(self):
        for label, target in TARGETS.items():
            original = {name: name.encode() for name in executables(target)}
            bad = [{}, {**original, "pbrain-other": b"extra"}]
            if len(original) == 2:
                base, optional = original
                bad.extend([{base: b"a"}, {optional: b"b"}, {base: b"a", optional: b""},
                            {base: b"a", optional: b"a"}])
            else:
                bad.append({**original, "pbrain-tengen-bmi2": b"extra"})
            for files in bad:
                with self.subTest(target=target, files=files):
                    self.pack(label, files)
                    with self.assertRaises(ValueError):
                        checksums(self.tag, self.dist)
                    self.assertFalse((self.dist / "SHA256SUMS").exists())
            self.pack(label, original)

    def test_manifest_contains_only_archives(self):
        checksums(self.tag, self.dist)
        rows = (self.dist / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(rows), 4)
        for row in rows:
            digest, name = row.split("  ")
            self.assertIn(name, archives(self.tag).values())
            self.assertEqual(digest, hashlib.sha256((self.dist / name).read_bytes()).hexdigest())

    def test_invalid_batches_do_not_write_a_manifest(self):
        bench = next(self.dist.glob("bench-*.txt"))
        for data in ("", "nodes 124\n", "nodes 123\nnodes 123\n"):
            bench.write_text(data)
            with self.assertRaises(ValueError):
                checksums(self.tag, self.dist)
        bench.write_text("nodes 123\n")
        archive = next(self.dist.glob("*.zip"))
        archive.write_bytes(b"")
        with self.assertRaises(ValueError):
            checksums(self.tag, self.dist)
        archive.unlink()
        with self.assertRaises(ValueError):
            checksums(self.tag, self.dist)
        self.assertFalse((self.dist / "SHA256SUMS").exists())


if __name__ == "__main__":
    unittest.main()
