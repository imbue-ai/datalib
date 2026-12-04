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
import tarfile
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from curate_tng import curate
from curated_client import Applets, Served

CURATED = "datalib_curated"


def config_applets(applet_bin):
    """The contacts and Annotations apps, which the TNG root's config runs
    none of: the tree places the labels under the Annotations app only when
    the config runs it."""
    return "".join(
        f'\n[[applets]]\nid = "{app}"\ncommand = "\'{applet_bin}\' {app}"\nnetwork = "none"\n'
        for app in ("datalib_contacts", "datalib_annotations")
    )


def pack(curated_dir, out_tar):
    """`curated_dir` as `datalib_curated/…`, each entry in name order with no
    owner or time of its own, so the archive says only what the stores
    hold."""

    def plain(info):
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = 0
        info.mode = 0o755 if info.isdir() else 0o644
        return info

    with tarfile.open(out_tar, "w") as tar:
        for dirpath, dirnames, filenames in os.walk(curated_dir):
            dirnames.sort()
            rel = os.path.relpath(dirpath, os.path.dirname(curated_dir))
            tar.add(dirpath, arcname=rel, recursive=False, filter=plain)
            for name in sorted(filenames):
                if name.endswith(".doltlite_db"):
                    tar.add(
                        os.path.join(dirpath, name),
                        arcname=os.path.join(rel, name),
                        filter=plain,
                    )


def main(out_tar, lay, applet_bin, *lay_args):
    applet_bin = os.path.abspath(applet_bin)
    work = tempfile.mkdtemp(prefix="curated_tng.")
    try:
        root = os.path.join(work, "root")
        subprocess.run(
            [lay, root, applet_bin, *lay_args], check=True, stdout=subprocess.DEVNULL
        )
        with open(os.path.join(root, "config.toml"), "a") as f:
            f.write(config_applets(applet_bin))
        state = os.path.join(work, "state")
        served = Served(root, state, applet_bin)
        try:
            curate(Applets(state))
        except BaseException:
            for name in sorted(os.listdir(state)):
                if name.endswith(".log"):
                    with open(os.path.join(state, name)) as f:
                        print(f"--- {name}\n{f.read()[-4000:]}", file=sys.stderr)
            raise
        finally:
            served.close()
        pack(os.path.join(root, CURATED), out_tar)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
