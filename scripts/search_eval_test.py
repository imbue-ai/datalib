"""The checks `search_eval.py` trusts: an order check that cannot fail would
report a wrong order as a pass, a left-out source that hid a target would
report a miss the search never made, and a statement filed under the wrong
query, or its work added up wrong, would send someone to read the wrong plan."""

import datetime
import json
import tempfile
import unittest
from typing import ClassVar

from search_eval import (
    NotInLibrary,
    Pages,
    add_work,
    attribute,
    landing,
    left_out,
    load,
    missing,
    out_of_order,
    place,
    region_table,
    sql_work_of,
    sql_work_table,
    statement_from_log_line,
    statement_from_run_store,
    statements_table,
)


def rows(field, *values):
    return [{field: v} for v in values]


class OutOfOrder(unittest.TestCase):
    def test_sizes_in_order_pass_and_out_of_order_fail(self):
        self.assertIsNone(
            out_of_order(rows("size_bytes", 30, 20, 10), "size_bytes:desc")
        )
        self.assertIsNone(
            out_of_order(rows("size_bytes", 10, 20, 30), "size_bytes:asc")
        )
        self.assertIsNotNone(
            out_of_order(rows("size_bytes", 10, 30, 20), "size_bytes:desc")
        )
        self.assertIsNotNone(
            out_of_order(rows("size_bytes", 10, 30, 20), "size_bytes:asc")
        )

    def test_a_bare_column_runs_ascending_as_the_server_reads_it(self):
        self.assertIsNone(out_of_order(rows("size_bytes", 10, 20), "size_bytes"))
        self.assertIsNotNone(out_of_order(rows("size_bytes", 20, 10), "size_bytes"))

    def test_a_blank_comes_last_whichever_way_the_column_runs(self):
        self.assertIsNone(
            out_of_order(rows("size_bytes", 10, 20, None), "size_bytes:asc")
        )
        self.assertIsNone(
            out_of_order(rows("size_bytes", 20, 10, None), "size_bytes:desc")
        )
        self.assertIsNotNone(
            out_of_order(rows("size_bytes", None, 10), "size_bytes:asc")
        )
        self.assertIsNotNone(out_of_order(rows("author", "", "Data"), "author_ref:asc"))

    def test_text_ignores_case(self):
        names = rows("author", "Admiral", "jlpicard", "Me")
        self.assertIsNone(out_of_order(names, "author_ref:asc"))
        self.assertIsNotNone(
            out_of_order(rows("author", "Me", "jlpicard"), "author_ref:asc")
        )

    def test_stamps_compare_as_instants_whatever_their_offsets(self):
        # 09:00+02:00 is before 08:00Z, though it reads later.
        stamps = rows("touched_at", "2026-01-01T09:00:00+02:00", "2026-01-01T08:00:00Z")
        self.assertIsNone(out_of_order(stamps, "touched_at:asc"))
        self.assertIsNotNone(out_of_order(stamps, "touched_at:desc"))

    def test_only_the_first_column_is_checked_and_an_unknown_one_not_at_all(self):
        assert (
            out_of_order(rows("author", "A", "B"), "author_ref:asc,touched_at:desc")
            is None
        )
        self.assertIsNone(out_of_order(rows("channel", "b", "a"), "channel:asc"))


class LeftOut(unittest.TestCase):
    def test_a_query_leaves_out_every_source_but_its_targets_own(self):
        target = {"source_id": "gmail"}
        self.assertEqual(
            left_out("lunch friday", target, ["claude-code", "codex"]),
            "lunch friday -source:claude-code -source:codex",
        )
        self.assertEqual(
            left_out("lunch friday", {"source_id": "codex"}, ["claude-code", "codex"]),
            "lunch friday -source:claude-code",
        )

    def test_a_query_that_names_a_source_is_asked_as_written(self):
        q = "lunch source:gmail"
        self.assertEqual(left_out(q, {"source_id": "gmail"}, ["claude-code"]), q)
        q = "lunch -source:slack"
        self.assertEqual(left_out(q, {"source_id": "gmail"}, ["claude-code"]), q)

    def test_nothing_left_out_asks_the_query_unchanged(self):
        self.assertEqual(left_out("lunch", {"source_id": "gmail"}, []), "lunch")


class Place(unittest.TestCase):
    """A target that is one message of a long chat is found only by a hit
    that opens the chat at it or beside it."""

    TARGET: ClassVar[dict[str, object]] = {
        "id": "T",
        "uuid": "m5",
        "document_uuid": "chat",
        "source_id": "slack",
    }

    def pages(self):
        pieces = [{"uuid": f"m{i}", "md": f"Message {i}"} for i in range(9)]
        return Pages(lambda _path: {"pieces": pieces})

    def place(self, *landed, target=None):
        rows = [
            {"uuid": uuid, "document_uuid": document, "snippet": ""}
            for document, uuid in landed
        ]
        return place(target or self.TARGET, rows, self.pages())

    def test_a_hit_within_two_items_finds_it_and_one_further_off_does_not(self):
        for uuid, rank in (("m5", 1), ("m3", 1), ("m7", 1), ("m2", None), ("m8", None)):
            found = self.place(("chat", uuid))
            self.assertEqual((found["rank"], found["page_rank"]), (rank, 1), uuid)

    def test_a_later_row_that_lands_on_it_is_its_rank(self):
        found = self.place(("other", "x"), ("chat", "m0"), ("chat", "m5"))
        self.assertEqual((found["rank"], found["page_rank"]), (3, 2))
        self.assertEqual(found["landing"]["off"], 5)

    def test_the_documents_own_row_opens_it_at_the_top(self):
        self.assertIsNone(self.place(("chat", "chat"))["rank"])
        first = {**self.TARGET, "uuid": "m1"}
        self.assertEqual(self.place(("chat", "chat"), target=first)["rank"], 1)

    def test_any_hit_in_a_target_that_is_a_document_finds_it(self):
        whole = {**self.TARGET, "uuid": "chat"}
        self.assertEqual(self.place(("chat", "m8"), target=whole)["rank"], 1)

    def test_only_the_target_itself_counts_for_an_exact_one(self):
        exact = {**self.TARGET, "exact": True}
        self.assertIsNone(self.place(("chat", "m4"), target=exact)["rank"])
        self.assertEqual(self.place(("chat", "m5"), target=exact)["rank"], 1)

    def test_a_copy_counts_as_the_target(self):
        twice = {
            **self.TARGET,
            "also": [{"uuid": "m1", "document_uuid": "copy", "source_id": "slack-2"}],
        }
        rows = (("copy", "m1"), ("chat", "m5"))
        self.assertEqual(self.place(*rows, target=twice)["rank"], 1)
        self.assertEqual(self.place(*rows)["rank"], 2)
        self.assertEqual(
            left_out("lunch", twice, ["slack-2", "codex"]), "lunch -source:codex"
        )


class Missing(unittest.TestCase):
    """A target the library no longer holds is refused, not scored as a
    search that missed it."""

    TARGET: ClassVar[dict[str, object]] = {
        "id": "T",
        "uuid": "m1",
        "document_uuid": "chat",
        "source_id": "slack",
        "region": "venting plasma",
    }

    def get(self, path):
        pieces = [
            {"uuid": "m1", "md": "Contained by venting plasma."},
            {"uuid": "m2", "md": "Good work."},
        ]
        answers = {
            "/node/m1": {"document_uuid": "chat"},
            "/node/m2": {"document_uuid": "chat"},
            "/node/fold": {"document_uuid": "chat"},
            "/node/chat": {"document_uuid": "chat"},
            "/chat/chat?pieces=true": {"pieces": pieces},
        }
        if path not in answers:
            raise NotInLibrary(path)
        return answers[path]

    def wrong(self, **changed):
        return missing([{**self.TARGET, **changed}], self.get, Pages(self.get))

    def test_a_target_where_the_set_says_is_fine(self):
        self.assertEqual(self.wrong(), [])
        self.assertEqual(self.wrong(uuid="chat"), [])

    def test_each_way_to_be_gone_is_named(self):
        for changed, why in (
            ({"uuid": "gone"}, "T: gone is not in this library"),
            ({"document_uuid": "old"}, "T: m1 is in document chat, not old"),
            ({"uuid": "fold"}, "T: fold is no item of its document's page"),
            ({"uuid": "m2"}, "T: m2 does not hold its passage"),
            ({"region": "ejected the core"}, "T: m1 does not hold its passage"),
        ):
            self.assertEqual(self.wrong(**changed), [why])

    def test_a_copy_is_checked_too(self):
        gone = {"uuid": "gone", "document_uuid": "chat", "source_id": "slack-2"}
        self.assertEqual(self.wrong(also=[gone]), ["T: gone is not in this library"])

    def test_a_page_that_cannot_be_read_is_not_an_empty_one(self):
        def refuse(_path):
            raise OSError("500")

        with self.assertRaises(OSError):
            Pages(refuse).of("chat")


class Load(unittest.TestCase):
    def test_a_run_scored_by_page_is_rescored_by_where_it_landed(self):
        def answer(off):
            landed = {"section": off == 0, "off": off, "snippet": None}
            return {"rank": 2, "ms": 1, "landing": landed}

        modes = {"on": answer(0), "off": answer(40), "0.3": {"rank": 2, "ms": 1}}
        with tempfile.NamedTemporaryFile("w", suffix=".json") as f:
            json.dump({"results": [{"modes": modes}]}, f)
            f.flush()
            read = load(f.name)["results"][0]["modes"]
        self.assertEqual(
            {m: (a["rank"], a["page_rank"]) for m, a in read.items()},
            {"on": (2, 2), "off": (None, 2), "0.3": (2, 2)},
        )


# One instant, which both lines below spell: one in +01:00, one in UTC.
NINE_UTC = datetime.datetime(2026, 11, 20, 9, 0, 1, 500000, datetime.UTC).timestamp()

HEAVY = {
    "message": "heavy statement: 5800000 steps for 0 rows",
    "statement": "SELECT n.uuid FROM data_nodes n WHERE n.source_id = ?",
    "file": "/root/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite",
    "params": "text(12)",
    "vm_steps": 5800000,
    "fullscan_steps": 0,
    "rows": 0,
    "elapsed_secs": 3.2,
}


class Statements(unittest.TestCase):
    def test_the_applets_own_line_is_read_and_others_are_not(self):
        line = json.dumps(
            {
                "timestamp": "2026-11-20T10:00:01.500000+01:00",
                "level": "WARN",
                "fields": HEAVY,
                "target": "datalib::sql_work",
            }
        )
        found = statement_from_log_line(line)
        assert found is not None
        self.assertEqual(found["kind"], "heavy")
        self.assertEqual(found["vm_steps"], 5800000)
        self.assertEqual(found["at"], NINE_UTC)
        info = json.loads(line) | {"level": "INFO"}
        self.assertIsNone(statement_from_log_line(json.dumps(info)))
        other = json.loads(line) | {"target": "datalib_applet"}
        self.assertIsNone(statement_from_log_line(json.dumps(other)))
        self.assertIsNone(statement_from_log_line("not json"))

    def test_a_slow_statement_from_the_servers_log_is_read(self):
        inner = {"db.statement": "\n\nSELECT hash FROM vectors\n", "elapsed_secs": 1.3}
        fields = json.dumps(
            {
                "applet": "unified_grid_and_search_index",
                "applet_target": "sqlx::query",
                "applet_fields": json.dumps(inner),
            }
        )
        found = statement_from_run_store("2026-11-20T09:00:01.500000+00:00", fields)
        assert found is not None
        self.assertEqual(found["kind"], "slow")
        self.assertEqual(found["statement"], "SELECT hash FROM vectors")
        self.assertEqual(found["at"], NINE_UTC)

    def test_each_line_goes_under_the_query_asked_when_it_was_written(self):
        logged = [{"at": t, "kind": "slow", "statement": str(t)} for t in (1, 5, 7, 12)]
        by_query, outside = attribute(logged, [(4, 6), (6.5, 10)])
        self.assertEqual([[s["at"] for s in q] for q in by_query], [[5], [7]])
        self.assertEqual([s["at"] for s in outside], [1, 12])

    def test_the_report_names_the_query_whose_statements_did_most(self):
        slow = {"kind": "slow", "statement": "S", "elapsed_secs": 1.1}
        light = {"id": "A", "q": "light", "statements": [slow]}
        heavy = {"id": "B", "q": "a | b", "statements": [{"kind": "heavy", **HEAVY}]}
        none = {"id": "C", "q": "none", "statements": []}
        lines = statements_table([light, heavy, none])
        rows = [line for line in lines if line.startswith(("| A", "| B", "| C"))]
        self.assertEqual(len(rows), 2, lines)
        self.assertTrue(
            rows[0].startswith(
                "| B | a \\| b | 1 | 0 | 5.8M steps for 0 rows | db.sqlite |"
            ),
            rows[0],
        )
        self.assertEqual(statements_table([none]), [])


LOOKUP: dict[str, object] = {
    "runs": 2,
    "rows": 4,
    "rows_scanned": 40,
    "vm_steps": 300,
    "micros": 1500,
    "max_micros": 900,
    "loops": {"SEARCH search_terms USING INDEX terms_by_value (value=?)": 40},
}


class SqlWork(unittest.TestCase):
    """What each answer's statements did, from the applet's header, added
    up per query."""

    def test_answers_add_up_name_by_name_and_loop_by_loop(self):
        total = {}
        for header in [json.dumps({"search_index.read.rank": LOOKUP})] * 2:
            add_work(total, sql_work_of(header))
        w = total["search_index.read.rank"]
        self.assertEqual((w["runs"], w["rows_scanned"], w["micros"]), (4, 80, 3000))
        self.assertEqual(w["max_micros"], 900)
        self.assertEqual(
            w["loops"], {"SEARCH search_terms USING INDEX terms_by_value (value=?)": 80}
        )

    def test_a_missing_or_broken_header_is_no_work(self):
        self.assertEqual(sql_work_of(None), {})
        self.assertEqual(sql_work_of("not json"), {})

    def test_the_report_puts_the_costliest_statement_first_with_its_index(self):
        cheap = dict(LOOKUP, micros=10, loops={})
        results = [
            {"sql_work": {"a.cheap": cheap, "b.costly": LOOKUP}},
            {"sql_work": {"b.costly": LOOKUP}},
        ]
        table = sql_work_table(results)
        rows = [line for line in table if line.startswith("| ") and "---" not in line]
        self.assertTrue(rows[1].startswith("| b.costly | 4 | 80 |"), rows)
        self.assertIn("USING INDEX terms_by_value", rows[1])
        self.assertTrue(rows[2].startswith("| a.cheap |"), rows)


def filler(start, n):
    return " ".join(f"word{i:04d}" for i in range(start, start + n))


class Region(unittest.TestCase):
    """A passage in the middle of one long message: the quote counts as on
    it only where it overlaps the passage itself, though anything within a
    screen of it counts as near."""

    BEFORE = filler(0, 300)
    REGION = "the warp core breach was contained by venting plasma into the nacelles"
    AFTER = filler(300, 300)
    TARGET: ClassVar[dict[str, str]] = {
        "id": "R",
        "uuid": "m2",
        "document_uuid": "chat",
        "region": REGION,
    }

    def land(self, snippet, uuid="m2", target=None):
        pieces = [
            {"uuid": "m1", "class": "msg", "md": "Engineering log\n\n"},
            {
                "uuid": "m2",
                "class": "msg",
                "md": f"{self.BEFORE}\n\n{self.REGION}\n\n{self.AFTER}\n\n",
            },
        ]
        pages = Pages(lambda _path: {"pieces": pieces})
        found = landing(
            target or self.TARGET, {"uuid": uuid, "snippet": snippet}, pages
        )
        assert found is not None
        return found

    def test_a_node_drawn_in_no_box_holds_its_own_text(self):
        """A Google Doc's text after a comment thread is a `Part` the page
        draws in no box; the passage in it is the Part's, not the thread's."""
        pieces = [
            {"uuid": "doc", "md": "# Away team report\n\n"},
            {"uuid": "h1", "class": "msg", "md": "## Away team\n\nPhaser on stun.\n\n"},
            {
                "fold": "comment-thread",
                "summary": "1 comment",
                "pieces": [
                    {"uuid": "c1", "class": "msg", "md": "Set phasers to kill."}
                ],
            },
            {"uuid": "p1", "md": f"{self.REGION}\n\n{self.AFTER}\n\n"},
        ]
        pages = Pages(lambda _path: {"pieces": pieces})
        target = {**self.TARGET, "uuid": "p1", "document_uuid": "doc"}
        found = landing(target, {"uuid": "p1", "snippet": self.REGION[:60]}, pages)
        assert found is not None
        self.assertEqual((found["section"], found["off"]), (True, 0))
        self.assertEqual((found["on_region"], found["region_chars"]), (True, 0))
        beside = landing(target, {"uuid": "c1", "snippet": "Set phasers"}, pages)
        assert beside is not None
        self.assertEqual((beside["section"], beside["off"]), (False, 1))

    def test_a_quote_of_the_passage_is_on_it(self):
        found = self.land("…" + self.REGION[4:60] + "…")
        self.assertEqual((found["on_region"], found["region_chars"]), (True, 0))
        self.assertTrue(found["snippet"])

    def test_a_quote_in_other_marks_is_placed_by_its_words(self):
        found = self.land("The **warp core** breach was [contained](x) by venting")
        self.assertEqual((found["on_region"], found["region_chars"]), (True, 0))

    def test_a_quote_from_the_same_message_away_from_the_passage_is_not_on_it(self):
        found = self.land(filler(150, 20))
        self.assertTrue(found["section"])
        self.assertTrue(found["snippet"], "within a screen counts as near")
        self.assertFalse(found["on_region"])
        self.assertEqual(found["region_chars"], len(f" {filler(170, 130)} "))

    def test_a_quote_not_on_the_page_is_not_placed(self):
        found = self.land("nothing here matches anything at all")
        self.assertIsNone(found["on_region"])
        self.assertIsNone(found["region_chars"])

    def report(self, results, modes):
        return {
            line.split(" | ")[0][2:]: line
            for line in region_table(results, modes)
            if line.startswith("| o")
        }

    def test_the_report_shows_a_dash_for_a_run_from_before_the_quote_was_placed(self):
        old = {"section": True, "off": 0, "snippet": True, "region_at": 0.5}
        new = self.land(filler(150, 20))
        rows = self.report(
            [{"modes": {"on": {"landing": old}}}, {"modes": {"off": {"landing": new}}}],
            ["on", "off"],
        )
        self.assertTrue(rows["on"].endswith("| - | - |"), rows["on"])
        self.assertTrue(
            rows["off"].endswith(f"| 0% of 1 | {new['region_chars']} |"), rows["off"]
        )

    def test_the_report_splits_hits_by_the_item_they_landed_on(self):
        on_it = self.land("…" + self.REGION[4:60] + "…")
        beside = self.land("Engineering log", uuid="m1")
        self.assertFalse(beside["section"])
        rows = self.report(
            [{"modes": {"on": {"landing": x}}} for x in (on_it, beside)], ["on"]
        )
        self.assertEqual(
            sorted(rows), ["on", "on, elsewhere on its page", "on, on its item"]
        )
        self.assertTrue(rows["on"].startswith("| on | 2 |"), rows["on"])
        self.assertIn("| 100% of 1 | 0 |", rows["on, on its item"])
        self.assertTrue(
            rows["on, elsewhere on its page"].startswith(
                "| on, elsewhere on its page | 1 |"
            )
        )


if __name__ == "__main__":
    unittest.main()
