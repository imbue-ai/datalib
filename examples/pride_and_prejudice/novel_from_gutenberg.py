"""Turns Project Gutenberg's plain text of *Pride and Prejudice* (eBook
#1342, the 1894 George Allen edition) into the three volumes of 1813 as
Markdown notes, one heading per chapter, so a link can name a chapter.

Usage: novel_from_gutenberg.py <pg1342.txt> <out_dir>

What it drops: Gutenberg's header, licence and footer, the 1894 preface
and front matter, and the illustrations' captions. What it keeps is
Austen's text, as that edition printed it.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

from story import VOLUMES

CHAPTER = re.compile(r"^\s*(?:CHAPTER|Chapter) ([IVXL]+)\.?\]?\s*$")
ROMAN = {"I": 1, "V": 5, "X": 10, "L": 50}


def roman(s: str) -> int:
    values = [ROMAN[c] for c in s]
    return sum(
        -v if i + 1 < len(values) and v < values[i + 1] else v
        for i, v in enumerate(values)
    )


def without_illustrations(text: str) -> str:
    """Cut every `[Illustration…]`, whose caption may hold brackets of
    its own and run over several lines."""
    out, i = [], 0
    while (start := text.find("[Illustration", i)) >= 0:
        out.append(text[i:start])
        depth, j = 0, start
        while j < len(text):
            depth += {"[": 1, "]": -1}.get(text[j], 0)
            j += 1
            if depth == 0:
                break
        i = j
    out.append(text[i:])
    return "".join(out)


def quoted(paragraph: str) -> str:
    """A letter the book sets in from the margin, as a blockquote rather
    than the code block Markdown makes of an indented paragraph."""
    lines = paragraph.split("\n")
    if all(line.startswith("    ") for line in lines):
        return "\n".join("> " + line.strip() for line in lines)
    return paragraph


def chapters(raw: str) -> dict[int, str]:
    text = raw.replace("\r\n", "\n")
    body = text.split("*** START OF THE PROJECT GUTENBERG EBOOK", 1)[1].split("\n", 1)[
        1
    ]
    body = body.split("*** END OF THE PROJECT GUTENBERG EBOOK", 1)[0]
    # The first chapter's heading sits inside the title page's illustration.
    first = body.index("It is a truth universally acknowledged")
    found: dict[int, list[str]] = {1: []}
    current = 1
    for line in body[first:].split("\n"):
        m = CHAPTER.match(line)
        if m:
            current = roman(m.group(1))
            found[current] = []
            continue
        found[current].append(line)
    out = {}
    for n, lines in found.items():
        chapter = without_illustrations("\n".join(lines))
        chapter = chapter.split("CHISWICK PRESS", 1)[0]
        chapter = re.sub(r"/\* *(?:NIND|RIGHT|CENTER)? *(.*?) *\*/", r"\1", chapter)
        chapter = re.sub(r"[ \t]+\n", "\n", chapter)
        chapter = re.sub(r"\n{3,}", "\n\n", chapter).strip()
        out[n] = "\n\n".join(
            quoted(p) for p in chapter.removesuffix("THE END").strip().split("\n\n")
        )
    if sorted(out) != list(range(1, 62)):
        raise SystemExit(f"found chapters {sorted(out)}, wanted 1 to 61")
    return out


def main(src: str, out_dir: str) -> None:
    found = chapters(Path(src).read_text(encoding="utf-8"))
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    for volume, first, last in VOLUMES:
        parts = [
            "---",
            f"title: Pride and Prejudice, Volume {volume}",
            "author: Jane Austen",
            "published: 1813-01-28",
            f"chapters: {first}–{last}",
            "---",
            "",
            f"# Volume {volume}",
            "",
        ]
        for n in range(first, last + 1):
            parts += [f"## Chapter {n}", "", found[n], ""]
        (out / f"Volume {volume}.md").write_text("\n".join(parts))


if __name__ == "__main__":
    main(*sys.argv[1:])
