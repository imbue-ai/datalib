"""The questions of questions.toml, with each answer found in a built
library: the eval set `scripts/search_eval.py` reads. An answer is named by
its source and its title or words, since a uuid says nothing to whoever
reads the question and changes with the story."""

from __future__ import annotations

import sqlite3
import tomllib
from pathlib import Path
from typing import Any

QUESTIONS = Path(__file__).with_name("questions.toml")
INDEX = "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
STYLES = ("words", "paraphrase", "keys")
FIELDS = {"id", "is", "also", *STYLES}
NAMES = {"source", "kind", "name", "says", "passage"}


def words(text: str | None) -> str:
    return " ".join((text or "").split())


class Library:
    """The nodes of a library, to find the one an answer names."""

    def __init__(self, root: Path):
        db = sqlite3.connect(f"file:{root / INDEX}?mode=ro", uri=True)
        db.row_factory = sqlite3.Row
        try:
            self.nodes = db.execute(
                "SELECT uuid, document_uuid, source_id, kind, name, preview "
                "FROM datalib_nodes WHERE source_id IS NOT NULL"
            ).fetchall()
        finally:
            db.close()

    def one(self, answer: dict[str, str]) -> dict[str, Any]:
        if unknown := answer.keys() - NAMES:
            raise ValueError(f"{answer}: no such field as {sorted(unknown)}")
        if ("name" in answer) == ("says" in answer):
            raise ValueError(f"{answer} needs either a `name` or what it `says`")
        found = [
            n
            for n in self.nodes
            if n["source_id"] == answer["source"]
            and answer.get("kind", n["kind"]) == n["kind"]
            and answer.get("name", n["name"]) == n["name"]
            and words(answer.get("says")) in words(n["preview"])
        ]
        if len(found) != 1:
            kinds = sorted(n["kind"] for n in found)
            raise ValueError(f"{answer} is {len(found)} things, not one: {kinds}")
        (node,) = found
        # With a passage, only a result showing words from near it will do.
        # The rest say they have none, or a copy would take its target's.
        return {
            **{k: node[k] for k in ("uuid", "document_uuid", "source_id")},
            "region": answer.get("passage", ""),
            "exact": "passage" in answer,
        }


def eval_set(root: Path, questions: Path = QUESTIONS) -> dict[str, Any]:
    """Every question with its answers; it refuses the whole set, naming
    each answer the library does not hold just once."""
    library = Library(root)
    targets, wrong = [], []
    for asked in tomllib.loads(questions.read_text())["target"]:
        name = asked["id"]
        if unknown := asked.keys() - FIELDS:
            wrong.append(f"{name}: no such field as {sorted(unknown)}")
            continue
        try:
            target = library.one(asked["is"])
            also = [library.one(a) for a in asked.get("also", [])]
        except ValueError as e:
            wrong.append(f"{name}: {e}")
            continue
        target |= {"id": name, "also": also}
        target["queries"] = [
            {"q": q, "style": style} for style in STYLES for q in asked.get(style, [])
        ]
        targets.append(target)
    ids = [t["id"] for t in targets]
    wrong += [f"{i}: two targets have this id" for i in {*ids} if ids.count(i) > 1]
    if wrong:
        raise SystemExit("\n".join(wrong))
    return {"tz": "UTC", "targets": targets}
