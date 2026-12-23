"""Exercise the HTTP reader with a synthetic tournament ZIP."""

from io import BytesIO
from unittest import TestCase, main
from unittest.mock import patch
from urllib.error import HTTPError
from zipfile import BadZipFile, ZipFile

import gomocup_openings as importer


class RangeTests(TestCase):
    def setUp(self):
        buf = BytesIO()
        with ZipFile(buf, "w") as archive:
            archive.writestr("openings.txt", "0,0")
            archive.writestr("games.log", bytes(1_000_000))
        self.data = buf.getvalue()
        self.transferred = 0

    def respond(self, request, timeout):
        first, last = request.get_header("Range").split("=")[1].split("-")
        size = len(self.data)
        start, end = (int(first), int(last)) if first else (size - int(last), size - 1)
        chunk = self.data[start:end + 1]
        self.transferred += len(chunk)
        response = BytesIO(chunk)
        response.status = 206
        response.headers = {"Content-Range": f"bytes {start}-{end}/{size}"}
        return response

    def test_skip_game_data_and_retry_interrupted_range(self):
        def interrupted(request, timeout):
            response = self.respond(request, timeout)
            if self.transferred == importer.READ_AHEAD:
                response.truncate(10)
            return response

        with patch.object(importer, "urlopen", interrupted), patch("time.sleep"):
            with ZipFile(importer.Archive("https://example.org/test.zip")) as archive:
                self.assertEqual(archive.read("openings.txt"), b"0,0")
        self.assertLess(self.transferred, 100_000)

    def test_reject_corrupt_opening(self):
        self.data = self.data.replace(b"0,0", b"0,1")
        with patch.object(importer, "urlopen", self.respond):
            with ZipFile(importer.Archive("https://example.org/test.zip")) as archive:
                with self.assertRaises(BadZipFile):
                    archive.read("openings.txt")

    def test_reject_wrong_offset(self):
        def shifted(request, timeout):
            response = self.respond(request, timeout)
            response.headers["Content-Range"] = "bytes 0-16383/1000000"
            return response

        with patch.object(importer, "urlopen", shifted), self.assertRaises(ValueError):
            importer.download(2026)

    def test_only_early_missing_years_are_optional(self):
        with patch.object(importer, "urlopen", side_effect=HTTPError("", 404, "", {}, None)):
            importer.download(2007)
            with self.assertRaisesRegex(RuntimeError, "2008"):
                importer.download(2008)


if __name__ == "__main__":
    main()
