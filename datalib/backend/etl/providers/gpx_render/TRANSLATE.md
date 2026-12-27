# GPX: what becomes what

The raw store names the recording in each file and says where the file is
([`../gpx/INGEST.md`](../gpx/INGEST.md)); its points stay in the person's
folder, and the render reads them there.

## Functions

[`organize.rs`](src/organize.rs) is three functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | reads besides | makes |
|---|---|---|---|
| `path` | row of `gpx_paths` or `gpx_deleted_files` | | a row of `organize_in_folders` for each folder above it |
| `folder` | folder there | | its node |
| `recording` | value of `gpx_files.recording` | the files that have it, their paths, the scan's root, the files themselves | the recording, its waypoints and its track |

## Nodes

- **`GPX Track`** is the document: its title is the name the file gives,
  else the file's own; it is dated from its first point to its last; its
  text is where each is, how many points there are, and its waypoints. It
  has no place of its own (`h3` is NULL), since it has thousands: where it
  went is in `track_cells`.
- **`GPX Waypoint`** is under it, with its own place and time. What search
  finds it by is its name, else its comment, else its description. Many
  apps write speed and height as the description, so where there is a name
  the description is shown and not searched.
- **`Folder`**: those a GPX file is in, at any depth, keyed by path. The
  recording sits in the folder of its first path and is filed under that of
  each other.

Their uuids (`src/ids.rs`) are minted from the recording's key, with the
waypoint's own point after it for a waypoint: its place and time,
normalized the same way. Two waypoints of one recording at one place and
time are told apart by their order. So editing a waypoint's name keeps its
node, and moving it makes another.

## Where it went

`track.rs` gathers the points of a recording by H3 cell and stretch of time,
at the grain the render's `h3_resolution` and `time_bucket_minutes` say, and
writes a row of `track_cells` for each
([`datalib_nodes.md`](/docs/dev/datalib_nodes.md) §"Where a track went").
Route points count too, with no time.

A recording that never stops in a cell for long makes the most rows: about
one for each cell it crosses. One that stays in a place makes one an hour.

## Several files of one recording

The waypoints of each are put together, once each, and so are the cells;
the name, and what the page says of the points, are the first file's by
path. While any of the files is in the folder, the deleted ones are passed
over.

`RENDER_VERSION` is in `src/organize.rs`.
