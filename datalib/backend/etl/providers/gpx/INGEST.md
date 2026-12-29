# gpx — download

Lists a folder for `*.gpx`, reads each file it has not seen, and records
what names the recording in it. The store holds no points, and no copy of
a file unless the person asked to keep those they delete. The options, what
is left out, and each table's columns are on the source's page,
[`docs/user/sources/gpx.md`](/docs/user/sources/gpx.md) (`datalib-step help
gpx`). What becomes of a file is in
[`../gpx_render/TRANSLATE.md`](../gpx_render/TRANSLATE.md).

The scan, what it does when part of it fails, and what it does about files
that are gone are the shared engine's
([`etl/files/README.md`](/datalib/backend/etl/files/README.md) §"A folder
indexed in place"). What is this source's own is
[`datalib_gpx`](/datalib/backend/gpx/src/file.rs), which reads one file, and `describe` in
[`src/ingest/mod.rs`](src/ingest/mod.rs), which makes its row.

## What names a file

A recording is its first point (`Gpx::key`), so its file may be renamed,
moved, edited later on, or written again with more recorded, and stay the
same node. The points are those of its tracks; of its routes where it has no
track; of its waypoints where it has neither.

- **First by time**, where any point has one. Some programs write the
  newest track first, and a file is the same recording whichever way it was
  written.
- **A time is taken to the second, in UTC, and the place beside it to three
  decimals**, about 110 m. The time does nearly all of the telling apart. The
  finer a place is kept, the more often another program's rounding moves it
  to the next one: at five decimals, saving a file again with six changed one
  point in seventeen.
- **A lone point with no time keeps four decimals**, about 11 m, since its
  place is all there is to tell it by: a waypoint with no time, most often.
- **Several points with no times are named by all of them**, as places to
  three decimals, hashed. Two plans that leave from one place, or run between
  the same two, would otherwise be one. So editing such a route makes another.
  Points that all have the same time count as having none: a program stamped
  them when it wrote the file.

Two files with one key are one recording, so an exported copy beside a
cleaned-up one makes one node with what either has, and so does an earlier
export beside a later one. Two recorders started in the same second within
about 110 m would be taken for one. A trim of the beginning makes another
recording.

A file with no point in it is named by the hash of its bytes.

## What is read

`trkpt`, `rtept` and `wpt`, wherever GPX 1.0 or 1.1 puts them, in any
namespace. `extensions` are passed over, so a name inside one is not the
waypoint's. Of a track or a route, its `name`, `cmt`, `desc` and `type` too.
A point with no latitude and longitude on the globe is left out
and counted (`unplaced`); one with a time that does not read as one is kept
without it and counted (`misdated`). The render turns both counts into
problems on the recording, since it is what reads the file for its points.

A file that is not XML, is not GPX, or ends partway is a
`gpx_paths:<path>` problem.

## Fixtures

`tests/fixtures/gpx_tng/` is made up: its `README.md` says what each file is
there for.
