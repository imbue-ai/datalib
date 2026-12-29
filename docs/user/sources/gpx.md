# GPS tracks (`gpx`)

## GPS Tracks (Local)

`type = "gpx"` — a folder of GPX files on disk (`fswalk.path`), and every
folder in it. The files stay where they are. Datalib reads each one, and
finds each track in it by its name, by where it went, and by when.

`fswalk.path` is the folder to scan, and the only setting a source needs.
The ingest step's other options:

- `ignore`: gitignore-style patterns left out of the scan. Default: none.
- `max_bytes`: files larger than this are not read, in bytes or as a
  string such as `"1 GB"`. Default 256 MiB, about two million points; `0`
  is refused.
- `when_deleted_upstream`: what becomes of a file you delete from the
  folder. `"delete_local_copy"`, the default, removes it from Datalib at
  the next sync. `"keep_local_copy"` keeps it, marked as deleted, and to be
  able to, copies every file in the folder into the library
  ([`deleted_upstream.md`](../../dev/deleted_upstream.md)).

The render step has two, which say how finely a track is indexed. Changing
either indexes every file again, at the next sync:

- `h3_resolution`: the size of the [H3](https://h3geo.org) cells, from 0 to
  15. Default 9, hexagons about 350 m across. Each step finer makes them a
  seventh the area.
- `time_bucket_minutes`: how long a stretch of time one entry of the index
  covers, from 1 to 1440 (a day). Default 60.

```toml
[[steps]]
id = "gpx/render_markdown"
command = "datalib-step run render_markdown gpx"
network = "none"
inputs = ["gpx/ingest"]
reads = "pinned"

[steps.params]
h3_resolution = 9
time_bucket_minutes = 60
```

### Finding where you were, and when

- `near:44.43,-110.59,2km` finds every track that passed within 2 km.
- `near:44.43,-110.59,2km after:2024-06-01 before:2024-07-01` finds those
  that were there in June. The place and the time have to hold of the same
  part of the track: one that began nearby in May and was elsewhere in
  June is not found.
- `kind:"GPX Track" after:2024-06-01 before:2024-06-02` finds what was being
  recorded that day, however long before it began.
- `kind:"GPX Waypoint" near:…` finds the points you named.
- `kind:"GPX Route" near:…` finds the routes planned through there.

[`searching.md`](../searching.md) §"Where it was" has the rest.

### Seeing where you went

A GPX file opens as a map of it, from the Library, a search or a link. Its
tracks and waypoints are listed beside the map. The bar under it is the time
selected, which is lit on the map: drag either end, drag the bar to move
both, or click a track to select its time. Click a line to see when you were
there and how fast. A track, a route, a segment or a waypoint opens the same
map on itself, and the link beside each copies its address. The file's page
is the tab beside the map's.

The points are read from the file, so a file you have changed since the last
sync is not drawn until the next. The map underneath is outlines that come
with the app, or OpenStreetMap's, by the same switch as the places map's.

### Limitations

- **A track is found by cell, not to the meter.** A search for a place takes in every index cell the place touches, so a track that passed up to a cell away (about 350 m at the default) can be found too. In time it is exact to within one entry: the first and last moment the track was in the cell during that hour. Cause: Datalib's own implementation. `h3_resolution` and `time_bucket_minutes` change it, at the cost of a larger index.
- **A place finds a track, not the segment of it that was there.** A segment is found by its dates. Cause: Datalib's own implementation.
- **Only recorded points count, not the line between them.** A recording with a point every ten minutes has not been in the cells it crossed between two. Cause: Datalib's own implementation. Nothing changes it.
- **The places map shades the hexagons a track went through, and counts it in each; it draws no line.** Open the file for that. Zoomed in past the size they are indexed at (about 350 m at the default), the hexagons only get larger on screen. Cause: Datalib's own implementation. A finer `h3_resolution` draws smaller ones, at the cost of a larger index.
- **Elevation is not shown.** The map shows distance and speed, worked out from the points as recorded, so a receiver's drift while you stand still adds to both. A recording's page has neither. Cause: Datalib's own implementation.
- **Two files that begin at the same second and place are one recording.** That is what lets a file be renamed, moved, cleaned up or added to and stay the same one. So a trimmed copy beside its original is one recording with it, and so are two devices started in the same second within about 110 m. A trim of the start makes it a different recording. The same goes for each track and segment in it, by its own first point. Cause: Datalib's own implementation, deliberate.
- **A track or route with no times is told by all its points**, since two plans may leave from one place. Renaming or moving its file changes nothing; editing a point makes it a different one. Points that all have the same time count as having none. Cause: Datalib's own implementation, deliberate.
- **A point's own time is what counts, never the file's.** A point with no time, or one that does not read as a time, is found by place alone; the second is a warning in `problems`. A planned route usually has no times. Cause: the GPX format.
- **Extensions are not read.** Heart rate, cadence, temperature and what an app adds under `<extensions>` are left in the file. Cause: Datalib's own implementation.
- **Only files whose name ends in `.gpx` are read**, in any case. KML, KMZ, FIT, TCX and a zipped GPX are not. Cause: Datalib's own implementation.
- **A file that does not parse is left out**, with an error in `problems` saying what was wrong with it, and is tried again every sync. Cause: Datalib's own implementation.
- **If a file changes between the sync's download and its render, its page says so** and shows nothing of the file until the next sync, with a warning in `problems`. Cause: Datalib's own implementation: the files are read where they are.
- **Rendered rows hold this computer's absolute path when `fswalk.path` is absolute.** A node's `source_url` is then a `file://` URL, so moving the folder changes every row. A folder inside the library, named relative to it, gives `datalib:file/<path>` links instead. Cause: Datalib's own implementation, deliberate.

### Reading the copy

The nodes nest as the file does:

| kind | in | what it is |
|---|---|---|
| `GPX File` | its folder | one recording, titled with the name the file gives, else its file name |
| `GPX Waypoint` | the file | a point you named, with its place and its time |
| `GPX Route` | the file | where you planned to go |
| `GPX Track` | the file | where you went |
| `GPX Segment` | its track | one unbroken stretch of the track: an app starts another when it loses its signal or is paused |

A file, a track, a route and a segment are each dated from their first point
to their last. A track or a route with no name of its own is called by the
file's, with its number where the file has several. A segment with no points
is left out. The folders the files are in are nodes too, as they are on
disk. No time series, no occurrences.

Where a track or a route went is not nodes: it is the `track_cells` table of
the render store and of the search index, one row for each cell it was in
during each stretch of time, naming it. So a day of recording is a few dozen
rows and not thousands of points.

## The raw store

The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`. It
holds what each file is, not its points: those are read from the file, or,
for a file kept after you deleted it, from the copy in `blobs.sqlite`
beside it.

**Every file, with what it is:**

```sql
SELECT p.id AS path, f.name, f.started_at, f.ended_at,
       f.track_point_count, f.waypoint_count
  FROM gpx_paths p JOIN gpx_files f ON f.blake3 = p.blake3
 ORDER BY f.started_at;
```

**Recordings that are in more than one file:**

```sql
SELECT f.recording, group_concat(p.id, ' | ') AS paths
  FROM gpx_files f JOIN gpx_paths p ON p.blake3 = f.blake3
 GROUP BY f.recording
HAVING count(*) > 1;
```

### Is the copy complete?

Every scan walks the whole folder. What it could not do is in `problems`:
`listing:files` where part of the folder would not list (that scan deleted
nothing), `gpx_paths:<path>` for a file that could not be read, and
`files:<path>`, a warning, for one over `max_bytes`.

### `gpx_files`

One row per distinct file, by its bytes.

| column | what it holds |
|---|---|
| `blake3` | the blake3 hash of the file's bytes, lowercase hex |
| `recording` | what names the recording in it: its first point, as a place and a time, or a hash of all its points where they have no times. Two files that share it are one recording |
| `size_bytes` | the file's size in bytes |
| `name` | the name the file gives; NULL if none |
| `creator` | the app or device that wrote it, as it names itself |
| `started_at` | the time of the first point, as the file writes it; NULL if it has none |
| `ended_at` | the time of the last point, the same way |
| `track_point_count` | how many points its tracks have |
| `route_point_count` | how many points its routes have |
| `waypoint_count` | how many waypoints it has |

### `gpx_paths`

One row per GPX file in the folder, as of the last scan.

| column | what it holds |
|---|---|
| `id` | its path relative to the scanned folder, `/`-separated |
| `blake3` | the hash of its bytes, joining to `gpx_files.blake3` |

### `gpx_deleted_files`

One row per file that is gone from the folder and kept, which only
`when_deleted_upstream = "keep_local_copy"` makes.

| column | what it holds |
|---|---|
| `id` | the path it had |
| `blake3` | the hash of its bytes |
| `deleted_at_utc` | when a scan first found it gone |
| `tz_offset` | the offset of the computer's clock then |

### `gpx_copies`

One row per file whose bytes are in `blobs.sqlite`, which only
`when_deleted_upstream = "keep_local_copy"` makes.

| column | what it holds |
|---|---|
| `id` | the row's key, made of the next two |
| `owner_id` | the hash of the file's bytes |
| `name` | the same |
| `blake3` | the same, which names the bytes in `blobs.sqlite` |

### `gpx_scan_meta`

One row: the folder scanned.

| column | what it holds |
|---|---|
| `id` | the source's id |
| `root` | the folder, as the config names it with `~` expanded |
