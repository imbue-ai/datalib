"""Writes the source-support audit's viewer and its JSON as one HTML file (docs/dev/audits/source_support/README.md)."""

import argparse
import json
import pathlib

AUDIT = (
    pathlib.Path(__file__).resolve().parent.parent / "docs/dev/audits/source_support"
)
MARKER = "<!-- BAKED DATA -->"


def bake(page: str, data: str) -> str:
    if page.count(MARKER) != 1:
        raise SystemExit(f"index.html must hold {MARKER!r} exactly once")
    compact = json.dumps(json.loads(data), ensure_ascii=False, separators=(",", ":"))
    # "</" would end the <script> element early; "<\/" is the same string to JSON.
    safe = compact.replace("</", "<\\/")
    block = f'<script id="baked-data" type="application/json">{safe}</script>'
    return page.replace(MARKER, block)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "out", type=pathlib.Path, help="where to write the single HTML file"
    )
    args = parser.parse_args()
    page = (AUDIT / "index.html").read_text(encoding="utf-8")
    data = (AUDIT / "source_support.json").read_text(encoding="utf-8")
    args.out.write_text(bake(page, data), encoding="utf-8")


if __name__ == "__main__":
    main()
