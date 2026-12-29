# `datalib_h3_tiles`: H3 cells as web map tiles

The places map (`ui/src/cards/PlacesCard.ce.vue`) is drawn by
[MapLibre GL JS](https://maplibre.org), which asks for the world in
square tiles named `z/x/y`: zoom `z` cuts the Web Mercator square into
`2^z × 2^z` tiles, numbered from the north-west corner. This crate
answers one such tile with the H3 cells (`datalib/backend/h3/README.md`)
that reach into it, how many of a search's nodes each holds and how many
recorded tracks went through it, as a
[Mapbox Vector Tile](https://github.com/mapbox/vector-tile-spec) (MVT),
the format MapLibre reads. The index applet serves it at

```
GET /applet/unified_grid_and_search_index/cells/{z}/{x}/{y}?q=<search>&detail=<n>&tracks=<true|false>
```

(`applets/src/unified_grid_and_search_index/tiles.rs`). The URL names a
fixed tile and the search, nothing about the screen, so MapLibre keeps
each tile it fetched and panning back to a place it has drawn sends no
request.

With `tracks=true` it also counts the recorded tracks the search finds in the
cells they went through (`unified_grid_and_search_index/src/tracks.rs`); the
map leaves that out when a person turns them off. One tile holds both, since
the number in a cell adds them up. A track is held in cells of
one resolution (`docs/dev/datalib_nodes.md` §"Where a track went"), so a zoom
that would draw finer ones draws those. Zoomed out, every row in the tile is
read: 0.5 s for 1.4 million, 14 years of days, and the tile waits for it.

## What a tile holds

Three layers, each feature carrying `cell` (the cell's 15 hex digits, as
`h3:` takes it) and `count`:

- **`cells`**: the outline of each cell with nodes in it, a polygon. A cell
  that crosses a tile's edge is in both tiles, whole, with its full count;
  MapLibre clips it to each.
- **`tracks`**: the same for each cell that tracks went through.
- **`labels`**: a point at a cell's centre, only in the one tile the
  centre falls in, so each number is drawn once. The number is the cell's
  nodes and the tracks through it, what a search for `h3:<cell>` finds
  (`numbers`). A track counts in every cell it went through. Zoomed in past
  the tracks' own resolution, a cell of theirs that holds finer numbered ones
  has no number, and its tracks count in each of those.

## The resolution is the zoom's

`resolution_for_zoom` takes the resolution whose average cell is nearest
3,000 square pixels on screen at the equator (some 300 cells on a
1200×800 map), goes one resolution finer, a seventh of the area
(cells about 430 square pixels, some 20 across), and then moves finer
or coarser by `detail`, which the card's Finer and Coarser buttons set.
It depends on the zoom alone, never on the tile, so neighbouring tiles
draw the same cells and their outlines meet. The cost is that cells
look larger toward the poles, where Web Mercator stretches the map.

## Which cells, and how they are counted

`ranges_touching` covers the tile's box with `datalib_h3::cover`, which
holds every cell that reaches into the box and the ring around those;
on the top and bottom rows the box runs to the poles, past the edge of
the Mercator square. It covers at the 300-cell resolution above, or the
drawn one where that is coarser: `cover` places a test point every half
cell edge across the box, and at the drawn resolution a tile would take
some 7,000, and 50,000 once Finer is pressed, past the 20,000 it
allows. A finer cell reaching into the box has its parent among the
covered cells or the ring around them, so the covered cells'
`finest_range`s, merged, hold every drawn cell whole.
The applet counts the search's nodes per cell with the bitwise parent
(`datalib_h3::parent_bits`) in one `GROUP BY`, walking the `h3` column's
index over those ranges only.

## Drawing a cell in a tile

`encode` writes each outline in tile coordinates, `0..4096` across the
tile:

- **Across the antimeridian** a cell's corners are taken on the same
  side as its centre, and the whole cell is moved to the copy of the
  world nearest the tile, so a cell near ±180° stays one hexagon.
- **Winding**: an outer ring is written so its area, by the shoelace
  formula in tile coordinates (y down), is positive, as the spec asks.
- A ring that rounds to fewer than three distinct points is left out.

`vector_tile.proto` is the spec's schema (version 2.1), written out with
only what a tile here uses; prost compiles it. `read_layer` reads a
layer back, for tests.
