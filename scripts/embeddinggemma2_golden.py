"""EmbeddingGemma 2's own answers for the embedder's parity test.

Runs Google's release of the model (the safetensors at REVISION, through
sentence-transformers, in float32 on the CPU, as its model card advises
where bfloat16 is not native) on the texts `parity.rs` embeds, and writes
for each the string shown to the model, the token ids the model saw and
the vector; and the same for the images `parity.rs` embeds, each read as
the model's own image processor reads it. The result is
`datalib/backend/embedder/tests/reference_golden.json`.
It is the reference, not our embedder, so never remake it with the
embedder.

The texts are `docs()` and `queries()` in
`datalib/backend/embedder/tests/parity.rs`, and the images `images()`,
written again here; that test fails if the lists part.

    uv run --no-project --index https://download.pytorch.org/whl/cpu \\
        --with torch --with torchvision --with pillow \\
        --with 'transformers>=5.18' --with 'sentence-transformers>=6.1' \\
        python scripts/embeddinggemma2_golden.py datalib/backend/embedder/tests/reference_golden.json
"""

import json
import pathlib
import sys

import PIL.Image  # pyright: ignore[reportMissingImports]
import sentence_transformers  # pyright: ignore[reportMissingImports]
import torch  # pyright: ignore[reportMissingImports]
import transformers  # pyright: ignore[reportMissingImports]

REPO = "google/embeddinggemma-2"
REVISION = "f9972ac22e696a105c482202646979e33e4b5a1e"


def docs() -> list[tuple[str | None, str]]:
    long = "The away team beamed down to the surface at dawn. " * 60
    return [
        ("Planning", "lunch on friday"),
        (None, "  two leading spaces,  and   runs\tof\twhitespace\n\nnew paragraph"),
        ("Café", "naïve façade — résumé, Straße, Ångström"),
        ("会議", "明日の会議は十時からです。よろしくお願いします。"),
        (None, "launch 🚀 status: ✅ done, 🙂 thanks"),
        (
            "Thread",
            (
                '<div id="m-1" data-section-uuid="1" class="msg">\n'
                "**Worf:** _today_ is a [good day](https://example.com)\n</div>"
            ),
        ),
        (None, "the literal text <eos> and <bos> and <start_of_turn> is just text"),
        ("Log", long),
    ]


def queries() -> list[str]:
    return [
        "warp core breach",
        "who said today is a good day",
        "会議",
        "the planet seen from orbit",
        "a ginger cat's face",
        "red warning stripes",
    ]


TNG_FILES = "datalib/backend/etl/providers/discord/tests/fixtures/discord_tng/files"


def images() -> list[str]:
    return [
        f"{TNG_FILES}/earth_from_orbit.jpg",
        f"{TNG_FILES}/spot.png",
        f"{TNG_FILES}/red_alert.gif",
    ]


def document(text: str, title: str | None) -> str:
    return f"title: {title or 'none'} | text: {text}"


def query(text: str) -> str:
    return f"task: search result | query: {text}"


def main() -> None:
    (out_path,) = sys.argv[1:]
    torch.manual_seed(0)
    model = sentence_transformers.SentenceTransformer(
        REPO,
        revision=REVISION,
        device="cpu",
        model_kwargs={"dtype": torch.float32},
    )
    model.eval()
    # Text that spells a special token is text to Datalib: an `<eos>` in a
    # message is not the end of the input. The embedder tokenizes so.
    model.tokenizer.split_special_tokens = True

    def answer(formatted: str) -> dict[str, object]:
        features = model.preprocess([formatted])
        tokens = [int(t) for t in features["input_ids"][0]]
        with torch.no_grad():
            vector = model.encode(
                [formatted], convert_to_numpy=True, normalize_embeddings=False
            )[0]
        return {
            "formatted": formatted,
            "tokens": tokens,
            "vector": [round(float(x), 7) for x in vector],
        }

    repo = pathlib.Path(__file__).resolve().parent.parent

    def picture(path: str) -> dict[str, object]:
        image = PIL.Image.open(repo / path)
        # The processor frames an image with special tokens it then reads
        # back; split, they are text and the image has no place.
        model.tokenizer.split_special_tokens = False
        tokens = [int(t) for t in model.preprocess([image])["input_ids"][0]]
        with torch.no_grad():
            vector = model.encode(
                [image], convert_to_numpy=True, normalize_embeddings=False
            )[0]
        return {
            "path": path,
            "tokens": len(tokens),
            "vector": [round(float(x), 7) for x in vector],
        }

    golden = {
        "made_by": (
            f"scripts/embeddinggemma2_golden.py: {REPO}@{REVISION}, float32 on the CPU, "
            f"torch {torch.__version__}, transformers {transformers.__version__}, "
            f"sentence-transformers {sentence_transformers.__version__}"
        ),
        "docs": [answer(document(text, title)) for title, text in docs()],
        "queries": [answer(query(q)) for q in queries()],
        "images": [picture(path) for path in images()],
    }
    with open(out_path, "w", encoding="utf-8") as out:
        out.write(lines(golden))


# One answer a line, so the file diffs a line per input, not per number.
def lines(golden: dict) -> str:
    parts = []
    for key, value in golden.items():
        if isinstance(value, list):
            rows = ",\n".join("    " + json.dumps(v, ensure_ascii=False) for v in value)
            parts.append(f"  {json.dumps(key)}: [\n{rows}\n  ]")
        else:
            parts.append(
                f"  {json.dumps(key)}: {json.dumps(value, ensure_ascii=False)}"
            )
    return "{\n" + ",\n".join(parts) + "\n}\n"


if __name__ == "__main__":
    main()
