"""What Elizabeth says about her library, through the contacts and
Annotations apps' routes, as a person and an agent make those stores:
her contacts with their faces, her bookmarks, labels, stars, thumbs and
comments, and the novel's chapters as labels that each hold the
chapter's own heading beside what happened in it, which an agent filed
and she confirmed. `build_library.py` calls `curate` once the library
has synced.
"""

from __future__ import annotations

from make_inputs import NOTE_TITLE
from story import SOURCE_OF_KIND, Beat, Story

GRID = "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite"
READER = "austen-reader"


def rows(a, sql: str, params: list | None = None) -> list[list]:
    out, offset = [], 0
    while True:
        page = a.call(
            "unified_grid_and_search_index",
            "POST",
            "/sql",
            {"store": GRID, "sql": sql, "params": params or [], "offset": offset},
        )
        out += page["rows"]
        if page.get("next_offset") is None:
            return out
        offset = page["next_offset"]


class Found:
    """Each beat's node and each chapter's heading, by their
    `datalib:node/` names, read from the grid index the sync built."""

    def __init__(self, a, story: Story):
        self.story = story
        self.by_time = {
            (source, kind, at): uuid
            for source, kind, at, uuid in rows(
                a,
                "SELECT source_id, kind, created_at_utc, uuid FROM datalib_nodes "
                "WHERE created_at_utc IS NOT NULL",
            )
        }
        # A day's summary has no time of its own; its date is its id.
        self.days = {
            day: uuid
            for day, uuid in rows(
                a,
                "SELECT upstream_id, uuid FROM datalib_nodes WHERE kind = 'Garmin Day'",
            )
        }
        # A planned route has no time, and is found by its name.
        self.routes = {
            name: uuid
            for name, uuid in rows(
                a,
                "SELECT name, uuid FROM datalib_nodes "
                "WHERE kind = 'GPX File' AND created_at_utc IS NULL",
            )
        }
        self.headings = {
            name: uuid
            for name, uuid in rows(
                a,
                "SELECT name, uuid FROM datalib_nodes "
                "WHERE source_id = 'novel' AND kind = 'Heading'",
            )
        }
        self.volumes = {
            name: uuid
            for name, uuid in rows(
                a,
                "SELECT name, uuid FROM datalib_nodes WHERE source_id = 'novel' AND kind = 'Note'",
            )
        }
        # The note on how the pictures were made, and its headings: one per
        # picture, named as the photo is.
        self.making_of = {
            name: uuid
            for name, uuid in rows(
                a,
                "SELECT name, uuid FROM datalib_nodes WHERE source_id = 'making_of' "
                "AND kind IN ('Note', 'Heading')",
            )
        }

    def beat(self, b: Beat) -> str:
        source, kind = SOURCE_OF_KIND[b.kind]
        if b.kind == "whatsapp" and b.get("reaction"):
            kind = "WhatsApp Reaction"
        if b.kind == "day":
            uuid = self.days.get(b.at.strftime("%Y-%m-%d"))
        elif b.kind == "route":
            uuid = self.routes.get(b.need("name"))
        else:
            uuid = self.at(b, source, kind)
        if uuid is None:
            raise SystemExit(f"{b.where}: no {kind} row in {source} for it")
        return f"datalib:node/{uuid}"

    def at(self, b: Beat, source: str, kind: str) -> str | None:
        at = b.at.strftime("%Y-%m-%dT%H:%M:%S.000000Z")
        return self.by_time.get((source, kind, at))

    def records(self, b: Beat) -> list[str]:
        """Every record of a beat: a walk is in Garmin, and in the GPX file
        exported from it."""
        if b.kind != "walk":
            return [self.beat(b)]
        exported = self.at(b, "tracks", "GPX File")
        if exported is None:
            raise SystemExit(f"{b.where}: no GPX File row in tracks for it")
        return [self.beat(b), f"datalib:node/{exported}"]

    def chapter(self, n: int) -> str:
        return f"datalib:node/{self.headings[f'Chapter {n}']}"

    def volume(self, v: str) -> str:
        return f"datalib:node/{self.volumes[f'Volume {v}']}"

    def made(self, name: str) -> str:
        return f"datalib:node/{self.making_of[name]}"

    def one(self, predicate, what: str) -> str:
        """The one beat `predicate` picks out."""
        found = [b for b in self.story.beats if predicate(b)]
        if len(found) != 1:
            raise SystemExit(f"{len(found)} beats are {what}; wanted one")
        return self.beat(found[0])

    def by_id(self, beat_id: str) -> str:
        return self.one(lambda b: b.get("id") == beat_id, f"`id = {beat_id!r}`")

    def by_image(self, image: str) -> str:
        return self.one(
            lambda b: b.kind == "photo" and b.get("image") == image,
            f"the photo {image}",
        )

    def by_text(self, start: str) -> str:
        return self.one(
            lambda b: (b.get("text") or "").startswith(start),
            f"a message starting {start!r}",
        )


def contacts(a, story: Story) -> dict[str, str]:
    """A contact for each person, with every handle a source writes them
    by: the addresses and the number the story gives them, their name on a
    comment in Drive, where Google says no more, and the person Photos has
    their face tagged as. Lydia's married
    address is held back for an agent to find. Each has the face drawn for
    them."""
    held_back = {"email:mrs.wickham@newcastle-quarters.example"}
    commenters = {
        handle
        for (handle,) in rows(
            a,
            "SELECT DISTINCT author_handle FROM datalib_nodes "
            "WHERE author_handle LIKE 'google:name/%'",
        )
    }
    tagged = {
        name: handle
        for handle, name in rows(
            a, "SELECT DISTINCT handle, name FROM row_people WHERE role = 'pictured'"
        )
    }
    made = {}
    order = [story.me] + [pid for pid in story.people if pid != story.me]
    for pid in order:
        p = story.people[pid]
        handles = [f"email:{e}" for e in p.emails] + ([f"tel:{p.tel}"] if p.tel else [])
        on_drive = f"google:name/{p.name}"
        if on_drive in commenters:
            handles.append(on_drive)
            commenters.remove(on_drive)
        if p.name in tagged:
            handles.append(tagged.pop(p.name))
        made[pid] = a.make(p.name, [h for h in handles if h not in held_back])
        avatar = story.images[f"avatar_{pid}"].file
        a.contacts(
            "PUT", f"/photo/{made[pid]}", raw=avatar.read_bytes(), ctype="image/jpeg"
        )
    if commenters or tagged:
        strangers = sorted(commenters) + sorted(tagged)
        raise SystemExit(f"no one in cast.toml is who {strangers} is")
    a.contacts("POST", "/me", {"contact_id": made[story.me], "me": True})
    # Charlotte's Lucas Lodge address, from before she married.
    a.contacts(
        "POST",
        "/stopped_working",
        {
            "handle": "email:charlotte@lucaslodge.example",
            "contact_id": made["charlotte"],
            "by": "1812-01",
        },
    )
    a.edit_fields(
        made["darcy"],
        [
            {
                "field_id": "f-darcy-income",
                "kind": "other",
                "label": "a year",
                "value": "Ten thousand",
                "copied_from": None,
            },
        ],
        note="Of Pemberley, Derbyshire. Improves on acquaintance.",
    )
    # An agent proposes; Elizabeth confirms one, turns one down, leaves one.
    a.contacts(
        "POST",
        "/proposals",
        {
            "agent": READER,
            "run": "pride-and-prejudice",
            "contacts": [
                {
                    "contact_id": made["lydia"],
                    "handles": ["email:mrs.wickham@newcastle-quarters.example"],
                    "reason": "the letter from Newcastle is signed Lydia Wickham",
                    "confidence": 0.9,
                },
                {
                    "contact_id": made["wickham"],
                    "handles": ["tel:+447700900302"],
                    "reason": "a number in Lydia's messages from Brighton",
                    "confidence": 0.3,
                },
                {
                    "contact_id": made["col_fitzwilliam"],
                    "handles": ["tel:+447700900204"],
                    "reason": "a number that wrote from Rosings, signed F.",
                    "confidence": 0.5,
                },
            ],
        },
    )
    a.contacts(
        "POST",
        "/review/confirm",
        {"subjects": ["email:mrs.wickham@newcastle-quarters.example"]},
    )
    a.contacts("POST", "/review/reject", {"subjects": ["tel:+447700900302"]})
    return made


def label(a, name: str, parent: str | None = None) -> str:
    body = {"name": name, **({"parent_uuid": parent} if parent else {})}
    return a.annotations("POST", "/labels", body)["label_uuid"]


def file(a, targets: list[str], label_uuid: str, shown: str | None = None) -> None:
    a.annotations(
        "POST",
        "/file",
        {"targets": targets, "label_uuid": label_uuid, "in": True, "shown_as": shown},
    )


def chapters(a, story: Story, found: Found) -> None:
    """A label for each chapter the story reaches, under its volume's,
    under the novel's. An agent files the chapter's heading and every
    record of what happened in it; Elizabeth confirms all but the last
    chapter's, which wait for her."""
    novel = label(a, "Pride and Prejudice")
    volumes = {v: label(a, f"Volume {v}", novel) for v in ("I", "II", "III")}
    for v, uuid in volumes.items():
        file(a, [found.volume(v)], uuid, f"Volume {v}, the text")
    labels = {
        c.n: label(a, f"Chapter {c.n}: {c.gist}", volumes[c.volume])
        for c in sorted(story.chapters.values(), key=lambda c: c.n)
    }
    proposals = []
    for c in story.chapters.values():
        proposals.append(
            {
                "target": found.chapter(c.n),
                "kind": "filing",
                "label_uuid": labels[c.n],
                "reason": f"the novel's Chapter {c.n}",
                "confidence": 1.0,
            }
        )
    for b in story.beats:
        c = story.chapter_of(b)
        proposals += [
            {
                "target": target,
                "kind": "filing",
                "label_uuid": labels[c.n],
                "reason": f"happens in Chapter {c.n}",
                "confidence": 0.8,
            }
            for target in found.records(b)
        ]
    a.annotations(
        "POST",
        "/proposals",
        {"agent": READER, "run": "pride-and-prejudice", "annotations": proposals},
    )
    last = max(story.chapters)
    waiting = a.annotations("GET", "/suggestions")["suggestions"]
    a.annotations(
        "POST",
        "/review/confirm",
        {
            "annotations": [
                w["annotation_uuid"]
                for w in waiting
                if w.get("label_uuid") != labels[last]
            ]
        },
    )


FAMILY = [
    "mr_bennet",
    "mrs_bennet",
    "jane",
    "mary",
    "kitty",
    "lydia",
    "mr_gardiner",
    "mrs_gardiner",
    "collins",
]


def label_people(a, made: dict[str, str]) -> None:
    """Who is who among her contacts."""
    for name, people in [
        ("Family", FAMILY),
        ("Not to be believed", ["wickham", "caroline"]),
    ]:
        file(a, [f"datalib:contact/{made[pid]}" for pid in people], label(a, name))


def annotate(a, found: Found) -> None:
    letter = found.by_id("darcys-letter")
    reveal = found.by_id("aunt-gardiner-reveals")
    in_the_middle = found.by_id("darcy-in-the-middle")
    pemberley = found.by_image("pemberley_view")
    second = found.by_image("second_proposal_walk")
    wickham_first = found.by_text("Miss Elizabeth, forgive the liberty")
    collins_proposal = found.by_text("Mr. Collins has just proposed")
    never_knew = found.by_text("How despicably I have acted!")
    tolerable = found.by_text("Charlotte. You will not believe what I just overheard")

    a.annotations(
        "POST",
        "/file",
        {"targets": [letter, pemberley, second], "label": "Bookmarks", "in": True},
    )

    rereading = label(a, "Letters worth rereading")
    from_fd = label(a, "From F. D.", rereading)
    file(a, [reveal, found.by_id("gardiner-terms")], rereading)
    file(a, [letter, in_the_middle], from_fd)

    pride = label(a, "His pride")
    prejudice = label(a, "Her prejudice")
    file(a, [tolerable, letter], pride)
    file(
        a,
        [wickham_first, found.by_text("I have learnt the whole truth about Mr. Darcy")],
        prejudice,
    )
    file(a, [never_knew], prejudice)

    for target, stars in [
        (letter, 5),
        (reveal, 5),
        (in_the_middle, 4),
        (found.by_id("collins-welcome-to-hunsford"), 1),
    ]:
        a.annotations("POST", "/rate", {"targets": [target], "stars": stars})
    a.annotations("POST", "/pick", {"targets": [second, pemberley], "pick": 1})
    a.annotations(
        "POST",
        "/pick",
        {
            "targets": [collins_proposal, found.by_id("collins-olive-branch")],
            "pick": -1,
        },
    )

    said = a.annotations(
        "POST",
        "/comments",
        {"target": letter, "text": "Till this moment I never knew myself."},
    )
    a.annotations(
        "POST",
        "/comments",
        {
            "target": f"datalib:annotation/{said['annotation_uuid']}",
            "text": "Read it again in October. Every word of it was true.",
        },
    )
    a.annotations(
        "POST",
        "/comments",
        {
            "target": wickham_first,
            "text": "Mrs. Phillips gave him my number. Of course she did.",
        },
    )
    a.annotations(
        "POST",
        "/comments",
        {
            "target": pemberley,
            "text": "And of this place, I thought, I might have been mistress!",
        },
    )

    # The agent's own word on a few things, which waits for Elizabeth.
    a.annotations(
        "POST",
        "/proposals",
        {
            "agent": READER,
            "run": "pride-and-prejudice",
            "annotations": [
                {
                    "target": wickham_first,
                    "kind": "pick",
                    "value": -1,
                    "reason": "the first message of a man who lied to her",
                    "confidence": 0.6,
                },
                {
                    "target": never_knew,
                    "kind": "rating",
                    "value": 5,
                    "reason": "the turn of the whole story",
                    "confidence": 0.7,
                },
            ],
        },
    )

    # Bookmarks: the novel, and Pemberley.
    reading = a.label("Reading alongside", parent=a.bookmarks())
    for v in ("I", "II", "III"):
        a.bookmark(found.volume(v), f"Volume {v}", label=reading)
    a.bookmark(
        a.place("Annotations", "Pride and Prejudice"),
        "Chapter by chapter",
        label=reading,
    )
    derbyshire = a.label("Pemberley", parent=a.bookmarks())
    for target, name in [
        (found.chapter(43), "Chapter 43, in the novel"),
        (pemberley, "From the top of the rise"),
        (found.by_image("pemberley_meeting"), "By the stables"),
        (
            found.one(
                lambda b: b.get("name") == "Pemberley park, round the water",
                "the Pemberley walk",
            ),
            "Round the water",
        ),
        (reveal, "What he did for Lydia"),
        (
            found.made("Pemberley, from the top of the rise"),
            "How that picture was drawn",
        ),
    ]:
        a.bookmark(target, name, label=derbyshire)
    a.bookmark(letter, "His letter")
    a.bookmark(found.made(NOTE_TITLE), NOTE_TITLE)


def curate(a, story: Story) -> None:
    made = contacts(a, story)
    label_people(a, made)
    found = Found(a, story)
    chapters(a, story, found)
    annotate(a, found)
