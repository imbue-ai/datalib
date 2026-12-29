"""Draws the story's pictures on Modal's GPUs with Qwen-Image-2.1, in three
stages: the family's photograph (`cast.toml`'s `[portrait]`); every face,
the family's cut out of that photograph and everyone else's from words;
then every scene in `images.toml`, given the faces of its `people`, so a
person looks the same in every picture. Each picture lands at
images/<id>.jpg, and `images/made.toml` records the model, seed, pictures
given and whole prompt it was drawn from.

    modal run examples/pride_and_prejudice/make_images.py
    modal run examples/pride_and_prejudice/make_images.py --only darcy,pemberley_view

A picture whose record in made.toml matches what it would be drawn from
now is kept; one with no record (a placeholder) or a changed prompt is
drawn again, and so is every picture drawn from one that was. `--only`
draws just the pictures it names, up to date or not, and leaves the ones
drawn from them for the next run. `--force` draws everything. The same
seed and prompt give a close picture again, not the same one.
"""

# Modal is installed only where this runs, not where it is type-checked.
# pyright: reportMissingImports=false, reportAttributeAccessIssue=false

from __future__ import annotations

import io
import sys
from datetime import datetime
from pathlib import Path

import modal

sys.path.insert(0, str(Path(__file__).absolute().parent))
from pictures import MODEL, PORTRAIT_WIDTH, plan, read_drawn, read_made, write_made

# What is kept in the repository. A face is the top middle of its picture,
# where the head is; the family's photograph stays full size, since every
# family face is drawn from it.
FACE_SIZE = 512
FACE_CROP = 0.75
SCENE_WIDTH = 1024
JPEG_QUALITY = 85

image = (
    modal.Image.debian_slim(python_version="3.12")
    .apt_install("git")
    .pip_install(
        # QwenImage21Pipeline is in no diffusers release yet.
        "git+https://github.com/huggingface/diffusers@7db8167bea15e9ee2db2dc23d0436ddfa6f719a8",
        "torch==2.9.1",
        "torchvision==0.24.1",
        "transformers==5.27.0",
        "accelerate==1.12.0",
        "sentencepiece==0.2.1",
        "pillow==12.0.0",
    )
    .add_local_python_source("pictures")
)
weights = modal.Volume.from_name("pride-and-prejudice-weights", create_if_missing=True)
app = modal.App("pride-and-prejudice-images", image=image)


def jpeg(picture, width: int, face: bool) -> bytes:
    if face:
        side = round(min(picture.size) * FACE_CROP)
        left = (picture.width - side) // 2
        picture = picture.crop((left, 0, left + side, side))
    height = round(picture.height * width / picture.width)
    out = io.BytesIO()
    picture.convert("RGB").resize((width, height)).save(
        out, "JPEG", quality=JPEG_QUALITY
    )
    return out.getvalue()


# One container at a time: the first downloads the weights (about 60 GB)
# into the volume, and two would each download them.
@app.cls(gpu="H100", volumes={"/weights": weights}, timeout=3600, max_containers=1)
class Draw:
    @modal.enter()
    def load(self):
        import torch
        from diffusers import QwenImage21Pipeline

        self.pipe = QwenImage21Pipeline.from_pretrained(
            MODEL, torch_dtype=torch.bfloat16, cache_dir="/weights"
        ).to("cuda")

    @modal.method()
    def draw(
        self,
        prompt: str,
        references: list[bytes],
        seed: int,
        width: int,
        height: int,
        out_width: int,
        face: bool,
    ) -> bytes:
        import torch
        from PIL import Image

        pictures = [Image.open(io.BytesIO(r)).convert("RGB") for r in references]
        given = {}
        if pictures:
            given["image"] = pictures if len(pictures) > 1 else pictures[0]
        picture = self.pipe(
            prompt=prompt,
            width=width,
            height=height,
            num_inference_steps=40,
            generator=torch.Generator("cuda").manual_seed(seed),
            **given,
        ).images[0]
        return jpeg(picture, out_width, face)


def stage(image_id: str) -> int:
    if image_id.startswith("portrait_"):
        return 0
    return 1 if image_id.startswith("avatar_") else 2


@app.local_entrypoint()
def main(only: str = "", force: bool = False):
    from story import load

    story = load()
    wanted = plan(story)
    made, when = read_made(), read_drawn()
    named = {f"avatar_{n}" if n in story.people else n for n in only.split(",") if n}
    unknown = named - set(wanted)
    if unknown:
        raise SystemExit(f"no picture is {', '.join(sorted(unknown))}")

    drawn: set[str] = set()
    for n in range(3):
        todo = [
            i
            for i in wanted
            if stage(i) == n
            and (
                i in named
                if named
                else force
                or made.get(i) != wanted[i]
                or any(r in drawn for r in wanted[i].get("references", []))
            )
        ]
        args = []
        for image_id in todo:
            img = story.images[image_id]
            face = image_id.startswith("avatar_")
            out_width = PORTRAIT_WIDTH if n == 0 else FACE_SIZE if face else SCENE_WIDTH
            references = [
                story.images[r].file.read_bytes()
                for r in wanted[image_id].get("references", [])
            ]
            args.append(
                (
                    wanted[image_id]["prompt"],
                    references,
                    wanted[image_id]["seed"],
                    img.width,
                    img.height,
                    out_width,
                    face,
                )
            )
        for image_id, picture in zip(todo, Draw().draw.starmap(args)):
            story.images[image_id].drawn.write_bytes(picture)
            made[image_id] = wanted[image_id]
            when[image_id] = datetime.now().astimezone().replace(microsecond=0)
            drawn.add(image_id)
            print(f"drew {image_id}", flush=True)
        write_made(made, when)
