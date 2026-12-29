"""The story a library is made from, read from its TOML files: who is in
it (`cast.toml`), the chats and places they share, the pictures
(`images.toml`), and what happened, in order (`story/*.toml`). Every
other script here reads the story through `load`. README.md says how to
write one.
"""

from __future__ import annotations

import tomllib
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

HERE = Path(__file__).parent

# Every message, letter and walk is one of these.
KINDS = (
    "email",
    "whatsapp",
    "imessage",
    "photo",
    "walk",
    "day",
    "event",
    "review",
    "starred",
    "journey",
    "route",
)

# The library's source each kind lands in, by its id, and the kind of grid
# row a beat becomes there.
SOURCE_OF_KIND = {
    "email": ("letters", "Email"),
    "whatsapp": ("whatsapp", "WhatsApp Message"),
    "imessage": ("texts", "Messages Message"),
    "photo": ("photos", "Photo"),
    "walk": ("walks", "Garmin Activity"),
    "day": ("walks", "Garmin Day"),
    "event": ("calendar", "Event"),
    "review": ("places", "Google Maps Review"),
    "starred": ("places", "Google Maps Saved Place"),
    "journey": ("tracks", "GPX File"),
    "route": ("tracks", "GPX File"),
}


@dataclass
class Person:
    id: str
    name: str
    given: str
    family: str
    # What Elizabeth calls them, where it is not their given name: Papa,
    # Mama, Kitty.
    nickname: str | None
    emails: list[str]
    # When each address after the first took over from the one before it:
    # Charlotte's and Lydia's married addresses.
    email_since: dict[str, datetime]
    tel: str | None
    title: str | None
    org: str | None
    note: str | None
    in_address_book: bool
    whatsapp_name: str | None
    avatar: str | None
    # Where the person stands in the family's photograph, if they are in it.
    in_portrait: str | None
    portrait_seed: int | None
    keep: str | None
    # What is behind someone who is not in the family's photograph.
    seen_at: str | None
    avatar_seed: int | None

    @property
    def first_email(self) -> str:
        return self.emails[0]

    def email_on(self, at: datetime) -> str:
        """The address they wrote from, and were written to at, on `at`."""
        current = self.emails[0]
        for address in self.emails[1:]:
            since = self.email_since.get(address)
            if since is None:
                raise SystemExit(f"{self.id}: `{address}` has no `email_since` time")
            if at >= _aware(since, f"cast.toml `{self.id}`"):
                current = address
        return current

    @property
    def known_as(self) -> str:
        return self.nickname or self.given


@dataclass
class Chat:
    id: str
    source: str
    name: str | None
    members: list[str]


@dataclass
class Place:
    id: str
    name: str
    lat: float
    lon: float


@dataclass
class Stop:
    """Somewhere a journey or a planned route passes. Without a `note`, it
    only shapes the way."""

    name: str | None
    lat: float
    lon: float
    note: str | None
    # When she got there, if she stopped for a while or for good, and when
    # she went on.
    arrive: datetime | None
    leave: datetime | None


@dataclass
class PlaceList:
    """A list of places on Google Maps: each place's id and Elizabeth's
    note on it. Google's export says nothing of when a place was added."""

    name: str
    about: str | None
    places: list[tuple[str, str | None]]


@dataclass
class Image:
    id: str
    prompt: str
    people: list[str]
    width: int
    height: int
    # Put before the prompt in place of images.toml's `style`: the image's
    # own, or the `[look]` it names.
    style: str | None = None
    # The draw chosen of several; with none, a seed made from the id.
    seed: int | None = None

    @property
    def drawn(self) -> Path:
        """Where `make_images.py` puts the picture once it has drawn it."""
        return HERE / "images" / f"{self.id}.jpg"

    @property
    def file(self) -> Path:
        """The picture, or until it is drawn, the placeholder every face or
        every scene shares."""
        if self.drawn.exists():
            return self.drawn
        kind = "face" if self.id.startswith("avatar_") else "scene"
        return HERE / "images" / f"placeholder_{kind}.jpg"


@dataclass
class Chapter:
    n: int
    gist: str

    @property
    def volume(self) -> str:
        return next(v for v, first, last in VOLUMES if first <= self.n <= last)


# The longest name the Annotations app takes for a label, which each
# chapter's is: `Chapter <n>: <gist>`.
LABEL_LEN = 64

# How the first edition split the 61 chapters into its three volumes.
VOLUMES = (("I", 1, 23), ("II", 24, 42), ("III", 43, 61))


@dataclass
class Beat:
    """One thing that happened: `kind` says which source it lands in, and
    `fields` holds the rest of its TOML table."""

    at: datetime
    kind: str
    fields: dict[str, Any]
    file: str
    index: int

    def get(self, key: str, default: Any = None) -> Any:
        return self.fields.get(key, default)

    def need(self, key: str) -> Any:
        if key not in self.fields:
            raise SystemExit(f"{self.where}: a {self.kind} needs `{key}`")
        return self.fields[key]

    @property
    def where(self) -> str:
        return f"{self.file} beat {self.index + 1} ({self.at.isoformat()})"


@dataclass
class Story:
    me: str
    now: datetime
    avatar_style: str
    portrait_prompt: str
    portrait_seeds: list[int]
    scene_style: str
    people: dict[str, Person]
    chats: dict[str, Chat]
    places: dict[str, Place]
    place_lists: list[PlaceList]
    images: dict[str, Image]
    chapters: dict[int, Chapter] = field(default_factory=dict)
    chapter_spans: list[tuple[datetime, int]] = field(default_factory=list)
    beats: list[Beat] = field(default_factory=list)

    def chapter_of(self, b: Beat) -> Chapter:
        """The novel's chapter a beat is in: its own `chapter`, else the
        last span of `chapters.toml` that starts at or before it."""
        if b.get("chapter"):
            return self.chapters[b.get("chapter")]
        n = None
        for start, chapter in self.chapter_spans:
            if start <= b.at:
                n = chapter
        if n is None:
            raise SystemExit(f"{b.where}: before the first chapter in chapters.toml")
        return self.chapters[n]

    def of_kind(self, kind: str) -> list[Beat]:
        return [b for b in self.beats if b.kind == kind]

    def person(self, pid: str, where: str) -> Person:
        if pid not in self.people:
            raise SystemExit(f"{where}: no one in cast.toml is `{pid}`")
        return self.people[pid]

    def spot(self, b: Beat) -> Place | None:
        """Where a beat happened: its `place`, moved to the beat's own
        `lat` and `lon` when it gives them, and renamed by its `spot`."""
        if not b.get("place"):
            return None
        place = self.places[b.get("place")]
        return Place(
            place.id,
            b.get("spot", place.name),
            b.get("lat", place.lat),
            b.get("lon", place.lon),
        )

    def way(self, b: Beat) -> list[tuple[float, float]]:
        """The points a walk's `way` passes, each a place's id or its own
        latitude and longitude."""

        def point(p: str | list[float]) -> tuple[float, float]:
            if isinstance(p, str):
                place = self._place(p, b.where)
                return place.lat, place.lon
            lat, lon = p
            return lat, lon

        return [point(p) for p in b.need("way")]

    def stops(self, b: Beat) -> list[Stop]:
        out = []
        for s in b.need("stop"):
            place = self._place(s["place"], b.where) if "place" in s else None
            name = s.get("name", place.name if place else None)
            if s.get("note") and not name:
                raise SystemExit(f"{b.where}: a stop with a `note` needs a `name`")
            out.append(
                Stop(
                    name,
                    s["lat"] if place is None else place.lat,
                    s["lon"] if place is None else place.lon,
                    " ".join(s["note"].split()) if "note" in s else None,
                    *(
                        _aware(s[k], b.where) if k in s else None
                        for k in ("arrive", "leave")
                    ),
                )
            )
        return out

    def _place(self, pid: str, where: str) -> Place:
        if pid not in self.places:
            raise SystemExit(f"{where}: no place in cast.toml is `{pid}`")
        return self.places[pid]

    def image(self, iid: str, where: str) -> Image:
        if iid not in self.images:
            raise SystemExit(f"{where}: no picture in images.toml is `{iid}`")
        return self.images[iid]


def _aware(at: datetime, where: str) -> datetime:
    if at.tzinfo is None:
        raise SystemExit(f"{where}: `at = {at}` names no offset; write +00:00")
    return at.astimezone(UTC)


def _look(images_toml: dict, image: dict) -> str | None:
    if "look" not in image:
        return None
    looks = images_toml.get("look", {})
    if image["look"] not in looks:
        raise SystemExit(
            f"images.toml: `{image['id']}` names the look `{image['look']}`; "
            f"there are {', '.join(sorted(looks)) or 'none'}"
        )
    return looks[image["look"]]


def load(root: Path = HERE) -> Story:
    cast = tomllib.loads((root / "cast.toml").read_text())
    people = {
        p["id"]: Person(
            id=p["id"],
            name=p["name"],
            given=p.get("given", p["name"].split()[0]),
            family=p.get("family", p["name"].split()[-1]),
            nickname=p.get("nickname"),
            emails=p.get("emails", []),
            email_since=p.get("email_since", {}),
            tel=p.get("tel"),
            title=p.get("title"),
            org=p.get("org"),
            note=p.get("note"),
            in_address_book=p.get("in_address_book", True),
            whatsapp_name=p.get("whatsapp_name"),
            avatar=p.get("avatar"),
            in_portrait=p.get("in_portrait"),
            portrait_seed=p.get("portrait_seed"),
            keep=p.get("keep"),
            seen_at=p.get("seen_at"),
            avatar_seed=p.get("avatar_seed"),
        )
        for p in cast["person"]
    }
    chats = {
        c["id"]: Chat(c["id"], c["source"], c.get("name"), c["members"])
        for c in cast.get("chat", [])
    }
    places = {
        p["id"]: Place(p["id"], p["name"], p["lat"], p["lon"])
        for p in cast.get("place", [])
    }
    place_lists = [
        PlaceList(
            li["name"],
            li.get("about"),
            [(p["place"], p.get("note")) for p in li["entry"]],
        )
        for li in cast.get("place_list", [])
    ]
    images_toml = tomllib.loads((root / "images.toml").read_text())
    images = {
        i["id"]: Image(
            i["id"],
            i["prompt"],
            i.get("people", []),
            i.get("width", 1536),
            i.get("height", 1024),
            i.get("style") or _look(images_toml, i),
            i.get("seed"),
        )
        for i in images_toml["image"]
    }
    if len(images) != len(images_toml["image"]):
        ids = [i["id"] for i in images_toml["image"]]
        twice = sorted({i for i in ids if ids.count(i) > 1})
        raise SystemExit(f"images.toml: more than one picture is {', '.join(twice)}")
    portrait = cast["portrait"]
    for seed in portrait["seeds"]:
        images[f"portrait_{seed}"] = Image(
            f"portrait_{seed}", portrait["prompt"], [], 2752, 1536
        )
    for p in people.values():
        if p.avatar:
            images[f"avatar_{p.id}"] = Image(f"avatar_{p.id}", p.avatar, [], 1024, 1024)
    story = Story(
        me=cast["me"],
        now=_aware(cast["now"], "cast.toml"),
        avatar_style=cast["avatar_style"],
        portrait_prompt=portrait["prompt"],
        portrait_seeds=portrait["seeds"],
        scene_style=images_toml["style"],
        people=people,
        chats=chats,
        places=places,
        place_lists=place_lists,
        images=images,
    )
    gists: dict[int, str] = {}
    for c in tomllib.loads((root / "chapters.toml").read_text())["chapter"]:
        story.chapter_spans.append(
            (_aware(c["from"], f"chapters.toml chapter {c['n']}"), c["n"])
        )
        if "gist" in c:
            gists[c["n"]] = c["gist"]
    story.chapter_spans.sort()
    for n in {n for _, n in story.chapter_spans}:
        if n not in gists:
            raise SystemExit(f"chapters.toml: chapter {n} has no `gist`")
        if len(f"Chapter {n}: {gists[n]}") > LABEL_LEN:
            raise SystemExit(
                f"chapters.toml: chapter {n}'s `gist` is too long for a label"
            )
        story.chapters[n] = Chapter(n, gists[n])
    for path in sorted((root / "story").glob("*.toml")):
        for i, raw in enumerate(tomllib.loads(path.read_text())["beat"]):
            raw = dict(raw)
            where = f"{path.name} beat {i + 1}"
            kinds = [k for k in KINDS if raw.get("kind") == k]
            if not kinds:
                raise SystemExit(f"{where}: `kind` is one of {', '.join(KINDS)}")
            at = _aware(raw.pop("at"), where)
            story.beats.append(Beat(at, raw.pop("kind"), raw, path.name, i))
    _check(story)
    story.beats.sort(key=lambda b: b.at)
    return story


def _check(story: Story) -> None:
    """Fail on a name the story does not define, naming where it is used,
    rather than leave a gap in the library."""
    for b in story.beats:
        for key in ("from", "with"):
            if key in b.fields:
                story.person(b.fields[key], b.where)
        for key in ("to", "cc", "people", "attendees"):
            for pid in b.fields.get(key, []):
                story.person(pid, b.where)
        if "image" in b.fields:
            story.image(b.fields["image"], b.where)
        if "chat" in b.fields and b.fields["chat"] not in story.chats:
            raise SystemExit(f"{b.where}: no chat in cast.toml is `{b.fields['chat']}`")
        for key in ("place", "share", "live_to"):
            if key in b.fields and b.fields[key] not in story.places:
                raise SystemExit(
                    f"{b.where}: no place in cast.toml is `{b.fields[key]}`"
                )
        if (
            "lat" in b.fields or "lon" in b.fields or "spot" in b.fields
        ) and "place" not in b.fields:
            raise SystemExit(
                f"{b.where}: `lat`, `lon` and `spot` move a `place`; name one"
            )
        if b.get("chapter") and b.get("chapter") not in story.chapters:
            raise SystemExit(
                f"{b.where}: chapters.toml has no chapter {b.get('chapter')}"
            )
        story.chapter_of(b)
        if b.at >= story.now:
            raise SystemExit(f"{b.where}: after the library's `now`")
    known_on_maps = {b.get("place") for b in story.of_kind("review")} | {
        b.get("place") for b in story.of_kind("starred")
    }
    for li in story.place_lists:
        for place, _ in li.places:
            if place not in known_on_maps:
                raise SystemExit(
                    f"cast.toml list `{li.name}`: `{place}` is neither reviewed nor "
                    "starred, so nothing in the export says where it is"
                )
    for img in story.images.values():
        for pid in img.people:
            story.person(pid, f"images.toml `{img.id}`")
    for p in story.people.values():
        if p.avatar and (p.in_portrait is None) == (p.seen_at is None):
            raise SystemExit(
                f"cast.toml `{p.id}`: a face needs `in_portrait` or `seen_at`, not both"
            )
        if p.portrait_seed is not None and p.portrait_seed not in story.portrait_seeds:
            raise SystemExit(
                f"cast.toml `{p.id}`: no draw of the portrait has seed {p.portrait_seed}"
            )


def minutes(d: timedelta) -> int:
    return int(d.total_seconds() // 60)
