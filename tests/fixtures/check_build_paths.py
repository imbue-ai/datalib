#!/usr/bin/env python3
"""Refuse an `:ingested_tng` whose stores hold a path of the build itself.

Every release publishes the TNG library (docs/user/sample_library.md). A
store that recorded where the build ran would change with the sandbox
and carry the builder's home directory to everyone who unpacks it. The
fixture sync names every file it reads relative to its data root
(`run_sync_pipeline.py`), so no store has reason to hold the folder the
build ran in, or anything under it.

Args (positional):
    1: the doltlite shell, which reads doltlite stores and plain SQLite alike
    2: the folder the build ran in
    3…: what the build ships: SQLite files, and tars of stores
"""

from __future__ import annotations

import os
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

STORE_SUFFIXES = (".doltlite_db", ".sqlite")

# How many lines of a store's dump to show for each store that holds one.
SHOWN = 3


def is_store(name: str) -> bool:
    return name.endswith(STORE_SUFFIXES)


def stores_in(shipped: list[Path], into: Path) -> list[tuple[str, Path]]:
    """Each store among what ships, by the name it ships under, with a
    path to read it at. A tar's stores are extracted under `into`."""
    out = []
    for path in shipped:
        if not tarfile.is_tarfile(path):
            out.append((path.name, path))
            continue
        dest = into / path.name
        with tarfile.open(path) as tf:
            members = [m for m in tf.getmembers() if m.isfile() and is_store(m.name)]
            tf.extractall(dest, members=members, filter="data")
        out.extend((f"{path.name}:{m.name}", dest / m.name) for m in members)
    return out


def lines_naming(dump: str, dirs: set[str]) -> list[str]:
    return [line for line in dump.splitlines() if any(d in line for d in dirs)]


def dump(doltlite: Path, store: Path) -> str:
    return subprocess.run(
        [str(doltlite), "-readonly", str(store), ".dump"],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        errors="replace",
    ).stdout


def main(argv: list[str]) -> int:
    doltlite, build_dir = Path(argv[1]), argv[2]
    dirs = {build_dir, os.path.realpath(build_dir)}
    found = []
    with tempfile.TemporaryDirectory() as tmp:
        for name, store in stores_in([Path(p) for p in argv[3:]], Path(tmp)):
            lines = lines_naming(dump(doltlite, store), dirs)
            if lines:
                shown = [line[:300] for line in lines[:SHOWN]]
                if len(lines) > SHOWN:
                    shown.append(f"and {len(lines) - SHOWN} more")
                found.append(f"{name}:\n    " + "\n    ".join(shown))
    if found:
        print(
            f"{len(found)} stores hold a path under the folder the build ran in, "
            f"{build_dir}:\n  " + "\n  ".join(found),
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
