"""`sql_scans.py` judges a statement by its plan, read through the doltlite
shell: a scan of an empty table is a scan, which counting the rows it walked
would miss, and a statement whose plan cannot be read falls back to what it
did as it ran. The plan also names the indexes it reads and the tables it
writes, and the store lists the indexes it declares.

Usage: sql_scans_plan_test.py <doltlite shell>
"""

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from sql_scans import Plan, index_rows, judge, plans_in

DOLTLITE = Path(sys.argv.pop(1))

LOOKUP = "SELECT v FROM t WHERE k = ?"
SCAN = "SELECT k FROM t WHERE v = ?"
QUOTED = "SELECT k FROM t WHERE v = 'it''s'"
UNPLANNABLE = "SELECT x FROM temp_only"
BY_INDEX = "SELECT k FROM t WHERE v = ?"
UPDATE = "UPDATE t SET v = ? WHERE k = ?"


class Plans(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.store = Path(self.dir.name) / "store.doltlite_db"
        subprocess.run(
            [str(DOLTLITE), str(self.store)],
            input="CREATE TABLE t (k INTEGER PRIMARY KEY, v TEXT);\n"
            "CREATE TABLE u (k INTEGER PRIMARY KEY, w TEXT);\n",
            text=True,
            check=True,
        )

    def tearDown(self):
        self.dir.cleanup()

    def test_a_scan_of_an_empty_table_is_read_from_its_plan(self):
        plans, _ = plans_in(DOLTLITE, self.store, [LOOKUP, SCAN, QUOTED, UNPLANNABLE])
        self.assertEqual(
            {i: p.scans for i, p in plans.items()}, {0: False, 1: True, 2: True}
        )

    def test_the_plan_names_the_index_it_searches_and_the_table_it_writes(self):
        self.index(
            "CREATE INDEX t_by_v ON t(v);\nCREATE INDEX u_by_w ON u(w);\n"
            "CREATE UNIQUE INDEX u_once ON u(w, k);\n"
        )
        plans, declared = plans_in(DOLTLITE, self.store, [BY_INDEX, UPDATE])
        self.assertEqual(plans[0].indexes, {"t_by_v": "search"})
        self.assertEqual(plans[0].writes, set())
        self.assertEqual(plans[1].writes, {"t"})
        self.assertEqual(sorted(declared), ["t_by_v", "u_by_w"])
        file = str(self.store)
        ran = {(BY_INDEX, file): False, (UPDATE, file): False}
        self.assertEqual(
            index_rows(
                {file: declared}, {(BY_INDEX, file): plans[0]}, ran, self.store.parent
            ),
            [
                {"store": "store.doltlite_db", "index": "t_by_v", "read": True},
                {"store": "store.doltlite_db", "index": "u_by_w", "read": False},
            ],
        )

    def index(self, ddl: str) -> None:
        subprocess.run(
            [str(DOLTLITE), str(self.store)], input=ddl, text=True, check=True
        )

    def test_a_statement_with_no_plan_is_judged_by_what_it_did(self):
        file = str(self.store)
        ran = {(SCAN, file): False, (UNPLANNABLE, file): True}
        plans = {(SCAN, file): Plan(scans=True)}
        self.assertEqual(
            judge(ran, plans),
            {(SCAN, file): (True, "plan"), (UNPLANNABLE, file): (True, "ran")},
        )


if __name__ == "__main__":
    unittest.main()
