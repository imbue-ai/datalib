"""Make the TNG corpus's `datalib_curated/` the way a person and an agent
make theirs: lay down the TNG root (`lay_tng_root.sh`), serve the applets
that write `datalib_curated/` over it, run `curate_tng.py` against their
routes, and pack what they wrote. What `//tests/fixtures/curated:tng`
runs, so every build's demo, dev root and overlay test take stores this
build's routes made (datalib/backend/curated_overlay/README.md).

    make_curated.py <out.tar> <lay_tng_root.sh> <datalib-applet> <lay_tng_root.sh's other arguments>…
"""

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
from curate_tng import curate
from library_builder import curate as serve_and_curate
from library_builder import curated_applets, pack_curated

CURATED = "datalib_curated"


def main(out_tar, lay, applet_bin, *lay_args):
    applet_bin = os.path.abspath(applet_bin)
    work = tempfile.mkdtemp(prefix="curated_tng.")
    try:
        root = os.path.join(work, "root")
        subprocess.run(
            [lay, root, applet_bin, *lay_args], check=True, stdout=subprocess.DEVNULL
        )
        with open(os.path.join(root, "config.toml"), "a") as f:
            f.write(curated_applets(applet_bin))
        serve_and_curate(Path(root), Path(work) / "state", applet_bin, curate)
        pack_curated(os.path.join(root, CURATED), out_tar)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
