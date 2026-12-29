"""The checks `search_eval.py` trusts: an order check that cannot fail would
report a wrong order as a pass, a left-out source that hid a target would
report a miss the search never made, and a statement filed under the wrong
query, or its work added up wrong, would send someone to read the wrong plan."""

import argparse
import contextlib
import datetime
import io
import json
import subprocess
import sys
import tempfile
import unittest
import unittest.mock
import urllib.parse
from pathlib import Path
from typing import Any, ClassVar

import search_eval
from search_eval import (
    MemoryWatch,
    NotInLibrary,
    Pages,
    add_work,
    applet_memory,
    attribute,
    finds,
    landing,
    left_out,
    load,
    memory_lines,
    memory_of,
    missing,
    out_of_order,
    place,
    quoting,
    quoting_table,
    region_table,
    set_aside,
    sql_work_of,
    sql_work_table,
    statement_from_log_line,
    statement_from_run_store,
    statements_table,
    work_moved,
    work_of,
    work_table,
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
        self.assertIsNone(out_of_order(rows("name", "Bridge", "crew"), "name_ref:asc"))
        self.assertIsNotNone(
            out_of_order(rows("name", "crew", "Bridge"), "name_ref:asc")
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

    def test_a_copy_can_be_exact_where_the_target_is_not(self):
        copy = {"uuid": "m1", "document_uuid": "copy", "source_id": "slack-2"}
        twice = {**self.TARGET, "also": [{**copy, "exact": True}]}
        self.assertIsNone(self.place(("copy", "m2"), target=twice)["rank"])
        self.assertEqual(self.place(("copy", "m1"), target=twice)["rank"], 1)
        self.assertEqual(self.place(("chat", "m4"), target=twice)["rank"], 1)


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


class SetAside(unittest.TestCase):
    """A session that ran the eval holds its queries word for word, and
    outranks what they were written to find."""

    QUERIES: ClassVar[list[str]] = [
        *(f"warp core log {i}" for i in range(20)),
        "from:riker beard trimming tips",
        "holodeck",
    ]

    def get(self, path):
        """A search for a phrase, over what each document says."""
        said = {
            "session": " ".join(self.QUERIES).replace(":", " "),
            "manual": " ".join(self.QUERIES[:19]),
            "chat": "holodeck",
        }
        q = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(path).query))["q"]
        self.assertTrue(q.startswith('"') and q.endswith('" semantic:off'), q)
        phrase = q.split('"')[1]
        # A document can be found by more than one of its messages.
        rows = [
            {"uuid": f"{d}-{i}", "document_uuid": d, "source_id": "codex"}
            for d, text in said.items()
            for i in range(2)
            if f" {phrase} " in f" {text} "
        ]
        return {"rows": rows, "total": len(rows)}

    def test_only_a_document_with_many_of_the_queries_quotes_the_set(self):
        found = quoting(self.get, self.QUERIES)
        self.assertEqual(
            found["documents"],
            [{"document_uuid": "session", "source_id": "codex", "queries": 21}],
        )
        self.assertEqual(found["unanswered"], [])

    def test_a_search_that_failed_is_told_and_the_rest_go_on(self):
        def get(path):
            if "beard" in path:
                raise OSError("timed out")
            return self.get(path)

        found = quoting(get, self.QUERIES)
        self.assertEqual(found["unanswered"], ["from riker beard trimming tips"])
        self.assertEqual(found["documents"][0]["queries"], 20)

    def aside(self, *documents, target="chat", also=()):
        rows = [{"uuid": d, "document_uuid": d, "snippet": ""} for d in documents]
        described = {
            "id": "T",
            "uuid": target,
            "document_uuid": target,
            "source_id": "slack",
            "also": [{"uuid": d, "document_uuid": d, "source_id": "x"} for d in also],
        }
        pages = Pages(lambda _path: {"pieces": []})
        return set_aside(described, {"rows": rows}, {"session", "other"}, pages)

    def test_the_target_moves_up_past_the_documents_that_quote(self):
        self.assertEqual(
            self.aside("manual", "session", "other", "chat"),
            {"rank": 2, "page_rank": 2, "quoted_at": 2},
        )
        self.assertEqual(
            self.aside("chat", "manual"),
            {"rank": 1, "page_rank": 1, "quoted_at": None},
        )
        self.assertIsNone(self.aside("session")["rank"])

    def test_the_targets_own_document_and_its_copies_are_never_set_aside(self):
        self.assertEqual(self.aside("other", "session", target="session")["rank"], 1)
        copied = self.aside("other", "session", also=("session",))
        self.assertEqual(copied["rank"], 1)

    def test_the_report_gives_both_scores(self):
        def answer(rank, aside, quoted_at):
            moved = {"rank": aside, "page_rank": aside, "quoted_at": quoted_at}
            return {"modes": {"on": {"rank": rank, "ms": 1, "aside": moved}}}

        record = {
            "depth": 20,
            "results": [answer(2, 1, 1), answer(1, 1, None)],
            "quoting": quoting(self.get, self.QUERIES),
        }
        lines = quoting_table(record, ["on", "off"])
        self.assertIn("the 1 documents set aside", lines[1])
        self.assertIn("1 in codex", lines[1])
        self.assertEqual(lines[-1], "| on | 2 | 100% | 100% | 100% | 1.00 | 1 |")
        self.assertEqual(quoting_table({"results": []}, ["on"]), [])


class FirstPages(unittest.TestCase):
    """The search answers a sort it does not know in its default order, so
    its time and its order say nothing about the one asked for."""

    def run_over(self, answers, orderings):
        class Server:
            def get(self, path):
                asked = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(path).query))
                return answers(asked["sort"], int(asked["offset"]))

            def close(self):
                pass

            def sql_work(self, _start, _end):
                return []

            def watch_memory(self):
                return MemoryWatch(lambda: {"rss": 5_000_000}, 60)

        with tempfile.TemporaryDirectory() as tmp:
            evals, out = Path(tmp) / "evals.json", Path(tmp) / "out.json"
            evals.write_text(json.dumps({"orderings": orderings}))
            args = argparse.Namespace(
                root=tmp,
                evals=evals,
                out=out,
                http=None,
                budget_ms=60_000,
                applet="",
            )
            printed, code = io.StringIO(), 0
            with (
                unittest.mock.patch.object(search_eval, "connect", lambda *_: Server()),
                # It asks git, and a test's sandbox is no checkout.
                unittest.mock.patch.object(
                    search_eval, "provenance", lambda *_: {"load": [0.0]}
                ),
                contextlib.redirect_stdout(printed),
                contextlib.redirect_stderr(io.StringIO()),
            ):
                try:
                    search_eval.first_pages(args)
                except SystemExit as e:
                    code = e.code
            record: dict[str, Any] = json.loads(out.read_text())
        return code, record["first_pages"], printed.getvalue()

    @staticmethod
    def page(offset, **more):
        rows = [{"uuid": f"n{offset + i}", "size_bytes": 9 - i} for i in range(2)]
        return {"rows": rows, "total": 4, **more}

    def test_a_sort_the_search_does_not_know_is_a_failure_with_no_time(self):
        why = 'unknown sort "mass:desc"; showing the default order'

        def answers(sort, offset):
            return self.page(offset, errors=[why] if sort == "mass:desc" else [])

        good = {"q": "kind:Photo", "sort": "size_bytes:desc"}
        code, _, _ = self.run_over(answers, [good])
        self.assertEqual(code, 0)
        code, found, printed = self.run_over(
            answers, [{"q": "kind:Photo", "sort": "mass:desc"}, good]
        )
        self.assertEqual(code, 1)
        self.assertEqual(found[0]["unasked"], [why])
        self.assertNotIn("first_ms", found[0])
        self.assertIn(f"| - | - | - | - | **not tested**: {why} |", printed)
        self.assertIn("**1 of them were not tested: mend the eval set**", printed)
        self.assertIn("first_ms", found[1])
        self.assertIn("the applet's memory (resident): 5 MB at most", printed)

    def test_a_next_page_with_an_error_is_a_failure(self):
        def answers(_sort, offset):
            if offset:
                return {**self.page(offset), "errors": ["the index moved"]}
            return self.page(0, next_offset=2)

        ordering = {"q": "kind:Photo", "sort": "kind:asc"}
        code, found, _ = self.run_over(answers, [ordering])
        self.assertEqual((code, found[0]["problems"]), (1, ["the index moved"]))


class Memory(unittest.TestCase):
    def test_a_process_that_takes_memory_is_seen_to(self):
        """Read from the system for a process of our own, so a wrong offset
        into macOS's answer shows."""
        script = "import sys; sys.stdin.readline(); b = b'x' * 200_000_000; print('held', flush=True); sys.stdin.readline()"
        with subprocess.Popen(
            [sys.executable, "-c", script],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        ) as p:
            assert p.stdin is not None and p.stdout is not None
            before = memory_of(p.pid)
            p.stdin.write("\n")
            p.stdin.flush()
            self.assertEqual(p.stdout.readline(), "held\n")
            after = memory_of(p.pid)
            p.stdin.write("\n")
        self.assertIn("rss", before)
        for measure, held in before.items():
            if measure == "rss" and "footprint" in before:
                continue  # A Mac short of RAM compresses pages out of this one.
            grew = after[measure] - held
            self.assertTrue(190_000_000 < grew < 260_000_000, f"{measure}: {grew}")

    def test_the_most_held_is_kept_for_the_run_and_for_each_query(self):
        watch = MemoryWatch(dict, 60)
        watch.stop()
        watch.samples = [
            (1, {"rss": 10, "footprint": 10}),
            (2, {"rss": 90, "footprint": 40}),
            (3, {"rss": 20, "footprint": 70}),
            (9, {"rss": 30, "footprint": 30}),
        ]
        self.assertEqual(watch.peak(), {"rss": 90, "footprint": 70})
        self.assertEqual(watch.peak(3, 9), {"rss": 30, "footprint": 70})
        self.assertEqual(watch.peak(4, 5), {})
        told = watch.summary(warm_at=2.5)
        self.assertEqual(told["started"]["footprint"], 10)
        self.assertEqual(told["warm"]["footprint"], 40)
        self.assertEqual(told["ended"]["footprint"], 30)

    def test_the_report_names_the_query_that_took_most(self):
        held = {"rss": 1_000_000, "footprint": 3_000_000}
        less = {"rss": 1_000_000, "footprint": 2_000_000}
        record = {
            "memory": {"started": less, "warm": less, "ended": less, "peak": held},
            "results": [
                {"id": "A", "q": "tea", "memory": less},
                {"id": "B", "q": "earl grey", "memory": held},
                {"id": "C", "q": "hot", "memory": {}},
            ],
        }
        lines = memory_lines(record)
        self.assertIn("(footprint): 3 MB at most, 2 MB started", lines[1])
        self.assertEqual(lines[2], "most during B: earl grey")
        self.assertEqual(memory_lines({"results": []}), [])

    def test_the_servers_own_reading_is_the_search_applets(self):
        metrics = (
            "# TYPE datalib_applet_rss_bytes gauge\n"
            'datalib_applet_rss_bytes{applet="contacts"} 7\n'
            'datalib_applet_rss_bytes{applet="unified_grid_and_search_index"} 700\n'
            'datalib_applet_rss_peak_bytes{applet="unified_grid_and_search_index"} 900\n'
        )
        self.assertEqual(applet_memory(metrics), {"rss": 700})
        self.assertEqual(applet_memory(""), {})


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

    def test_a_querys_work_is_the_same_kept_as_whole(self):
        whole = {"id": "A", "q": "x", "sql_work": {"a": LOOKUP, "b": LOOKUP}}
        self.assertEqual(work_of(whole), {"vm_steps": 600, "rows_scanned": 80})
        with tempfile.TemporaryDirectory() as tmp:
            made = {"commit": "c" * 40, "load": [1.0]}
            run = {"at": "2026-12-27T17:00:00+0000", "provenance": made}
            results = Path(tmp) / "run.json"
            results.write_text(json.dumps({**run, "results": [{**whole, "modes": {}}]}))
            args = argparse.Namespace(
                results=str(results), note="n", commit=None, history=tmp + "/kept"
            )
            printed = io.StringIO()
            with contextlib.redirect_stdout(printed):
                search_eval.keep(args)
                kept = load(printed.getvalue().strip())
                search_eval.history(args)
        self.assertEqual(work_of(kept["results"][0]), work_of(whole))
        header, _, row = printed.getvalue().splitlines()[1:]
        self.assertEqual(header.count("|"), row.count("|"))
        self.assertIn("| 0.00M |", row)

    def test_a_run_that_measured_no_work_reports_none(self):
        for unmeasured in ({"sql_work": {}}, {"work": None}, {}):
            self.assertIsNone(work_of(unmeasured))
            self.assertEqual(work_table([unmeasured]), [])
            self.assertEqual(
                work_moved([(unmeasured, {"sql_work": {"a": LOOKUP}})]), []
            )

    def test_the_work_table_and_what_moved_most(self):
        def took(name, steps):
            work = {"vm_steps": steps, "rows_scanned": 1_000_000}
            return {"id": name, "q": f"{name} | q", "work": work}

        before = [took("A", 5_000_000), took("B", 90_000_000), took("C", 7_000_000)]
        after = [took("A", 6_000_000), took("B", 10_000_000), took("C", 7_000_000)]
        self.assertIn(
            "| SQL steps | 3 | 7.00M | 90.00M | 90.00M | 102.00M |", work_table(before)
        )
        moved = work_moved(list(zip(before, after, strict=True)))[5:]
        self.assertEqual(
            moved,
            [
                "| all |  | 102.00M → 23.00M | 3.00M → 3.00M |",
                "| B | B \\| q | 90.00M → 10.00M | 1.00M → 1.00M |",
                "| A | A \\| q | 5.00M → 6.00M | 1.00M → 1.00M |",
            ],
        )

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

    def test_an_exact_passage_is_found_only_by_words_from_near_it(self):
        near = self.land(self.REGION[:60])
        far = self.land(filler(0, 20))
        self.assertTrue(far["section"], "it is the right message, elsewhere in it")
        self.assertTrue(finds(near, exact=True))
        self.assertFalse(finds(far, exact=True))
        self.assertTrue(finds(far), "a passage alone does not move the rank")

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
