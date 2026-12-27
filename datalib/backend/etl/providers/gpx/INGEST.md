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
[`src/gpx.rs`](src/gpx.rs), which reads one file, and `describe` in
[`src/ingest/mod.rs`](src/ingest/mod.rs), which makes its row.

## What names a file

A recording is its first and last point (`Gpx::key`), so its file may be
renamed, moved or edited in between and stay the same node. The points are
those of its tracks; of its routes where it has no track; of its waypoints
where it has neither.

- **First and last by time**, where any point has one. Some programs write
  the newest track first, and a file is the same recording whichever way it
  was written.
- **A place is rounded to five decimals**, about a meter, and **a time to
  the second, in UTC**. Another program saving the same file writes more
  digits or fewer, or the same moment on another clock.
- **A point with no time is `undated`**, and so is one whose time does not
  read as one.

Two files with one key are one recording, so an exported copy beside a
cleaned-up one makes one node with what either has. Two different
recordings that begin and end at the same second and the same meter would
be taken for one; undated routes between the same two places are the
likeliest, and are one node that lists both files.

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
