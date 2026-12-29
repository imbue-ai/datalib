#!/usr/bin/env python3
"""Generate the all-day recordings of the `gpx` provider's fixture: a phone
that records from waking to midnight, on Picard's leave at home in La Barre
and a week in San Francisco, one file a day.

They are what the places map has to draw (many files through the same few
hexagons, and days out that reach further) and what a search for a place and
a time has to tell apart. Everything is invented but the towns and roads'
rough positions.

Written by the build, not checked in: `run_sync_pipeline.py` puts them in a
`daily/` folder beside the checked-in recordings. To read them:

    python3 tests/fixtures/make_gpx_fixtures.py <folder>

Every number is rounded and drawn from a seed of the day's own, so each run
writes the same bytes.
"""

from __future__ import annotations

import datetime
import math
import pathlib
import random
import sys

Point = tuple[float, float]

# La Barre, in the Haute-Saône, and what is around it.
CHATEAU = (47.4215, 6.1040)
VINES = (47.4262, 6.1121)
VILLAGE = (47.4188, 6.0968)
RIVER = (47.4095, 6.0905)
VESOUL = (47.6200, 6.1550)
BESANCON = (47.2370, 6.0240)

# San Francisco.
QUARTERS = (37.7990, -122.4660)
HEADQUARTERS = (37.8050, -122.4740)
ACADEMY = (37.7935, -122.4840)
BRIDGE = (37.8110, -122.4775)
FERRY = (37.7955, -122.3935)
SAUSALITO = (37.8590, -122.4850)
MUIR_WOODS = (37.8970, -122.5810)
PARK = (37.7690, -122.4830)

# A day is its stops: the hour it is reached, and where. The way between two
# takes the last `travel` minutes before the next.
Day = tuple[str, int, list[tuple[float, Point]], str]

DAYS: list[Day] = [
    (
        "2367-06-20",
        1,
        [(7, CHATEAU), (9, VINES), (12, CHATEAU), (16, VILLAGE), (19, CHATEAU)],
        "",
    ),
    (
        "2367-06-21",
        1,
        [
            (7, CHATEAU),
            (10, RIVER),
            (13, VILLAGE),
            (15, CHATEAU),
            (18, VINES),
            (20, CHATEAU),
        ],
        "",
    ),
    (
        "2367-06-22",
        1,
        [(7, CHATEAU), (10, VESOUL), (15, CHATEAU), (18, VINES), (20, CHATEAU)],
        "Market in Vesoul",
    ),
    (
        "2367-06-23",
        1,
        [(7, CHATEAU), (11, BESANCON), (17, VILLAGE), (19, CHATEAU)],
        "The citadel",
    ),
    (
        "2368-03-02",
        -8,
        [
            (7, QUARTERS),
            (8.5, HEADQUARTERS),
            (12, ACADEMY),
            (14, HEADQUARTERS),
            (18, QUARTERS),
        ],
        "",
    ),
    (
        "2368-03-03",
        -8,
        [
            (7, QUARTERS),
            (8.5, HEADQUARTERS),
            (13, FERRY),
            (15, HEADQUARTERS),
            (19, QUARTERS),
        ],
        "",
    ),
    (
        "2368-03-04",
        -8,
        [(7, QUARTERS), (8.5, ACADEMY), (12, PARK), (14, ACADEMY), (18, QUARTERS)],
        "",
    ),
    (
        "2368-03-05",
        -8,
        [(7, QUARTERS), (8.5, HEADQUARTERS), (17, BRIDGE), (19, QUARTERS)],
        "",
    ),
    (
        "2368-03-06",
        -8,
        [
            (8, QUARTERS),
            (10, BRIDGE),
            (12, SAUSALITO),
            (15, MUIR_WOODS),
            (19, QUARTERS),
        ],
        "Under the redwoods",
    ),
    ("2368-03-07", -8, [(9, QUARTERS), (12, PARK), (16, FERRY), (20, QUARTERS)], ""),
]

METERS_PER_DEGREE = 111_320.0
TRAVEL_HOURS = 0.75


def nudged(rng: random.Random, at: Point, meters: float) -> Point:
    spread = meters / METERS_PER_DEGREE
    return at[0] + rng.gauss(0, spread), at[1] + rng.gauss(0, spread)


def between(a: Point, b: Point, part: float) -> Point:
    """`part` of the way from `a` to `b`, by a road that bends to one side."""
    bend = 0.12 * math.sin(math.pi * part)
    d_lat, d_lng = b[0] - a[0], b[1] - a[1]
    return a[0] + part * d_lat - bend * d_lng, a[1] + part * d_lng + bend * d_lat


def points(
    rng: random.Random, stops: list[tuple[float, Point]]
) -> list[tuple[float, Point]]:
    """Every minute on the way somewhere, and every half hour at rest."""
    out: list[tuple[float, Point]] = []
    for (hour, here), (next_hour, there) in zip(
        stops, [*stops[1:], (24.0, stops[-1][1])]
    ):
        leaves = next_hour if there == here else next_hour - TRAVEL_HOURS
        at = hour
        while at < leaves:
            out.append((at, nudged(rng, here, 12)))
            at += 0.5
        if there != here:
            minutes = round(TRAVEL_HOURS * 60)
            for m in range(minutes):
                part = between(here, there, m / minutes)
                out.append((leaves + m / 60, nudged(rng, part, 5)))
    return out


def gpx(day: Day) -> str:
    date, offset, stops, named = day
    rng = random.Random(date)
    zone = datetime.timezone(datetime.timedelta(hours=offset))
    midnight = datetime.datetime.fromisoformat(date).replace(tzinfo=zone)

    def stamp(hour: float) -> str:
        at = midnight + datetime.timedelta(seconds=round(hour * 3600))
        return at.astimezone(datetime.UTC).strftime("%Y-%m-%dT%H:%M:%SZ")

    lines = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        '<gpx version="1.1" creator="Tricorder daily log" xmlns="http://www.topografix.com/GPX/1/1">',
    ]
    if named:
        far = max(stops, key=lambda s: math.dist(s[1], stops[0][1]))
        lines.append(
            f'<wpt lat="{far[1][0]:.5f}" lon="{far[1][1]:.5f}"><time>{stamp(far[0] + 1)}</time><name>{named}</name></wpt>'
        )
    lines.append(f"<trk><name>{date}</name><trkseg>")
    lines += [
        f'<trkpt lat="{lat:.5f}" lon="{lng:.5f}"><time>{stamp(hour)}</time></trkpt>'
        for hour, (lat, lng) in points(rng, stops)
    ]
    lines += ["</trkseg></trk>", "</gpx>", ""]
    return "\n".join(lines)


def write_days(folder: pathlib.Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    for day in DAYS:
        (folder / f"{day[0]}.gpx").write_text(gpx(day), encoding="utf-8")


if __name__ == "__main__":
    write_days(pathlib.Path(sys.argv[1]))
