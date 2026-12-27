"""The library's text, searched by meaning: the vectors of its chunks are
checked in as text_vectors.tsv, so packing the library embeds nothing and
needs no cache that has embedded it before. `update` writes the vectors
`:vectors` made into the checkout under the model the search looks them
up by; `check` compares the file with what `:vectors` makes now; and
`pack_library.py` reads it through `checked`.

The file's first line is `# <model key>`; then one line per chunk,
`<prompt hash>\t<vector as JSON>`, as `embed_prompts` writes them.

    text_vectors.py update|check <cache_vectors> <vectors.tsv> <text_vectors.tsv>
"""

from __future__ import annotations

import json
import math
import os
import subprocess
import sys
from pathlib import Path

UPDATE = "bazelisk run //examples/pride_and_prejudice:text_vectors.update"

# Two embeddings of one chunk on two machines agree at least this well.
SAME = 0.999


def model_key(cache_vectors: str) -> str:
    return subprocess.run(
        [os.path.abspath(cache_vectors), "model-key"],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    ).stdout.strip()


def hashes(rows: list[str]) -> set[str]:
    return {row.split("\t", 1)[0] for row in rows}


def checked(path: str, cache_vectors: str, prompts: str) -> str:
    """The checked-in vectors as `cache_vectors` reads them, once the file
    is known to hold one for every chunk the library has and no other,
    made by the model this build embeds with. A vector no chunk names
    would be swept by the first sync, which then changes the library."""
    lines = Path(path).read_text().splitlines(keepends=True)
    head = lines[0].rstrip("\n").removeprefix("# ") if lines else ""
    want = model_key(cache_vectors)
    if head != want:
        raise SystemExit(
            f"{path} was embedded with {head!r}, and this build embeds with "
            f"{want!r}; run `{UPDATE}`"
        )
    rows = lines[1:]
    have = hashes(rows)
    need = hashes(Path(prompts).read_text().splitlines())
    if have != need:
        raise SystemExit(
            f"{path} has no vector for {len(need - have)} of the library's "
            f"{len(need)} chunks, and {len(have - need)} vectors for no chunk; "
            f"run `{UPDATE}`"
        )
    return "".join(rows)


def vectors(text: str) -> dict[str, list[float]]:
    return {
        h: json.loads(v)
        for h, v in (line.split("\t", 1) for line in text.splitlines() if line)
    }


def cosine(a: list[float], b: list[float]) -> float:
    dot = sum(x * y for x, y in zip(a, b))
    return dot / math.sqrt(sum(x * x for x in a) * sum(y * y for y in b))


def check(made: str, path: str, key: str) -> int:
    text = Path(path).read_text()
    head, _, rows = text.partition("\n")
    if head != f"# {key}":
        print(f"{path} was embedded with {head!r}, and this build embeds with {key!r}")
        return 1
    want, have = vectors(Path(made).read_text()), vectors(rows)
    if want.keys() != have.keys():
        print(
            f"{path} holds {len(have)} chunks and the library has {len(want)}, "
            f"{len(want.keys() & have.keys())} of them the same"
        )
        return 1
    worst = min((cosine(want[h], have[h]), h) for h in want)
    if worst[0] < SAME:
        print(f"chunk {worst[1]}: cosine {worst[0]:.6f} with the file, below {SAME}")
        return 1
    print(f"{len(want)} chunks; the least alike agree to cosine {worst[0]:.6f}")
    return 0


def main(mode: str, cache_vectors: str, made: str, path: str) -> int:
    key = model_key(cache_vectors)
    if mode == "check":
        return check(made, path, key)
    workspace = os.environ.get("BUILD_WORKSPACE_DIRECTORY")
    if mode != "update" or not workspace:
        print("update rewrites a file in the checkout: run it with bazelisk run")
        return 2
    out = Path(workspace) / path
    out.write_text(f"# {key}\n" + Path(made).read_text())
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
