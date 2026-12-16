"""Make the sample library a release publishes: the TNG library, synced,
as a folder a person unpacks anywhere and opens with the app
(docs/user/sample_library.md). `lay_tng_root.sh` lays the stores down;
this adds Picard's curated stores, writes a config that names nothing
outside the folder, syncs it once with the shipped binaries in
`<bin_dir>` on TNG's clock and keeps the record of that sync
(`library_builder.sync_and_keep_record`), and packs it as a zip
(`library_builder.pack_library`): `star_trek_tng_demo_library.datalib/…`.

    make_sample_library.py <out.zip> <bin_dir> <now> <model>
        <datalib_curated.tar> <applets.toml> <lay_tng_root.sh>
        <lay_tng_root.sh's arguments after the root>…
"""

import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from library_builder import pack_library, sync_and_keep_record

TOP = "star_trek_tng_demo_library"

# Where the library's config says its inputs are, as the fixture build
# leaves it (`run_sync_pipeline.py`'s INPUTS).
INPUTS_PLACEHOLDER = "@INPUTS@"

HEADER = """\
# The sample library: the TNG library (made-up data from Star Trek: The
# Next Generation), synced by this release. Open this folder with the app.
# No `data_root`: it is this file's folder. The sources that read files
# read their copies under inputs/, a path relative to this folder; the
# rest keep what their raw stores hold (`common.download = false`).

"""

# What `lay_tng_root.sh` lays down for a test's root that a person's
# library has no use for: a folder for the `file_inventory` scanner that
# no source of the library reads.
NOT_SHIPPED = ("file_inventory_scan",)


def portable_config(config_body, applets_toml):
    with open(config_body) as f:
        body = f.read()
    with open(applets_toml) as f:
        applets = f.read()
    return HEADER + body.replace(INPUTS_PLACEHOLDER, "inputs") + "\n" + applets


def main(out, bin_dir, now, model, curated_tar, applets_toml, lay, *lay_args):
    # lay_tng_root.sh's arguments after the root: the applet, then the
    # index, the cache (its vectors files beside it), the three archives,
    # the config and the scanner's folder.
    config_body = lay_args[5]
    work = tempfile.mkdtemp(prefix="sample_library.")
    try:
        root = os.path.join(work, TOP)
        subprocess.run([lay, root, *lay_args], check=True, stdout=subprocess.DEVNULL)
        for rel in NOT_SHIPPED:
            path = os.path.join(root, rel)
            if os.path.isdir(path) and not os.path.islink(path):
                shutil.rmtree(path)
            else:
                os.remove(path)
        with tarfile.open(curated_tar) as tar:
            tar.extractall(root, filter="data")
        with open(os.path.join(root, "config.toml"), "w") as f:
            f.write(portable_config(config_body, applets_toml))
        sync_and_keep_record(Path(root), Path(bin_dir).resolve(), [model], now)
        pack_library(root, out)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
