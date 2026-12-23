"""Read just the opening text files from the annual Gomocup results ZIPs."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from http.client import IncompleteRead
from pathlib import Path
import re
from tempfile import TemporaryDirectory
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from zipfile import ZipFile


SOURCE = "https://gomocup.org/static/tournaments"
READ_AHEAD = 16 * 1024


class Archive:
    """A seekable HTTP reader for ZipFile, with read-ahead for adjacent entries."""

    def __init__(self, url):
        self.url = url
        self.pos = 0
        self.size = None
        self.transferred = 0
        self.fetch(f"-{READ_AHEAD}")

    def fetch(self, span):
        request = Request(self.url, headers={"Range": f"bytes={span}", "User-Agent": "Tengen opening importer"})
        for attempt in range(3):
            try:
                with urlopen(request, timeout=45) as response:
                    match = re.fullmatch(r"bytes (\d+)-(\d+)/(\d+)", response.headers.get("Content-Range", ""))
                    if response.status != 206 or not match:
                        raise ValueError(f"Expected a byte range from {self.url}")
                    start, end, size = map(int, match.groups())
                    if self.size is None:
                        expected = (max(0, size - READ_AHEAD), size - 1)
                    else:
                        expected = tuple(map(int, span.split("-")))
                    if (start, end) != expected or self.size not in (None, size):
                        raise ValueError(f"Unexpected range or changed ZIP at {self.url}")
                    data = response.read()
                    if len(data) != end - start + 1:
                        raise OSError("incomplete range")
                    self.transferred += len(data)
                    self.size, self.start, self.data = size, start, data
                    return
            except (OSError, IncompleteRead) as error:
                if attempt == 2 or (isinstance(error, HTTPError) and error.code == 404):
                    raise
                print(f"Retrying {self.url} bytes={span} ({error})", flush=True)
                time.sleep(2 ** attempt)

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        pos = (0, self.pos, self.size)[whence] + offset
        if pos < 0:
            raise OSError("negative seek")
        self.pos = pos
        return pos

    def read(self, count=-1):
        end = self.size if count < 0 else min(self.size, self.pos + count)
        if end <= self.pos:
            return b""
        if self.pos < self.start or end > self.start + len(self.data):
            last = min(self.size, max(end, self.pos + READ_AHEAD)) - 1
            self.fetch(f"{self.pos}-{last}")
        data = self.data[self.pos - self.start:end - self.start]
        self.pos = end
        return data


def download(year, root):
    url = f"{SOURCE}/{year}/results/gomocup{year}results.zip"
    try:
        archive = Archive(url)
    except OSError as error:
        if year < 2008 and isinstance(error, HTTPError) and error.code == 404:
            print(f"{year}: no published archive", flush=True)
            return
        raise RuntimeError(f"Cannot download {url}") from error
    with ZipFile(archive) as results:
        for name in results.namelist():
            if "opening" in name.lower() and name.lower().endswith(".txt"):
                print(results.extract(name, root / str(year)), flush=True)
    print(f"{year}: read {archive.transferred} of {archive.size} bytes", flush=True)


# Preserve the original file ordering: the first year wins on duplicates.
BOOKS = {
    "freestyle-15": (15, ["202[4-9]/**/*freestyle15*.txt"]),
    "freestyle-20": (20, ["20*/**/openings.txt", "2009/**/openings2009.txt",
                          "20*/**/openings_freestyle.txt", "202[4-9]/**/*freestyle20*.txt"]),
    "standard-15": (15, ["20*/**/*standard*.txt"]),
    "renju-15": (15, ["20*/**/*renju*.txt"]),
    "caro-15": (15, ["20*/**/*caro*.txt"]),
}
MANIFEST = Path(__file__).with_name("gomocup-books.sha256")


def make_books(root, output):
    output.mkdir()
    for book, (size, patterns) in BOOKS.items():
        files = sorted({path for pattern in patterns for path in root.glob(pattern)})
        lines = {}
        for path in files:
            year = path.relative_to(root).parts[0]
            for index, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                # Convert offsets from the centre to zero-based board coordinates.
                coords = [int(n) + size // 2 for n in re.findall(r"-?\d+", raw)]
                if not coords:
                    continue
                cells = tuple(zip(coords[::2], coords[1::2]))
                if len(coords) % 2 or not all(0 <= n < size for n in coords) or len(set(cells)) != len(cells):
                    raise ValueError(f"Invalid opening at {path}:{index}")
                lines.setdefault(cells, year)
        if not lines:
            raise ValueError(f"No openings found for {book}")
        with (output / f"{book}.txt").open("w", encoding="utf-8", newline="\n") as out:
            out.write(f"# Gomocup openings for {book}, chosen by Gomoku and renju experts\n")
            out.write("# for each year's tournament (year after the ;), from the results\n")
            out.write("# archives on gomocup.org; made by the Gomocup openings workflow.\n")
            for cells, year in lines.items():
                out.write(" ".join(f"{x},{y}" for x, y in cells) + f" ; gomocup {year}\n")
        print(f"{book}: {len(lines)} openings from {len(files)} files, 0 skipped")


def verify(directory, manifest=MANIFEST):
    expected = {f"{book}.txt" for book in BOOKS}
    entries = [line.split() for line in manifest.read_text().splitlines()]
    if len(entries) != len(expected) or {name for digest, name in entries} != expected:
        raise ValueError("Incomplete or duplicate book manifest")
    if {path.name for path in directory.glob("*.txt")} != expected:
        raise ValueError("Unexpected or missing Gomocup book")
    for digest, name in entries:
        actual = sha256((directory / name).read_bytes()).hexdigest()
        if actual != digest:
            raise ValueError(f"SHA-256 mismatch for {name}: {actual}, expected {digest}")
        print(f"{name}: {actual}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", type=Path, help="verify a book directory without downloading")
    args = parser.parse_args()
    if args.check:
        verify(args.check)
        return

    # Never combine files left over from an earlier run with fresh input.
    with TemporaryDirectory() as tmp:
        root = Path(tmp)
        with ThreadPoolExecutor(max_workers=4) as pool:
            list(pool.map(lambda year: download(year, root), range(2026, 2005, -1)))
        output = Path("books")
        make_books(root, output)
        verify(output)


if __name__ == "__main__":
    main()
