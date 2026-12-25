"""What each of the story's pictures is drawn from: the model, the seed,
the pictures it is given and the whole prompt, as `make_images.py` draws
it and the library's note on how the pictures were made shows it; and
`images/made.toml`, the record of what each picture in the folder was
drawn from and when. Standard library only, so the library's build reads it
without Modal."""

from __future__ import annotations

import tomllib
import zlib
from datetime import datetime
from pathlib import Path

MADE = Path(__file__).absolute().parent / "images" / "made.toml"

MODEL = "Qwen/Qwen-Image-2.1"

PORTRAIT_WIDTH, PORTRAIT_HEIGHT = 2752, 1536

# Put before the words for a face drawn from the family's photograph.
FROM_PORTRAIT = """Make a new photograph in exactly the same photographic style as Image 1:
the same naturalistic period-film look, soft daylight, warm earthy colour,
35mm film grain and real skin texture. A close portrait of one person, head
and shoulders, three-quarter view, looking toward the camera, the background
softly out of focus. Every detail exact to England in 1811. No text, no
watermark."""

NUMBERS = [
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
]


def seed_of(image_id: str) -> int:
    return zlib.crc32(image_id.encode())


def portrait_id(seed: int) -> str:
    return f"portrait_{seed}"


def references(story, people: list[str]) -> str:
    names = [story.people[pid].name for pid in people]
    return "".join(f"Image {i + 1} is {n}. " for i, n in enumerate(names))


def face(story, person) -> dict:
    """A face drawn from the family's photograph, the person cut out of it
    alone; or, for someone not in it, from words and the same look."""
    avatar = " ".join(person.avatar.split())
    image_id = f"avatar_{person.id}"
    seed = person.avatar_seed if person.avatar_seed is not None else seed_of(image_id)
    if person.in_portrait is None:
        return {
            "model": MODEL,
            "seed": seed,
            "prompt": f"{story.avatar_style}\n\nA close portrait of one person alone, "
            "head and shoulders, three-quarter view, looking toward the camera; "
            f"behind them, softly out of focus, {person.seen_at}. An original "
            "character with a face of their own, not any actor or real person. "
            f"{person.name}: {avatar}",
        }
    in_it = sum(1 for p in story.people.values() if p.in_portrait is not None)
    portrait = portrait_id(person.portrait_seed or story.portrait_seeds[0])
    keep = person.keep or "the same face, age, hair and clothes as in Image 1"
    return {
        "model": MODEL,
        "seed": seed,
        "references": [portrait],
        "prompt": f"Image 1 is a photograph of a family of {NUMBERS[in_it - 1]}. "
        f"{FROM_PORTRAIT}\n\nThe person is {person.name}, {person.in_portrait} in "
        f"Image 1: keep exactly {keep}. They are alone in the photograph: no "
        "other person is in it. Behind them only the softly blurred wall and "
        f"window of the room. {avatar}",
    }


def plan(story) -> dict[str, dict]:
    """What each picture would be drawn from now, in the order it is drawn:
    the family's photograph, then the faces, then the scenes."""
    out = {}
    for seed in story.portrait_seeds:
        out[portrait_id(seed)] = {
            "model": MODEL,
            "seed": seed,
            "prompt": story.portrait_prompt,
        }
    for pid, person in story.people.items():
        out[f"avatar_{pid}"] = face(story, person)
    for img in story.images.values():
        if img.id.startswith(("avatar_", "portrait_")):
            continue
        out[img.id] = {
            "model": MODEL,
            "seed": img.seed if img.seed is not None else seed_of(img.id),
            "prompt": f"{references(story, img.people)}{img.style or story.scene_style}"
            f"\n\n{img.prompt}",
        }
        if img.people:
            out[img.id]["references"] = [f"avatar_{pid}" for pid in img.people]
    return out


def toml_string(s: str) -> str:
    return '"""' + s.replace("\\", "\\\\").replace('"""', '\\"""') + '"""'


def write_made(made: dict[str, dict], drawn: dict[str, datetime]) -> None:
    lines = [
        "# What each picture in this folder was drawn from and when, written",
        "# by make_images.py. A picture with no entry is a placeholder.",
    ]
    for image_id in sorted(made):
        m = made[image_id]
        lines += [
            "",
            "[[image]]",
            f'id = "{image_id}"',
            f'model = "{m["model"]}"',
            f"seed = {m['seed']}",
            f"drawn = {drawn[image_id].isoformat()}",
        ]
        if m.get("references"):
            refs = ", ".join(f'"{f}"' for f in m["references"])
            lines.append(f"references = [{refs}]")
        lines.append(f"prompt = {toml_string(m['prompt'])}")
    MADE.write_text("\n".join(lines) + "\n")


def _entries() -> list[dict]:
    return tomllib.loads(MADE.read_text())["image"] if MADE.exists() else []


def read_made() -> dict[str, dict]:
    """What each drawn picture was drawn from, in the shape `plan` gives."""
    return {
        m["id"]: {k: v for k, v in m.items() if k not in ("id", "drawn")}
        for m in _entries()
    }


def read_drawn() -> dict[str, datetime]:
    """When each drawn picture was drawn, on the clock it was drawn on."""
    return {m["id"]: m["drawn"] for m in _entries()}
