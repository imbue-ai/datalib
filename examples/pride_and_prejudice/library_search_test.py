"""The finished library answers the searches its README invites: each
query below is one a person would type, with what Austen's story says it
has to find. The archive is unpacked as a person unpacks it and searched
with the shipped `datalib-applet search`, which answers as the app's
search box does.

    library_search_test.py <library.zip> <bin dir>
"""

from __future__ import annotations

import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import zipfile
from dataclasses import dataclass
from pathlib import Path

from library_builder import lay_models

LIBRARY: Path
BIN_DIR: Path


@dataclass
class Search:
    """`query` finds, in each source of `finds`, a result whose title or
    words hold each of these. With `only`, it finds nothing in any other
    source. `{Jane Bennet}` stands for that contact's id."""

    query: str
    finds: dict[str, list[str]]
    only: bool = False


SEARCHES = [
    # Lydia and Mr. Wickham at Brighton: by the words, by their faces, by
    # the place, and by who and when.
    Search(
        "lydia wickham brighton source:photos semantic:off",
        {"photos": ["From Lydia: the camp at Brighton"]},
    ),
    Search(
        "pictured:lydia pictured:wickham",
        {"photos": ["the camp at Brighton", "Mr. and Mrs. Wickham"]},
        only=True,
    ),
    Search(
        # Five kilometres round Lydia's photo, as its card's "photos within
        # 5 km" searches: the camp and the Steyne, and nothing else.
        "near:50.8285,-0.1135,5km",
        {
            "photos": ["From Lydia: the camp at Brighton"],
            "whatsapp": ["The Steyne, Brighton"],
        },
        only=True,
    ),
    Search(
        "with:lydia after:1812-06-01 before:1812-07-01",
        {"photos": ["the camp at Brighton"], "whatsapp": ["OFF TO BRIGHTON"]},
        only=True,
    ),
    # One person across every source that knows them: by name, and by
    # their contact.
    Search(
        'with:"Jane Bennet"',
        {
            "texts": ["He is just what a young man ought to be"],
            "letters": ["something has occurred of a most unexpected"],
            "whatsapp": [""],
            "calendar": ["Ball at Netherfield", "Our wedding, and Jane's"],
            "photos": ["Jane and Mr. Bingley"],
            "address_book": ["Jane Bennet"],
        },
        only=True,
    ),
    Search(
        "with:contact:{Jane Bennet}",
        {
            "texts": ["He is just what a young man ought to be"],
            "letters": ["something has occurred of a most unexpected"],
            "calendar": ["Ball at Netherfield"],
            "photos": ["Jane and Mr. Bingley"],
        },
    ),
    # A face tagged in Photos is one more way to reach a contact.
    Search(
        "pictured:contact:{Lydia Bennet} pictured:contact:{George Wickham}",
        {"photos": ["the camp at Brighton", "Mr. and Mrs. Wickham"]},
        only=True,
    ),
    Search(
        "with:contact:{Edward Gardiner}",
        {
            "drive": ["He has asked me to fish here"],
            "letters": [""],
            "calendar": ["Uncle and Aunt Gardiner for Christmas"],
        },
    ),
    Search(
        # Both her addresses, the married one an agent found.
        "from:contact:{Lydia Bennet}",
        {
            "letters": ["My dear Lizzy, I wish you joy"],
            "whatsapp": ["Mrs. Forster says"],
        },
        only=True,
    ),
    Search(
        "with:contact:{Fitzwilliam Darcy}",
        {
            "letters": ["Be not alarmed, Madam"],
            "drive": ["Pemberley: a guide for visitors"],
            "calendar": ["Easter dinner at Rosings"],
        },
    ),
    Search(
        "with:darcy with:collins",
        {"calendar": ["Ball at Netherfield", "Easter dinner at Rosings"]},
        only=True,
    ),
    Search("with:me source:calendar", {"calendar": ["Easter dinner at Rosings"]}),
    # What she and the agent said about things.
    Search(
        'label:"Not to be believed"',
        {"whatsapp": ["Miss Elizabeth, forgive the liberty"]},
    ),
    Search(
        'label:"Chapter 43"',
        {
            "novel": ["Chapter 43"],
            "photos": ["By the stables"],
            "places": ["Pemberley"],
            "walks": ["Pemberley park, round the water"],
            "tracks": [
                "Pemberley park, round the water",
                "To Pemberley, through the woods",
            ],
        },
    ),
    # A waypoint by what she wrote there, and whatever track passed a place.
    Search(
        '"high flutter" source:tracks semantic:off',
        {"tracks": ["The lodge, Pemberley"]},
    ),
    Search(
        "near:52.6369,-1.1310,2km",
        {"tracks": ["The Bell, Leicester", "Home from Lambton"]},
        only=True,
    ),
    # Dunstable, which the carriage only drove through: the track is found by
    # its middle, far from its ends and from every waypoint.
    Search(
        "bbox:-0.55,51.87,-0.49,51.91",
        {"tracks": ["Home from Lambton"]},
        only=True,
    ),
    Search('label:"From F. D."', {"letters": ["Be not alarmed, Madam"]}, only=True),
    # By what a picture shows and what is said about it: no result holds
    # all of these words. The painful moments with him and the happy ones.
    Search(
        "emotionally intense moments with Darcy",
        {
            "photos": [
                "The last man in the world",
                "The inn at Lambton, Jane's news",
                "One word from me",
                "Mr. Darcy, learning to be laughed at",
            ],
            "letters": ["I write without any intention of paining you"],
            "novel": ["Chapter 34", "Chapter 58"],
        },
    ),
    # Words, across the sources and the novel.
    Search(
        '"ten thousand a year" semantic:off',
        {
            "whatsapp": ["Ten thousand a year and Pemberley"],
            "novel": ["Chapter 59"],
        },
    ),
    Search('"universally acknowledged" semantic:off', {"novel": ["Chapter 1"]}),
]


# What names a person and gives no handle, so a name finds it and a
# contact, which holds handles, does not: whose watch Garmin says it is.
NAMES_ONLY = {"walks"}

# The novel's line in the Library tree, as `datalib-applet tree` prints it.
NOVEL = "The Novel  [data]"


class LibrarySearchTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.tmp = tempfile.TemporaryDirectory()
        unpacked, models = Path(cls.tmp.name, "library"), Path(cls.tmp.name, "models")
        with zipfile.ZipFile(LIBRARY) as zf:
            zf.extractall(unpacked)
        (cls.root,) = unpacked.iterdir()
        lay_models(os.environ["INGESTED_TNG_EMBED_MODEL"].split(), models)
        cls.env = {
            **os.environ,
            "DATALIB_MODELS_DIR": str(models),
            "DATALIB_MODELS_NO_FETCH": "1",
        }
        linked = cls.run_tool(
            "datalib-doltlite",
            "-readonly",
            "-json",
            str(cls.root / "datalib_curated/datalib_contacts/contacts.doltlite_db"),
            "SELECT c.name, c.contact_id, h.handle FROM contacts c "
            "JOIN handles h USING (contact_id)",
        )
        cls.contacts: dict[str, str] = {}
        cls.linked: set[str] = set()
        for row in json.loads(linked):
            cls.contacts[row["name"]] = row["contact_id"]
            cls.linked.add(row["handle"])

    @classmethod
    def tearDownClass(cls) -> None:
        cls.tmp.cleanup()

    @classmethod
    def run_tool(cls, name: str, *args: str) -> str:
        proc = subprocess.run(
            [str(BIN_DIR / name), *args],
            capture_output=True,
            text=True,
            check=False,
            env=cls.env,
        )
        if proc.returncode != 0:
            raise AssertionError(
                f"{name} {args} exited {proc.returncode}: {proc.stderr}"
            )
        return proc.stdout

    @classmethod
    def index(cls, sql: str) -> list[tuple]:
        """The grid index is plain SQLite."""
        db = "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
        con = sqlite3.connect(f"file:{cls.root / db}?mode=ro", uri=True)
        try:
            return con.execute(sql).fetchall()
        finally:
            con.close()

    def search(self, query: str) -> dict[str, list[str]]:
        """Each source's results, as their title and words."""
        answer = json.loads(
            self.run_tool(
                "datalib-applet", "search", str(self.root), query, "--limit", "1000"
            )
        )
        found: dict[str, list[str]] = {}
        for row in answer["rows"]:
            says = f"{row['name'] or ''}\n{row['snippet'] or ''}"
            found.setdefault(row["source_id"], []).append(says)
        return found

    def test_each_search_finds_what_the_story_says(self) -> None:
        for search in SEARCHES:
            query = search.query
            for name, contact_id in self.contacts.items():
                query = query.replace(f"{{{name}}}", contact_id)
            with self.subTest(search.query):
                found = self.search(query)
                for source, wanted in search.finds.items():
                    for words in wanted:
                        self.assertTrue(
                            any(words in says for says in found.get(source, [])),
                            f"no result in {source} says {words!r}; "
                            f"it found {found.get(source)}",
                        )
                if search.only:
                    self.assertEqual(sorted(found), sorted(search.finds))

    def test_a_contact_reaches_every_source_that_names_them(self) -> None:
        self.assertGreater(len(self.contacts), 15)
        for name, contact_id in self.contacts.items():
            with self.subTest(name):
                by_name = set(self.search(f'with:"{name}"')) - NAMES_ONLY
                by_contact = set(self.search(f"with:contact:{contact_id}"))
                self.assertEqual(sorted(by_name - by_contact), [])

    def test_everyone_who_wrote_to_her_is_a_contact(self) -> None:
        wrote = {
            handle
            for (handle,) in self.index(
                "SELECT DISTINCT author_handle FROM datalib_nodes "
                "WHERE author_handle IS NOT NULL AND author_handle <> 'me:self'"
            )
        }
        self.assertTrue(wrote)
        self.assertEqual(sorted(wrote - self.linked), [])

    def test_the_tracks_are_files_inside_the_library(self) -> None:
        # The track view reads a file from where its scan says it was, so a
        # folder of the build's would leave nothing to draw.
        scanned = self.run_tool(
            "datalib-doltlite",
            "-readonly",
            "-json",
            str(self.root / "tracks/ingest/entities.doltlite_db"),
            "SELECT m.root, p.id FROM gpx_scan_meta m JOIN gpx_paths p",
        )
        files = [Path(row["root"], row["id"]) for row in json.loads(scanned)]
        self.assertEqual(len(files), 17)
        for file in files:
            with self.subTest(str(file)):
                self.assertFalse(file.is_absolute())
                self.assertTrue((self.root / file).is_file())

    def test_every_source_has_a_name_a_person_would_give_it(self) -> None:
        named = self.index(
            "SELECT source_id, name FROM datalib_nodes WHERE kind = 'Source'"
        )
        self.assertTrue(named)
        self.assertEqual([sid for sid, name in named if name == sid], [])

    def test_the_novel_opens_to_its_volumes_and_they_to_their_chapters(self) -> None:
        lines = self.run_tool("datalib-applet", "tree", str(self.root)).splitlines()
        start = next(i for i, ln in enumerate(lines) if ln.strip() == NOVEL)
        depth = len(lines[start]) - len(lines[start].lstrip())
        opened: dict[str, list[str]] = {}
        for line in lines[start + 1 :]:
            level, name = len(line) - len(line.lstrip()), line.split("  [")[0].strip()
            if level <= depth:
                break
            if level == depth + 2:
                opened[name] = []
            elif level == depth + 4 and not name.startswith("- "):
                opened[list(opened)[-1]].append(name)
        chapters = [f"Chapter {n}" for n in range(1, 62)]
        self.assertEqual(
            opened,
            {
                "Volume I": chapters[:23],
                "Volume II": chapters[23:42],
                "Volume III": chapters[42:],
            },
        )

    def test_every_person_in_a_photograph_has_their_face_marked(self) -> None:
        photos = {
            photo["title"]: photo
            for photo in (
                json.loads(text)
                for (text,) in self.index("SELECT photo_json FROM source_photos")
            )
        }
        tagged = [p for p in photos.values() if p["people"]]
        self.assertEqual(len(tagged), 25)
        for photo in tagged:
            for person in photo["people"]:
                self.assertIsNotNone(
                    person["face"], f"{person['name']} in {photo['title']}"
                )
        brighton = photos["From Lydia: the camp at Brighton"]
        lydia, wickham = (
            next(p["face"] for p in brighton["people"] if p["name"] == name)
            for name in ("Lydia Bennet", "George Wickham")
        )
        # She is on the left, laughing, and a head shorter than he is.
        self.assertTrue(lydia["left"] < 1 / 3 < lydia["right"] < wickham["left"])
        self.assertLess(wickham["top"], lydia["top"])
        self.assertLess(lydia["bottom"], 0.6)


if __name__ == "__main__":
    LIBRARY = Path(sys.argv[1]).resolve()
    BIN_DIR = Path(sys.argv[2]).resolve()
    del sys.argv[1:3]
    unittest.main()
