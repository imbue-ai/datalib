"""Zip the Pride and Prejudice library with its search by meaning filled:
the library `build_library.py` made, as a tar, with the vectors
`embed_prompts` made of its chunks filed into its inference cache by
`cache_vectors`, so a person's first sync has nothing left to embed.

    pack_library.py <library.tar> <cache_vectors> <vectors.tsv>
        <chunks.sqlite> <out.zip>
"""

from __future__ import annotations

import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).absolute().parents[2] / "tests" / "fixtures"))
from library_builder import pack_library


def main(
    library_tar: str, cache_vectors: str, vectors: str, chunks: str, out_zip: str
) -> int:
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run(["tar", "-xf", library_tar, "-C", tmp], check=True)
        (root,) = Path(tmp).iterdir()
        cache = (
            root
            / "unified_grid_and_search_index"
            / "search_index"
            / "inference_cache.sqlite"
        )
        cache.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run([cache_vectors, vectors, chunks, str(cache)], check=True)
        pack_library(str(root), out_zip)
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
