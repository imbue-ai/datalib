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
| `recording` | value of `gpx_files.recording` | the files that have it, their paths, the scan's root, the files themselves | the file, what is in it, and where each track went |

## Nodes

- **`GPX File`** is the document: its title is the name the file gives,
  else the file's own; it is dated from its first point to its last; its
  text is where each is and how many points there are.
- **`GPX Waypoint`** is under it, with its own place and time. What search
  finds it by is its name, else its comment, else its description. Many
  apps write speed and height as the description, so where there is a name
  the description is shown and not searched.
- **`GPX Route`** and **`GPX Track`** are under it, after the waypoints:
  named as the file names them, else by the file's title, with a number
  where it has several, which is also what search finds them by. A comment
  and a description are shown and not searched, as many apps write the
  figures there. Neither has a place of its own (`h3` is NULL), since it has
  thousands: where it went is in `track_cells`, for a search by place finds
  the track that was there and not the file around it. One with no points is
  a node still.
- **`GPX Segment`** is under its track: "Segment 1" and on, in the file's
  order. The page says something of each only where there are several. An
  empty `<trkseg>` is none.
- **`Folder`**: those a GPX file is in, at any depth, keyed by path. The
  recording sits in the folder of its first path and is filed under that of
  each other.

Their uuids ([`datalib_gpx::ids`](/datalib/backend/gpx/src/ids.rs)) are minted from the recording's key, and after it
the key of a waypoint's own point, or of the points of a route, a track or a
segment, made the same way ([`INGEST.md`](../gpx/INGEST.md) §"What names a
file"). So each keeps its node when the file is renamed or moved, when it is
given another name, when more is recorded, and when later points are cut.
Moving a waypoint, trimming the start of a track, or editing a route that has
no times makes another.

Each uuid begins with the time in its own key, so files, waypoints, tracks and
segments sort by when they were recorded. That is the node's `created_at`,
which is why that is kept to the second. What has no time in its key has no
time in its uuid. Two of one sort with the same key in one file are told apart by
their order.

## Where it went

`track.rs` gathers the points of a track or a route by H3 cell and stretch of time,
at the grain the render's `h3_resolution` and `time_bucket_minutes` say, and
writes a row of `track_cells` for each
([`datalib_nodes.md`](/docs/dev/datalib_nodes.md) §"Where a track went").
Route points count too, with no time.

A track that never stops in a cell for long makes the most rows: about
one for each cell it crosses. One that stays in a place makes one an hour.

## Several files of one recording

What is in each is put together, once each, and a track that several have
gets the cells of every copy; the name, and what the page says of the points,
are those of the file with the most points, since another may be an earlier
export or a part of it. While any of the files is in the folder, the deleted ones are passed
over.

`RENDER_VERSION` is in `src/organize.rs`.
