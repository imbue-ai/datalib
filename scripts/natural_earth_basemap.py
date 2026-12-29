"""Write the places map's offline basemap from Natural Earth's GeoJSON.

Reads the four layers the card draws from a directory holding them, as
`github.com/nvkelso/natural-earth-vector`'s `geojson/` has them, and writes
`datalib/ui/src/cards/basemap/natural_earth.json`: every ring or line as a
flat list of integers, its first point in hundredths of a degree and each
later one as the step from the one before, with steps of zero dropped.

    python3 scripts/natural_earth_basemap.py <dir holding the .geojson files>

The pinned commit and each file's sha256 are in
`datalib/ui/src/cards/basemap/README.md`; update them with the output.
"""

import json
import sys
from pathlib import Path
from typing import Any

# A hundredth of a degree is about a kilometre: finer than a 1:50m map draws.
SCALE = 100

# Each layer the card draws, and the Natural Earth file it comes from.
LAYERS = {
    "land110": "ne_110m_land",
    "land50": "ne_50m_land",
    "lakes50": "ne_50m_lakes",
    "borders50": "ne_50m_admin_0_boundary_lines_land",
}

OUT = (
    Path(__file__).resolve().parent.parent
    / "datalib/ui/src/cards/basemap/natural_earth.json"
)


def encode_line(points: list[list[float]]) -> list[int]:
    """A ring or line as `[x0, y0, dx1, dy1, …]` in hundredths of a degree;
    a point that rounds onto the one before it is dropped."""
    out: list[int] = []
    px = py = 0
    for lng, lat in ((p[0], p[1]) for p in points):
        x, y = round(lng * SCALE), round(lat * SCALE)
        if out and (x, y) == (px, py):
            continue
        out.extend((x, y) if not out else (x - px, y - py))
        px, py = x, y
    return out


def lines_of(geometry: dict[str, Any]) -> list[list[list[float]]]:
    """Every ring of a polygon and every line of a line string, alike."""
    kind, coords = geometry["type"], geometry["coordinates"]
    if kind == "Polygon":
        return list(coords)
    if kind == "MultiPolygon":
        return [ring for polygon in coords for ring in polygon]
    if kind == "LineString":
        return [coords]
    if kind == "MultiLineString":
        return list(coords)
    raise ValueError(f"a {kind} is not a ring or a line")


def encode_layer(collection: dict[str, Any]) -> list[list[int]]:
    encoded = (
        encode_line(line)
        for feature in collection["features"]
        for line in lines_of(feature["geometry"])
    )
    # A ring that rounds to fewer than three points draws nothing.
    return [line for line in encoded if len(line) >= 4]


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    src = Path(argv[1])
    basemap = {
        "scale": SCALE,
        "layers": {
            name: encode_layer(json.loads((src / f"{stem}.geojson").read_text()))
            for name, stem in LAYERS.items()
        },
    }
    OUT.write_text(json.dumps(basemap, separators=(",", ":")) + "\n")
    print(f"{OUT}: {OUT.stat().st_size:,} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
