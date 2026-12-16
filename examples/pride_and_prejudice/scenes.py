"""The library's copy of the novel: `novel/`, with each chapter's date
and place from scenes.toml written under its heading, and a `###`
heading before each scene that moves to another day or place,
numbered after its chapter (`### 52.2 Mrs. Gardiner's letter`; the
chapter's own heading is its first scene). The
lines are the ones Obsidian's Dataview (`date:: …`) and Map View
(`[name](geo:lat,lon)`) read, and Datalib's Markdown render reads them
too."""

from __future__ import annotations

import re
import tomllib
from dataclasses import dataclass
from datetime import date, datetime
from pathlib import Path

from story import VOLUMES, Place, Story

HERE = Path(__file__).absolute().parent
CHAPTER = re.compile(r"^## Chapter (\d+)$")


@dataclass
class Scene:
    title: str | None
    starts: str | None
    at: date | datetime
    place: Place | None


def _place(value, places: dict[str, Place], where: str) -> Place | None:
    if value is None:
        return None
    if isinstance(value, str):
        if value not in places:
            raise SystemExit(
                f"scenes.toml: {where} names no place in cast.toml: {value!r}"
            )
        return places[value]
    return Place("", value["name"], value["lat"], value["lon"])


def load(story: Story, root: Path = HERE) -> dict[int, list[Scene]]:
    """Each chapter's scenes, the first being the chapter's own."""
    out: dict[int, list[Scene]] = {}
    for c in tomllib.loads((root / "scenes.toml").read_text())["chapter"]:
        n = c["n"]
        where = f"chapter {n}"
        out[n] = [
            Scene(None, None, c["at"], _place(c.get("place"), story.places, where))
        ]
        for s in c.get("scene", []):
            out[n].append(
                Scene(
                    s["title"],
                    s["starts"],
                    s["at"],
                    _place(s.get("place"), story.places, f"{where}, {s['title']!r}"),
                )
            )
    if sorted(out) != list(range(1, 62)):
        raise SystemExit(f"scenes.toml: has chapters {sorted(out)}, wanted 1 to 61")
    return out


def markers(scene: Scene) -> list[str]:
    at = scene.at
    lines = [
        "date:: "
        + (
            at.isoformat(timespec="minutes")
            if isinstance(at, datetime)
            else at.isoformat()
        )
    ]
    if scene.place:
        p = scene.place
        lines.append(f"[{p.name}](geo:{p.lat},{p.lon})")
    return lines


def _plain(paragraph: str) -> str:
    text = paragraph.translate(str.maketrans("‘’“”", "''\"\""))
    return " ".join(text.lstrip("> \"'").split())


def mark_volume(text: str, scenes: dict[int, list[Scene]]) -> str:
    """`text` with the markers under each chapter's heading and each
    scene's heading put in. A scene whose `starts` opens no paragraph of
    its chapter, or more than one, stops the build."""
    head, *rest = re.split(r"(?m)^(?=## Chapter \d+$)", text)
    volume = re.search(r"(?m)^# Volume (\w+)$", head)
    assert volume, "a volume opens with its `# Volume <n>` heading"
    # Ids, so a link to a volume, a chapter or a scene survives a rename:
    # the volume's in its properties, a chapter's in Pandoc's `{#id}`, a
    # scene's in Obsidian's `^id`, beside the Dataview and Map View lines.
    out = [
        head.replace(
            "---\n\n",
            f"id: volume-{volume.group(1).lower()}\nlocations:\n---\n\n",
            1,
        )
    ]
    for chapter in rest:
        heading, body = chapter.split("\n", 1)
        m = CHAPTER.match(heading)
        assert m, heading
        n = int(m.group(1))
        first, *later = scenes[n]
        paragraphs = body.strip("\n").split("\n\n")
        at = 0
        for number, s in enumerate(later, start=2):
            hits = [
                i
                for i, p in enumerate(paragraphs)
                if _plain(p).startswith(_plain(s.starts or ""))
            ]
            if len(hits) != 1:
                raise SystemExit(
                    f"scenes.toml: chapter {n}'s {s.title!r} starts {len(hits)} "
                    f"paragraphs, wanted 1: {s.starts!r}"
                )
            if hits[0] < at:
                raise SystemExit(f"scenes.toml: chapter {n}'s scenes are out of order")
            at = hits[0]
            paragraphs[at] = "\n\n".join(
                [
                    f"### {n}.{number} {s.title} ^scene-{n}-{number}",
                    "\n".join(markers(s)),
                    paragraphs[at],
                ]
            )
        out.append(
            "\n\n".join(
                [f"{heading} {{#chapter-{n}}}", "\n".join(markers(first)), *paragraphs]
            )
            + "\n\n"
        )
    return "".join(out).rstrip("\n") + "\n"


def write_novel(story: Story, out: Path, novel: Path = HERE / "novel") -> None:
    scenes = load(story)
    out.mkdir(parents=True, exist_ok=True)
    for volume, _, _ in VOLUMES:
        name = f"Volume {volume}.md"
        (out / name).write_text(mark_volume((novel / name).read_text(), scenes))
