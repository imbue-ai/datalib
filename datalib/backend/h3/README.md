# `datalib_h3`: where a thing is

[H3](https://h3geo.org) cuts the globe into hexagons, at sixteen
resolutions from 0 (a hexagon the size of a continent) to 15 (about a
square metre). Each hexagon, a *cell*, is named by a 64-bit integer, and
each cell below resolution 0 has one *parent* at every coarser
resolution. [`h3o`](https://github.com/HydroniumLabs/h3o), a Rust port of
Uber's library (BSD-3-Clause), does all the geometry; this crate is the
few rules Datalib keeps on top of it.

| resolution | a cell is about | as in |
|---|---|---|
| 4 | 1,770 km² | a region |
| 6 | 36 km² | a town |
| 8 | 0.74 km² | a neighbourhood |
| 10 | 15,000 m² | a block |
| 15 | 0.9 m² | where you stood |

## The rule: keep the finest cell, search by range

**A location is stored once, as its resolution-15 cell, in an indexed
INTEGER column** (`datalib_nodes.h3`; a node keeps no other copy of where
it is). A cell at any coarser resolution is then one unbroken run of those
integers, from its first resolution-15 descendant to its last
(`finest_range`), so "everything inside this cell" is

```sql
WHERE h3 BETWEEN :first AND :last
```

which SQLite answers by walking its index from `:first` to `:last` and
nothing else. One column serves every resolution; no row stores a cell
per resolution.

## Inside a cell: by parent, not on the map

Hexagons do not nest. Seven small ones never exactly cover a big one, so
H3 assigns each cell to one parent, and "inside" in the rule above means
*descended from*. Near a cell's edge that differs from the map: for a few
percent of points, the cell the point lies in at, say, resolution 6 is
not the resolution-6 parent of the cell it lies in at resolution 15.

Two consequences, and what we do about them:

- **Every coarse cell we show is found by parent** (`ancestor`), never by
  locating the point again at that resolution. Then a photo shown "in"
  a cell is always found by searching that cell.
- **`h3:<cell>` searches by parent alone**, so it finds what the map
  counted in the cell.
- **A search that must not miss anything near an edge reaches past
  it.** The parent is always the cell the point lies in on the map or
  one of its six neighbours (fact 4), so a cell can hold points up to
  about two and a half edges from its centre. `near:` keeps every cell
  whose centre is within its radius plus three and a half edges.

## A coarser cell by bits

A cell's integer holds its resolution in bits 52–55 and one 3-bit digit
per resolution below its base cell, digit 15 lowest; a digit past the
cell's resolution is `7`. So a finest cell's ancestor at resolution `r`
is the finest cell with the resolution field set to `r` and its lowest
`3 × (15 − r)` bits set to ones: `(h3 & keep) | set` (`parent_bits`).
SQL counts rows per cell at any resolution with that expression in a
`GROUP BY`, still walking the column's index for the rows; nothing is
stored per resolution (fact 7).

## A box: covered by cells

`bbox:west,south,east,north` (GeoJSON's order) is answered by cells,
like everything else here: `box_ranges` picks the resolution at which
about 150 cells fit in the box, locates a lattice of points spaced at
half a cell's edge over it, widens what it found by one ring, and
merges the cells' ranges. It holds every node in the box and some in a
thin rim outside it. The places map reads one map tile at a time the
same way, with `cover` over the tile
(`datalib/backend/h3_tiles/README.md`).

## A circle: covered by cells

`near:lat,lng,radius` (or `near:cell,radius`, around the cell's centre)
is answered the same way: `circle_ranges` picks the resolution at which
about 2,000 cells fit in the circle, keeps the cells of a disk around
the centre whose centres are close enough (above), and merges their
ranges. It holds every node within the radius and some in a rim about a
tenth of the radius wide. That is a thousand-odd ranges; each is one
seek of the index, a few microseconds, and the rows found cost more.

## A coarser column: whole cells at its resolution

`track_cells.cell` is not a finest cell: each source keeps its tracks at the
resolution its config names. Its ranges are of cells at that resolution
(`range_at`, `merged_ranges_at`): a coarser cell asked for is the range of its
children there, and a finer one is its parent there. The integer starts with
its resolution, so tracks held at two resolutions are two runs of one index,
and `all_stored_at` is the run of one.

## The facts

Each is a test in `//datalib/backend/h3:h3_facts`, over 20,000 points
spread evenly over the globe. An `h3o` bump that moves one fails by name.

1. **Every cell's integer is positive as a signed 64-bit integer**, so a
   SQLite INTEGER column holds it in order. Among cells of one
   resolution that is also `h3o`'s order; across resolutions it is not
   (`h3o` compares as if the resolution were cleared), so a column holds
   one resolution.
2. **The resolution-15 cells inside a cell are one run of integers**,
   exactly: every point's finest cell is in the range of each of its
   ancestors, and the cells just before and after a range are outside
   the cell. That holds at the twelve pentagons too, where H3's
   numbering skips a branch.
3. **By parent and on the map disagree near the edge**: for between 2%
   and 15% of points at every resolution (about 6–7% in practice).
4. **The parent is the cell on the map or one of its neighbours.**
5. **A cell's name is 15 lowercase hex digits at every resolution**, so
   names sort as the integers do.
6. **SQLite serves `BETWEEN` on the indexed column from the index**: the
   plan is an index range search, not a table scan.
7. **A parent is the finest cell with some bits changed**,
   `(h3 & keep) | set` (`parent_bits`), at every resolution, and
   SQLite's `&` and `|` on the stored integer compute the same.
