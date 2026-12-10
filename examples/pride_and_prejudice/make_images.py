"""Draws the story's pictures on Modal's GPUs: first every face, from
`cast.toml`'s `avatar_style` and each person's `avatar`, by Qwen-Image;
then every scene in `images.toml`, from its `style` and `prompt`, by
Qwen-Image-Edit-2509 with the faces of its `people` given as reference
pictures, so a person looks the same in every picture. Both models are
Apache 2.0. Each picture lands at images/<id>.jpg, and `images/made.toml`
records the model, seed and whole prompt it was drawn from.

    modal run examples/pride_and_prejudice/make_images.py
    modal run examples/pride_and_prejudice/make_images.py --only darcy,pemberley_view

A picture whose record in made.toml matches what it would be drawn from
now is kept; one with no record (a placeholder) or a changed prompt is
drawn again. `--force` draws everything. A redrawn face redraws every
scene it is in.
"""

# Modal is installed only where this runs, not where it is type-checked.
# pyright: reportMissingImports=false, reportAttributeAccessIssue=false

from __future__ import annotations

import io
import sys
from pathlib import Path

import modal

sys.path.insert(0, str(Path(__file__).absolute().parent))
from pictures import (
    FACE_MODEL,
    MOST_REFERENCES,
    SCENE_MODEL,
    plan,
    read_made,
    write_made,
)

# What is kept in the repository: large enough for a card, small enough
# that 43 pictures stay a few megabytes.
FACE_SIZE = 512
SCENE_WIDTH = 1024
JPEG_QUALITY = 85

image = (
    modal.Image.debian_slim(python_version="3.12")
    .pip_install(
        # 0.36.0 is the first release with QwenImageEditPlusPipeline.
        "diffusers==0.36.0",
        "torch==2.9.1",
        "transformers==4.57.3",
        "accelerate==1.12.0",
        "sentencepiece==0.2.1",
        "pillow==12.0.0",
    )
    # The models' names, which each class loads, are pictures.py's.
    .add_local_python_source("pictures")
)
weights = modal.Volume.from_name("pride-and-prejudice-weights", create_if_missing=True)
app = modal.App("pride-and-prejudice-images", image=image)


def jpeg(picture, width: int) -> bytes:
    height = round(picture.height * width / picture.width)
    out = io.BytesIO()
    picture.convert("RGB").resize((width, height)).save(
        out, "JPEG", quality=JPEG_QUALITY
    )
    return out.getvalue()


@app.cls(gpu="H100", volumes={"/weights": weights}, timeout=3600)
class Faces:
    @modal.enter()
    def load(self):
        import torch
        from diffusers import QwenImagePipeline

        self.pipe = QwenImagePipeline.from_pretrained(
            FACE_MODEL, torch_dtype=torch.bfloat16, cache_dir="/weights"
        ).to("cuda")

    @modal.method()
    def draw(self, prompt: str, seed: int) -> bytes:
        import torch

        picture = self.pipe(
            prompt=prompt,
            negative_prompt=" ",
            width=1024,
            height=1024,
            num_inference_steps=50,
            true_cfg_scale=4.0,
            generator=torch.Generator("cuda").manual_seed(seed),
        ).images[0]
        return jpeg(picture, FACE_SIZE)


@app.cls(gpu="H100", volumes={"/weights": weights}, timeout=3600)
class Scenes:
    @modal.enter()
    def load(self):
        import torch
        from diffusers import QwenImageEditPlusPipeline

        self.pipe = QwenImageEditPlusPipeline.from_pretrained(
            SCENE_MODEL, torch_dtype=torch.bfloat16, cache_dir="/weights"
        ).to("cuda")

    @modal.method()
    def draw(
        self, prompt: str, faces: list[bytes], seed: int, width: int, height: int
    ) -> bytes:
        import torch
        from PIL import Image

        pictures = [Image.open(io.BytesIO(f)).convert("RGB") for f in faces]
        if len(pictures) > MOST_REFERENCES:
            sheet = Image.new("RGB", (FACE_SIZE * len(pictures), FACE_SIZE), "white")
            for i, p in enumerate(pictures):
                sheet.paste(p.resize((FACE_SIZE, FACE_SIZE)), (i * FACE_SIZE, 0))
            pictures = [sheet]
        picture = self.pipe(
            image=pictures or None,
            prompt=prompt,
            negative_prompt=" ",
            width=width,
            height=height,
            num_inference_steps=40,
            true_cfg_scale=4.0,
            guidance_scale=1.0,
            generator=torch.Generator("cuda").manual_seed(seed),
        ).images[0]
        return jpeg(picture, SCENE_WIDTH)


@app.local_entrypoint()
def main(only: str = "", force: bool = False):
    from story import load

    story = load()
    wanted = plan(story)
    made = read_made()
    named = {f"avatar_{n}" if n in story.people else n for n in only.split(",") if n}
    unknown = named - set(wanted)
    if unknown:
        raise SystemExit(f"no picture is {', '.join(sorted(unknown))}")

    def stale(image_id: str) -> bool:
        return force or made.get(image_id) != wanted[image_id] or image_id in named

    faces = [i for i in wanted if i.startswith("avatar_") and stale(i)]
    for image_id, picture in zip(
        faces,
        Faces().draw.starmap([(wanted[i]["prompt"], wanted[i]["seed"]) for i in faces]),
    ):
        story.images[image_id].drawn.write_bytes(picture)
        made[image_id] = wanted[image_id]
        print(f"drew {image_id}")
    write_made(made)

    scenes = [
        i
        for i in wanted
        if not i.startswith("avatar_")
        and (stale(i) or any(f in faces for f in wanted[i].get("faces", [])))
    ]
    args = []
    for image_id in scenes:
        img = story.images[image_id]
        face_bytes = [
            story.images[f].file.read_bytes() for f in wanted[image_id].get("faces", [])
        ]
        args.append(
            (
                wanted[image_id]["prompt"],
                face_bytes,
                wanted[image_id]["seed"],
                img.width,
                img.height,
            )
        )
    for image_id, picture in zip(scenes, Scenes().draw.starmap(args)):
        story.images[image_id].drawn.write_bytes(picture)
        made[image_id] = wanted[image_id]
        print(f"drew {image_id}")
    write_made(made)
