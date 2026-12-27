"""The fixture's pictures, through `fixture_pictures`
(datalib/backend/datalib_step/lib/tools/fixture_pictures.rs): lays a root
from `:ingested_tng`'s rendered tree (the blob stores the pictures are in),
its library (the Photos library's pictures, under `inputs/`), the grid
index (which pictures each source has) and the text-only inference cache,
then runs the tool over every source with a picture.

`replay` files the checked-in vectors (picture_vectors.tsv) in the cache
and copies the cache, its vectors files and the grid index, marked with
what the cache holds, to <out dir> (`search_index.sqlite`); it is the
fixture's genrule, and needs no model. `update` embeds every picture with
the real model and rewrites picture_vectors.tsv in the checkout, so it is
run with `bazelisk run`; `check` embeds them again and compares.

Usage: fixture_pictures.py <tool> <rendered.tar> <library.tar> <grid.sqlite>
       <inference_cache.sqlite> <out dir>
       replay <picture_vectors.tsv>
     | update <model> <projector> <picture_vectors.tsv in the checkout>
     | check <model> <projector> <picture_vectors.tsv>
"""

import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path


def lay_root(
    root: Path, rendered_tar: str, library_tar: str, grid: str, cache: str
) -> list[str]:
    for tar in (rendered_tar, library_tar):
        subprocess.run(
            ["tar", "-xf", tar, "-C", str(root), "--strip-components=1"],
            check=True,
        )
    index = root / "unified_grid_and_search_index"
    (index / "unified_grid_and_search_index").mkdir(parents=True)
    (index / "search_index").mkdir()
    shutil.copyfile(grid, index / "unified_grid_and_search_index" / "db.sqlite")
    # The cache finds its vectors files beside it, by their names.
    for f in [Path(cache), *Path(cache).parent.glob("vectors.*.f16")]:
        shutil.copyfile(f, index / "search_index" / f.name)
        os.chmod(index / "search_index" / f.name, 0o644)
    with sqlite3.connect(f"file:{grid}?mode=ro", uri=True) as conn:
        rows = conn.execute(
            "SELECT source_id FROM row_images UNION SELECT source_id FROM source_photos"
        ).fetchall()
    return sorted(r[0] for r in rows)


def main() -> int:
    tool, rendered_tar, library_tar, grid, cache, out_dir, mode, *rest = sys.argv[1:]
    if mode == "update":
        workspace = os.environ.get("BUILD_WORKSPACE_DIRECTORY")
        if not workspace:
            print("update rewrites a file in the checkout: run it with bazelisk run")
            return 2
        rest[-1] = str(Path(workspace) / rest[-1])
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        groups = lay_root(root, rendered_tar, library_tar, grid, cache)
        # From inside the root, as a step runs: a Photos library's path is
        # relative to it.
        rest = [os.path.abspath(a) if os.path.exists(a) else a for a in rest]
        subprocess.run(
            [os.path.abspath(tool), mode, str(root), *rest, *groups],
            check=True,
            cwd=root,
        )
        if mode != "replay":
            return 0
        made = root / "unified_grid_and_search_index" / "search_index"
        index = made.parent / "unified_grid_and_search_index" / "db.sqlite"
        for db in (made / "inference_cache.sqlite", index):
            with sqlite3.connect(db) as conn:
                conn.execute("PRAGMA journal_mode=DELETE")
        shutil.copyfile(index, Path(out_dir) / "search_index.sqlite")
        for f in [made / "inference_cache.sqlite", *made.glob("vectors.*.f16")]:
            shutil.copyfile(f, Path(out_dir) / f.name)
    return 0


if __name__ == "__main__":
    sys.exit(main())
