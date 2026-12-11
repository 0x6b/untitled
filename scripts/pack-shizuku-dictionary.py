#!/usr/bin/env python3
"""Pack the pinned azooKey dictionary without changing its entries or scores."""

import gzip
import struct
import sys
from pathlib import Path


def pack(source, output):
    files = sorted([*(source / "cb").glob("*.binary"), *(source / "louds").iterdir(), source / "mm.binary"])
    if not (source / "louds/charID.chid").is_file() or not (source / "cb/0.binary").is_file():
        raise ValueError(f"Not an azooKey dictionary: {source}")
    with output.open("wb") as out:
        for path in files:
            name = path.relative_to(source).as_posix().encode("ascii")
            data = gzip.compress(path.read_bytes(), mtime=0)
            out.write(struct.pack("<HI", len(name), len(data)))
            out.write(name)
            out.write(data)


if __name__ == "__main__":
    pack(*map(Path, sys.argv[1:]))
