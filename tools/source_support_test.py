"""Checks docs/dev/audits/source_support/source_support.json's shape, so a hand edit cannot leave its viewer reading a value it does not know."""

import json
import math
import pathlib
import unittest
from typing import Any

AUDIT = pathlib.Path("docs/dev/audits/source_support/source_support.json")
LATCHKEY_HOLDS = {"built_in", "plugin", "registered"}
DATALIB_READS = {"supported", "partial"}


def load() -> dict[str, Any]:
    with open(AUDIT, encoding="utf-8") as fh:
        return json.load(fh)


def mechanisms(doc: dict[str, Any]) -> list[tuple[str, str, dict[str, Any]]]:
    return [
        (c["company"], p["product"], m)
        for c in doc["companies"]
        for p in c["products"]
        for m in p["mechanisms"]
    ]


class SourceSupportTest(unittest.TestCase):
    def setUp(self) -> None:
        self.doc = load()
        self.vocab = self.doc["vocabulary"]

    def test_companies_then_products_are_sorted(self) -> None:
        names = [c["company"] for c in self.doc["companies"]]
        self.assertEqual(names, sorted(names, key=str.casefold))
        self.assertEqual(len(names), len(set(names)))
        for c in self.doc["companies"]:
            products = [p["product"] for p in c["products"]]
            self.assertEqual(products, sorted(products, key=str.casefold), c["company"])
            self.assertEqual(len(products), len(set(products)), c["company"])

    def test_every_value_is_in_the_vocabulary(self) -> None:
        for company, product, m in mechanisms(self.doc):
            where = f"{company} / {product} / {m['name']}"
            self.assertIn(m["kind"], self.vocab["mechanism_kind"], where)
            self.assertIn(m["status"], self.vocab["status"], where)
            self.assertIn(m["incremental"], self.vocab["tristate"], where)
            self.assertIn(m["write_access"], self.vocab["tristate"], where)
            self.assertIn(
                m["latchkey"]["support"], self.vocab["latchkey_support"], where
            )
            self.assertIn(m["datalib"]["support"], self.vocab["datalib_support"], where)
            self.assertIn(m["audience"], self.vocab["audience"], where)
            for risk in m["thin_ice"]:
                self.assertIn(risk["kind"], self.vocab["thin_ice"], where)
                self.assertTrue(risk["note"], where)

    def test_userbase_is_a_power_of_ten(self) -> None:
        for c in self.doc["companies"]:
            for p in c["products"]:
                n = p["estimated_userbase"]
                if n is None:
                    continue
                self.assertEqual(
                    10 ** round(math.log10(n)),
                    n,
                    f"{c['company']} / {p['product']}: {n}",
                )

    def test_support_names_what_provides_it(self) -> None:
        for company, product, m in mechanisms(self.doc):
            where = f"{company} / {product} / {m['name']}"
            holds = m["latchkey"]["support"] in LATCHKEY_HOLDS
            self.assertEqual(holds, bool(m["latchkey"]["services"]), where)
            self.assertTrue(m["service"], where)
            if holds:
                self.assertIn(m["service"], m["latchkey"]["services"], where)
            if m["datalib"]["support"] in DATALIB_READS:
                self.assertTrue(m["datalib"]["source_type"], where)
                self.assertTrue(m["datalib"]["notes"], where)


if __name__ == "__main__":
    unittest.main()
