"""Elizabeth's GPS tracks, a folder of `.gpx` files: each of her walks as
Garmin Connect exports one, her journeys as a phone's tracker records
them, and a route she planned. The story gives the places a way passes;
the bends between them are made up here, the same on every build.
"""

from __future__ import annotations

import math
import random
import xml.etree.ElementTree as ET
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from itertools import pairwise
from pathlib import Path

from story import Beat, Stop, Story

GPX = "http://www.topografix.com/GPX/1/1"
TRACK_POINT = "http://www.garmin.com/xmlschemas/TrackPointExtension/v1"
ET.register_namespace("", GPX)
ET.register_namespace("gpxtpx", TRACK_POINT)

METRES_A_DEGREE = 111_195.0
# How much further a road is than the straight lines between its stops.
ROAD = 1.15
# A bend is no shorter than this share of the whole way.
FINEST = 1 / 150

LatLon = tuple[float, float]


@dataclass
class Point:
    lat: float
    lon: float
    at: datetime


def metres(a: LatLon, b: LatLon) -> float:
    east = (b[1] - a[1]) * math.cos(math.radians((a[0] + b[0]) / 2))
    return math.hypot(b[0] - a[0], east) * METRES_A_DEGREE


def length(way: list[LatLon]) -> float:
    return sum(metres(a, b) for a, b in pairwise(way))


def _bent(
    a: LatLon, b: LatLon, bend: float, finest: float, rnd: random.Random
) -> list[LatLon]:
    """The way from `a` up to `b`, its middle moved aside, and the middle
    of each half, down to stretches of `finest` metres."""
    if metres(a, b) <= finest:
        return [a]
    aside = rnd.uniform(-1, 1) * bend
    narrow = math.cos(math.radians(a[0]))
    middle = (
        (a[0] + b[0]) / 2 + (b[1] - a[1]) * narrow * aside,
        (a[1] + b[1]) / 2 - (b[0] - a[0]) / narrow * aside,
    )
    return _bent(a, middle, bend, finest, rnd) + _bent(middle, b, bend, finest, rnd)


def winding(stops: list[LatLon], far: float, seed: str) -> tuple[list[LatLon], list]:
    """A way through `stops` that is `far` metres long, and how far along
    it each stop is."""
    straight = length(stops)
    if not 1.02 <= far / straight <= 1.6:
        raise SystemExit(
            f"{seed}: {far:.0f} m long, and its stops are {straight:.0f} m apart in "
            "straight lines; a way is 1.02 to 1.6 times that"
        )

    def through(bend: float) -> tuple[list[LatLon], list[float]]:
        rnd = random.Random(seed)
        way: list[LatLon] = []
        along = [0.0]
        for a, b in pairwise(stops):
            leg = _bent(a, b, bend, straight * FINEST, rnd)
            way += leg
            along.append(along[-1] + length([*leg, b]))
        return [*way, stops[-1]], along

    low, high = 0.0, 0.6
    for _ in range(40):
        bend = (low + high) / 2
        if through(bend)[1][-1] < far:
            low = bend
        else:
            high = bend
    return through(low)


def walked(
    way: list[LatLon], start: datetime, end: datetime, every: int
) -> list[Point]:
    """Where someone was every `every` seconds, going the whole of `way`
    at one pace."""
    seconds = (end - start).total_seconds()
    pace = length(way) / seconds
    out = []
    at, leg, before = 0.0, 0, 0.0
    while at < seconds:
        while (
            leg < len(way) - 2 and before + metres(way[leg], way[leg + 1]) < at * pace
        ):
            before += metres(way[leg], way[leg + 1])
            leg += 1
        a, b = way[leg], way[leg + 1]
        share = min(1.0, (at * pace - before) / metres(a, b))
        lat, lon = (p + (q - p) * share for p, q in zip(a, b))
        out.append(Point(lat, lon, start + timedelta(seconds=at)))
        at += every
    return [*out, Point(*way[-1], end)]


# ── Writing GPX ─────────────────────────────────────────────────────


def _add(parent: ET.Element, tag: str, says: str | None = None, **more) -> ET.Element:
    out = ET.SubElement(parent, f"{{{GPX}}}{tag}", more)
    out.text = says
    return out


def _stamp(at: datetime) -> str:
    return at.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%S.000Z")


def _place(parent: ET.Element, tag: str, lat: float, lon: float) -> ET.Element:
    return _add(parent, tag, lat=f"{lat:.6f}", lon=f"{lon:.6f}")


def _gpx(creator: str) -> ET.Element:
    return ET.Element(f"{{{GPX}}}gpx", creator=creator, version="1.1")


def _write(gpx: ET.Element, out: Path) -> None:
    out.parent.mkdir(parents=True, exist_ok=True)
    ET.indent(gpx)
    ET.ElementTree(gpx).write(out, encoding="UTF-8", xml_declaration=True)


def _said(b: Beat) -> str | None:
    text = b.get("description")
    return " ".join(text.split()) if text else None


def write_walk(story: Story, b: Beat, activity: int, out: Path) -> None:
    """As Garmin Connect's "Export to GPX" writes an activity: its name,
    its type, and her heart rate at each point."""
    begins = story.spot(b)
    if begins is None:
        raise SystemExit(f"{b.where}: a walk needs a `place` to begin at")
    stops = [(begins.lat, begins.lon), *story.way(b)]
    way, _ = winding(stops, float(b.need("km")) * 1000, b.need("name"))
    end = b.at + timedelta(minutes=float(b.need("minutes")))
    gpx = _gpx("Garmin Connect")
    about = _add(gpx, "metadata")
    link = _add(about, "link", href="connect.garmin.com")
    _add(link, "text", "Garmin Connect")
    _add(about, "time", _stamp(b.at))
    track = _add(gpx, "trk")
    _add(track, "name", b.need("name"))
    _add(track, "type", b.get("type", "walking"))
    segment = _add(track, "trkseg")
    usual, most = float(b.need("avg_hr")), float(b.need("max_hr"))
    for p in walked(way, b.at, end, every=10):
        point = _place(segment, "trkpt", p.lat, p.lon)
        _add(point, "time", _stamp(p.at))
        # Highest half way, and as far below its average at both ends.
        share = (p.at - b.at) / (end - b.at)
        beats = usual - (most - usual) * math.cos(2 * math.pi * share)
        extensions = _add(point, "extensions")
        more = ET.SubElement(extensions, f"{{{TRACK_POINT}}}TrackPointExtension")
        ET.SubElement(more, f"{{{TRACK_POINT}}}hr").text = str(round(beats))
    _write(gpx, out / "Garmin Connect" / f"activity_{activity}.gpx")


@dataclass
class Stage:
    """A stretch she did without a rest."""

    stops: list[Stop]
    start: datetime
    end: datetime


def _stages(b: Beat, stops: list[Stop]) -> list[Stage]:
    """One stage ends, and the next begins, where a stop says when she left
    it again."""
    stages = []
    start, passed = b.at, [stops[0]]
    for stop in stops[1:]:
        passed.append(stop)
        if stop.leave is None and stop is not stops[-1]:
            continue
        if stop.arrive is None:
            raise SystemExit(f"{b.where}: a stage ends at a stop with an `arrive`")
        stages.append(Stage(passed, start, stop.arrive))
        start, passed = stop.leave or stop.arrive, [stop]
    return stages


def write_journey(story: Story, b: Beat, out: Path) -> None:
    """One track, a segment for each stage of it, and a waypoint at every
    stop she had something to say about."""
    stops = story.stops(b)
    marks: list[tuple[Stop, datetime]] = []
    segments = []
    for n, stage in enumerate(_stages(b, stops)):
        places = [(s.lat, s.lon) for s in stage.stops]
        way, along = winding(places, length(places) * ROAD, f"{b.need('name')} {n}")
        segments.append(walked(way, stage.start, stage.end, every=60))
        seconds = (stage.end - stage.start).total_seconds()
        for stop, far in zip(stage.stops, along):
            if n == 0 or stop is not stage.stops[0]:
                passed = round(seconds * far / along[-1])
                marks.append((stop, stage.start + timedelta(seconds=passed)))
    gpx = _gpx("Post-chaise Tracker")
    about = _add(gpx, "metadata")
    _add(about, "name", b.need("name"))
    _add(about, "time", _stamp(b.at))
    for stop, at in marks:
        if stop.note:
            mark = _place(gpx, "wpt", stop.lat, stop.lon)
            _add(mark, "time", _stamp(at))
            _add(mark, "name", stop.name)
            _add(mark, "desc", stop.note)
    track = _add(gpx, "trk")
    _add(track, "name", b.need("name"))
    if said := _said(b):
        _add(track, "desc", said)
    for points in segments:
        segment = _add(track, "trkseg")
        for p in points:
            _add(_place(segment, "trkpt", p.lat, p.lon), "time", _stamp(p.at))
    _write(gpx, out / b.need("folder") / f"{b.at:%Y-%m-%d} {b.need('name')}.gpx")


def write_route(story: Story, b: Beat, out: Path) -> None:
    """Where she meant to go: stops with no times."""
    gpx = _gpx("Post-chaise Tracker")
    route = _add(gpx, "rte")
    _add(route, "name", b.need("name"))
    if said := _said(b):
        _add(route, "desc", said)
    for stop in story.stops(b):
        _add(_place(route, "rtept", stop.lat, stop.lon), "name", stop.name)
    _write(gpx, out / b.need("folder") / f"{b.need('name')}.gpx")


def write_tracks(story: Story, activities: list[int], out: Path) -> None:
    """`activities` are Garmin's numbers for her walks, in their order."""
    for b, activity in zip(story.of_kind("walk"), activities, strict=True):
        write_walk(story, b, activity, out)
    for b in story.of_kind("journey"):
        write_journey(story, b, out)
    for b in story.of_kind("route"):
        write_route(story, b, out)
