"""Scores the search box on Elizabeth's library, as README.md says.

measure.py <library.zip> <bin dir> [any flag of `scripts/search_eval.py run`]
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import zipfile
from pathlib import Path

import search_eval
from eval_set import eval_set
from library_builder import lay_models


def unpack(library: Path, scratch: Path) -> Path:
    """The library as a person unzips it, and the models its search needs."""
    with zipfile.ZipFile(library) as zf:
        zf.extractall(scratch / "library")
    (root,) = (scratch / "library").iterdir()
    lay_models(os.environ["INGESTED_TNG_EMBED_MODEL"].split(), scratch / "models")
    os.environ["DATALIB_MODELS_DIR"] = str(scratch / "models")
    os.environ["DATALIB_MODELS_NO_FETCH"] = "1"
    return root


def main() -> None:
    library, bin_dir = (Path(a).resolve() for a in sys.argv[1:3])
    asked = sys.argv[3:]
    with tempfile.TemporaryDirectory() as tmp:
        root = unpack(library, Path(tmp))
        evals = Path(tmp) / "evals.json"
        evals.write_text(json.dumps(eval_set(root)))
        # `bazel run` starts in the runfiles, where the model is named from;
        # a path in a flag is meant from where the command was typed.
        os.chdir(os.environ.get("BUILD_WORKING_DIRECTORY", "."))
        sys.argv = [
            *("search_eval.py", "run"),
            *("--root", str(root), "--evals", str(evals)),
            *("--applet", str(bin_dir / "datalib-applet")),
            *asked,
        ]
        search_eval.main()


if __name__ == "__main__":
    main()
