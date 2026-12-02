"""Make the sample library a release publishes: the TNG library, synced,
as a folder a person unpacks anywhere and opens with the app
(docs/user/sample_library.md). `lay_tng_root.sh` lays the stores down;
this adds Picard's curated stores, writes a config that names nothing
outside the folder, and packs it as `datalib-sample-library/…`, each
entry in name order with no owner or time of its own.

    make_sample_library.py <out.tar.gz> <datalib_curated.tar> <applets.toml>
        <lay_tng_root.sh> <lay_tng_root.sh's arguments after the root>…
"""

import gzip
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile

TOP = "datalib-sample-library"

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
# library has no use for: a link to the embedding model in the build's
# own tree, which the app fetches on first use, and a folder for the
# `file_inventory` scanner that no source of the library reads.
NOT_SHIPPED = ("unified_grid_and_search_index/models", "file_inventory_scan")


def portable_config(config_body, applets_toml):
    with open(config_body) as f:
        body = f.read()
    with open(applets_toml) as f:
        applets = f.read()
    return HEADER + body.replace(INPUTS_PLACEHOLDER, "inputs") + "\n" + applets


def is_lock(name):
    """A lock file a store's writer held while the fixture build ran
    (`<store>.lock`, `.<store>-lock`): a process's, not the library's."""
    return name.endswith(".doltlite_db.lock") or (
        name.startswith(".") and name.endswith(".doltlite_db-lock")
    )


def pack(root, out):
    """`root` as `TOP/…`, gzipped with no name or time in its header, so the
    archive is the same bytes for the same stores."""

    def plain(info):
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = 0
        info.mode = 0o755 if info.isdir() else 0o644
        return info

    with (
        open(out, "wb") as raw,
        gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz,
        tarfile.open(fileobj=gz, mode="w", format=tarfile.PAX_FORMAT) as tar,
    ):
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames.sort()
            rel = os.path.relpath(dirpath, os.path.dirname(root))
            tar.add(dirpath, arcname=rel, recursive=False, filter=plain)
            for name in sorted(filenames):
                if is_lock(name):
                    continue
                path = os.path.join(dirpath, name)
                if os.path.islink(path):
                    raise SystemExit(f"a link in the sample library: {path}")
                tar.add(path, arcname=os.path.join(rel, name), filter=plain)


def main(out, curated_tar, applets_toml, lay, *lay_args):
    # lay_tng_root.sh's arguments after the root: the applet, then the
    # index, the cache and its vectors, the three archives, the config,
    # the model and the scanner's folder.
    config_body = lay_args[6]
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
        pack(root, out)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
