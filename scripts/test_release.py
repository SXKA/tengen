"""Offline checks for the release workflow. Run from the repository root."""
import hashlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from release import TARGETS, archives, checksums, notes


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
        for name in archives(self.tag).values():
            (self.dist / name).write_bytes(name.encode())

    def test_manifest_contains_only_archives(self):
        checksums(self.tag, self.dist)
        rows = (self.dist / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(rows), 4)
        for row in rows:
            digest, name = row.split("  ")
            self.assertIn(name, archives(self.tag).values())
            self.assertEqual(digest, hashlib.sha256(name.encode()).hexdigest())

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
