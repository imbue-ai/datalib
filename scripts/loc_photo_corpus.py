#!/usr/bin/env -S uv run python
"""Builds a folder of historical photos to test image search on, from the
Library of Congress's "Free to Use and Reuse" data package
(https://data.labs.loc.gov/free-to-use/).

It keeps the photos whose record has a date, a place with coordinates and a
rights statement of "no known restrictions" or "public domain", downloads
each one, and writes its date, place, caption, people and subjects into the
JPEG with exiftool, so that Apple Photos (or Lightroom) shows them after an
import. Beside the images it writes `photos.jsonl`, one record per photo, and
`queries.jsonl`, searches whose right answers are known: each photo's caption,
each person named in a subject heading, and each city.

    uv run python scripts/loc_photo_corpus.py --out ~/datalib-corpora/loc_photos
    uv run python scripts/loc_photo_corpus.py --out ~/datalib-corpora/loc_photos_100 --limit 100

A photo's coordinates are LOC's geocoding of the place its catalog record
names, not where the camera stood: "United States" is the middle of Kansas,
and a record naming several places is placed at the most specific one.
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import dataclasses
import hashlib
import json
import re
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path
from typing import Any

BASE = "https://data.labs.loc.gov/free-to-use"
USER_AGENT = "datalib-loc-photo-corpus/1"
PHOTO_FORMAT = "Photo, print, drawing"
FREE_RIGHTS = ("no known restrictions", "public domain")
ADDRESS_SETTLEMENTS = ("city", "town", "village", "hamlet")
PERSON_HEADING = re.compile(r"^(?P<last>[^,()]+), (?P<first>[^,()]+),--\d{4}")
MONTHS = (
    "jan",
    "feb",
    "mar",
    "apr",
    "may",
    "jun",
    "jul",
    "aug",
    "sep",
    "oct",
    "nov",
    "dec",
)
DATE_TEXT = re.compile(
    r"^\[?c?(?P<year>\d{4}) (?P<month>[A-Z][a-z]+)\.?(?: (?P<day>\d{1,2})\b)?"
)

Item = dict[str, Any]


@dataclasses.dataclass(frozen=True)
class Place:
    name: str
    latitude: float
    longitude: float
    settlement: str | None


@dataclasses.dataclass(frozen=True)
class Photo:
    id: str
    file: str
    url: str
    caption: str
    title: str
    description: str
    date: str
    date_text: str
    exif_date: str
    xmp_date: str
    places: list[Place]
    place: Place
    sets: list[str]
    subjects: list[str]
    people: list[str]
    creators: list[str]
    rights: str


def item_id(url: str) -> str:
    return url.rstrip("/").rsplit("/", 1)[-1]


def is_free(rights: list[str]) -> bool:
    return any(phrase in r.lower() for r in rights for phrase in FREE_RIGHTS)


def known_date(date: str, date_text: str) -> str | None:
    """The date as far as it is known, `1922`, `1922-06` or `1922-06-15`.
    `Date` is often the year alone where `Date_text` names the month
    (`1922 June.`, `c1888 Oct. 3`)."""
    if re.fullmatch(r"\d{4}(-\d{2}){0,2}", date) is None:
        return None
    m = DATE_TEXT.match(date_text)
    if len(date) > 4 or m is None or m.group("year") != date:
        return date
    month = m.group("month")[:3].lower()
    if month not in MONTHS:
        return date
    out = f"{date}-{MONTHS.index(month) + 1:02d}"
    return f"{out}-{int(m.group('day')):02d}" if m.group("day") else out


def exif_date(known: str) -> str:
    """The first day of what is known, at noon, so a viewer that reads the
    stamp in another zone keeps the day."""
    year, month, day = (known.split("-") + ["01", "01"])[:3]
    return f"{year}:{month}:{day} 12:00:00"


def places(item: Item) -> list[Place]:
    out: list[Place] = []
    for loc in item.get("Location") or []:
        coords = loc.get("Coordinates")
        if not coords:
            continue
        address = loc.get("Address") or {}
        settlement = next(
            (address[k] for k in ADDRESS_SETTLEMENTS if k in address), None
        )
        out.append(
            Place(loc["Full_name"], float(coords[0]), float(coords[1]), settlement)
        )
    return out


def most_specific(candidates: list[Place]) -> Place:
    """The place whose name has the most parts; the first listed on a tie."""
    return max(candidates, key=lambda p: (p.name.count(","), -candidates.index(p)))


def person(heading: str) -> str | None:
    """`Cleveland, Grover,--1837-1908` is Grover Cleveland; a heading with no
    life dates names a place or a topic."""
    m = PERSON_HEADING.match(heading)
    if m is None:
        return None
    return f"{m.group('first').strip()} {m.group('last').strip()}"


def caption(title: str) -> str:
    """A cataloger's title is in brackets; the caption drops them."""
    t = title.strip()
    if t.startswith("[") and "]" in t:
        t = t[1:].replace("]", "", 1)
    return re.sub(r"\s+", " ", t).strip(" /.")


def photo(item: Item, file: str | None) -> tuple[Photo | None, str]:
    """The photo, or None and why the item was left out."""
    if PHOTO_FORMAT not in (item.get("Original_format") or []):
        return None, "not a photo, print or drawing"
    rights = [r for r in item.get("Rights") or [] if r]
    if not is_free(rights):
        return None, "rights not stated as free"
    date_text = item.get("Date_text") or ""
    known = known_date(item.get("Date") or "", date_text)
    if known is None:
        return None, "no date to the day, month or year"
    found = places(item)
    if not found:
        return None, "no place with coordinates"
    if file is None:
        return None, "no image in the package"
    headings = item.get("Subject_headings") or []
    description = " ".join(d for d in item.get("Description") or [] if d)
    return Photo(
        id=item_id(item["Id"]),
        file=file,
        url=item["Url"],
        caption=caption(item["Title"]),
        title=item["Title"],
        description=description,
        date=item["Date"],
        date_text=date_text,
        exif_date=exif_date(known),
        xmp_date=known,
        places=found,
        place=most_specific(found),
        sets=list(item.get("Set") or []),
        subjects=list(item.get("Subjects") or []),
        people=sorted({p for h in headings if (p := person(h)) is not None}),
        creators=[c["Name"] for c in item.get("Creators") or [] if c.get("Name")],
        rights=re.sub(r"<[^>]+>|\s+", " ", rights[0]).strip(),
    ), ""


def pick(photos: list[Photo], limit: int | None) -> list[Photo]:
    """Takes from each set in turn, so a small cut still spans every set."""
    ordered = sorted(photos, key=lambda p: p.id)
    if limit is None or limit >= len(ordered):
        return ordered
    by_set: dict[str, list[Photo]] = collections.defaultdict(list)
    for p in ordered:
        by_set[p.sets[0] if p.sets else ""].append(p)
    queues = [by_set[s] for s in sorted(by_set)]
    chosen: list[Photo] = []
    while len(chosen) < limit:
        for q in queues:
            if q and len(chosen) < limit:
                chosen.append(q.pop(0))
    return sorted(chosen, key=lambda p: p.id)


def exif_tags(p: Photo, path: str) -> dict[str, Any]:
    text = p.caption if not p.description else f"{p.caption}\n\n{p.description}"
    keywords = sorted({*p.sets, *p.people, *p.subjects})
    return {
        "SourceFile": path,
        "EXIF:DateTimeOriginal": p.exif_date,
        "EXIF:CreateDate": p.exif_date,
        "EXIF:ImageDescription": text,
        "EXIF:Artist": "; ".join(p.creators),
        "EXIF:Copyright": p.rights,
        "GPS:GPSLatitude": abs(p.place.latitude),
        "GPS:GPSLatitudeRef": "N" if p.place.latitude >= 0 else "S",
        "GPS:GPSLongitude": abs(p.place.longitude),
        "GPS:GPSLongitudeRef": "E" if p.place.longitude >= 0 else "W",
        "XMP-dc:Title": p.caption,
        "XMP-dc:Description": text,
        "XMP-dc:Subject": keywords,
        "XMP-dc:Creator": p.creators,
        "XMP-dc:Rights": p.rights,
        "XMP-dc:Source": p.url,
        "XMP-photoshop:DateCreated": p.xmp_date,
        "XMP-iptcCore:Location": p.place.name,
        "IPTC:ObjectName": p.caption[:64],
        "IPTC:Caption-Abstract": text[:2000],
        "IPTC:Keywords": [k[:64] for k in keywords],
    }


def queries(photos: list[Photo]) -> list[dict[str, Any]]:
    """A caption finds its photo; a person or a city finds every photo of them."""
    out: list[dict[str, Any]] = [
        {"q": p.caption, "style": "caption", "expect": [p.id]} for p in photos
    ]
    by_person: dict[str, list[str]] = collections.defaultdict(list)
    by_city: dict[str, list[str]] = collections.defaultdict(list)
    for p in photos:
        for name in p.people:
            by_person[name].append(p.id)
        if p.place.settlement:
            by_city[p.place.settlement].append(p.id)
    out += [
        {"q": name, "style": "person", "expect": ids}
        for name, ids in sorted(by_person.items())
    ]
    out += [
        {"q": f"photos taken in {city}", "style": "place", "expect": ids}
        for city, ids in sorted(by_city.items())
    ]
    return out


# The shell: everything above is pure; everything below reads or writes.


def fetch(url: str, dest: Path) -> None:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    tmp = dest.with_suffix(dest.suffix + ".part")
    with urllib.request.urlopen(req, timeout=120) as resp, tmp.open("wb") as f:
        shutil.copyfileobj(resp, f)
    tmp.replace(dest)


def fetch_once(url: str, dest: Path) -> Path:
    if not dest.exists():
        fetch(url, dest)
    return dest


def fetch_verified(file: str, md5: str, dest: Path) -> None:
    if dest.exists() and hashlib.md5(dest.read_bytes()).hexdigest() == md5:
        return
    fetch(f"{BASE}/data/{file}", dest)
    got = hashlib.md5(dest.read_bytes()).hexdigest()
    if got != md5:
        dest.unlink()
        raise SystemExit(f"{file}: md5 {got}, the manifest says {md5}")


def first_files(manifest: dict[str, Any]) -> dict[str, tuple[str, str]]:
    """item id -> (file name, md5) of the item's first image."""
    cols: list[str] = manifest["cols"]
    rows: list[list[Any]] = manifest["rows"]
    name, item, md5 = cols.index("filename"), cols.index("item_id"), cols.index("md5")
    out: dict[str, tuple[str, str]] = {}
    for r in sorted(rows, key=lambda r: r[name]):
        out.setdefault(item_id(r[item]), (r[name], r[md5]))
    return out


def main() -> None:
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    ap.add_argument(
        "--out",
        type=Path,
        required=True,
        help="the folder to fill; reruns reuse its downloads",
    )
    ap.add_argument(
        "--limit", type=int, help="keep this many photos, taken from every set in turn"
    )
    args = ap.parse_args()
    exiftool = shutil.which("exiftool")
    if exiftool is None:
        raise SystemExit("exiftool is not on PATH; `brew install exiftool`")

    out: Path = args.out.expanduser()
    source, originals, images = out / "source", out / "originals", out / "images"
    source.mkdir(parents=True, exist_ok=True)
    originals.mkdir(exist_ok=True)
    items: list[Item] = json.loads(
        fetch_once(f"{BASE}/metadata.json", source / "metadata.json").read_text()
    )
    files = first_files(
        json.loads(
            fetch_once(f"{BASE}/manifest.json", source / "manifest.json").read_text()
        )
    )

    kept: list[Photo] = []
    dropped: collections.Counter[str] = collections.Counter()
    for item in items:
        f = files.get(item_id(item["Id"]))
        p, why = photo(item, f[0] if f else None)
        if p is None:
            dropped[why] += 1
        else:
            kept.append(p)
    chosen = pick(kept, args.limit)
    print(f"{len(items)} items: {len(kept)} usable photos, keeping {len(chosen)}")
    for why, n in dropped.most_common():
        print(f"  left out {n}: {why}")

    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        jobs = [
            pool.submit(fetch_verified, p.file, files[p.id][1], originals / p.file)
            for p in chosen
        ]
        for i, job in enumerate(concurrent.futures.as_completed(jobs), 1):
            job.result()
            if i % 100 == 0 or i == len(jobs):
                print(f"  downloaded {i}/{len(jobs)}")

    if images.exists():
        shutil.rmtree(images)
    images.mkdir()
    tags = [exif_tags(p, str(originals / p.file)) for p in chosen]
    (source / "tags.json").write_text(json.dumps(tags, indent=1))
    subprocess.run(
        [
            exiftool,
            "-q",
            "-m",
            "-charset",
            "iptc=UTF8",
            "-codedcharacterset=utf8",
            f"-json={source / 'tags.json'}",
            "-o",
            f"{images}/",
            *(t["SourceFile"] for t in tags),
        ],
        check=True,
    )
    written = sorted(x.name for x in images.iterdir())
    if written != sorted(p.file for p in chosen):
        raise SystemExit(
            f"exiftool wrote {len(written)} images, {len(chosen)} were asked for"
        )

    with (out / "photos.jsonl").open("w") as f:
        for p in chosen:
            f.write(json.dumps(dataclasses.asdict(p), ensure_ascii=False) + "\n")
    qs = queries(chosen)
    with (out / "queries.jsonl").open("w") as f:
        for q in qs:
            f.write(json.dumps(q, ensure_ascii=False) + "\n")
    styles = collections.Counter(q["style"] for q in qs)
    print(f"wrote {len(chosen)} images to {images}, {len(qs)} queries ({dict(styles)})")


if __name__ == "__main__":
    sys.exit(main())
