"""`filter_eval.py` over the TNG library: every search it makes of the real
applet answers with the rows the eval's own reading of the query keeps.

Arguments: `materialize_tng_root`, Picard's contacts and annotations, the
shipped binaries, the eval set.
"""

from __future__ import annotations

import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

import filter_eval

# Enough for every kind of start and of filter a random ladder draws.
RANDOM, TREES, VIEWS = 15, 4, 10


def main() -> None:
    materialize, curated, bin_dir, evals = (Path(a).resolve() for a in sys.argv[1:5])
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "library"
        subprocess.run(
            [str(materialize), str(root)], check=True, stdout=subprocess.DEVNULL
        )
        with tarfile.open(curated) as tar:
            tar.extractall(root, filter="data")
        sys.argv = [
            "filter_eval.py",
            "run",
            *("--bin", str(bin_dir), "--root", str(root), "--evals", str(evals)),
            *("--random", str(RANDOM), "--trees", str(TREES), "--views", str(VIEWS)),
        ]
        filter_eval.main()


if __name__ == "__main__":
    main()
