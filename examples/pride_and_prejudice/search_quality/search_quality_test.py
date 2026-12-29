"""The search box finds most of what questions.toml asks for, near the top,
without much more work in the database than it takes today: a change that
makes it much worse at either fails here. `:measure` prints the scores and
the work themselves.

    search_quality_test.py <library.zip> <bin dir>
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path
from typing import Any

import search_eval
from eval_set import eval_set
from measure import unpack

LIBRARY: Path
BIN_DIR: Path

DEPTH = 10

# The share of each style's questions whose answer has to be in the first 1, 3
# and 10. They sit below the scores of the day they were set, in the comments,
# since a machine without a GPU ranks a few by meaning otherwise.
FOUND_WITHIN = {
    "words": {1: 0.78, 3: 0.93, 10: 0.96},  # 86%, 100%, 100%
    "paraphrase": {1: 0.18, 3: 0.44, 10: 0.72},  # 27%, 54%, 82%
    "keys": {1: 0.71, 3: 0.82, 10: 0.9},  # 82%, 93%, 100%
}

# The most work the database may do for a question on average, and for any one:
# 5% and 25% over what it did here when these were set (`:measure` counts more,
# since it asks for more results). Counts, since a busy machine changes how
# long a search takes and hardly changes these. The room is small because the
# library is: one statement that stopped using its index, and read every row
# for each search, added 9% to the average.
MOST_WORK = {
    "vm_steps": {"average": 39_700, "one": 138_000},
    "rows_scanned": {"average": 5_080, "one": 16_500},
}


class SearchQualityTest(unittest.TestCase):
    root: Path

    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        root = cls.root = unpack(LIBRARY, Path(cls.tmp.name))
        evals = eval_set(root)
        applet = search_eval.Applet(str(BIN_DIR / "datalib-applet"), root, evals["tz"])
        cls.addClassCleanup(applet.close)
        pages = search_eval.Pages(applet.get)
        cls.misplaced = search_eval.missing(evals["targets"], applet.get, pages)
        # The first search also loads the model and the vectors.
        search_eval.search(applet.get, "warm up", "on", 1)
        cls.results = []
        for target in evals["targets"]:
            for query in target["queries"]:
                before = len(applet.worked)
                answer = search_eval.search(applet.get, query["q"], "on", DEPTH)
                worked: dict[str, dict[str, Any]] = {}
                for one in applet.worked[before:]:
                    search_eval.add_work(worked, one["statements"])
                answer |= search_eval.place(target, answer.get("rows", []), pages)
                cls.results.append(
                    {
                        "id": target["id"],
                        **query,
                        "modes": {"on": answer},
                        "sql_work": worked,
                    }
                )

    def test_every_answer_is_where_the_set_says(self) -> None:
        self.assertEqual(self.misplaced, [])

    def test_no_question_is_refused(self) -> None:
        refused = [
            (r["q"], error)
            for r in self.results
            if (error := r["modes"]["on"].get("error"))
        ]
        self.assertEqual(refused, [])

    def test_the_search_finds_most_of_them_near_the_top(self) -> None:
        for style, bars in FOUND_WITHIN.items():
            asked = [r for r in self.results if r["style"] == style]
            self.assertTrue(asked, style)
            for within, bar in bars.items():
                missed = [
                    r["q"]
                    for r in asked
                    if (rank := r["modes"]["on"]["rank"]) is None or rank > within
                ]
                found = 1 - len(missed) / len(asked)
                with self.subTest(style=style, within=within):
                    self.assertGreaterEqual(found, bar, f"it missed {missed}")

    def test_the_searches_take_no_more_work_than_they_did(self) -> None:
        uncounted = [r["q"] for r in self.results if not r["sql_work"]]
        self.assertEqual(uncounted, [])
        for count, most in MOST_WORK.items():
            took = {
                r["q"]: sum(work[count] for work in r["sql_work"].values())
                for r in self.results
            }
            with self.subTest(count=count, of="average"):
                by_statement: Counter[str] = Counter()
                for r in self.results:
                    for name, work in r["sql_work"].items():
                        by_statement[name] += work[count]
                self.assertLessEqual(
                    sum(took.values()) / len(took),
                    most["average"],
                    f"over all of them, most of it in {by_statement.most_common(5)}",
                )
            with self.subTest(count=count, of="one"):
                costliest = max(took, key=took.__getitem__)
                self.assertLessEqual(took[costliest], most["one"], costliest)

    def test_a_word_already_searched_for_is_not_counted_again(self) -> None:
        """A search weighs a word by how many pieces hold it, which takes
        reading its whole list. Each search counted its words again, and
        read their lists once more to see which pages said one themselves."""
        applet = search_eval.Applet(str(BIN_DIR / "datalib-applet"), self.root)
        self.addCleanup(applet.close)

        def rows_read(words: str) -> tuple[int, int]:
            """In the words' lists: by every statement, and to count."""
            before = len(applet.worked)
            answer = search_eval.search(applet.get, words, "off", DEPTH)
            self.assertTrue(answer["rows"], words)
            read: Counter[str] = Counter()
            for one in applet.worked[before:]:
                for name, work in one["statements"].items():
                    for loop, rows in work.get("loops", {}).items():
                        if "search_fts VIRTUAL TABLE" in loop:
                            read[name] += rows
            return read.total(), sum(n for s, n in read.items() if ".count_" in s)

        first, counted = rows_read("the inn at Lambton and the road to it")
        self.assertGreater(counted, 0)
        # In another order it is another search, and as a phrase is nowhere.
        again, counted = rows_read("to the road and it the inn at Lambton")
        self.assertEqual(counted, 0)
        self.assertLess(again, first / 2)


if __name__ == "__main__":
    LIBRARY = Path(sys.argv[1]).resolve()
    BIN_DIR = Path(sys.argv[2]).resolve()
    del sys.argv[1:3]
    unittest.main()
