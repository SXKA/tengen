"""Read just the opening text files from the annual Gomocup results ZIPs."""

from concurrent.futures import ThreadPoolExecutor
from http.client import IncompleteRead
from pathlib import Path
import re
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


def download(year):
    url = f"{SOURCE}/{year}/results/gomocup{year}results.zip"
    try:
        archive = Archive(url)
    except HTTPError as error:
        if year < 2008 and error.code == 404:
            print(f"{year}: no published archive", flush=True)
            return
        raise RuntimeError(f"Cannot download {url}") from error
    with ZipFile(archive) as results:
        for name in results.namelist():
            if "opening" in name.lower() and name.lower().endswith(".txt"):
                print(results.extract(name, Path("x") / str(year)), flush=True)
    print(f"{year}: read {archive.transferred} of {archive.size} bytes", flush=True)


if __name__ == "__main__":
    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(download, range(2026, 2005, -1)))
