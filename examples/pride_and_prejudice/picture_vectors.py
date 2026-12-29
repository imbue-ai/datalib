"""The library's pictures, searched by meaning: their vectors are checked
in as picture_vectors.tsv, and filed by `fixture_pictures`
(datalib/backend/datalib_step/lib/tools/fixture_pictures.rs) through the
`embed_images` step's own code. The library's build changes on every
build of the step program, so it does not embed: `pack_library.py`
replays the file. `update` embeds every picture with the real model and
rewrites the file in the checkout, so it is run with `bazelisk run`;
`check` embeds them again and compares.

    picture_vectors.py <fixture_pictures> <library.tar>
        update|check <model> <projector> <picture_vectors.tsv>
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

# The sources whose pictures are embedded: each has an `embed_images` step
# in the library's config. Mr. Bennet's Drive is not among them, since
# `embed_images` does not read a Google Doc's pictures.
IMAGE_GROUPS = ("photos", "letters", "whatsapp", "making_of")


def laid(library_tar: str, into: str) -> Path:
    subprocess.run(["tar", "-xf", library_tar, "-C", into], check=True)
    (root,) = Path(into).iterdir()
    return root


def fixture_pictures(tool: str, mode: str, root: Path, *args: str) -> None:
    """Run the tool over every source in IMAGE_GROUPS, from inside the
    root, as a step runs: the Photos library's path is relative to it."""
    subprocess.run(
        [os.path.abspath(tool), mode, str(root), *args, *IMAGE_GROUPS],
        check=True,
        cwd=root,
    )


def main(tool: str, library_tar: str, mode: str, *given: str) -> int:
    rest = [os.path.abspath(a) if os.path.exists(a) else a for a in given]
    if mode == "update":
        workspace = os.environ.get("BUILD_WORKSPACE_DIRECTORY")
        if not workspace:
            print("update rewrites a file in the checkout: run it with bazelisk run")
            return 2
        rest[-1] = str(Path(workspace) / rest[-1])
    with tempfile.TemporaryDirectory() as tmp:
        fixture_pictures(tool, mode, laid(library_tar, tmp), *rest)
    return 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:]))
