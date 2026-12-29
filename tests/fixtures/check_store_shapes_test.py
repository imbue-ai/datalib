"""`check_store_shapes.py` against the built library, and against small
stores each made to break one rule, so a rule that stopped firing fails
here rather than letting a store through."""

from __future__ import annotations

import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from check_store_shapes import check, source_types


class CheckStoreShapesTest(unittest.TestCase):
    doltlite: Path
    library_tar: Path
    config_body: Path

    def store(self, sql: str, source_type: str = "slack") -> list[str]:
        """What the check says of a root holding one raw store, made by `sql`."""
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        store = root / "src" / "ingest" / "entities.doltlite_db"
        store.parent.mkdir(parents=True)
        subprocess.run([str(self.doltlite), str(store), sql], check=True)
        return check(self.doltlite, root, {"src": source_type})

    def assertFound(self, sql: str, said: str, source_type: str = "slack") -> None:
        found = self.store(sql, source_type)
        self.assertTrue(any(said in f for f in found), f"{said!r} not in {found}")

    def test_the_built_library_keeps_every_rule(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        with tarfile.open(self.library_tar) as tf:
            tf.extractall(root, filter="data")
        types = source_types(self.config_body.read_text())
        self.assertEqual(check(self.doltlite, root / "root", types), [])

    def test_a_store_that_keeps_every_rule_passes(self):
        self.assertEqual(
            self.store(
                "CREATE TABLE things (id TEXT PRIMARY KEY, payload BLOB, size_bytes INTEGER);"
                "CREATE TABLE things_bookkeeping (id TEXT PRIMARY KEY, held_version TEXT);"
                "CREATE TABLE listed_things (id TEXT PRIMARY KEY, version TEXT);"
                "CREATE TABLE things_listings (id TEXT PRIMARY KEY);"
                "INSERT INTO things VALUES ('a', jsonb('{}'), 1);"
                "INSERT INTO things_bookkeeping VALUES ('a', NULL);"
            ),
            [],
        )

    def test_a_type_outside_the_four(self):
        self.assertFound(
            "CREATE TABLE t (id TEXT PRIMARY KEY, n INT);", "t.n is declared INT"
        )

    def test_a_type_upstream_declared_in_a_mirror_passes(self):
        self.assertEqual(
            self.store("CREATE TABLE message (id VARCHAR PRIMARY KEY);", "beeper"), []
        )

    def test_a_full_text_index_passes(self):
        self.assertEqual(
            self.store("CREATE VIRTUAL TABLE docs_fts USING fts5(title, body);"), []
        )

    def test_a_byte_count_named_otherwise(self):
        self.assertFound(
            "CREATE TABLE t (id TEXT PRIMARY KEY, size INTEGER);", "byte count"
        )

    def test_a_stamp_naming_no_unit_or_clock(self):
        self.assertFound(
            "CREATE TABLE t (id TEXT PRIMARY KEY, when_ts TEXT);",
            "names no unit or clock",
        )

    def test_a_count_of_time_units_held_as_text(self):
        self.assertFound(
            "CREATE TABLE t (id TEXT PRIMARY KEY, wall_ms TEXT);", "counts time units"
        )

    def test_a_kept_listing_of_another_shape(self):
        self.assertFound(
            "CREATE TABLE listed_things (id TEXT PRIMARY KEY, stamp TEXT);",
            "listed_things is a kept listing",
        )

    def test_a_listing_read_whole_keyed_otherwise(self):
        self.assertFound(
            "CREATE TABLE things_listings (scope TEXT PRIMARY KEY);",
            "things_listings is a listing read whole keyed ['scope']",
        )

    def test_a_listing_named_otherwise(self):
        self.assertFound(
            "CREATE TABLE whole_listing (scope TEXT PRIMARY KEY);",
            "whole_listing is named for a listing",
        )

    def test_a_payload_held_as_text(self):
        sql = "CREATE TABLE t (id TEXT PRIMARY KEY, payload TEXT); INSERT INTO t VALUES ('a', '{}');"
        self.assertFound(sql, "t.payload holds 1 text value(s), not JSONB")
        self.assertFound(sql, "t.payload holds JSONB and is declared TEXT")

    def test_a_uuid_column_holding_another_key(self):
        self.assertFound(
            "CREATE TABLE t (id TEXT PRIMARY KEY, owner_uuid TEXT);"
            "INSERT INTO t VALUES ('a', 'C024BE91L');",
            "t.owner_uuid holds 1 value(s) that are not uuids",
        )

    def test_a_record_with_no_sidecar_row(self):
        self.assertFound(
            "CREATE TABLE t (id TEXT PRIMARY KEY);"
            "CREATE TABLE t_bookkeeping (id TEXT PRIMARY KEY);"
            "INSERT INTO t VALUES ('a');",
            "t: 1 of 1 records have no row in t_bookkeeping",
        )

    def test_a_remote_media_reference_nobody_let_load_passes(self):
        self.assertEqual(
            self.store(
                "CREATE TABLE src_remote_media (id TEXT PRIMARY KEY);"
                "CREATE TABLE src_remote_media_bookkeeping (id TEXT PRIMARY KEY);"
                "INSERT INTO src_remote_media VALUES ('a');"
            ),
            [],
        )

    def test_a_read_mark_saying_both(self):
        self.assertFound(
            "CREATE TABLE read_marks (id TEXT PRIMARY KEY, read_through TEXT, read INTEGER);"
            "INSERT INTO read_marks VALUES ('a', '1', 1);",
            "read_marks: 1 rows say both or neither",
        )


if __name__ == "__main__":
    (
        CheckStoreShapesTest.doltlite,
        CheckStoreShapesTest.library_tar,
        CheckStoreShapesTest.config_body,
    ) = (Path(a).resolve() for a in sys.argv[1:4])
    unittest.main(argv=sys.argv[:1])
