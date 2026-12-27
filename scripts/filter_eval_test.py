"""What `filter_eval.py` stands on: an oracle that reads a filter wrongly
calls a right search wrong, or a wrong one right, and a check that cannot
fail passes a search that lost rows. The library is made up, and the search
asked is one the test can break."""

import datetime
import itertools
import json
import random
import sqlite3
import tempfile
import unittest
import urllib.parse
import zoneinfo
from collections.abc import Callable
from pathlib import Path
from typing import Any, ClassVar

from filter_eval import (
    GRID_INDEX,
    Asker,
    Box,
    Checker,
    Drawer,
    Facts,
    Oracle,
    Term,
    View,
    bound,
    climb,
    dialled_at_home,
    finds_words,
    grow,
    parse,
    slow_orders,
    spelled,
    window_parts,
    words_of,
)

PARIS = zoneinfo.ZoneInfo("Europe/Paris")

# uuid, kind, parent, document, touched, author handle, author, name, search key
NODES = [
    ("fleet", "Workspace", None, None, None, None, None, "Starfleet", "org"),
    ("bridge", "Channel", "fleet", None, None, None, None, "bridge", "channel"),
    ("holodeck", "Channel", "fleet", None, None, None, None, "holodeck", "channel"),
    ("urgent", "Label", "fleet", None, None, None, None, "urgent", None),
    ("borg", "Label", "urgent", None, None, None, None, "borg", None),
    (
        "log",
        "Chat",
        "bridge",
        "log",
        "2369-05-03T10:00:00.000000Z",
        None,
        None,
        "Log",
        None,
    ),
    (
        "log-1",
        "Message",
        "log",
        "log",
        "2369-05-01T22:00:00.000000Z",
        "email:picard@e",
        "Picard",
        None,
        None,
    ),
    (
        "log-2",
        "Message",
        "log",
        "log",
        "2369-05-02T10:00:00.000000Z",
        "email:riker@e",
        "Riker",
        None,
        None,
    ),
    (
        "log-3",
        "Message",
        "log",
        "log",
        "2369-05-03T10:00:00.000000Z",
        "email:picard@e",
        "Picard",
        None,
        None,
    ),
    (
        "poker",
        "Chat",
        "holodeck",
        "poker",
        "2369-06-01T10:00:00.000000Z",
        None,
        None,
        "Poker",
        None,
    ),
    (
        "poker-1",
        "Message",
        "poker",
        "poker",
        "2369-06-01T10:00:00.000000Z",
        "email:riker@e",
        "Riker",
        None,
        None,
    ),
    (
        "risa",
        "Photo",
        "holodeck",
        "risa",
        "2369-07-01T10:00:00.000000Z",
        None,
        None,
        "Risa",
        None,
    ),
    (
        "vulcan",
        "Photo",
        "holodeck",
        "vulcan",
        "2369-08-01T10:00:00.000000Z",
        None,
        None,
        "Vulcan",
        None,
    ),
]
FILED = [("poker", "borg"), ("risa", "urgent")]
PEOPLE = {"log-2": [{"role": "to", "handle": "email:picard@e", "name": "Jean-Luc"}]}
TAKEN_AT = {"risa": (48.0, 2.0), "vulcan": (48.0, 2.9)}


def library(root: Path) -> None:
    (root / GRID_INDEX).parent.mkdir(parents=True)
    (root / "config.toml").write_text("")
    db = sqlite3.connect(root / GRID_INDEX)
    db.executescript(
        "CREATE TABLE datalib_nodes (uuid, kind, source_id, parent_uuid, document_uuid, "
        "place_uuid, is_document, touched_at_utc, author, author_handle, name, search_key, "
        "supplied_terms, people, is_place, h3, created_at_utc, size_bytes);"
        "CREATE TABLE node_filings (node_uuid, under_uuid);"
        "CREATE TABLE contact_records (contact_json, source_id, record_id);"
        "CREATE TABLE source_photos (document_uuid, photo_json);"
        "CREATE TABLE track_cells (document_uuid);"
    )
    for uuid, kind, parent, doc, touched, handle, author, name, key in NODES:
        people = json.dumps(PEOPLE[uuid]) if uuid in PEOPLE else None
        db.execute(
            f"INSERT INTO datalib_nodes VALUES ({', '.join('?' * 18)})",
            (
                *(uuid, kind, "slack", parent, doc, None, doc == uuid, touched),
                *(author, handle, name, key, None, people, int(key is not None), None),
                *(touched, None),
            ),
        )
    db.executemany("INSERT INTO node_filings VALUES (?, ?)", FILED)
    for uuid, (lat, lng) in TAKEN_AT.items():
        geo = json.dumps({"geo": {"latitude": lat, "longitude": lng}})
        db.execute("INSERT INTO source_photos VALUES (?, ?)", (uuid, geo))
    db.commit()
    db.close()


class FakeSearch:
    """Answers as the applet does, from the oracle, but for what a test
    makes it get wrong: `loses` is asked of each query and row."""

    def __init__(self, oracle: Oracle, loses=lambda q, uuid: False):
        self.oracle, self.loses = oracle, loses
        self.sorts: Callable[[str, View], list[str]] = lambda sort, view: view.in_order(
            sort, view.rows
        )

    def get(self, path: str):
        asked = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(path).query))
        q, f = asked["q"].removesuffix(" semantic:off"), self.oracle.facts
        terms = parse(q)
        rows = self.oracle.found if finds_words(terms) else self.oracle.rows
        kept = [f.uuid[i] for i in rows(terms)]
        kept = [u for u in kept if not self.loses(q, u)]
        kept.sort(key=lambda u: (f.touched[f.id[u]] or "", u), reverse=True)
        if sort := asked.get("sort"):
            kept = self.sorts(sort, View(Asker(self.get, 0), self.oracle, q))
        if path.startswith("/search/groups"):
            column = f.kind if asked["by"] == "kind" else f.source
            values = [column[f.id[u]] for u in kept]
            groups = [{"values": [v], "count": values.count(v)} for v in set(values)]
            return {"groups": groups}
        at, limit = int(asked.get("offset", 0)), int(asked["limit"])
        more = at + limit < len(kept)
        return {
            "total": len(kept),
            "rows": [{"uuid": u} for u in kept[at : at + limit]],
            "next_offset": at + limit if more else None,
            "among": [u for u in json.loads(asked.get("among", "[]")) if u in kept],
        }


class WithALibrary(unittest.TestCase):
    def setUp(self):
        made = tempfile.TemporaryDirectory()
        self.addCleanup(made.cleanup)
        self.root = Path(made.name)
        library(self.root)
        self.facts = Facts(self.root)
        self.oracle = Oracle(self.root, self.root, PARIS, self.facts)
        self.addCleanup(self.oracle.grid.close)

    def say(self, document: str, title: str, **messages: str) -> None:
        i = self.facts.id
        self.oracle.drawn[i[document]] = [
            (i[document], words_of(title)),
            *((i[m.replace("_", "-")], words_of(text)) for m, text in messages.items()),
        ]

    def kept(self, query: str) -> set[str]:
        return {self.facts.uuid[i] for i in self.oracle.rows(parse(query))}

    def checker(self, loses=lambda q, uuid: False, max_list=100) -> Checker:
        asker = Asker(FakeSearch(self.oracle, loses).get, max_list)
        return Checker(asker, self.oracle, seed=1)


class TheOracle(WithALibrary):
    def test_a_message_quoting_index_text_keeps_all_its_words(self):
        """A session that ran `index-text` holds its output, headers and
        all: what follows a quoted header is still that message's."""
        said = (
            "Riker ran it:\n=== slack poker Poker\n--- -\nphaser\n--- log-2\ntribble\n"
        )
        doc = {
            "source_id": "slack",
            "document_uuid": "log",
            "title": "Log",
            "context": "Starfleet",
            "sections": [
                {"uuid": None, "text": "bridge crew"},
                {"uuid": "log-1", "text": said},
                {"uuid": "log-2", "text": "Make it so."},
            ],
        }
        step = self.root / "datalib-step"
        step.write_text(f"#!/bin/sh\ncat <<'END'\n{json.dumps(doc)}\nEND\n")
        step.chmod(0o755)
        self.oracle.index_text("slack", "log")
        i = self.facts.id
        rows = {i[u] for u in ("log", "log-1", "log-2", "log-3")}
        for word, on in (
            ("phaser", "log-1"),
            ("tribble", "log-1"),
            ("poker", "log-1"),
            ("make", "log-2"),
        ):
            self.assertEqual(self.oracle.holding(word, rows), {i["log"], i[on]}, word)
            pieces = [
                r for r, said in self.oracle.drawn[i["log"]] if f" {word} " in said
            ]
            self.assertEqual(pieces, [i[on]], word)
        self.assertEqual(self.oracle.context[i["log"]], words_of("Starfleet"))
        self.assertNotIn(i["poker"], self.oracle.drawn)

    def test_under_goes_down_the_tree_and_into_what_is_filed_there(self):
        self.assertEqual(self.kept("under:borg"), {"borg", "poker", "poker-1"})
        self.assertEqual(
            self.kept("under:urgent"), {"urgent", "borg", "poker", "poker-1", "risa"}
        )
        self.assertEqual(self.kept("at:urgent"), {"risa"})
        self.assertNotIn("poker-1", self.kept("under:fleet -under:borg"))

    def test_a_day_begins_at_its_own_midnight_and_holds_it(self):
        self.assertEqual(bound("2369-05-02", PARIS), "2369-05-01T22:00:00.000000Z")
        self.assertEqual(
            self.kept("after:2369-05-02 before:2369-05-03"), {"log-1", "log-2"}
        )
        self.assertEqual(
            self.kept("after:2369-06 before:2369-07 -is:document"), {"poker-1"}
        )

    def test_a_person_is_found_by_the_part_they_played(self):
        self.assertEqual(self.kept("from:email:picard@e"), {"log-1", "log-3"})
        self.assertEqual(self.kept("to:picard@e"), {"log-2"})
        self.assertEqual(self.kept("with:email:picard@e"), {"log-1", "log-2", "log-3"})
        self.assertEqual(self.kept('with:"Jean-Luc"'), {"log-1", "log-2", "log-3"})

    def test_a_row_with_a_handle_alone_shows_the_name_on_its_sources_card(self):
        self.facts.cards["discord:1702"] = [
            ("mail", 1, "William Riker"),
            ("slack", 9, "Number One"),
            ("slack", 7, "Will"),
        ]
        self.assertEqual(self.facts.on_card("slack", "discord:1702"), "Will")
        self.assertEqual(self.facts.on_card("notion", "discord:1702"), "William Riker")
        self.assertIsNone(self.facts.on_card("slack", "discord:1701"))

    def test_a_number_is_found_on_a_card_that_leaves_out_its_country_code(self):
        self.assertEqual(
            dialled_at_home("tel:+12025550153"), {"12025550153", "2025550153"}
        )
        self.facts.say(self.facts.id["risa"], "about", "2025550153")
        self.assertEqual(self.kept("with:tel:+12025550153"), {"risa"})
        self.assertEqual(self.kept("with:tel:+12025550154"), set())

    def test_a_box_holds_its_photos_and_is_unsure_of_its_rim(self):
        box = "bbox:1.5,47.5,2.5,48.5"
        self.assertEqual(self.kept(box), {"risa"})
        either = self.oracle.either_way(parse(box))
        self.assertEqual({self.facts.uuid[i] for i in either}, {"vulcan"})

    def test_it_is_unsure_of_a_track_by_a_place_or_an_end(self):
        track = self.facts.id["risa"]
        self.facts.tracks = {track}
        unsure = ["before:2364-01-01", "-after:2364-01-01", "bbox:10,10,11,11"]
        for query in [*unsure, "after:2364-01-01", "is:document"]:
            either = self.oracle.either_way(parse(query))
            self.assertEqual(track in either, query in unsure, query)

    def test_a_key_it_does_not_know_stops_the_run(self):
        with self.assertRaises(SystemExit):
            self.oracle.rows(parse("rating:5"))
        with self.assertRaises(SystemExit):
            parse("3f225d008b37e7f0ecb2e83a90d7a8d8")

    def found(self, query: str) -> set[str]:
        return {self.facts.uuid[i] for i in self.oracle.found(parse(query))}

    def test_words_are_said_in_one_message_or_by_the_title(self):
        self.say("log", "Away team", log_1="Warp core", log_2="Core breach!")
        self.say("poker", "Poker", poker_1="Deal me in")
        self.oracle.drawn |= {self.facts.id[p]: [] for p in ("risa", "vulcan")}
        self.oracle.talks = {self.facts.id["log"], self.facts.id["poker"]}
        self.assertEqual(self.found("core WARP"), {"log"})
        self.assertEqual(self.found("warp breach"), set(), "in two messages")
        self.assertEqual(self.found("from:email:riker@e warp"), set())
        self.assertEqual(self.found("from:email:riker@e breach"), {"log"})
        # Its name is said for whatever is kept of it.
        self.assertEqual(self.found("away team"), {"log"})
        self.assertEqual(self.found("-from:email:picard@e away team"), {"log"})
        self.assertEqual(self.found("from:email:riker@e away team"), {"log"})
        self.oracle.talks = set()
        self.assertEqual(self.found("warp breach"), {"log"}, "a page says both")

    def test_a_phrase_of_the_title_is_said_for_the_rows_kept(self):
        self.say("log", "Away team", log_1="Warp core", log_2="Core breach!")
        self.say("poker", "Poker", poker_1="Deal me in")
        self.oracle.drawn |= {self.facts.id[p]: [] for p in ("risa", "vulcan")}
        self.assertEqual(self.kept('"away team"'), {"log"}, "its own row says it")
        riker = "from:email:riker@e"
        self.assertEqual(self.kept(f'{riker} "away team"'), {"log-2"})
        self.assertEqual(self.kept(f'{riker} "away team" breach'), {"log-2"})
        self.assertEqual(self.kept(f'{riker} "away team" "warp core"'), set())
        self.assertEqual(self.kept(f'{riker} -"away team"'), {"poker-1"})

    def test_a_search_with_words_tests_a_row_by_what_its_document_hands_it(self):
        f, i = self.facts, self.facts.id
        f.say(i["log"], "from", "email:picard@e")
        f.say(i["log"], "participant", "email:troi@e")
        f.touched[i["log-2"]] = None
        for said in f.said.values():
            for rows in said.values():
                rows[:] = [r for r in rows if r != i["log-2"]]
        page = {"log", "log-1", "log-2", "log-3"}
        for query, own in [
            ("from:email:picard@e", page - {"log-2"}),
            ("with:email:troi@e", {"log"}),
            ("after:2369-05-03 before:2369-05-04", {"log", "log-3"}),
        ]:
            self.assertEqual(self.kept(query), own, query)
            handed = self.oracle.rows(parse(query), handed=True)
            want = page if query.startswith("with:") else own | {"log-2"}
            self.assertEqual({f.uuid[r] for r in handed}, want, query)

    def test_an_address_typed_bare_is_who_a_row_names(self):
        self.assertEqual(self.kept("riker@e"), {"log-2", "poker-1"})
        self.assertEqual(
            self.kept("-is:document -riker@e under:log"), {"log-1", "log-3"}
        )


class TheChecks(WithALibrary):
    LADDER: ClassVar[dict[str, Any]] = {
        "id": "L",
        "family": "test",
        "steps": ["after:2369-05-01 before:2369-05-05", "from:email:picard@e"],
    }
    TREE: ClassVar[dict[str, Any]] = {
        "id": "T",
        "family": "test",
        "filters": ["under:bridge", "-is:document", "before:2370"],
    }

    def wrong(self, out) -> list[str]:
        return [w for x in [*out["queries"], *out["splits"]] for w in x["wrong"]]

    def test_a_page_out_of_order_is_wrong(self):
        search = FakeSearch(self.oracle)
        view = View(Asker(search.get, 0), self.oracle, "after:2369")
        self.assertEqual(view.sorted_by("author_ref:asc")["wrong"], [])
        # Those with no author belong last, whichever way the column runs.
        authors = {r["uuid"]: r["author"] for r in view.rows}
        self.assertEqual(
            [authors[u] for u in view.in_order("author_ref:desc", view.rows)],
            ["Riker"] * 2 + ["Picard"] * 2 + [None] * 4,
        )
        search.sorts = lambda sort, v: v.in_order(sort, v.rows)[::-1]
        self.assertIn(
            "wrong from its row 1", view.sorted_by("author_ref:asc")["wrong"][0]
        )

    def test_a_search_the_app_would_give_up_on_is_wrong_and_the_rest_go_on(self):
        def stuck(q, _uuid):
            if "from:" in q:
                raise TimeoutError
            return False

        first, *rest = climb(self.checker(stuck), self.LADDER)["queries"]
        self.assertEqual(first["wrong"], [])
        late = [q for q in rest if "from:" in q["q"]]
        self.assertTrue(late)
        for q in late:
            self.assertIn("no answer in 30 s", q["wrong"][0])

    def test_a_right_search_passes_listed_or_sampled(self):
        for most in (100, 0):
            self.assertEqual(
                self.wrong(climb(self.checker(max_list=most), self.LADDER)), []
            )
            self.assertEqual(
                self.wrong(grow(self.checker(max_list=most), self.TREE)), []
            )

    def test_a_row_lost_is_missing_listed_or_sampled(self):
        for most in (100, 0):
            checker = self.checker(lambda _, u: u == "log-1", most)
            found = " ".join(self.wrong(climb(checker, self.LADDER)))
            self.assertIn("1 missing: 1 Message of slack", found)

    def test_a_document_the_words_find_is_missing_listed_or_sampled(self):
        self.say("log", "Away team", log_1="Warp core")
        self.say("poker", "Poker", poker_1="Warp in")
        self.oracle.drawn |= {self.facts.id[p]: [] for p in ("risa", "vulcan")}
        self.oracle.talks = {self.facts.id["log"], self.facts.id["poker"]}
        for most in (100, 0):
            self.assertEqual(
                self.checker(max_list=most).check(parse("warp"))["wrong"], []
            )
            short = self.checker(lambda _, u: u == "poker", most)
            wrong = " ".join(short.check(parse("warp"))["wrong"])
            self.assertIn("total 1, expected 2 documents", wrong)
            self.assertIn("1 missing", wrong)

    def test_a_split_that_loses_a_row_needs_no_oracle(self):
        checker = self.checker(lambda q, u: "-from" in q and u == "log-2")
        split = climb(checker, self.LADDER)["splits"][-1]
        self.assertEqual(split["wrong"], ["1 in no piece: 1 Message of slack"])

    def test_one_order_of_the_same_filters_that_answers_otherwise_is_wrong(self):
        odd = "-is:document under:bridge"
        out = grow(self.checker(lambda q, u: q == odd and u == "log-3"), self.TREE)
        self.assertEqual({q["q"] for q in out["queries"] if q["wrong"]}, {odd})
        self.assertEqual([len(orders) for orders in out["sets"]], [1, 1, 1, 2, 2, 2, 6])

    def test_an_order_is_slow_beside_the_others_of_its_set(self):
        out = {
            "queries": [
                {"q": "a b", "ms": 100},
                {"q": "b a", "ms": 900},
                {"q": "a", "ms": 5000},
            ],
            "sets": [["a"], ["a b", "b a"]],
        }
        self.assertEqual(slow_orders(out), [(100, 900, "b a")])

    def test_a_ladder_drawn_from_the_library_keeps_something_at_first(self):
        drawer = object.__new__(Drawer)
        drawer.oracle, drawer.facts = self.oracle, self.facts
        drawer.random = random.Random(3)
        box = drawer.box(set(self.facts.located))
        self.assertEqual(box.key, "bbox")
        self.assertTrue(self.oracle.rows([box]))


class TheQueryLanguage(unittest.TestCase):
    def test_a_query_reads_back_as_it_was_written(self):
        for query in [
            '-kind:"Tool Result"',
            'from:"Jean-Luc" -"tea earl"',
            "under:borg",
        ]:
            self.assertEqual(" ".join(map(spelled, parse(query))), query)
        self.assertEqual(parse("+tea"), [Term("text", "tea", False, True)])

    def test_words_are_matched_whole_and_without_accents(self):
        self.assertIn(words_of("café, EARL"), words_of("Un Café: earl-grey"))
        self.assertNotIn(words_of("ear"), words_of("earl"))

    def test_a_window_is_cut_in_four_that_meet(self):
        parts = window_parts(parse("after:2369-05-01 before:2369-06-01")) or []
        ends = [(p[0].value, p[1].value) for p in parts]
        self.assertEqual((ends[0][0], ends[-1][1]), ("2369-05-01", "2369-06-01"))
        self.assertTrue(all(a[1] == b[0] for a, b in itertools.pairwise(ends)))
        self.assertIsNone(window_parts(parse("after:2369-05-01")))

    def test_a_box_across_the_antimeridian_holds_both_sides(self):
        box = Box.read("170,-10,-170,10")
        self.assertEqual(box.km_outside(0, 179), 0)
        self.assertEqual(box.km_outside(0, -175), 0)
        self.assertGreater(box.km_outside(0, 160), 1000)

    def test_a_year_and_a_month_begin_at_their_first_day(self):
        self.assertEqual(bound("2369", datetime.UTC), "2369-01-01T00:00:00.000000Z")
        self.assertEqual(bound("2369/05", datetime.UTC), "2369-05-01T00:00:00.000000Z")


if __name__ == "__main__":
    unittest.main()
