"""`check_build_paths.py` refuses a store holding a path under the folder
the build ran in, whether the store is shipped alone or in a tar, and
passes one that names its files relative to the library."""

from __future__ import annotations

import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path


class CheckBuildPathsTest(unittest.TestCase):
    doltlite: Path

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.build_dir = self.tmp / "sandbox" / "7" / "execroot" / "_main"
        self.build_dir.mkdir(parents=True)

    def check(self, *shipped: Path) -> subprocess.CompletedProcess:
        return subprocess.run(
            [
                sys.executable,
                str(Path(__file__).parent / "check_build_paths.py"),
                str(self.doltlite),
                str(self.build_dir),
                *map(str, shipped),
            ],
            capture_output=True,
            text=True,
            check=False,
        )

    def doltlite_store(self, root: str) -> Path:
        store = self.tmp / "pdf_tng" / "ingest" / "entities.doltlite_db"
        store.parent.mkdir(parents=True)
        subprocess.run(
            [
                str(self.doltlite),
                str(store),
                "CREATE TABLE pdf_scan_meta (id TEXT PRIMARY KEY, abs_root TEXT);"
                + f"INSERT INTO pdf_scan_meta VALUES ('tng_pdfs', '{root}');",
            ],
            check=True,
        )
        return store

    def tar_of_sqlite(self, url: str) -> Path:
        tree = self.tmp / "tree" / "root" / "tng_pdfs" / "render_markdown"
        tree.mkdir(parents=True)
        con = sqlite3.connect(tree / "grid.sqlite")
        con.execute("CREATE TABLE datalib_nodes (uuid TEXT, source_url TEXT)")
        con.execute("INSERT INTO datalib_nodes VALUES ('a', ?)", (url,))
        con.commit()
        con.close()
        out = self.tmp / "rendered.tar"
        with tarfile.open(out, "w") as tf:
            tf.add(self.tmp / "tree" / "root", arcname="root")
        return out

    def test_a_store_holding_the_builds_folder_fails_the_build(self):
        """2026-12-04: the TNG library carried the bazel sandbox's path,
        with the builder's home directory in it, in five raw stores and
        nine grid rows."""
        store = self.doltlite_store(f"{self.build_dir}/datalib/fixtures/pdf_tng")
        done = self.check(store)
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn("entities.doltlite_db:\n", done.stderr)
        self.assertIn("datalib/fixtures/pdf_tng", done.stderr)

    def test_a_store_in_a_tar_is_read_too(self):
        tar = self.tar_of_sqlite(f"file://{self.build_dir}/pdf_tng/hull_survey.pdf")
        done = self.check(tar)
        self.assertEqual(done.returncode, 1, done.stderr)
        self.assertIn(
            "rendered.tar:root/tng_pdfs/render_markdown/grid.sqlite", done.stderr
        )

    def test_the_folder_is_known_by_its_real_path_as_well(self):
        link = self.tmp / "link"
        link.symlink_to(self.build_dir)
        self.build_dir = link
        store = self.doltlite_store(f"{link.resolve()}/pdf_tng")
        done = self.check(store)
        self.assertEqual(done.returncode, 1, done.stderr)

    def test_a_path_relative_to_the_library_passes(self):
        store = self.doltlite_store("inputs/tng_pdfs/pdf_tng")
        tar = self.tar_of_sqlite("https://example.invalid/hull_survey.pdf")
        done = self.check(store, tar)
        self.assertEqual(done.returncode, 0, done.stderr)


if __name__ == "__main__":
    CheckBuildPathsTest.doltlite = Path(sys.argv[1]).resolve()
    unittest.main(argv=sys.argv[:1])
