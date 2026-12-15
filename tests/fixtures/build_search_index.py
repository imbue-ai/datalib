"""The fixture's search index: `:ingested_tng`'s stores and grid
index, with the `unified_grid_and_search_index` step run over them by the real
`datalib-step`, as a sync runs it: the grid is already loaded, so the
step's keyword pass over every source is what it writes. It is handed the
library's groups and steps from `config_body.toml`, as the runner hands
them to a step whose entry says `config_entries = true`, so the grid holds
the rows a sync of the library would make of them. It gets every step's
stores, not the rendered ones alone: the step copies each step's problems
into the index from where that step keeps them, and a download's are in
its raw store.

Writes the grid index with the search index's tables in it; then, as
each source's `embed` cuts them (`search_prompts`), every document's
chunks, filed in an inference cache with no vectors yet, and every
chunk's prompt, which `:ingested_tng_vectors` embeds. The step is given
no model and may not fetch one: the keyword pass needs none. The
embedding is its own action so that Bazel reruns it only when a prompt
changes: this one's inputs carry wall-clock stamps and change on every
run (tar_rendered.py).

Usage: build_search_index.py <datalib-step> <search_prompts> <model.gguf>
       <rendered.tar> <time_series.tar> <library.tar> <backend_index.sqlite> <config_body.toml>
       <out grid> <out prompts> <out chunks>
"""

import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

# A py_binary's interpreter runs with safe-path on, which leaves this
# script's own directory off `sys.path`.
sys.path.insert(0, str(Path(__file__).parent))

from library_builder import config_entries


def main() -> int:
    (
        step,
        prompts_bin,
        model,
        rendered_tar,
        time_series_tar,
        library_tar,
        grid,
        config_body,
        out_grid,
        out_prompts,
        out_chunks,
    ) = sys.argv[1:]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "root"
        root.mkdir()
        for stores in (rendered_tar, time_series_tar, library_tar):
            subprocess.run(
                ["tar", "-xf", stores, "-C", str(root), "--strip-components=1"],
                check=True,
            )
        db = (
            root
            / "unified_grid_and_search_index"
            / "unified_grid_and_search_index"
            / "db.sqlite"
        )
        db.parent.mkdir(parents=True)
        shutil.copyfile(grid, db)
        os.chmod(db, 0o644)
        groups = sorted(
            p.name for p in root.iterdir() if (p / "render_markdown").is_dir()
        )
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "DATALIB_DAG_DATA_ROOT": str(root),
            "DATALIB_DAG_STEP": "unified_grid_and_search_index/unified_grid_and_search_index",
            "DATALIB_DAG_INPUTS": "\n".join(f"{g}/render_markdown" for g in groups),
            "DATALIB_MODELS_NO_FETCH": "1",
            "DATALIB_DAG_CONFIG_ENTRIES": config_entries(Path(config_body).read_text()),
        }
        subprocess.run(
            [step, "run", "unified_grid_and_search_index"], env=env, check=True
        )
        chunks = Path(tmp) / "chunks.sqlite"
        subprocess.run(
            [prompts_bin, str(root), model, out_prompts, str(chunks)], check=True
        )
        # Each one file, no write-ahead log beside it.
        for made, out in [(db, out_grid), (chunks, out_chunks)]:
            with sqlite3.connect(made) as conn:
                conn.execute("PRAGMA journal_mode=DELETE")
            shutil.copyfile(made, out)
    print(f"[build_search_index] {len(groups)} sources indexed", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
