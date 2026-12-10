"""What each of the story's pictures is drawn from: the model, the seed
and the whole prompt, as `make_images.py` draws it and the library's note
on how the pictures were made shows it; and `images/made.toml`, the
record of what each picture in the folder was drawn from. Standard
library only, so the library's build reads it without Modal."""

from __future__ import annotations

import tomllib
import zlib
from pathlib import Path

MADE = Path(__file__).absolute().parent / "images" / "made.toml"

FACE_MODEL = "Qwen/Qwen-Image"
SCENE_MODEL = "Qwen/Qwen-Image-Edit-2509"
# The edit model reads at most three pictures well; a scene with more
# people gets one sheet of all their faces side by side instead.
MOST_REFERENCES = 3


def seed_of(image_id: str) -> int:
    return zlib.crc32(image_id.encode())


def references(story, people: list[str]) -> str:
    """How the prompt names each reference picture: by its place in the
    list, or by its place on the one sheet."""
    names = [story.people[pid].name for pid in people]
    if not names:
        return ""
    if len(names) > MOST_REFERENCES:
        where = ", ".join(
            f"{n} is face {i + 1} from the left" for i, n in enumerate(names)
        )
        return f"The reference picture is a sheet of faces: {where}. "
    return " ".join(f"Image {i + 1} is {n}." for i, n in enumerate(names)) + " "


def plan(story) -> dict[str, dict]:
    """What each picture would be drawn from now."""
    out = {}
    for pid, person in story.people.items():
        out[f"avatar_{pid}"] = {
            "model": FACE_MODEL,
            "seed": seed_of(f"avatar_{pid}"),
            "prompt": f"{story.avatar_style}\n\n{person.avatar}",
        }
    for img in story.images.values():
        if img.id.startswith("avatar_"):
            continue
        out[img.id] = {
            "model": SCENE_MODEL,
            "seed": seed_of(img.id),
            "prompt": f"{references(story, img.people)}{story.scene_style}\n\n{img.prompt}",
        }
        if img.people:
            out[img.id]["faces"] = [f"avatar_{pid}" for pid in img.people]
    return out


def toml_string(s: str) -> str:
    return '"""' + s.replace("\\", "\\\\").replace('"""', '\\"""') + '"""'


def write_made(made: dict[str, dict]) -> None:
    lines = [
        "# What each picture in this folder was drawn from, written by",
        "# make_images.py. A picture with no entry is a placeholder.",
    ]
    for image_id in sorted(made):
        m = made[image_id]
        lines += [
            "",
            "[[image]]",
            f'id = "{image_id}"',
            f'model = "{m["model"]}"',
            f"seed = {m['seed']}",
        ]
        if m.get("faces"):
            lines.append("faces = [" + ", ".join(f'"{f}"' for f in m["faces"]) + "]")
        lines.append(f"prompt = {toml_string(m['prompt'])}")
    MADE.write_text("\n".join(lines) + "\n")


def read_made() -> dict[str, dict]:
    if not MADE.exists():
        return {}
    return {
        m["id"]: {k: v for k, v in m.items() if k != "id"}
        for m in tomllib.loads(MADE.read_text())["image"]
    }
