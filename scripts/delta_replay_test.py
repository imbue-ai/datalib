"""What `delta_replay.py` rests its report on: which commits it renders in
full, which differences it excuses, and what it asks of an index's shape. A
wrong one reports a library as equal when it is not."""

import sqlite3
import tempfile
import unittest
from pathlib import Path

from delta_replay import (
    INDEX_VIEWS,
    ORPHANS,
    differs_sql,
    episodes,
    last_cause,
    moves_content,
    mutations,
    pick,
    unequal_sql,
    visit,
)


class Picking(unittest.TestCase):
    def test_only_commits_that_moved_content_and_always_the_last(self):
        moved = [True, False, True, True, False, True]
        self.assertEqual(pick(6, moved, 0), [0, 2, 3, 5])
        self.assertEqual(pick(6, moved, 2), [0, 5])
        self.assertEqual(pick(6, moved, 1), [5])

    def test_every_order_ends_at_a_commit_it_was_given(self):
        at = list(range(0, 40, 2))
        self.assertEqual(visit(at, "forward"), at)
        self.assertEqual(visit(at, "backward"), at[::-1])
        self.assertEqual(visit(at, "found"), [38])
        strides = visit(at, "strides")
        self.assertEqual((strides[0], strides[-1]), (0, 38))
        self.assertEqual(strides, sorted(set(strides)))
        self.assertLess(len(strides), len(at))
        shuffled = visit(at, "shuffled")
        self.assertEqual((shuffled[0], shuffled[-1]), (38, 38))
        self.assertEqual(set(shuffled), set(at))
        self.assertEqual(shuffled, visit(at, "shuffled"))

    def test_bookkeeping_moves_no_content(self):
        self.assertFalse(moves_content("sync_runs"))
        self.assertFalse(moves_content("messages_bookkeeping"))
        self.assertTrue(moves_content("messages"))


class Excusing(unittest.TestCase):
    def test_a_stamp_is_excused_on_a_problem_and_nowhere_else(self):
        self.assertIn("Problem", unequal_sql("datalib_nodes", "created_at"))
        self.assertNotIn("Problem", unequal_sql("datalib_nodes", "name"))
        self.assertNotIn("Problem", unequal_sql("sections", "created_at"))

    def test_an_ignored_column_is_not_compared(self):
        sql = differs_sql("render_cursor", ["source_id", "raw_commit"], {"raw_commit"})
        self.assertIn("source_id", sql)
        self.assertNotIn("raw_commit", sql)

    def test_a_kept_node_is_excused_only_when_asked(self):
        columns = ["document_uuid", "text"]
        self.assertNotIn("organize_nodes", differs_sql("sections", columns, ()))
        self.assertIn("organize_nodes", differs_sql("sections", columns, (), kept=True))


class Episodes(unittest.TestCase):
    def test_a_row_equal_again_ended_and_one_still_differing_did_not(self):
        got = episodes(
            [
                (0, {"t": {"a"}}),
                (1, {"t": {"a", "b"}}),
                (2, {"t": {"b"}}),
                (3, {"t": {"a", "b"}}),
            ]
        )
        self.assertEqual(
            [(e.key, e.first, e.last, e.healed) for e in got],
            [("a", 0, 1, True), ("b", 1, 3, False), ("a", 3, 3, False)],
        )


class Mutating(unittest.TestCase):
    def test_every_column_and_field_changes_and_the_same_way_each_time(self):
        ids = [f"crew-{n}" for n in range(40)]
        fields = {"payload": ["name", "rank"]}
        got = mutations("crew", "id", ids, ["ship", "payload"], fields, 7)
        self.assertEqual(
            [m.label for m in got], ["crew: rows deleted", "crew: values swapped"]
        )
        swaps = "\n".join(got[1].sql)
        for changed in ('"ship" =', '$."name"', '$."rank"'):
            self.assertEqual(swaps.count(changed), {'"ship" =': 3}.get(changed, 6))
        self.assertEqual(
            got, mutations("crew", "id", ids, ["ship", "payload"], fields, 7)
        )

    def test_the_edits_run(self):
        con = sqlite3.connect(":memory:")
        con.execute("CREATE TABLE crew (id TEXT PRIMARY KEY, ship TEXT)")
        ids = [f"o'brien-{n}" for n in range(30)]
        con.executemany(
            "INSERT INTO crew VALUES (?, ?)", [(i, f"NCC-{i}") for i in ids]
        )
        before = dict(con.execute("SELECT id, ship FROM crew"))
        deleted, swapped = mutations("crew", "id", ids, ["ship"], {}, 1)
        for sql in swapped.sql:
            con.execute(sql)
        after = dict(con.execute("SELECT id, ship FROM crew"))
        self.assertTrue(0 < sum(after[i] != before[i] for i in ids) <= 3)
        con.execute(deleted.sql[0])
        self.assertEqual(con.execute("SELECT count(*) FROM crew").fetchone(), (21,))


class Shape(unittest.TestCase):
    """The tree checks count nothing in a whole tree, and each planted fault."""

    CHECKS = (
        "nodes under no node",
        "nodes of no document",
        "nodes in a loop, or under one",
    )

    def counts(self, nodes):
        with tempfile.TemporaryDirectory() as d:
            con = sqlite3.connect(Path(d) / "index.sqlite")
            con.execute("ATTACH ? AS i", (str(Path(d) / "i.sqlite"),))
            con.execute(
                "CREATE TABLE i.datalib_nodes "
                "(uuid TEXT, parent_uuid TEXT, document_uuid TEXT, is_document INT)"
            )
            con.executemany("INSERT INTO i.datalib_nodes VALUES (?, ?, ?, ?)", nodes)
            got = {c: con.execute(ORPHANS[c]).fetchone()[0] for c in self.CHECKS}
            con.close()
            return {c: n for c, n in got.items() if n}

    TREE = (
        ("source", None, None, 0),
        ("chat", "source", "chat", 1),
        ("message", "chat", "chat", 0),
    )

    def test_a_whole_tree_has_no_fault(self):
        self.assertEqual(self.counts(self.TREE), {})

    def test_a_node_whose_parent_is_gone(self):
        self.assertEqual(
            self.counts([*self.TREE, ("lost", "nowhere", None, 0)]),
            {"nodes under no node": 1},
        )

    def test_a_node_whose_document_is_gone(self):
        self.assertEqual(
            self.counts([*self.TREE, ("stray", "chat", "nowhere", 0)]),
            {"nodes of no document": 1},
        )

    def test_nodes_that_hold_each_other(self):
        loop = [("a", "b", None, 0), ("b", "a", None, 0), ("under", "a", None, 0)]
        self.assertEqual(
            self.counts([*self.TREE, *loop]), {"nodes in a loop, or under one": 3}
        )


class Keys(unittest.TestCase):
    def test_a_title_and_a_block_of_one_node_are_told_apart(self):
        """A title's row in `search_nodes` has no `order_key`, and a key
        column of the compared table may not be null."""
        con = sqlite3.connect(":memory:")
        con.executescript(
            "ATTACH ':memory:' AS i;"
            "CREATE TABLE i.search_documents (doc_id, document_uuid);"
            "CREATE TABLE i.search_nodes (doc_id, uuid, order_key, message);"
            "INSERT INTO i.search_documents VALUES (1, 'log');"
            "INSERT INTO i.search_nodes VALUES (1, 'log', NULL, 0), (1, 'log', '0', 0);"
        )
        key, select = INDEX_VIEWS["search_nodes"]
        rows = con.execute(f"SELECT {key} FROM ({select})").fetchall()
        self.assertEqual(sorted(rows), [("log", "log", "0"), ("log", "log", "title")])


class Causes(unittest.TestCase):
    def test_the_innermost_error_and_not_the_log_around_it(self):
        line = '{"level":"%s","fields":{"message":"%s"}}'
        said = "\n".join(
            [
                line % ("ERROR", "outer"),
                line % ("ERROR", "inner"),
                line % ("INFO", "bye"),
            ]
        )
        self.assertEqual(last_cause(said), "inner")
        self.assertIsNone(last_cause(line % ("INFO", "fine")))


if __name__ == "__main__":
    unittest.main()
