"""`sql_scans_test.check` refuses a scan the allowlist does not name, and an
entry naming a statement that no longer scans, so the list can only shrink
as statements are fixed. The same holds for a statement with no name, a
search by an index the statement does not name, an index nothing reads and
a package that writes `problems` itself. A list of `?`s to match is refused
outright.
"""

import unittest

from sql_scans_test import (
    check,
    placeholder_list_problems,
    problems_writer_problems,
    unnamed_index_problems,
    unnamed_problems,
    unread_index_problems,
)

SCAN = "SELECT id FROM t WHERE v = ?"
GONE = "SELECT id FROM t WHERE w = ?"


def entry(statement: str) -> dict[str, str]:
    return {"statement": statement, "why": "a reason"}


def row(
    statement: str, scans: bool = True, judged_by: str = "plan"
) -> dict[str, object]:
    return {
        "statement": statement,
        "files": ["*/s.db"],
        "judged_by": [judged_by],
        "scans": scans,
    }


class Check(unittest.TestCase):
    def test_a_listed_scan_passes(self):
        self.assertEqual(check([row(SCAN)], {"scan": [entry(SCAN)]}), [])

    def test_an_unlisted_scan_fails_with_a_stanza_to_paste(self):
        [error] = check([row(SCAN)], {"scan": []})
        self.assertIn(f'statement = "{SCAN}"', error)

    def test_a_scan_is_allowed_by_its_name_while_one_so_named_runs(self):
        named = {"name": r"e\.list\[\w+\]", "why": "a reason"}
        allowed: dict[str, object] = {"scan_named": [named]}
        listed = [row(f"/* sql:e.list[{t}] */ {SCAN}") for t in ("t", "u")]
        self.assertEqual(check(listed, allowed), [])
        [error] = check([row(SCAN, scans=False)], allowed)
        self.assertIn("matches no statement", error)
        [error, _] = check([row(f"/* sql:e.list */ {SCAN}")], allowed)
        self.assertIn("does not name it", error)

    def test_an_entry_the_sync_no_longer_runs_fails(self):
        [error] = check([row(SCAN)], {"scan": [entry(SCAN), entry(GONE)]})
        self.assertIn("no longer runs", error)
        self.assertIn(GONE, error)

    def test_an_entry_not_every_sync_runs_may_go_unrun_but_must_still_scan(self):
        allowed: dict[str, object] = {
            "scan": [entry(SCAN), {**entry(GONE), "not_every_sync": True}]
        }
        self.assertEqual(check([row(SCAN)], allowed), [])
        self.assertEqual(check([row(SCAN), row(GONE)], allowed), [])
        [error] = check([row(SCAN), row(GONE, scans=False)], allowed)
        self.assertIn("no longer walks", error)

    def test_an_entry_whose_plan_no_longer_scans_fails(self):
        recorded = [row(SCAN), row(GONE, scans=False)]
        [error] = check(recorded, {"scan": [entry(SCAN), entry(GONE)]})
        self.assertIn("no longer walks", error)

    def test_an_entry_judged_by_the_rows_it_walked_may_walk_none(self):
        recorded = [row(SCAN), row(GONE, scans=False, judged_by="ran")]
        self.assertEqual(check(recorded, {"scan": [entry(SCAN), entry(GONE)]}), [])

    def test_an_entry_with_no_reason_fails(self):
        [error] = check([row(SCAN)], {"scan": [{"statement": SCAN, "why": " "}]})
        self.assertIn("no reason", error)

    def test_a_read_of_the_catalog_alone_needs_no_entry(self):
        """Doltlite's own read names its schema in quotes; the rule missed it."""
        for statement in [
            "SELECT name FROM sqlite_master WHERE type = 'table'",
            'SELECT name, sql FROM "main".sqlite_master WHERE rootpage>0',
            "SELECT name FROM 'main'.'sqlite_schema'",
        ]:
            self.assertEqual(check([row(statement)], {"scan": []}), [], statement)
        [error] = check([row('SELECT x FROM "main".t')], {"scan": []})
        self.assertIn("walks a whole table", error)

    def test_a_statement_with_no_name_fails_unless_listed(self):
        named = row("/* sql:runs.count_tables */ SELECT 1")
        fts = row("DELETE FROM 'main'.'vals_fts_idx' WHERE segid=?")
        [error] = unnamed_problems([named, fts], {})
        self.assertIn("without a name", error)
        listed: dict[str, object] = {
            "unnamed": [
                {"like": r"DELETE FROM 'main'\.'\w+_idx' WHERE segid=\?", "why": "FTS5"}
            ]
        }
        self.assertEqual(unnamed_problems([named, fts], listed), [])

    def test_an_unnamed_entry_nothing_matches_fails(self):
        listed: dict[str, object] = {"unnamed": [{"like": "SELECT 2", "why": "gone"}]}
        [error] = unnamed_problems([row("/* sql:a.b */ SELECT 1")], listed)
        self.assertIn("matches nothing", error)

    def test_two_entries_for_one_statement_fail(self):
        """The run store's newest-run read was listed twice, with two
        reasons, and nothing noticed."""
        [error] = check([row(SCAN)], {"scan": [entry(SCAN), entry(SCAN)]})
        self.assertIn("two entries", error)

    def test_a_search_by_an_index_the_statement_does_not_name_fails(self):
        unnamed = {
            **row("/* sql:slack.list */ SELECT id FROM messages WHERE channel_id = ?"),
            "searches": ["messages_by_channel"],
        }
        [error] = unnamed_index_problems([unnamed], {})
        self.assertIn("messages_by_channel", error)
        named = {
            **row(
                "/* sql:slack.list */ SELECT id FROM messages INDEXED BY messages_by_channel"
            ),
            "searches": ["messages_by_channel"],
        }
        self.assertEqual(unnamed_index_problems([named], {}), [])
        listed: dict[str, object] = {
            "index_unnamed": [{"name": r"slack\..*", "why": "a reason"}]
        }
        self.assertEqual(unnamed_index_problems([unnamed], listed), [])
        [stale] = unnamed_index_problems([named], listed)
        self.assertIn("matches nothing", stale)

    def test_an_index_nothing_reads_fails_unless_listed(self):
        indexes = [
            {"store": "*/ingest/s.db", "index": "t_by_a", "read": True},
            {"store": "*/ingest/s.db", "index": "t_by_b", "read": False},
        ]
        [error] = unread_index_problems(indexes, {})
        self.assertIn("t_by_b", error)
        listed: dict[str, object] = {
            "index_unread": [
                {"store": r"\*/ingest/s\.db", "index": "t_by_b", "why": "app"}
            ]
        }
        self.assertEqual(unread_index_problems(indexes, listed), [])
        indexes[1]["read"] = True
        [stale] = unread_index_problems(indexes, listed)
        self.assertIn("no index the sync leaves unread", stale)

    def test_a_package_that_writes_problems_itself_fails_unless_listed(self):
        shared = {
            **row(
                "/* sql:etl.download_problems.insert_problem */ INSERT INTO problems"
            ),
            "writes": ["problems"],
        }
        own = {
            **row("/* sql:garmin.delete_daily_problems */ DELETE FROM problems"),
            "writes": ["problems"],
        }
        listed: dict[str, object] = {
            "problems_writer": [{"package": "etl", "why": "shared"}]
        }
        self.assertEqual(problems_writer_problems([shared], listed), [])
        [error] = problems_writer_problems([shared, own], listed)
        self.assertIn("`garmin`", error)
        [stale] = problems_writer_problems([], listed)
        self.assertIn("writes no `problems` table any more", stale)

    def test_a_list_of_placeholders_to_match_fails(self):
        one = row(
            "/* sql:a.b */ SELECT id FROM t WHERE id IN (SELECT value FROM json_each(?))"
        )
        listed = row("/* sql:a.c */ SELECT id FROM t WHERE id IN (?…)")
        pairs = row("/* sql:a.d */ SELECT id FROM t WHERE (a, b) IN ((?…)…)")
        rows = row("/* sql:a.e */ INSERT INTO t (a, b) VALUES (?…)…")
        self.assertEqual(placeholder_list_problems([one, rows]), [])
        errors = placeholder_list_problems([listed, pairs])
        self.assertEqual(len(errors), 2)
        self.assertIn("json_each", errors[0])


if __name__ == "__main__":
    unittest.main()
