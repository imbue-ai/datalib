"""Zip the Pride and Prejudice library with its search by meaning filled:
the library `build_library.py` made, as a tar, with its chunks'
checked-in vectors filed into its inference cache by `cache_vectors`
(text_vectors.py), and its pictures' checked-in vectors filed by
`fixture_pictures` (picture_vectors.py), so a person's first sync has
nothing left to embed and the build embeds nothing either.

    pack_library.py <library.tar> <cache_vectors> <text_vectors.tsv>
        <search_prompts.tsv> <chunks.sqlite> <fixture_pictures>
        <picture_vectors.tsv> <out.zip>
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).absolute().parent))
sys.path.insert(0, str(Path(__file__).absolute().parents[2] / "tests" / "fixtures"))
from library_builder import pack_library
from picture_vectors import fixture_pictures, laid
from text_vectors import checked


def main(
    library_tar: str,
    cache_vectors: str,
    text_vectors: str,
    prompts: str,
    chunks: str,
    tool: str,
    picture_vectors: str,
    out_zip: str,
) -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = laid(library_tar, tmp)
        cache = (
            root
            / "unified_grid_and_search_index"
            / "search_index"
            / "inference_cache.sqlite"
        )
        cache.parent.mkdir(parents=True, exist_ok=True)
        vectors = Path(tmp) / "vectors.tsv"
        vectors.write_text(checked(text_vectors, cache_vectors, prompts))
        subprocess.run([cache_vectors, str(vectors), chunks, str(cache)], check=True)
        fixture_pictures(tool, "replay", root, os.path.abspath(picture_vectors))
        pack_library(str(root), out_zip)
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
