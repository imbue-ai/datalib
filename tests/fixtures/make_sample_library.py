"""Make the sample library a release publishes: the TNG library, synced,
as a folder a person unpacks anywhere and opens with the app
(docs/user/sample_library.md). `lay_tng_root.sh` lays the stores down;
this adds Picard's curated stores, writes a config that names nothing
outside the folder, and packs it as a zip, which every platform opens:
`star_trek_tng_demo_library.datalib/…`, each entry in name order with no
time of its own.

    make_sample_library.py <out.zip> <datalib_curated.tar> <applets.toml>
        <lay_tng_root.sh> <lay_tng_root.sh's arguments after the root>…
"""

import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import zipfile

TOP = "star_trek_tng_demo_library.datalib"

# The earliest time a zip entry can record: every entry gets it, so the
# archive is the same bytes for the same stores. The notes folder's files
# are last modified at this time already (`VAULT_MTIME` in
# `run_sync_pipeline.py`), since a note's date is its file's.
ZIP_EPOCH = (1980, 1, 1, 0, 0, 0)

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
    """`root` as `TOP/…`, zipped with no time or owner of its own, so the
    archive is the same bytes for the same stores. A symbolic link (the
    notes folder under `inputs/` has three) is not packed as a link, since
    Windows Explorer's unzip makes none: a link to a file is packed as a
    copy of the file, which the scan reads as the same note, and a link to
    a folder, which the scan never follows, is left out."""

    def entry(arcname, mode):
        info = zipfile.ZipInfo(arcname, date_time=ZIP_EPOCH)
        info.create_system = 3  # Unix, so an unzip there keeps the modes
        info.external_attr = mode << 16
        info.compress_type = zipfile.ZIP_DEFLATED
        return info

    inside = os.path.realpath(root) + os.sep
    with zipfile.ZipFile(out, "w") as zf:
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames.sort()
            rel = os.path.relpath(dirpath, os.path.dirname(root))
            zf.writestr(entry(rel + "/", stat.S_IFDIR | 0o755), b"")
            for name in sorted(filenames):
                if is_lock(name):
                    continue
                path = os.path.join(dirpath, name)
                if os.path.islink(path) and not os.path.realpath(path).startswith(
                    inside
                ):
                    raise SystemExit(f"a link out of the sample library: {path}")
                with open(path, "rb") as f:
                    data = f.read()
                zf.writestr(entry(f"{rel}/{name}", stat.S_IFREG | 0o644), data)


def main(out, curated_tar, applets_toml, lay, *lay_args):
    # lay_tng_root.sh's arguments after the root: the applet, then the
    # index, the cache (its vectors files beside it), the three archives,
    # the config, the model and the scanner's folder.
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
        pack(root, out)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main(*sys.argv[1:])
