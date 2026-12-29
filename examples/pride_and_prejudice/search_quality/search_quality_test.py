"""The search box finds most of what questions.toml asks for: a change that
makes it find much less fails here. The bars sit below what it scored when
they were set, since a machine without a GPU ranks a few by meaning
otherwise; `:measure` prints the scores themselves.

    search_quality_test.py <library.zip> <bin dir>
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

import search_eval
from eval_set import eval_set
from measure import unpack

LIBRARY: Path
BIN_DIR: Path

DEPTH = 10

# The share of each style's questions whose answer has to be in the first
# ten. When these were set it was 96%, 82% and 100%.
FOUND_IN_TEN = {"words": 0.92, "paraphrase": 0.72, "keys": 0.9}


class SearchQualityTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.tmp.cleanup)
        root = unpack(LIBRARY, Path(cls.tmp.name))
        evals = eval_set(root)
        applet = search_eval.Applet(str(BIN_DIR / "datalib-applet"), root, evals["tz"])
        cls.addClassCleanup(applet.close)
        pages = search_eval.Pages(applet.get)
        cls.misplaced = search_eval.missing(evals["targets"], applet.get, pages)
        cls.results = []
        for target in evals["targets"]:
            for query in target["queries"]:
                answer = search_eval.search(applet.get, query["q"], "on", DEPTH)
                answer |= search_eval.place(target, answer.get("rows", []), pages)
                cls.results.append(
                    {"id": target["id"], **query, "modes": {"on": answer}}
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

    def test_the_search_finds_most_of_them(self) -> None:
        for style, bar in FOUND_IN_TEN.items():
            asked = [r for r in self.results if r["style"] == style]
            missed = [r["q"] for r in asked if r["modes"]["on"]["rank"] is None]
            with self.subTest(style):
                self.assertTrue(asked)
                self.assertGreaterEqual(
                    1 - len(missed) / len(asked), bar, f"it missed {missed}"
                )


if __name__ == "__main__":
    LIBRARY = Path(sys.argv[1]).resolve()
    BIN_DIR = Path(sys.argv[2]).resolve()
    del sys.argv[1:3]
    unittest.main()
