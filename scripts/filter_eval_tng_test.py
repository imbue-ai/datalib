"""`filter_eval.py` over the TNG library: every search it makes of the real
applet answers with the rows the eval's own reading of the query keeps. And
`clone` copies that library, with every handle the agent suggested accepted
in the copy alone.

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


def filter_eval_command(*args: str | int | Path) -> None:
    sys.argv = ["filter_eval.py", *map(str, args)]
    filter_eval.main()


def handles_waiting(bin_dir: Path, root: Path) -> list[str]:
    """The handles an agent suggested that nobody has accepted."""
    rows = filter_eval.doltlite(
        bin_dir,
        root / filter_eval.CONTACTS,
        "SELECT handle FROM handles "
        "WHERE decided_how = 'agent' AND reviewed_at_utc IS NULL",
    )
    return [handle for (handle,) in rows]


def check_clone(bin_dir: Path, root: Path, to: Path) -> None:
    waiting = handles_waiting(bin_dir, root)
    assert waiting, "the TNG library has no suggested handle to accept"
    filter_eval_command("clone", "--bin", bin_dir, root, to)
    assert handles_waiting(bin_dir, to) == [], "a suggestion still waits in the copy"
    assert handles_waiting(bin_dir, root) == waiting, "the library itself changed"
    stores = filter_eval.render_stores(root)
    assert stores and filter_eval.render_stores(to).keys() == stores.keys()


def main() -> None:
    materialize, curated, bin_dir, evals = (Path(a).resolve() for a in sys.argv[1:5])
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp) / "library"
        subprocess.run(
            [str(materialize), str(root)], check=True, stdout=subprocess.DEVNULL
        )
        with tarfile.open(curated) as tar:
            tar.extractall(root, filter="data")
        check_clone(bin_dir, root, Path(tmp) / "clone")
        filter_eval_command(
            "run",
            *("--bin", bin_dir, "--root", root, "--evals", evals),
            *("--random", RANDOM, "--trees", TREES, "--views", VIEWS),
        )


if __name__ == "__main__":
    main()
