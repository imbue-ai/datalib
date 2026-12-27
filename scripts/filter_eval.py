#!/usr/bin/env -S uv run python
"""Checks that a search's filters keep exactly the rows they should, and times them.

`search_eval.py` asks where one known target ranked. This asks the other
question: for a search narrowed by keys (`under:`, `from:`, `after:`, …) and
words (`warp core`, `"two words"`, `+word`, `-word`), is every row that should
be in the answer there, is every row there one that should be, and how long
did it take. Search by meaning is out of it: every query is asked with
`semantic:off`. So is the order words rank documents in.

**What a query should keep is worked out here, a second time, from
`docs/user/searching.md`** (`Oracle`). It reads only what a render wrote about
each node: its parent, what it is filed under, its author, its people, its
stamp, and its text as `datalib-step index-text` draws it. It reads none of
the tables the search answers from (`node_descendants`, `terms`, `names`,
`search_fts`), so a row one of those lost shows up as missing. A key the
oracle does not know stops the run rather than pass unchecked.

An eval set is JSON: {"tz", "ladders": [{"id", "family", "note", "steps":
[…]}]}. A ladder is one search narrowed a step at a time: query `n` is its
first `n` steps together. For every query the run checks:

1. the rows, every one of them, against the oracle's: missing, extra,
   repeated, and out of newest-first order across the pages. Above
   `--max-list` rows it checks the count, and up to 1,000 rows that should be
   there and 1,000 that should not (`among=`);
2. `total`, and the counts of `/search/groups` by source and by kind;
3. that the search agrees with itself, which needs no oracle: a step's
   answer and the answer with that step negated share no row and together
   make up the step before; and a window of days cut in four holds what the
   whole window does.

A tree is an entry with `filters` in place of `steps`: the same few filters
applied in every order. Each of its branches is a search narrowed step by
step, and where two branches have applied the same filters they are the same
search, so every set of filters is checked as above, and every order of the
set must give the same count and the same first page. The order is also what
SQLite is given to plan from, so the report says where one order took over
three times another's time. Filters that each keep a quarter to three
quarters of what is left tell an order apart best, and the report gives each
one's share, of the documents once there is a word and of the rows before.

A view is an entry with a `query`: one search as the grid shows it. It is
asked in each of `SORTS` and grouped each of `GROUPINGS`, and the whole order
and every group are worked out from the nodes: each page the app's size at
the start, in the middle, at the end and past it, every group's count and the
row it is shown by, and the pages inside its largest, its middle and its
smallest group. No `bbox:`, whose edge nobody but the search knows.

A search with words to find answers one row a document, so there the
documents are compared, each must land on a row the filters keep, and the
rows themselves are checked through the negated step (`-"two words"` lists
rows). A document's title is its own words, and no message's: it answers a
quoted phrase for the messages only where `from:` or another filter drops the
document's own row, and a `-` takes them out with it. With words to find, a
row is also tested by what its document hands it: an author or a time where
it has none, and the people in it.

`--random N` adds N ladders built from the library itself: each step is drawn
from a row the ladder still keeps, so a search is rarely empty. `--seed`
repeats a run. They start at places, filings, long documents, sources and
people in turn. `--trees N` adds N trees of filters that each keep a quarter
to three quarters, every other one over the photos with a location,
beginning with a `bbox:`. `--views N` adds N searches to view.

Times: `ms` is the first page (50 rows, as the search card asks), asked
before anything else of that query; `groups` is the source chips. With
`--rounds` above 1 each query's two times are taken again from a freshly
started applet, whose caches are empty, in a shuffled order, and the report
gives the median.
Build with `-c opt`, and read times taken on a busy machine as rough.

`audit` checks what the oracle trusts: that every source's rows in the grid
index are the ones its render store holds, that the tree holds together (a
row inside a document is below it, a place is the nearest one above), and that a
conversation's participants are the people in its messages.

`clone` makes the root to run on: the index, the render stores and the
curated stores of a real root (APFS copies, no disk), without the vectors.
It says Yes, in the copy, to every handle an agent suggested for a contact;
until a person does, `contact:` reaches only handles they linked themselves.

    bazelisk build -c opt //datalib/backend:bin
    uv run python scripts/filter_eval.py clone ~/datalib/<root> <clone>
    uv run python scripts/filter_eval.py audit --root <clone>
    uv run python scripts/filter_eval.py run --root <clone> --evals <evals.json> --random 50 --out after.json
    uv run python scripts/filter_eval.py compare before.json after.json

`run` exits 1 when any check fails. An eval set built from a real library, and
a run's output, are that library's data, and never go in this repo.
"""

from __future__ import annotations

import argparse
import collections
import dataclasses
import datetime
import itertools
import json
import math
import random
import re
import sqlite3
import statistics
import subprocess
import sys
import time
import tomllib
import unicodedata
import urllib.parse
import zoneinfo
from collections.abc import Callable, Iterable, Iterator
from pathlib import Path
from typing import Any

import search_eval

BIN = "bazel-bin/datalib/backend/bin"
GRID_INDEX = "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
RENDER_STORE = "render_markdown/indexed_markdown.doltlite_db"
# Shares the files' blocks where the disk can, so a copy costs no space.
COPY = ["cp", "-cR"] if sys.platform == "darwin" else ["cp", "-R", "--reflink=auto"]
CONTACTS = "datalib_curated/datalib_contacts/contacts.doltlite_db"
ANNOTATIONS = "datalib_curated/datalib_annotations/annotations.doltlite_db"
PAGE = 20_000
SAMPLE = 1000
# Seconds. datalib/backend/http/src/applets.rs `APPLET_READ_TIMEOUT`.
PATIENCE = 30

Ids = set[int]


# ---- The query language, read a second time ----


@dataclasses.dataclass(frozen=True)
class Term:
    """One filter, whose `key` is `text` for a quoted phrase or a `+word`; or,
    with `word`, a bare word, which filters no row and finds documents."""

    key: str
    value: str
    negate: bool = False
    quoted: bool = False


TOKEN = re.compile(r'(?:"(?:[^"\\]|\\.)*"|[^\s"])+')
# What is no word when typed bare: it filters by the rows that name it.
ADDRESS = re.compile(r"^(?:[^\s@:]+@[^\s@]+|\+\d{7,15})$")
UUID_AT_END = re.compile(
    r"(?:^|[-/])[0-9a-fA-F]{8}(?:-?[0-9a-fA-F]{4}){3}-?[0-9a-fA-F]{12}$"
)
KEYED = re.compile(r"^([A-Za-z_]\w*):(.+)$", re.DOTALL)


def unquoted(s: str) -> tuple[str, bool]:
    if len(s) >= 2 and s[0] == s[-1] == '"':
        return re.sub(r"\\(.)", r"\1", s[1:-1]), True
    return s, False


def parse(query: str) -> list[Term]:
    terms = []
    for token in TOKEN.findall(query):
        negate, body = token[0] == "-", token.removeprefix("-")
        keyed = KEYED.match(body)
        if keyed:
            value, quoted = unquoted(keyed[2])
            terms.append(Term(keyed[1], value, negate, quoted))
            continue
        value, quoted = unquoted(body)
        if not quoted and UUID_AT_END.search(value):
            raise SystemExit(f"the oracle does not read an id as free text: {token}")
        if not quoted and ADDRESS.match(value):
            terms.append(Term("names", value, negate))
            continue
        if not quoted and not negate and not body.startswith("+"):
            terms.append(Term("word", value))
            continue
        terms.append(Term("text", value.removeprefix("+"), negate, True))
    return terms


def spelled(term: Term) -> str:
    not_ = "-" if term.negate else ""
    if term.key == "word":
        return term.value
    if term.key == "names":
        return f"{not_}{term.value}"
    if term.key == "text":
        return f'{not_}"{term.value}"'
    bare = not term.quoted and not re.search(r'[\s"]', term.value)
    escaped = term.value.replace("\\", "\\\\").replace('"', '\\"')
    return f"{not_}{term.key}:{term.value if bare else chr(34) + escaped + chr(34)}"


def bound(value: str, tz: datetime.tzinfo) -> str:
    """The instant a typed time names, as `touched_at_utc` spells one."""
    padded = {4: "-01-01", 7: "-01"}.get(len(value), "")
    at = datetime.datetime.fromisoformat(value.replace("/", "-") + padded)
    at = at if at.tzinfo else at.replace(tzinfo=tz)
    return at.astimezone(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def dialled_at_home(handle: str) -> set[str]:
    """What an address-book card may hold for a `tel:+…`: its digits, or
    those without the country code, which for +1 and +7 is one digit and for
    any other is two or three."""
    digits = handle.removeprefix("tel:+")
    codes = (0, 1) if digits[0] in "17" else (0, 2, 3)
    return {digits[n:] for n in codes}


def words_of(text: str) -> str:
    """The words of `text` as FTS5's `unicode61 remove_diacritics 2` reads
    them, between single spaces, so a phrase is a substring."""
    text = text.lower()
    if not text.isascii():
        text = "".join(
            c
            for c in unicodedata.normalize("NFD", text)
            if not unicodedata.combining(c)
        )
        # `_` and the like are no part of a word; every letter and number is.
        return f" {' '.join(re.findall(r'[^\W_]+', text))} "
    return f" {' '.join(re.findall(r'[a-z0-9]+', text))} "


# The average area of an H3 cell by resolution, from h3geo.org's table.
CELL_KM2 = [
    4_357_449.42,
    609_788.44,
    86_801.78,
    12_393.43,
    1_770.35,
    252.9,
    36.13,
    5.16,
    0.74,
]
KM_PER_DEGREE = 111.2
EARTH_KM = 6371.0


@dataclasses.dataclass(frozen=True)
class Box:
    """A `bbox:`, west to east, with its east past 180 where it crosses."""

    west: float
    south: float
    east: float
    north: float

    @staticmethod
    def read(value: str) -> Box:
        west, south, east, north = map(float, value.split(","))
        return Box(west, south, east + 360 if east < west else east, north)

    def km_outside(self, lat: float, lng: float) -> float:
        """How far out a point is, at least roughly; 0 inside."""
        lng = min((lng + turn for turn in (-360, 0, 360)), key=self.degrees_past)
        up = max(self.south - lat, lat - self.north, 0)
        return (
            math.hypot(up, self.degrees_past(lng) * math.cos(math.radians(lat)))
            * KM_PER_DEGREE
        )

    def degrees_past(self, lng: float) -> float:
        return max(self.west - lng, lng - self.east, 0)

    def rim_km(self) -> float:
        """How far outside it a row may still be found, "a few just outside,
        since the box is covered by H3 cells": 150 cells at most cover its
        area, with a ring of them around it (`box_ranges` in
        datalib/backend/h3)."""
        sines = math.sin(math.radians(self.north)) - math.sin(math.radians(self.south))
        area = EARTH_KM**2 * math.radians(self.east - self.west) * sines
        cell = next((a for a in reversed(CELL_KM2) if area / a <= 150), CELL_KM2[0])
        edge = math.sqrt(cell / 2.6)
        return 5 * edge


# ---- What the library says about each node ----

PEOPLE_ROLES = {"to": "to", "cc": "cc", "bcc": "bcc", "mentioned": "mention"}
# Who is found by name where the source gives no handle for them.
NAMED_ROLES = {"subject": "subject", "guest": "participant", "pictured": "pictured"}
PERSON_KEYS = {
    "from": ["from", "author"],
    "to": ["to"],
    "cc": ["cc"],
    "bcc": ["bcc"],
    "recipient": ["to", "cc", "bcc"],
    "mention": ["mention"],
    "pictured": ["pictured"],
    "with": [
        *["from", "author", "to", "cc", "bcc", "mention"],
        *["about", "participant", "subject", "pictured"],
    ],
}
LABEL_KEYS = {"label": ["label"], "keyword": ["keyword"], "collection": ["collection"]}
NAMED_NODE_KEYS = ["channel", "project", "org", "account", "calendar"]
ALIASES = {
    "author": "from",
    "involves": "with",
    "in": "label",
    "tag": "keyword",
    "album": "collection",
    "since": "after",
}


class Facts:
    """Every node of the grid index, from `datalib_nodes`, `node_filings`,
    `contact_records` and `source_photos` alone. A node is its rowid
    throughout."""

    def __init__(self, root: Path):
        path = root / GRID_INDEX
        db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        self.uuid: dict[int, str] = {}
        self.id: dict[str, int] = {}
        self.source: dict[int, str | None] = {}
        self.kind: dict[int, str] = {}
        self.touched: dict[int, str | None] = {}
        self.author: dict[int, str] = {}
        self.documents: Ids = set()
        # value (case-folded) -> rows, by the kind of thing it is to them.
        self.said: dict[str, dict[str, list[int]]] = collections.defaultdict(
            lambda: collections.defaultdict(list)
        )
        self.named: dict[str, list[int]] = collections.defaultdict(list)
        self.titled: dict[str, list[int]] = collections.defaultdict(list)
        self.search_key: dict[int, str] = {}
        self.name: dict[int, str] = {}
        self.names: dict[str, set[str]] = collections.defaultdict(set)
        self.mine: set[str] = {"me:self"}
        above: list[tuple[int, str]] = []
        inside: list[tuple[int, str]] = []
        places: list[tuple[int, str]] = []
        for row in db.execute(
            "SELECT rowid, uuid, kind, source_id, parent_uuid, document_uuid, place_uuid, "
            "is_document, touched_at_utc, author, author_handle, name, search_key, "
            "supplied_terms, people FROM datalib_nodes"
        ):
            i, uuid, kind, source, parent, doc, place, is_doc, touched = row[:9]
            author, handle, name, key, supplied, people = row[9:]
            self.uuid[i], self.id[uuid] = uuid, i
            self.kind[i], self.source[i], self.touched[i] = kind, source, touched
            above += [(i, parent)] if parent else []
            inside += [(i, doc)] if doc else []
            places += [(i, place)] if place else []
            if is_doc:
                self.documents.add(i)
            if name and doc in (None, uuid):
                self.titled[name.casefold()].append(i)
            if name:
                self.name[i] = name
                self.named[name].append(i)
            if key:
                self.search_key[i] = key
            for said, value in [("from", handle), ("author", author)]:
                if value and value.strip():
                    self.say(i, said, value.strip())
            if handle:
                self.author[i] = handle
                self.call(handle, author)
            for said, value in json.loads(supplied) if supplied else []:
                self.say(i, said, value)
            for person in json.loads(people) if people else []:
                self.say_person(i, person)
        self.parent = {i: self.id[p] for i, p in above if p in self.id}
        self.orphans = [i for i, p in above if p not in self.id]
        self.document = {i: self.id[d] for i, d in inside if d in self.id}
        self.place = {i: self.id[p] for i, p in places if p in self.id}
        self.is_place = {
            i
            for (i,) in db.execute("SELECT rowid FROM datalib_nodes WHERE is_place = 1")
        }
        self.filed: dict[int, list[int]] = collections.defaultdict(list)
        for node, under in db.execute("SELECT node_uuid, under_uuid FROM node_filings"):
            if node in self.id and under in self.id:
                self.filed[self.id[under]].append(self.id[node])
        # What a row shows as its author where it holds only their handle:
        # the name on a card of its own source's, else on the first of any.
        self.cards: dict[str, list[tuple[str, int, str]]] = collections.defaultdict(
            list
        )
        for contact, source, record in db.execute(
            "SELECT contact_json, source_id, record_id FROM contact_records"
        ):
            card = json.loads(contact)
            handles = [h["handle"] for h in card["handles"] if h.get("handle")]
            for handle in handles if card["names"] else []:
                self.cards[handle].append((source, record, card["names"][0]))
            for handle in handles:
                for name in card["names"]:
                    self.call(handle, name)
            if card.get("account"):
                self.mine.update(handles)
        # Where a photo was taken, as its library says it.
        self.located: dict[int, tuple[float, float]] = {
            self.id[d]: (lat, lng)
            for d, lat, lng in db.execute(
                "SELECT document_uuid, json_extract(photo_json, '$.geo.latitude'), "
                "json_extract(photo_json, '$.geo.longitude') FROM source_photos"
            )
            if lat is not None and d in self.id
        }
        # What has a location no one but the search's own column tells.
        self.somewhere: Ids = {
            i
            for (i,) in db.execute(
                "SELECT rowid FROM datalib_nodes WHERE h3 IS NOT NULL"
            )
        } - self.located.keys()
        # Where a recorded track went, and when, is only in that table too.
        self.tracks: Ids = {
            self.id[d]
            for (d,) in db.execute("SELECT DISTINCT document_uuid FROM track_cells")
            if d in self.id
        }
        db.close()
        self.all: Ids = set(self.uuid)
        self.below: dict[int, list[int]] = collections.defaultdict(list)
        for i, p in self.parent.items():
            self.below[p].append(i)

    def say(self, i: int, said: str, value: str) -> None:
        self.said[said][value.casefold()].append(i)

    def on_card(self, source: str | None, handle: str) -> str | None:
        cards = [(s != source, record, name) for s, record, name in self.cards[handle]]
        return min(cards)[2] if cards else None

    def say_person(self, i: int, person: dict[str, str]) -> None:
        role, handle, name = person["role"], person.get("handle"), person.get("name")
        if role == "account" and handle:
            self.mine.add(handle)
        elif role in NAMED_ROLES and (handle or name):
            self.say(i, NAMED_ROLES[role], handle or name or "")
        elif role in PEOPLE_ROLES and handle:
            self.say(i, PEOPLE_ROLES[role], handle)
        if handle:
            self.call(handle, name)

    def call(self, handle: str, name: str | None) -> None:
        """`handle` went by `name`, unless the name is an address itself."""
        name = re.sub(r"\s*<[^>]*>$", "", name or "").strip().strip('"')
        if name and not ("@" in name and " " not in name):
            self.names[name.casefold()].add(handle.casefold())

    def under(self, starts: Iterable[int]) -> Ids:
        """The nodes and everything below them, by parent and by filing."""
        seen: Ids = set()
        queue = list(starts)
        while queue:
            i = queue.pop()
            if i not in seen:
                seen.add(i)
                queue += self.below.get(i, ())
                queue += self.filed.get(i, ())
        return seen


# ---- What a query should keep ----


class Oracle:
    def __init__(self, root: Path, bin_dir: Path, tz: datetime.tzinfo, facts: Facts):
        self.root, self.bin, self.tz, self.facts = root, bin_dir, tz, facts
        self.grid = sqlite3.connect(f"file:{root / GRID_INDEX}?mode=ro", uri=True)
        self.kept: collections.OrderedDict[tuple[Term, bool], Ids] = (
            collections.OrderedDict()
        )
        # The words of each piece of a document, by the row it is.
        self.drawn: dict[int, list[tuple[int, str]]] = {}
        # The words of each document's title and the names of the places
        # above it, which every piece of it is also found by.
        self.context: dict[int, str] = {}
        self.drawn_whole: set[str] = set()
        self.talks: Ids | None = None
        with open(root / "config.toml", "rb") as f:
            steps = tomllib.load(f).get("steps", [])
        self.not_searched = {
            s for step in steps for s in step.get("params", {}).get("not_searched", [])
        }

    def rows(self, terms: list[Term], handed: bool = False) -> Ids:
        """The rows every one of `terms` keeps, by their own facts and, when
        `handed`, by their document's too. Words are asked last, of the
        documents the rest leave, since their text has to be drawn. A
        document's title says words for every row in it, where no row that is
        kept of the document says them all itself."""
        out: Ids | None = None
        terms = [t for t in terms if t.key != "word"]
        wanted = [t.value for t in terms if t.key == "text" and not t.negate]
        terms = [t for t in terms if t.key != "text" or t.negate]
        for term in sorted(terms, key=lambda t: t.key == "text"):
            if term.key == "text":
                within = self.facts.all if out is None else out
                out = within - self.holding(term.value, within)
                out -= self.titled(term.value, within)
                continue
            kept = self.keeps(dataclasses.replace(term, negate=False), handed)
            if out is None:
                out = self.facts.all - kept if term.negate else set(kept)
            elif term.negate:
                out -= kept
            else:
                out &= kept
        rows = set(self.facts.all) if out is None else out
        return self.saying(wanted, rows) if wanted else rows

    def saying(self, phrases: list[str], within: Ids) -> Ids:
        """The rows of `within` that say every phrase, and of a document with
        none, those it says them all for by its title or they say."""
        document = self.facts.document
        said, for_them = set(within), set(within)
        for phrase in phrases:
            held = self.holding(phrase, within)
            said &= held
            for_them &= held | self.titled(phrase, within)
        saying_it = {document[i] for i in said if i in document}
        return said | {i for i in for_them if document.get(i) not in saying_it}

    def titled(self, phrase: str, within: Ids) -> Ids:
        """The rows of `within` in a document whose title holds `phrase`."""
        document = self.facts.document
        documents = {document[i] for i in within if i in document}
        self.draw(documents)
        titled = {
            d
            for d in documents
            if words_of(phrase) in dict(self.drawn.get(d, ())[:1]).get(d, "")
        }
        return {i for i in within if document.get(i) in titled}

    def keeps(self, term: Term, handed: bool = False) -> Ids:
        term = dataclasses.replace(term, key=ALIASES.get(term.key, term.key))
        if (term, handed) not in self.kept:
            own = self.read(term)
            self.kept[term, handed] = self.hand_down(term.key, own) if handed else own
            if len(self.kept) > 40:  # A set of a million rows is 60 MB.
                self.kept.popitem(last=False)
        return self.kept[term, handed]

    def hand_down(self, key: str, own: Ids) -> Ids:
        """`own`, and the rows whose document, one of them, answers `key` for
        them."""
        f = self.facts
        if key == "with":
            has: Ids = set()
        elif key == "from":
            has = self.naming(PERSON_KEYS[key], lambda _: True, by_name=False)
        elif key in ("after", "before"):
            has = {i for i, t in f.touched.items() if t}
        else:
            return own
        return own | {i for i, d in f.document.items() if d in own and i not in has}

    def read(self, term: Term) -> Ids:
        f, key, value = self.facts, term.key, term.value
        if key in ("after", "before"):
            at = bound(value, self.tz)
            return {
                i
                for i, t in f.touched.items()
                if t and (t >= at if key == "after" else t < at)
            }
        if key == "is" and value == "document":
            return f.documents
        if key in ("source", "kind"):
            column = f.source if key == "source" else f.kind
            return {
                i for i, v in column.items() if (v == value or (value == "*" and v))
            }
        if key == "under":
            return f.under([f.id[value]] if value in f.id else [])
        if key == "at":
            return self.directly_at(f.id.get(value))
        if key == "subject":
            return f.under(i for i in f.named.get(value, ()) if i in f.documents)
        if key == "bbox":
            box = Box.read(value)
            return {i for i, at in f.located.items() if box.km_outside(*at) == 0}
        if key in NAMED_NODE_KEYS:
            nodes = f.search_key if value == "*" else f.named.get(value, ())
            return f.under(i for i in nodes if f.search_key.get(i) == key)
        if key == "names":
            handle = f"email:{value}" if "@" in value else f"tel:{value}"
            wanted = {value.casefold(), handle.casefold()}
            wanted |= set() if "@" in value else dialled_at_home(handle)
            titled = {i for v in wanted for i in f.titled.get(v, ())}
            inside = {i for i, d in f.document.items() if d in titled}
            return titled | inside | self.naming(list(f.said), wanted, by_name=False)
        if key in PERSON_KEYS:
            return self.naming(PERSON_KEYS[key], self.people(term), by_name=True)
        if key in LABEL_KEYS:
            if key == "label":
                self.refuse_annotations()
            return self.naming(LABEL_KEYS[key], self.matching(term), by_name=False)
        raise SystemExit(f"the oracle does not know {spelled(term)}")

    def either_way(self, terms: list[Term]) -> Ids:
        """The rows `terms` may keep or not: for a `bbox:`, those just
        outside it, and those whose coordinates only the search holds. A
        track is found by a time it was recording in, which may be before it
        was last touched."""
        boxed = any(t.key == "bbox" for t in terms)
        ends = any(t.key == ("after" if t.negate else "before") for t in terms)
        out: Ids = set(self.facts.somewhere) if boxed else set()
        out |= self.facts.tracks if boxed or ends else set()
        for box in (Box.read(t.value) for t in terms if t.key == "bbox"):
            rim = box.rim_km()
            out |= {
                i
                for i, at in self.facts.located.items()
                if 0 < box.km_outside(*at) <= rim
            }
        return out

    def directly_at(self, node: int | None) -> Ids:
        f = self.facts
        if node is None:
            return set()
        own = {i for i, d in f.document.items() if d == node and node in f.documents}
        filed = set(f.filed.get(node, ()))
        of_filed = {i for i, d in f.document.items() if d in filed}
        return own | of_filed | {i for i, p in f.place.items() if p == node}

    def naming(
        self, said: list[str], wanted: Callable[[str], bool] | set[str], by_name: bool
    ) -> Ids:
        """The rows to which a wanted value is one of `said`."""
        out: Ids = set()
        for kind in said:
            values = self.facts.said.get(kind, {})
            hits = (
                (v for v in wanted if v in values)
                if isinstance(wanted, set)
                else (v for v in values if wanted(v))
            )
            for v in hits:
                out.update(values[v])
        return out

    def matching(self, term: Term) -> Callable[[str], bool]:
        """A quoted value's words in order, each whole; a bare one anywhere."""
        value = term.value.casefold()
        if value == "*" and not term.quoted:
            return lambda _: True
        if not term.quoted:
            return lambda v: value in v
        # A handle or a path is one word (`TERMS_DDL`'s tokenchars).
        split = re.compile(r"[^\w@.\-+:/]+")
        want = f" {' '.join(split.split(value))} "
        return lambda v: want in f" {' '.join(split.split(v))} "

    def people(self, term: Term) -> Callable[[str], bool] | set[str]:
        value, names = term.value, self.facts.names
        if not term.quoted and value.lower() == "me":
            marked = self.sql(CONTACTS, "SELECT contact_id FROM me")
            return {
                h.casefold()
                for h in self.facts.mine.union(*(self.contact(c) for (c,) in marked))
            }
        if value.startswith("contact:"):
            return {h.casefold() for h in self.contact(value.removeprefix("contact:"))}
        if re.match(r"^tel:\+\d+$", value):
            return lambda v: v == value or v in dialled_at_home(value)
        if re.match(r"^[a-z]+:\S+$", value):
            return {value.casefold()}
        if "@" in value and " " not in value:
            return {value.casefold(), f"email:{value.casefold()}"}
        if sum(c.isdigit() for c in value) >= 7:
            raise SystemExit(f"write a number as its handle, tel:+…: {spelled(term)}")
        matches = self.matching(term)
        if value == "*":
            return matches
        folded = value.casefold()
        known = {
            h
            for name, handles in names.items()
            if (name == folded if term.quoted else folded in name)
            for h in handles
        }
        return lambda v: v in known or matches(v)

    def contact(self, contact: str) -> set[str]:
        """The handles a contact reaches: its own and those of every contact
        merged with it, but none an agent suggested and nobody accepted."""
        merged = self.sql(CONTACTS, "SELECT contact_id, merged_into FROM contacts")
        if not any(c == contact for c, _ in merged):
            raise SystemExit(f"the contacts app has no contact {contact}")
        same, grew = {contact}, True
        while grew:
            more = {
                x for c, m in merged if m and (c in same or m in same) for x in (c, m)
            }
            grew = not more <= same
            same |= more
        linked = self.sql(
            CONTACTS,
            "SELECT contact_id, handle FROM handles "
            "WHERE decided_how = 'manual' OR reviewed_at_utc IS NOT NULL",
        )
        return {h for c, h in linked if c in same}

    def refuse_annotations(self) -> None:
        """`label:` finds what a person filed too, which this does not read."""
        if (self.root / ANNOTATIONS).exists() and self.sql(
            ANNOTATIONS,
            "SELECT 1 FROM annotations "
            "WHERE NOT (decided_how = 'agent' AND reviewed_at_utc IS NULL) LIMIT 1",
        ):
            raise SystemExit("the oracle does not read what a person annotated")

    def sql(self, store: str, query: str) -> list[list[Any]]:
        return doltlite(self.bin, self.root / store, query)

    def holding(self, phrase: str, within: Ids) -> Ids:
        """The rows of `within` whose text holds `phrase`: a message its own,
        a document's row any piece of the document."""
        f, wanted = self.facts, words_of(phrase)
        documents = {f.document[i] for i in within if i in f.document}
        self.draw(documents)
        out: Ids = set()
        for d in documents:
            for row, words in self.drawn.get(d, ()):
                if wanted in words:
                    out.update((row, d))
        return out & within

    def found(self, terms: list[Term]) -> Ids:
        """The documents a search with words answers: a conversation when one
        message the filters keep holds every word, or its title does; a page
        when they are anywhere in what is kept of it or in its title. Either
        may hold a word only in its context (its title and the places above
        it), as long as it says one of the words itself. Filters that keep
        no message of a document keep all of it."""
        f, kept = self.facts, self.rows(terms, handed=True)
        words = [
            f" {word} "
            for t in terms
            if t.key in ("text", "word") and not t.negate
            for word in words_of(t.value).split()
        ]
        documents = {f.document[i] for i in kept if i in f.document}
        in_part = {f.document[i] for i in kept - f.documents if i in f.document}
        self.draw(documents)
        conversations = self.conversations()
        out: Ids = set()
        for d in documents:
            title, *pieces = self.drawn.get(d) or [(d, "")]
            seen = [w for row, w in pieces if d not in in_part or row in kept]
            seen.append(title[1])
            if pieces and (d not in in_part or pieces[0][0] in kept):
                seen.append(title[1] + pieces[0][1])
            if d not in conversations:
                seen = ["".join(seen)]
            context = self.context.get(d, "")
            if any(
                all(w in own + context for w in words) and any(w in own for w in words)
                for own in seen
            ):
                out.add(d)
        return out

    def conversations(self) -> Ids:
        """The one thing here the search worked out: which documents are
        made of messages, each said on its own."""
        if self.talks is None:
            self.talks = {
                self.facts.id[u]
                for (u,) in self.grid.execute(
                    "SELECT document_uuid FROM search_documents WHERE conversation"
                )
                if u in self.facts.id
            }
        return self.talks

    def draw(self, documents: Ids) -> None:
        f = self.facts
        wanted: dict[str, list[int]] = collections.defaultdict(list)
        for d in documents:
            source = f.source[d]
            if d not in self.drawn and source and source not in self.not_searched:
                wanted[source].append(d)
        for source, ds in wanted.items():
            if source in self.drawn_whole:
                continue
            if len(ds) > 40:
                self.drawn_whole.add(source)
                self.index_text(source)
            else:
                for d in ds:
                    self.index_text(source, f.uuid[d])

    def index_text(self, source: str, document: str | None = None) -> None:
        asked = [str(self.bin / "datalib-step"), "index-text", str(self.root)]
        asked += ["--source", source] + (["--document", document] if document else [])
        out = subprocess.run(
            asked, check=True, stdout=subprocess.PIPE, text=True
        ).stdout
        f = self.facts
        opens = re.compile(rf"^=== {re.escape(source)} ([0-9a-f-]{{36}}) ?(.*)$")
        here: int | None = None
        row, lines, in_context = 0, [], False

        def done() -> None:
            if here is None:
                return
            if in_context:
                self.context[here] = words_of("\n".join(lines))
            else:
                self.drawn[here].append((row, words_of("\n".join(lines))))

        # A session that ran `index-text` quotes these very lines, so one
        # opens a piece only when it names a document, or a row of this one.
        for line in out.split("\n"):
            if (m := opens.match(line)) and f.id.get(m[1]) in f.documents:
                done()
                here = row = f.id[m[1]]
                lines, in_context = [m[2]], False
                self.drawn[here] = []
            elif line == "--- context" and here is not None and not self.drawn[here]:
                done()
                lines, in_context = [], True
            elif line == "---" or not line.startswith("--- "):
                lines.append(line)
            elif line == "--- -" or f.document.get(f.id.get(line[4:], 0)) == here:
                done()
                row, lines = (here or 0) if line == "--- -" else f.id[line[4:]], []
                in_context = False
            else:
                lines.append(line)
        done()


def doltlite(bin_dir: Path, store: Path, query: str) -> list[list[Any]]:
    out = subprocess.run(
        [str(bin_dir / "datalib-doltlite"), "-readonly", "-json", str(store), query],
        check=True,
        stdout=subprocess.PIPE,
        text=True,
    ).stdout
    return [list(row.values()) for row in json.loads(out)] if out.strip() else []


# ---- Asking the search ----


@dataclasses.dataclass
class Answer:
    total: int
    uuids: list[str]
    listed: bool
    touched: list[str | None]
    says: list[str]


class Server:
    """A search applet given as long as the app gives it. One that is not
    back by then is still at work on that search, and would be late with the
    next, so another is started in its place."""

    def __init__(self, applet: str, root: Path, zone: str):
        self.args = (applet, root, zone, PATIENCE)
        self.start()

    def start(self) -> None:
        self.applet = search_eval.Applet(*self.args)
        # What the first search after a launch loads is no search's own time.
        if refused := said(Asker(self.applet.get, 0).page("is:document", limit=1)):
            self.close()
            raise SystemExit(f"the search cannot read {self.args[1]}: {refused}")
        Asker(self.applet.get, 0).timed("is:document")

    def get(self, path: str) -> Any:
        try:
            return self.applet.get(path)
        except TimeoutError as e:
            self.applet.proc.kill()
            self.applet.close()
            self.start()
            raise TimeoutError(asked_for(path)) from e

    def close(self) -> None:
        self.applet.close()


class Asker:
    def __init__(self, get: Callable[[str], Any], max_list: int):
        self.get, self.max_list = get, max_list

    def page(self, q: str, **more: Any) -> dict[str, Any]:
        asked = {"q": f"{q} semantic:off".strip(), **more}
        return self.get("/search?" + urllib.parse.urlencode(asked))

    def groups(self, q: str, by: str) -> dict[str, Any]:
        asked = {"q": f"{q} semantic:off".strip(), "by": by}
        return self.get("/search/groups?" + urllib.parse.urlencode(asked))

    def timed(self, q: str) -> tuple[int, int]:
        started = time.perf_counter()
        self.page(q, limit=search_eval.APP_PAGE)
        first = search_eval.ms_since(started)
        started = time.perf_counter()
        self.groups(q, "source_ref")
        return first, search_eval.ms_since(started)

    def everything(self, q: str) -> Answer:
        page = self.page(q, limit=1)
        total = page["total"]
        answer = Answer(total, [], total <= self.max_list, [], said(page))
        offset: int | None = 0
        while answer.listed and not answer.says and offset is not None:
            page = self.page(q, limit=PAGE, offset=offset)
            answer.says += said(page)
            answer.uuids += [r["uuid"] for r in page["rows"]]
            answer.touched += [r.get("touched_at") for r in page["rows"]]
            offset = page["next_offset"]
        return answer

    def among(self, q: str, uuids: list[str]) -> set[str]:
        out: set[str] = set()
        for at in range(0, len(uuids), 250):
            page = self.page(q, limit=1, among=json.dumps(uuids[at : at + 250]))
            out.update(page["among"])
        return out


def said(answer: dict[str, Any]) -> list[str]:
    echo = answer.get("query_echo") or {}
    out = [*answer.get("refused", []), *answer.get("errors", [])]
    out += [echo["search_error"]] if echo.get("search_error") else []
    out += ["no search index"] if echo.get("search_index_missing") else []
    out += [f"partial: {p}" for p in [echo.get("partial")] if p]
    return out


# ---- The checks ----


def asked_for(path: str) -> str:
    """A request without its query: whether a page of rows or which groups."""
    url = urllib.parse.urlsplit(path)
    asked = dict(urllib.parse.parse_qsl(url.query))
    return " ".join([url.path, *(f"{k}={v}" for k, v in asked.items() if k != "q")])


def late(q: str, expected: int | None, e: TimeoutError) -> dict[str, Any]:
    """What is recorded of a search the app would have given up on."""
    wrong = [f"no answer in {PATIENCE} s, when the app gives up: {e}"]
    times = {"ms": PATIENCE * 1000, "groups_ms": PATIENCE * 1000}
    return {"q": q, **times, "expected": expected, "total": None, "wrong": wrong}


def finds_words(terms: list[Term]) -> bool:
    return any(t.key in ("text", "word") and not t.negate for t in terms)


class Checker:
    def __init__(self, asker: Asker, oracle: Oracle, seed: int):
        self.asker, self.oracle, self.facts = asker, oracle, oracle.facts
        self.random = random.Random(seed)
        self.answers: dict[str, tuple[Answer, dict[str, Any]]] = {}
        self.either: Ids = set()

    def check(self, terms: list[Term], near: Ids | None = None) -> dict[str, Any]:
        """One query against the oracle. `near` is where a row that should
        not be there is likeliest to come from: the step before's rows."""
        q = " ".join(spelled(t) for t in terms)
        if q not in self.answers:
            try:
                self.answers[q] = self.answer(q, terms, near)
            except TimeoutError as e:
                nothing = Answer(0, [], False, [], [])
                self.answers[q] = (nothing, late(q, len(self.oracle.rows(terms)), e))
        return self.answers[q][1]

    def answer(
        self, q: str, terms: list[Term], near: Ids | None
    ) -> tuple[Answer, dict[str, Any]]:
        ms, groups_ms = self.asker.timed(q)
        want = self.oracle.rows(terms, handed=finds_words(terms))
        self.either = self.oracle.either_way(terms)
        got = self.asker.everything(q)
        out: dict[str, Any] = {"q": q, "ms": ms, "groups_ms": groups_ms}
        out |= {"expected": len(want), "total": got.total, "wrong": [*got.says]}
        if finds_words(terms):
            self.compare_documents(q, terms, want, got, out)
        else:
            self.compare_rows(q, want, near or self.facts.all, got, out)
            for by, column in [
                ("source_ref", self.facts.source),
                ("kind", self.facts.kind),
            ]:
                if not self.either:
                    self.compare_groups(q, by, column, want, out)
        return got, out

    def compare_rows(
        self, q: str, want: Ids, near: Ids, got: Answer, out: dict[str, Any]
    ) -> None:
        wrong, f = out["wrong"], self.facts
        if not len(want - self.either) <= got.total <= len(want | self.either):
            wrong.append(f"total {got.total}, expected {len(want)}")
        if got.listed:
            found = {f.id[u] for u in got.uuids if u in f.id}
            missing, extra = want - found, found - want
            if len(set(got.uuids)) != len(got.uuids):
                wrong.append(f"{len(got.uuids) - len(set(got.uuids))} rows repeated")
            if len(got.uuids) != got.total:
                wrong.append(f"{len(got.uuids)} rows listed of a total of {got.total}")
            if at := self.out_of_order(got):
                wrong.append(at)
        else:
            missing, extra = self.sampled(q, want, near, out)
        self.report(out, missing, extra)

    def compare_documents(
        self, q: str, terms: list[Term], want: Ids, got: Answer, out: dict[str, Any]
    ) -> None:
        f, wrong = self.facts, out["wrong"]
        documents = self.oracle.found(terms)
        out["expected_documents"] = len(documents)
        if (
            not len(documents - self.either)
            <= got.total
            <= len(documents | self.either)
        ):
            wrong.append(f"total {got.total}, expected {len(documents)} documents")
        if not self.either:
            self.compare_groups(q, "source_ref", f.source, documents, out)
        if not got.listed:
            near = set(f.document.values())
            self.report(out, *self.sampled(q, documents, near, out))
            return
        landed = [f.id[u] for u in got.uuids]
        if stray := set(landed) - want - self.either:
            wrong.append(
                f"{len(stray)} documents opened on a row the filters drop: "
                + self.described(stray)
            )
        found = {f.document[i] for i in landed}
        if len(found) != len(landed):
            wrong.append(f"{len(landed) - len(found)} documents given twice")
        self.report(out, documents - found, found - documents)

    def sampled(
        self, q: str, want: Ids, near: Ids, out: dict[str, Any]
    ) -> tuple[Ids, Ids]:
        """Of a list too long to read: some of the rows that should be there
        and are not, and some that should not be and are."""
        out["sampled"] = True
        inside, outside = self.sample(want), self.sample(near - want)
        f = self.facts
        held = {f.id[u] for u in self.asker.among(q, [f.uuid[i] for i in inside])}
        extra = {f.id[u] for u in self.asker.among(q, [f.uuid[i] for i in outside])}
        return inside - held, extra

    def report(self, out: dict[str, Any], missing: Ids, extra: Ids) -> None:
        for what, rows in [
            ("missing", missing - self.either),
            ("extra", extra - self.either),
        ]:
            out[what] = len(rows)
            if rows:
                out["wrong"].append(f"{len(rows)} {what}: {self.described(rows)}")
                out[f"{what}_rows"] = [self.facts.uuid[i] for i in sorted(rows)[:20]]

    def described(self, rows: Ids) -> str:
        f = self.facts
        kinds = collections.Counter((f.source[i], f.kind[i]) for i in rows)
        return ", ".join(f"{n} {k} of {s}" for (s, k), n in kinds.most_common(4))

    def compare_groups(
        self, q: str, by: str, column: dict[int, Any], want: Ids, out: dict[str, Any]
    ) -> None:
        answer = self.asker.groups(q, by)
        found = {(g["values"][0] or None): g["count"] for g in answer["groups"]}
        expected = collections.Counter(column[i] or None for i in want)
        if found != dict(expected) and not answer.get("truncated"):
            moved = {
                k
                for k in found.keys() | expected.keys()
                if found.get(k) != expected.get(k)
            }
            first = min(moved, key=str)
            out["wrong"].append(
                f"{len(moved)} groups by {by} count wrong, as {first}: "
                f"{found.get(first, 0)}, expected {expected.get(first, 0)}"
            )

    def out_of_order(self, got: Answer) -> str | None:
        """Newest first, a row with no time last."""
        f = self.facts
        stamps = [f.touched[f.id[u]] or "" for u in got.uuids if u in f.id]
        for at, (a, b) in enumerate(itertools.pairwise(stamps)):
            if a < b:
                return f"row {at + 1} is newer than the one before it"
        return None

    def sample(self, rows: Ids) -> Ids:
        return set(self.random.sample(sorted(rows), min(SAMPLE, len(rows))))

    def same(self, terms: list[Term], first: str) -> dict[str, Any]:
        """A query whose filters are another's in another order."""
        q = " ".join(spelled(t) for t in terms)
        try:
            ms, groups_ms = self.asker.timed(q)
            here, there = (self.asker.page(x, limit=SAMPLE) for x in (q, first))
        except TimeoutError as e:
            return late(q, None, e) | {"same_as": first}
        wrong = said(here)
        if here["total"] != there["total"]:
            wrong.append(f"total {here['total']}, but {there['total']} for {first}")
        if [r["uuid"] for r in here["rows"]] != [r["uuid"] for r in there["rows"]]:
            wrong.append(f"its first {SAMPLE} rows are not those of {first}")
        out = {"q": q, "ms": ms, "groups_ms": groups_ms, "wrong": wrong}
        return out | {
            "expected": there["total"],
            "total": here["total"],
            "same_as": first,
        }

    def listed(self, terms: list[Term]) -> set[str] | None:
        """What the search itself answered, when every row of it was read."""
        q = " ".join(spelled(t) for t in terms)
        got, _ = self.answers[q]
        rows = got.listed and not finds_words(terms) and not got.says
        return set(got.uuids) if rows else None

    def split(self, whole: list[Term], parts: list[list[Term]]) -> dict[str, Any]:
        """`parts`, each a query of its own, should cut `whole` into pieces:
        no row in two, none in no piece. Nothing here asks the oracle."""
        out: dict[str, Any] = {
            "into": [" ".join(map(spelled, p)) for p in parts],
            "wrong": [],
        }
        pieces = [self.listed(p) for p in parts]
        held = self.listed(whole)
        if held is None or any(p is None for p in pieces):
            return out | {"unread": True}
        seen = collections.Counter(u for p in pieces for u in p or ())
        for what, rows in [
            ("in no piece", held - seen.keys()),
            ("in two pieces", {u for u, n in seen.items() if n > 1}),
            ("in a piece and not in the whole", seen.keys() - held),
        ]:
            if rows:
                ids = {self.facts.id[u] for u in rows if u in self.facts.id}
                out["wrong"].append(f"{len(rows)} {what}: {self.described(ids)}")
        return out


def window_parts(terms: list[Term]) -> list[list[Term]] | None:
    """A window of whole days (`after:` and `before:`) cut in four."""
    ends = {
        t.key: t.value for t in terms if t.key in ("after", "before") and not t.negate
    }
    try:
        first, last = (
            datetime.date.fromisoformat(ends[k]) for k in ("after", "before")
        )
    except (KeyError, ValueError):
        return None
    days = (last - first).days
    cuts = sorted({first + datetime.timedelta(days * n // 4) for n in range(5)})
    if len(cuts) < 3:
        return None
    return [
        [Term("after", a.isoformat()), Term("before", b.isoformat())]
        for a, b in itertools.pairwise(cuts)
    ]


def climb(checker: Checker, ladder: dict[str, Any]) -> dict[str, Any]:
    """Every query of a ladder, and every split its steps allow."""
    before: list[Term] = []
    out: dict[str, Any] = {k: ladder.get(k) for k in ("id", "family", "note")}
    out |= {"queries": [], "splits": []}
    for step in ladder["steps"]:
        added = parse(step)
        near = checker.oracle.rows(before)
        whole = [*before, *added]
        out["queries"].append({"step": step, **checker.check(whole, near)})
        outside, cuts = whole, []
        if any(t.key in ("after", "before") for t in added):
            rest = [t for t in added if t.key not in ("after", "before")]
            cuts = [[*before, *rest, *p] for p in window_parts(added) or []]
        elif before and len(added) == 1:
            opposite = dataclasses.replace(added[0], negate=not added[0].negate)
            outside, cuts = before, [whole, [*before, opposite]]
        for cut in cuts:
            found = checker.check(cut, near)
            out["queries"].append({"step": None, **found})
        if cuts:
            out["splits"].append(checker.split(outside, cuts))
        before = whole
    seen: set[str] = set()
    out["queries"] = [
        q for q in out["queries"] if not (q["q"] in seen or seen.add(q["q"]))
    ]
    return out


def grow(checker: Checker, tree: dict[str, Any]) -> dict[str, Any]:
    """Every set of a tree's filters against the oracle, and every order of
    the set against the first."""
    filters = [parse(f) for f in tree["filters"]]
    out: dict[str, Any] = {k: tree.get(k) for k in ("id", "family", "note", "filters")}
    out |= {"queries": [], "splits": [], "sets": []}
    out["shares"] = shares(checker.oracle, filters)
    for size in range(1, len(filters) + 1):
        for chosen in itertools.combinations(range(len(filters)), size):
            terms = [t for n in chosen for t in filters[n]]
            first = checker.check(terms)
            orders = [first["q"]]
            out["queries"].append({"step": None, **first})
            for order in list(itertools.permutations(chosen))[1:]:
                found = checker.same([t for n in order for t in filters[n]], first["q"])
                orders.append(found["q"])
                out["queries"].append({"step": None, **found})
            out["sets"].append(orders)
    return out


def shares(oracle: Oracle, filters: list[list[Term]]) -> list[float]:
    """What part of the rows left each filter keeps, in the order given. A
    `bbox:` that comes first is of the rows that have a location."""
    f = oracle.facts
    boxed = bool(filters) and filters[0][0].key == "bbox"
    out, left = [], f.located.keys() if boxed else f.all
    for n in range(len(filters)):
        terms = [t for part in filters[: n + 1] for t in part]
        kept = oracle.rows(terms)
        if finds_words(terms):
            left = {f.document[i] for i in left if i in f.document}
            kept = oracle.found(terms)
        out.append(round(len(kept) / len(left), 4) if left else 0.0)
        left = kept
    return out


# ---- One search as the grid shows it: sorted, grouped, a page at a time ----

# The column of `datalib_nodes` a column of the grid sorts and groups by.
BEHIND = {
    "kind": "kind",
    "source_ref": "source_id",
    "author_ref": "author",
    "above_ref": "document_uuid",
    "name_ref": "name",
    "size_bytes": "size_bytes",
    "touched_at": "touched_at_utc",
    "created_at": "created_at_utc",
}
SORTS = [
    "",
    "touched_at:asc",
    "created_at:desc",
    "size_bytes:desc",
    "name_ref:asc",
    "author_ref:desc",
    "kind:asc,created_at:asc",
]
GROUPINGS = ["kind", "source_ref", "author_ref", "above_ref", "source_ref,kind"]
# datalib/backend/unified_grid_and_search_index/src/group.rs `MAX_GROUPS`.
MAX_GROUPS = 10_000
Values = tuple[str | None, ...]


def folded(value: Any) -> Any:
    """`value` as `NOCASE` compares it: A to Z alone lose their case."""
    if not isinstance(value, str):
        return value
    return re.sub("[A-Z]", lambda m: m[0].lower(), value).encode()


class View:
    """One search's rows with what the grid's columns sort and group by, the
    orders and groups worked out from those, and what the search answers
    for each."""

    def __init__(self, asker: Asker, oracle: Oracle, q: str):
        self.asker, self.q = asker, q
        self.ids = oracle.rows(parse(q))
        names = [
            *dict.fromkeys(BEHIND.values()),
            *["uuid", "is_document", "source_id", "author_handle"],
        ]
        names = [*dict.fromkeys(names)]
        rows = oracle.grid.execute(
            f"SELECT {', '.join(names)} FROM datalib_nodes "
            "WHERE rowid IN (SELECT value FROM json_each(?))",
            (json.dumps(sorted(self.ids)),),
        )
        self.rows = [dict(zip(names, r, strict=True)) for r in rows]
        for row in self.rows:
            if row["author"] is None and row["author_handle"]:
                row["author"] = oracle.facts.on_card(
                    row["source_id"], row["author_handle"]
                )

    def in_order(self, sort: str, rows: list[dict[str, Any]]) -> list[str]:
        """The uuids of `rows` in the order `sort` asks for: a row with
        nothing in a column after those with something, whichever way the
        column runs, and the uuid last, the way the first column runs."""
        steps = [
            (BEHIND[column], way == "desc")
            for column, way in (x.split(":") for x in sort.split(",") if x)
        ]
        first_descends = steps[0][1] if steps else True
        out = sorted(rows, key=lambda r: r["uuid"], reverse=first_descends)
        if not steps:
            out.sort(key=lambda r: r["is_document"], reverse=True)
            steps = [("touched_at_utc", True)]
        for column, descending in reversed(steps):
            blank = [r for r in out if r[column] in (None, "")]
            blank.sort(key=lambda r: r[column] == "", reverse=descending)
            some = [r for r in out if r[column] not in (None, "")]
            some.sort(key=lambda r: folded(r[column]), reverse=descending)
            out = some + blank
        return [r["uuid"] for r in out]

    def pages(self, want: list[str], **asked: Any) -> dict[str, Any]:
        """Pages of the app's size against `want`: the first, the next, one
        in the middle, the last, and one past the end."""
        size, n = search_eval.APP_PAGE, len(want)
        ms, wrong = [], []
        for at in dict.fromkeys([0, size, n // 2, max(0, n - size // 2), n + size]):
            started = time.perf_counter()
            page = self.asker.page(self.q, limit=size, offset=at, **asked)
            ms.append(search_eval.ms_since(started))
            wrong += said(page)
            got = [r["uuid"] for r in page["rows"]]
            if page["total"] != n:
                wrong.append(f"total {page['total']}, expected {n}")
            if got != want[at : at + size]:
                first = sum(
                    1
                    for _ in itertools.takewhile(
                        lambda p: p[0] == p[1], zip(got, want[at:], strict=False)
                    )
                )
                wrong.append(f"the page at {at} is wrong from its row {first + 1}")
            after = at + size if at + size < n else None
            if page["next_offset"] != after:
                wrong.append(f"the page at {at} says {page['next_offset']} is next")
        return {"rows": n, "ms": ms[0], "more_ms": max(ms[1:]), "wrong": wrong}

    def sorted_by(self, sort: str) -> dict[str, Any]:
        asked = {"sort": sort} if sort else {}
        return self.pages(self.in_order(sort, self.rows), **asked)

    def grouped_by(self, by: str) -> dict[str, Any]:
        """Every group and its count, and the rows of the largest, the
        middle one and the smallest, newest first and by size."""
        columns = [BEHIND[c] for c in by.split(",")]
        want: dict[Values, list[dict[str, Any]]] = collections.defaultdict(list)
        for r in self.rows:
            want[tuple(r[c] for c in columns)].append(r)
        started = time.perf_counter()
        answer = self.asker.groups(self.q, by)
        out: dict[str, Any] = {"rows": len(want), "ms": search_eval.ms_since(started)}
        out |= {"more_ms": 0, "wrong": said(answer)}
        got = {tuple(g["values"]): g for g in answer["groups"]}
        if len(got) != len(answer["groups"]):
            out["wrong"].append("a group is listed twice")
        left_out = len(want) > MAX_GROUPS
        listed = MAX_GROUPS if left_out else len(want)
        if (len(got), answer.get("truncated", False)) != (listed, left_out):
            out["wrong"].append(f"{len(got)} groups, expected {len(want)}")
        off = [v for v, g in got.items() if g["count"] != len(want.get(v, []))]
        if off:
            out["wrong"].append(f"{len(off)} groups with a wrong count, as {off[0]}")
        newest = lambda rows: max(r["touched_at_utc"] or "" for r in rows)
        touched = {r["uuid"]: r["touched_at_utc"] or "" for r in self.rows}
        late = [
            v
            for v, g in got.items()
            if v in want and touched.get(g["sample"]["uuid"]) != newest(want[v])
        ]
        if late:
            out["wrong"].append(f"{len(late)} groups shown by a row not their newest")
        sizes = sorted(got.keys() & want.keys(), key=lambda v: (len(want[v]), str(v)))
        for values in {sizes[n] for n in (0, len(sizes) // 2, -1)} if sizes else ():
            within = json.dumps(list(zip(by.split(","), values, strict=True)))
            for sort in ("", "size_bytes:desc"):
                asked = {"within": within} | ({"sort": sort} if sort else {})
                found = self.pages(self.in_order(sort, want[values]), **asked)
                out["more_ms"] = max(out["more_ms"], found["ms"], found["more_ms"])
                out["wrong"] += [f"in the group {values}: {w}" for w in found["wrong"]]
        return out


def look(checker: Checker, entry: dict[str, Any]) -> dict[str, Any]:
    """One search in every order and grouping."""
    out: dict[str, Any] = {k: entry.get(k) for k in ("id", "family", "note", "query")}
    out |= {"queries": [], "splits": [], "views": []}
    view = View(checker.asker, checker.oracle, entry["query"])
    ways = [
        *((view.sorted_by, "sort", x) for x in SORTS),
        *((view.grouped_by, "group", x) for x in GROUPINGS),
    ]
    for way, what, arg in ways:
        try:
            found = way(arg)
        except TimeoutError as e:
            found = late(entry["query"], None, e) | {"rows": None, "more_ms": 0}
        shown = f"{what} by {arg or 'newest first'}"
        out["views"].append({"q": f"{entry['query']} [{shown}]", "what": shown} | found)
    return out


# ---- Ladders and trees drawn from the library ----

STARTS = ["place", "filing", "document", "source", "person"]
LONGEST = 300
# Documents whose text a random search may have drawn to pick its words from.
MOST_DRAWN = 1500


class Drawer:
    """Ladders made from the rows a library holds."""

    def __init__(self, oracle: Oracle, seed: int):
        self.oracle, self.facts = oracle, oracle.facts
        self.random = random.Random(seed)
        f = self.facts
        self.rows = sorted(f.all)
        sizes = collections.Counter(f.document.values())
        self.longest = [d for d, _ in sizes.most_common(LONGEST)]
        self.filings = sorted(f.filed)
        self.sources = sorted({s for s in f.source.values() if s})
        self.contacts = {
            h: c
            for c, h in oracle.sql(
                CONTACTS,
                "SELECT contact_id, handle FROM handles "
                "WHERE decided_how = 'manual' OR reviewed_at_utc IS NOT NULL",
            )
        }

    def ladder(self, n: int) -> dict[str, Any]:
        start = STARTS[n % len(STARTS)]
        terms = [self.start(start)]
        steps = [spelled(terms[0])]
        kept = self.oracle.rows(terms)
        ways = ["window", "kind", "person", "under", "document"]
        self.random.shuffle(ways)
        for way in ways[:3]:
            added = self.narrow(way, kept) if kept else []
            terms += added
            steps += [" ".join(map(spelled, added))] if added else []
            kept = self.oracle.rows(terms)
        ask = self.random.choice([self.words, self.free, self.free, self.address])
        words = ask(kept)
        steps += [" ".join(map(spelled, words))] if words else []
        return {"id": f"R{n:03}", "family": f"random {start}", "steps": steps}

    def start(self, start: str) -> Term:
        f, pick = self.facts, self.random.choice
        if start == "filing" and self.filings:
            return Term("under", f.uuid[pick(self.filings)])
        if start == "document":
            return Term("under", f.uuid[pick(self.longest)])
        if start == "source":
            return Term("source", pick(self.sources))
        if start == "person" and (authors := sorted(f.author)):
            return self.person(pick(authors)) or Term("with", "me")
        above = [i for i in self.above(pick(self.rows)) if i in f.is_place]
        return Term("under", f.uuid[pick(above)]) if above else Term("is", "document")

    def above(self, i: int) -> list[int]:
        f, out = self.facts, []
        while i in f.parent and len(out) < 50:
            i = f.parent[i]
            out.append(i)
        return out

    def narrow(self, way: str, kept: Ids) -> list[Term]:
        f = self.facts
        row = self.random.choice(sorted(kept))
        negate = self.random.random() < 0.5
        if way == "window":
            return self.window(f.touched[row])
        if way == "kind":
            return [Term("kind", f.kind[row], negate)]
        if way == "document":
            return [Term("is", "document", negate)]
        if way == "under":
            above = self.above(row)
            return (
                [Term("under", f.uuid[self.random.choice(above)], negate)]
                if above
                else []
            )
        person = self.person(row)
        return [dataclasses.replace(person, negate=negate)] if person else []

    def window(self, touched: str | None) -> list[Term]:
        if not touched or not "1971" < touched < "2100":
            return []
        at = datetime.datetime.fromisoformat(touched).astimezone(self.oracle.tz).date()
        days = self.random.choice([1, 7, 31, 365])
        first = at - datetime.timedelta(self.random.randrange(days))
        last = first + datetime.timedelta(days)
        return [Term("after", first.isoformat()), Term("before", last.isoformat())]

    def tree(self, n: int) -> dict[str, Any]:
        """Filters that each keep a quarter to three quarters of what the
        ones before left: of every row, or of the photos with a location."""
        f, geo = self.facts, n % 2 == 1 and len(self.facts.located) >= 40
        kept = set(f.located) if geo else set(f.all)
        ways = ["window", "kind", "person", "under", "document", "keyword"]
        self.random.shuffle(ways)
        filters: list[str] = []
        wordy = n % 4 == 2
        for way in (["box"] if geo else []) + ways:
            if len(filters) == (2 if wordy else 3):
                break
            for _ in range(12):
                added = self.slice(way, kept)
                left = kept & self.oracle.rows(added) if added else set()
                if added and 0.25 <= len(left) / len(kept) <= 0.75:
                    kept = left
                    filters.append(" ".join(map(spelled, added)))
                    break
        if wordy and (word := self.common(kept)):
            filters.append(word)
        of = "tree of located photos" if geo else "tree of everything"
        return {"id": f"T{n:03}", "family": f"random {of}", "filters": filters}

    def common(self, kept: Ids) -> str | None:
        """A word that a quarter to three quarters of some of the documents
        kept say."""
        f = self.facts
        documents = sorted({f.document[i] for i in kept if i in f.document})
        some = set(self.random.sample(documents, min(30, len(documents))))
        self.oracle.draw(some)
        said = collections.Counter(
            w
            for d in some
            for w in {w for _, t in self.oracle.drawn.get(d, ()) for w in t.split()}
        )
        words = [
            w
            for w, n in sorted(said.items())
            if 0.25 <= n / len(some) <= 0.75 and len(w) > 2 and not w.isdigit()
        ]
        return self.random.choice(words) if words else None

    def view(self, n: int) -> dict[str, Any]:
        """The filters of a ladder, as one search."""
        ladder = self.ladder(n)
        kept = [x for x in ladder["steps"] if not finds_words(parse(x))]
        q = " ".join(kept[: 1 + n % 3])
        return {"id": f"V{n:03}", "family": "random view", "query": q}

    def slice(self, way: str, kept: Ids) -> list[Term]:
        f = self.facts
        if way == "window":
            stamps = sorted(
                t[:10] for i in kept if (t := f.touched[i]) and "1000" < t < "2100"
            )
            first = self.random.uniform(0, 0.6)
            ends = [first, first + self.random.uniform(0.3, 0.7)]
            at = [stamps[int(len(stamps) * e)] for e in ends if e < 1] if stamps else []
            return [
                Term(k, day) for k, day in zip(("after", "before"), at, strict=False)
            ]
        if way == "box":
            return [self.box(kept)]
        if way == "keyword":
            row = self.random.choice(sorted(kept))
            words = [
                v
                for v, rows in f.said["keyword"].items()
                if row in rows and '"' not in v
            ]
            words = [w for w in words if len(f.said["keyword"][w]) >= len(kept) / 10]
            return (
                [Term("keyword", self.random.choice(words), quoted=True)]
                if words
                else []
            )
        return self.narrow(way, kept)

    def box(self, kept: Ids) -> Term:
        """A box around the middle of a run of the longitudes there are."""
        at = sorted(
            (self.facts.located[i] for i in kept if i in self.facts.located),
            key=lambda p: p[1],
        )
        first = int(self.random.uniform(0, 0.5) * len(at))
        some = at[first : first + int(self.random.uniform(0.3, 0.7) * len(at)) + 1]
        lats = sorted(lat for lat, _ in some)
        south, north = lats[len(lats) // 20], lats[-1 - len(lats) // 20]
        sides = [some[0][1], south, some[-1][1], north]
        return Term("bbox", ",".join(f"{v:.2f}" for v in sides))

    def person(self, row: int) -> Term | None:
        """Someone the row or its document names, by the part they played."""
        named = [
            (key, value)
            for key, said in PERSON_KEYS.items()
            for value in self.said_of(row).get(said[0], ())
        ]
        if not named:
            return None
        key, handle = self.random.choice(sorted(named))
        if self.random.random() < 0.4:
            key = "with"
        contact = self.contacts.get(handle)
        if contact and self.random.random() < 0.6:
            return Term(key, f"contact:{contact}")
        return Term(key, handle) if re.match(r"^[a-z]+:\S+$", handle) else None

    def said_of(self, row: int) -> dict[str, list[str]]:
        db = self.oracle.grid
        author, people = db.execute(
            "SELECT author_handle, people FROM datalib_nodes WHERE rowid = ?", (row,)
        ).fetchone()
        out = collections.defaultdict(list, {"from": [author] if author else []})
        for p in json.loads(people) if people else []:
            if p["role"] in PEOPLE_ROLES and p.get("handle"):
                out[PEOPLE_ROLES[p["role"]]].append(p["handle"])
        return out

    def words(self, kept: Ids) -> list[Term]:
        """Two words running of a row still kept."""
        if not (words := self.text(kept)):
            return []
        at = self.random.randrange(len(words) - 1)
        phrase, negate = " ".join(words[at : at + 2]), self.random.random() < 0.5
        return [Term("text", phrase, negate, True)]

    def free(self, kept: Ids) -> list[Term]:
        """A few words a person might remember of what is still kept: of one
        row's text, anywhere in it, or of its document's title."""
        words = [w for w in self.text(kept) if 2 < len(w) < 32 and not w.isdigit()]
        most = min(len(words), self.random.choice([1, 2, 2, 3, 4]))
        return [Term("word", w) for w in self.random.sample(words, most)]

    def address(self, kept: Ids) -> list[Term]:
        """Someone's address or number, typed or pasted bare."""
        rows = self.random.sample(sorted(kept), min(20, len(kept)))
        named = {v for row in rows for said in self.said_of(row).values() for v in said}
        bare = [v.partition(":")[2] for v in named if v.startswith(("email:", "tel:"))]
        bare = sorted(v for v in bare if ADDRESS.match(v))
        return [Term("names", self.random.choice(bare))] if bare else []

    def text(self, kept: Ids) -> list[str]:
        """The words of a row's text or a document's title, where what is kept
        is little enough to draw."""
        f = self.facts
        documents = {f.document[i] for i in kept if i in f.document}
        if not 0 < len(documents) <= MOST_DRAWN:
            return []
        self.oracle.draw(documents)
        texts = [
            t
            for d in documents
            for row, t in self.oracle.drawn.get(d, ())
            if row in kept
        ]
        texts = sorted(t for t in texts if len(t.split()) > 3)
        return self.random.choice(texts).split() if texts else []


# ---- What the oracle trusts ----

# Columns a search reads, as each side holds them. A row at its source's top
# has no parent in the store, and its source's data in the index.
COMPARED = (
    "document_uuid, kind, is_document, touched_at_utc, author, author_handle, name, "
    "search_key, is_place, supplied_terms, people"
)
NODE_LINES = f"""SELECT json_array(uuid, parent_uuid, place_uuid,
    json_array({COMPARED})) FROM datalib_nodes"""


def lines_of(bin_dir: Path, store: Path, query: str) -> Iterator[Any]:
    """A query of one JSON column, read a row at a time."""
    shell = [str(bin_dir / "datalib-doltlite"), "-readonly", str(store), query]
    with subprocess.Popen(shell, stdout=subprocess.PIPE, text=True) as p:
        assert p.stdout is not None
        for line in p.stdout:
            yield json.loads(line)
    if p.returncode:
        raise SystemExit(f"{store}: {' '.join(shell[:2])} exited {p.returncode}")


def audit_store(bin_dir: Path, root: Path, source: str) -> tuple[int, list[str]]:
    """How many rows a source's render store holds, and where the index
    differs from it."""
    db = sqlite3.connect(f"file:{root / GRID_INDEX}?mode=ro", uri=True)
    held = {}
    for (line,) in db.execute(f"{NODE_LINES} WHERE source_id = ?", (source,)):
        uuid, parent, place, rest = json.loads(line)
        held[uuid] = (parent, place, json.dumps(rest))
    filed = set(
        db.execute(
            "SELECT f.node_uuid, f.under_uuid FROM node_filings f "
            "JOIN datalib_nodes n ON n.uuid = f.node_uuid WHERE n.source_id = ?",
            (source,),
        )
    )
    db.close()
    store = root / source / RENDER_STORE
    wrong: collections.Counter[str] = collections.Counter()
    rows = 0
    for uuid, parent, place, rest in lines_of(bin_dir, store, NODE_LINES):
        rows += 1
        mine = held.pop(uuid, None)
        if mine is None:
            wrong[f"not in the index: {rest[1]}"] += 1
            continue
        if json.dumps(rest) != mine[2]:
            theirs = json.loads(mine[2])
            columns = [
                c
                for c, a, b in zip(COMPARED.split(", "), rest, theirs, strict=True)
                if a != b
            ]
            wrong[f"{rest[1]}: {', '.join(columns)} differ"] += 1
        if (parent and parent != mine[0]) or (place and place != mine[1]):
            wrong[f"{rest[1]}: in another place"] += 1
    # The config's own nodes and problems kept elsewhere are the index's.
    made_here = {"Source", "Source Data", "Step", "Problem", "Comparison", "Index"}
    for _, _, rest in held.values():
        if json.loads(rest)[1] not in made_here:
            wrong[f"only in the index: {json.loads(rest)[1]}"] += 1
    stored = {
        tuple(f)
        for f in lines_of(
            bin_dir, store, "SELECT json_array(node_uuid, under_uuid) FROM node_filings"
        )
    }
    if stored - filed:
        wrong["filings not in the index"] = len(stored - filed)
    if filed - stored:
        wrong["filings only in the index"] = len(filed - stored)
    return rows, [f"{n} {what}" for what, n in wrong.most_common()]


def audit_tree(f: Facts) -> dict[str, list[int]]:
    """Rows whose place in the tree contradicts itself."""
    outside, misplaced = [], []
    for i in f.all:
        document, place, at, steps = f.document.get(i), None, i, 0
        below = document is None or document == i
        while at in f.parent and steps < 200:
            at, steps = f.parent[at], steps + 1
            below = below or at == document
            place = at if place is None and at in f.is_place else place
        if not below:
            outside.append(i)
        if place != f.place.get(i):
            misplaced.append(i)
    return {
        "whose parent the index does not hold": f.orphans,
        "inside a document but not below it": outside,
        "whose place is not the nearest one above": misplaced,
    }


def audit_participants(f: Facts) -> dict[str, list[int]]:
    """Conversations whose own row leaves out someone in their messages, by
    the part they played: what `is:document with:` does not find."""
    took: dict[int, set[str]] = collections.defaultdict(set)
    for said in PERSON_KEYS["with"]:
        for handle, rows in f.said[said].items():
            for i in rows:
                if i in f.documents:
                    took[i].add(handle)
    has = {i for rows in f.said["participant"].values() for i in rows}
    left_out: dict[str, set[int]] = collections.defaultdict(set)
    for said in ("from", "to", "cc", "bcc", "mention"):
        for handle, rows in f.said[said].items():
            if handle == "me:self":
                continue
            for i in rows:
                d = f.document.get(i)
                if d in has and handle not in took[d]:
                    left_out[said].add(d)
    return {
        f"without someone in their messages' {k}": sorted(v)
        for k, v in left_out.items()
    }


# ---- The commands ----


def bins(args: argparse.Namespace) -> Path:
    return Path(args.bin).expanduser()


def root_of(args: argparse.Namespace) -> Path:
    return Path(args.root).expanduser()


def render_stores(root: Path) -> dict[str, Path]:
    """The render store of each source the config has; a source taken out of
    it leaves its directory behind."""
    with open(root / "config.toml", "rb") as f:
        groups = [g["id"] for g in tomllib.load(f)["groups"]]
    return {g: s for g in sorted(groups) if (s := root / g / RENDER_STORE).exists()}


def clone(args: argparse.Namespace) -> None:
    """The parts of a root this reads, copied."""
    source, to = Path(args.source).expanduser(), Path(args.to).expanduser()
    if to.exists():
        raise SystemExit(f"{to} is already there")
    stores = [p.parent.relative_to(source) for p in render_stores(source).values()]
    for path in ["config.toml", Path(GRID_INDEX).parent, "datalib_curated", *stores]:
        if (source / path).exists():
            (to / path).parent.mkdir(parents=True, exist_ok=True)
            subprocess.run([*COPY, source / path, to / path], check=True)
    (to / "system").mkdir()
    if (to / CONTACTS).exists():
        accepted = subprocess.run(
            [
                *[bins(args) / "datalib-doltlite", to / CONTACTS],
                (
                    "UPDATE handles SET reviewed_at_utc = decided_at_utc "
                    "WHERE decided_how = 'agent' AND reviewed_at_utc IS NULL; SELECT changes(); "
                    "SELECT dolt_commit('-Am', 'filter_eval: every suggested handle accepted');"
                ),
            ],
            check=True,
            stdout=subprocess.PIPE,
            text=True,
        ).stdout.split()
        print(f"accepted {accepted[0]} suggested handles, in the copy")


def audit(args: argparse.Namespace) -> None:
    root = root_of(args)
    wrong = 0
    for source in render_stores(root):
        rows, found = audit_store(bins(args), root, source)
        wrong += len(found)
        print(
            f"{source}, {rows} rows: {'; '.join(found) or 'the index holds the same'}"
        )
    f = Facts(root)
    for what, rows in {**audit_tree(f), **audit_participants(f)}.items():
        kinds = collections.Counter((f.source[i], f.kind[i]) for i in rows)
        wrong += len(kinds)
        print(f"{len(rows)} rows {what}")
        for (source, kind), n in kinds.most_common(8):
            print(
                f"    {n} {kind} of {source}, as {f.uuid[next(i for i in rows if (f.source[i], f.kind[i]) == (source, kind))]}"
            )
    sys.exit(1 if wrong else 0)


def run(args: argparse.Namespace) -> None:
    evals = json.loads(Path(args.evals).expanduser().read_text()) if args.evals else {}
    zone = evals.get("tz") or args.tz
    root = root_of(args)
    applet = str(bins(args) / "datalib-applet")
    asked = argparse.Namespace(http=None, applet=applet, evals=args.evals or __file__)
    made = search_eval.provenance(asked, zone) if args.out else {}
    started = time.time()
    oracle = Oracle(root, bins(args), zoneinfo.ZoneInfo(zone), Facts(root))
    print(
        f"{len(oracle.facts.all)} rows read in {time.time() - started:.0f} s",
        file=sys.stderr,
    )
    ladders = [*evals.get("ladders", [])]
    only = set(args.only.split(",")) if args.only else None
    ladders = [x for x in ladders if not only or x["id"] in only or x["family"] in only]
    if args.random or args.trees or args.views:
        drawer = Drawer(oracle, args.seed)
        ladders += [drawer.ladder(n) for n in range(args.random)]
        ladders += [drawer.tree(n) for n in range(args.trees)]
        ladders += [drawer.view(n) for n in range(args.views)]
    server = Server(applet, root, zone)
    results = []
    try:
        asker = Asker(server.get, args.max_list)
        checker = Checker(asker, oracle, args.seed)
        for ladder in ladders:
            ask = look if "query" in ladder else grow if "filters" in ladder else climb
            out = ask(checker, ladder)
            results.append(out)
            print(ladder_lines(out), flush=True)
    finally:
        server.close()
    time_again(applet, root, zone, results, args)
    record = {
        "root": str(root),
        "tz": zone,
        "seed": args.seed,
        "provenance": made,
        "rows": len(oracle.facts.all),
        "ladders": results,
    }
    if args.out:
        Path(args.out).write_text(
            json.dumps(record, indent=1, ensure_ascii=False) + "\n"
        )
    print(summary(record))
    sys.exit(1 if failures(record) else 0)


def time_again(
    applet: str,
    root: Path,
    zone: str,
    results: list[dict[str, Any]],
    args: argparse.Namespace,
) -> None:
    """Each query's two times once more a round, from an applet that has
    answered nothing, so no round reads what an earlier one cached."""
    queries = [q for r in results for q in r["queries"]]
    for q in queries:
        q["all_ms"], q["all_groups_ms"] = [q["ms"]], [q["groups_ms"]]
    texts = list(dict.fromkeys(q["q"] for q in queries))
    shuffler = random.Random(args.seed)
    for _ in range(args.rounds - 1):
        shuffler.shuffle(texts)
        server = Server(applet, root, zone)
        try:
            asker = Asker(server.get, 0)
            for text in texts:
                try:
                    ms, groups_ms = asker.timed(text)
                except TimeoutError:
                    ms = groups_ms = PATIENCE * 1000
                for q in queries:
                    if q["q"] == text:
                        q["all_ms"].append(ms)
                        q["all_groups_ms"].append(groups_ms)
        finally:
            server.close()
    for q in queries:
        q["ms"] = round(statistics.median(q["all_ms"]))
        q["groups_ms"] = round(statistics.median(q["all_groups_ms"]))


def slow_orders(out: dict[str, Any]) -> list[tuple[int, int, str]]:
    """The sets one order of which took over three times, and 200 ms more
    than, another: the quickest's time, the slowest's, and the slowest."""
    ms = {q["q"]: q["ms"] for q in out["queries"]}
    found = []
    for orders in out.get("sets", []):
        quick, slow = (pick(orders, key=lambda q: ms[q]) for pick in (min, max))
        if ms[slow] > 3 * ms[quick] and ms[slow] - ms[quick] > 200:
            found.append((ms[quick], ms[slow], slow))
    return found


def tree_lines(out: dict[str, Any]) -> str:
    lines = [f"{out['id']}  {out['family']}: {out.get('note') or ''}".rstrip()]
    for text, share in zip(out["filters"], out["shares"], strict=True):
        lines.append(f"        keeps {share:>7.1%} of what is left: {text[:150]}")
    by_text = {q["q"]: q for q in out["queries"]}
    for orders in out["sets"]:
        some = [by_text[q] for q in orders]
        ms = [q["ms"] for q in some]
        mark = "WRONG" if any(q["wrong"] for q in some) else "ok   "
        took = f"{min(ms)}-{max(ms)}" if len(ms) > 1 else f"{ms[0]}"
        shown = f"{len(some)} order{'s' * (len(some) > 1)} of {orders[0]}"
        lines.append(
            f"  {mark} {some[0]['expected']:>8} rows {took:>13} ms  {shown[:170]}"
        )
        lines += [f"          {q['q']}: {w}" for q in some for w in q["wrong"]]
    return "\n".join(lines)


def view_lines(out: dict[str, Any]) -> str:
    lines = [f"{out['id']}  {out['family']}: {out['query']}"]
    for v in out["views"]:
        mark = "WRONG" if v["wrong"] else "ok   "
        lines.append(
            f"  {mark} {v['rows']!s:>8} {'groups' if 'group' in v['what'] else 'rows  '}"
            f" {v['ms']:>6} ms, then at most {v['more_ms']:>6} ms  {v['what']}"
        )
        lines += [f"          {w}" for w in v["wrong"]]
    return "\n".join(lines)


def ladder_lines(out: dict[str, Any]) -> str:
    if "views" in out:
        return view_lines(out)
    if "sets" in out:
        return tree_lines(out)
    lines = [f"{out['id']}  {out['family']}: {out.get('note') or ''}".rstrip()]
    for q in out["queries"]:
        rows = q.get("expected_documents", q["expected"])
        mark = "WRONG" if q["wrong"] else ("ok ~ " if q.get("sampled") else "ok   ")
        shown = q["step"] if q["step"] is not None else f"    ({q['q']})"
        lines.append(
            f"  {mark} {rows:>8} rows {q['ms']:>6} ms {q['groups_ms']:>6} ms  {shown[:170]}"
        )
        lines += [f"          {w}" for w in q["wrong"]]
    for s in out["splits"]:
        lines += [f"  WRONG cut into {' | '.join(s['into'])}" for _ in s["wrong"][:1]]
        lines += [f"          {w}" for w in s["wrong"]]
    return "\n".join(lines)


def failures(record: dict[str, Any]) -> list[str]:
    return [
        f"{r['id']}: {x.get('q') or ' | '.join(x['into'])}: {w}"
        for r in record["ladders"]
        for x in [*r["queries"], *r["splits"], *r.get("views", [])]
        for w in x["wrong"]
    ]


def summary(record: dict[str, Any]) -> str:
    families: dict[str, list[dict[str, Any]]] = collections.defaultdict(list)
    for r in record["ladders"]:
        families[r["family"]].append(r)
    lines = [
        "",
        "| family | ladders | queries | right | splits | right | p50 ms | p90 ms | max ms | groups p90 |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for family, rs in families.items():
        if "views" in rs[0]:
            continue
        queries = [q for r in rs for q in r["queries"]]
        splits = [s for r in rs for s in r["splits"] if not s.get("unread")]
        ms = sorted(q["ms"] for q in queries)
        groups = sorted(q["groups_ms"] for q in queries)
        at = lambda xs, share: xs[min(len(xs) - 1, int(len(xs) * share))]
        lines.append(
            f"| {family} | {len(rs)} | {len(queries)} | {sum(not q['wrong'] for q in queries)} "
            f"| {len(splits)} | {sum(not s['wrong'] for s in splits)} "
            f"| {at(ms, 0.5)} | {at(ms, 0.9)} | {ms[-1]} | {at(groups, 0.9)} |"
        )
    shown: dict[str, list[dict[str, Any]]] = collections.defaultdict(list)
    for v in (v for r in record["ladders"] for v in r.get("views", [])):
        shown[v["what"]].append(v)
    if shown:
        lines += [
            "",
            "| view | searches | right | p50 ms | max ms | a later page or a group, max ms |",
        ]
        lines.append("|---|---|---|---|---|---|")
    for what, vs in shown.items():
        ms = sorted(v["ms"] for v in vs)
        lines.append(
            f"| {what} | {len(vs)} | {sum(not v['wrong'] for v in vs)} "
            f"| {ms[len(ms) // 2]} | {ms[-1]} | {max(v['more_ms'] for v in vs)} |"
        )
    every = {q["q"]: q for r in record["ladders"] for q in r["queries"]}.values()
    lines += ["", "the slowest first pages:"]
    for q in sorted(every, key=lambda q: -q["ms"])[:10]:
        lines.append(f"  {q['ms']:>6} ms  {q['total']!s:>8} rows  {q['q'][:160]}")
    slow = [x for r in record["ladders"] for x in slow_orders(r)]
    lines += [
        "",
        f"{len(slow)} sets of filters where one order took over 3 times another:",
    ]
    for quick, slowest, q in sorted(slow, key=lambda x: x[0] - x[1])[:10]:
        lines.append(f"  {quick:>6} -> {slowest:>6} ms  {q[:160]}")
    return "\n".join(lines)


def compare(args: argparse.Namespace) -> None:
    """Which queries went right or wrong between two runs, and which times
    moved by half and 100 ms."""
    old, new = (
        {
            q["q"]: q
            for r in json.loads(Path(p).read_text())["ladders"]
            for q in r["queries"]
        }
        for p in (args.before, args.after)
    )
    both = [q for q in new if q in old]
    print(f"{len(both)} queries in both")
    for q in both:
        was, now = old[q], new[q]
        if bool(was["wrong"]) != bool(now["wrong"]):
            print(f"  now {'wrong' if now['wrong'] else 'right'}: {q}")
            for w in [*was["wrong"], *now["wrong"]]:
                print(f"      {w}")
    for what in ("ms", "groups_ms"):
        for q in sorted(both, key=lambda q: new[q][what] - old[q][what]):
            a, b = old[q][what], new[q][what]
            if abs(a - b) >= 100 and max(a, b) >= 1.5 * min(a, b):
                print(f"  {what} {a} -> {b}: {q}")


def main() -> None:
    parser = argparse.ArgumentParser(description=(__doc__ or "").split("\n")[0])
    commands = parser.add_subparsers(required=True)

    def command(
        name: str, does: Callable[[argparse.Namespace], None]
    ) -> argparse.ArgumentParser:
        p = commands.add_parser(name, help=(does.__doc__ or "").split("\n")[0])
        p.set_defaults(does=does)
        p.add_argument("--bin", default=BIN, help="the directory of the built binaries")
        return p

    p = command("run", run)
    p.add_argument("--root", required=True)
    p.add_argument(
        "--evals", help="the eval set; leave out to ask random ladders alone"
    )
    p.add_argument("--only", help="comma-separated ladder ids or families")
    p.add_argument("--random", type=int, default=0, metavar="N")
    p.add_argument("--trees", type=int, default=0, metavar="N")
    p.add_argument("--views", type=int, default=0, metavar="N")
    p.add_argument("--seed", type=int, default=1)
    p.add_argument("--rounds", type=int, default=1)
    p.add_argument("--max-list", type=int, default=60_000)
    p.add_argument(
        "--tz", default="UTC", help="the zone of a bare date, when no eval set says"
    )
    p.add_argument("--out")
    command("audit", audit).add_argument("--root", required=True)
    p = command("clone", clone)
    p.add_argument("source")
    p.add_argument("to")
    p = command("compare", compare)
    p.add_argument("before")
    p.add_argument("after")
    args = parser.parse_args()
    args.does(args)


if __name__ == "__main__":
    main()
