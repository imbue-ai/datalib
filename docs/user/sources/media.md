# Media (`media`)

## Media (Local)

`type = "media"` — a directory tree of music, photos and video
(`fswalk.path`). Mirrors every audio, image and video file with its
metadata — artist, album and track for music; camera, lens, exposure,
GPS and capture time for photos and video — plus `.m3u` playlists;
download-only, nothing is rendered.

Nothing but a path. Files are keyed on content hash, not path, so the
same song synced to three folders is one row with three locations, and
a second hash over just the signal (`payload_blake3`) survives
retagging. Query the raw store directly with `datalib-doltlite`:
`media_files` is one row per path, `media_items` one per content hash,
`media_visual` the camera, GPS and capture time, `media_playlists` and
`media_playlist_entries` the playlists.

### Limitations

- **None of the files is searchable or shown in the Library's tree.** `media` renders no documents and has no nodes; the Manage screen counts its files. Everything it learns is in the raw store, for SQL. Cause: Datalib's own implementation (no render side is built). Nothing changes it.
- **Only files with a known extension are looked at.** Audio: `mp3 flac wav wave aif aiff aifc m4a m4b aac alac ogg oga opus wma`. Images: `jpg jpeg jpe png gif tif tiff dng cr2 cr3 nef arw orf raf rw2 heic heif avif webp bmp`. Video: `mp4 m4v mov avi mkv webm wmv mpg mpeg m2ts mts 3gp`. Playlists: `m3u m3u8`. The match ignores case. Anything else (`.mp2`, `.ape`, `.jxl`, `.ts`) is not seen. Cause: Datalib's own implementation. Nothing changes it.
- **Many files are recorded with little or no metadata.** What a file is comes from its first bytes, so a file whose bytes match no format Datalib parses has `container = 'unknown'`. Tags and EXIF are read where the format allows; when a reader fails, the file is still recorded, without those fields and without any `problems` row. Cause: Datalib's own implementation (a metadata read failure is only logged at debug level). Nothing changes it.
- **Keywords, ratings, faces and other XMP or IPTC fields are not read.** Only EXIF fields (camera, lens, exposure, GPS, capture time, `ImageDescription`, `UserComment`) and audio tags (title, artist, album, album artist, composer, genre, date, track and disc numbers) are kept. Cause: Datalib's own implementation (no XMP reader). Nothing changes it.
- **A photo's capture time often has no time zone.** `captured_at` carries an offset only when the file wrote one (EXIF `OffsetTimeOriginal`, which most cameras omit); otherwise it is a local time with no offset. A video's time from QuickTime's `©day` tag keeps its offset; one taken from the movie header (`mvhd`) is written with `+00:00`, although many cameras store local time there. Cause: the file formats. Nothing changes it.
- **The `payload_blake3` "same recording" hash exists only for some formats.** It is computed for WAV, AVI, MP3, FLAC, JPEG, PNG, TIFF and DNG, MP4/M4A/MOV and HEIC; it is NULL for GIF, WebP, AIFF, Ogg, Matroska and WebM, for files Datalib could not parse, and for files over `payload_max_bytes` (8 GiB unless set). Re-encoding a file changes it even when nothing audible or visible changed. Cause: Datalib's own implementation. `payload_max_bytes` changes the size ceiling; nothing adds a format.
- **Files in iCloud Drive, Dropbox or OneDrive that are not on this computer are skipped.** A file with a size and no data on disk is treated as an online-only placeholder and not read, so it is not in the copy unless an earlier scan stored it; one warning in `problems` counts them. A filesystem that reports no data blocks for files it does hold (some network or compressed volumes) looks entirely online-only. Cause: Datalib's own implementation, a heuristic. `skip_dataless = false` (true unless set) reads them, which makes the sync client download each one.
- **There is no size limit by default.** Every file is read in full on the first scan and again whenever its size or times change, so a first scan of a large library takes as long as reading it from disk, twice for most files (once for the file hash and once for the payload hash). Cause: Datalib's own implementation. `max_bytes` (unset by default) skips larger files, with a warning naming each.
- **A file is examined once per distinct content.** Container, tags, EXIF and payload hash are read the first time a scan meets a file's bytes and never again, so a Datalib upgrade that reads more fields does not fill them in for files already stored. Cause: Datalib's own implementation. Only a change to the file's bytes, or a reset of the step, reads it again.
- **Copies are one item.** Files with identical bytes share one `media_items` row (and one `media_audio` or `media_visual` row) and have one `media_files` row each. A retagged copy is a different item; `payload_blake3` links the two where the format has a recipe. Cause: Datalib's own implementation.
- **A playlist entry with an absolute path or a URL never links to a file.** `resolved_path` is filled only for entries relative to the playlist's folder, and only when they stay inside the scanned folder; an absolute path (as iTunes and many players write) is kept as written with `resolved_path` NULL, even when it points into the scanned folder. Matching is by exact text, so a difference in letter case does not link. Cause: Datalib's own implementation. Nothing changes it.
- **A playlist's per-entry duration is kept only when it is a whole number of seconds.** `#EXTINF:9.009,` stores no duration. Cause: Datalib's own implementation.
- **HLS stream manifests are left out**, and so is any `.m3u8` containing an `#EXT-X-` line. A playlist over 16 MiB is not read (a warning). `playlists = false` (true unless set) leaves all playlists out and deletes the ones already stored at the next complete scan. Cause: Datalib's own implementation.
- **A deletion is noticed on the next complete scan and leaves the current copy.** A file gone from the folder loses its `media_files` row, and an item no path names is deleted with its audio and visual rows. There is no `when_deleted_upstream` option; deleted rows stay readable in the store's earlier commits. A scan that could not read part of the folder deletes nothing that run. Cause: Datalib's own implementation.
- **Hidden files and folders are scanned.** Names starting with a dot are walked, `.ignore` files are obeyed everywhere and `.gitignore` files only inside a git repository; links to files are read as those files, links to folders are not followed. Cause: Datalib's own implementation. `ignore` adds gitignore-style patterns (none by default).
- **A scan cannot be stopped part way, and a scan that is killed keeps none of its work.** Nothing is committed until the whole folder is done. The next scan does not read again the files the killed one hashed, but it parses again every item that was new. Cause: Datalib's own implementation.
- **`since` has no effect.** Every scan covers the whole folder. Cause: Datalib's own implementation.

### Reading the copy

`media` renders nothing: no documents, no nodes of its own, no time series. Query the raw store, `<data_root>/<group id>/ingest/entities.doltlite_db`.

- `media_files` has one row per file, its `id` the path under the scan root and its `blake3` the item it holds; `media_items` has one row per distinct content, keyed by `blake3`. Join them on `blake3`. `media_audio` (tags) and `media_visual` (EXIF, dimensions, video codecs) hang off `media_items.blake3` and exist only when something was found, so use `LEFT JOIN`.
- A file whose item could not be read has no `media_files` row; it is in `problems`.
- `media_items.blake3` changes on any edit, a retag included; `payload_blake3` (with `payload_scheme`) is the hash that survives a metadata edit. Compare two `payload_blake3` values only when their `payload_scheme` is the same.
- Playlists: `media_playlists` per file, `media_playlist_entries` per line in order. Whether an entry's file exists is `LEFT JOIN media_files f ON f.id = e.resolved_path`, never a stored column.

## The raw store

`media` keeps no upstream payload and no copy of any file: there is no `payload` column and no `blobs.sqlite`. Each scan walks the folder `fswalk.path` names, reads each audio, image, video or playlist file it has not seen before, and records what it is. The container is decided from the file's first bytes, not its name.

Files are keyed by content: a file's bytes are hashed with blake3, and the item behind it is one `media_items` row however many paths hold it. At the end of each scan, the path rows of files no longer in the folder are deleted, then the items no path names; a scan whose walk could not read part of the folder deletes nothing. The tables hold the folder as of the last complete scan; earlier states are earlier commits.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a file's path under the scan root | `media_files.id` |
| the blake3 of a file's bytes, lowercase hex | `media_files.blake3`, `media_items.blake3`, `media_audio.blake3`, `media_visual.blake3` |
| a hash of the file's audio or image data without its tags | `media_items.payload_blake3`, under `media_items.payload_scheme` |
| a playlist's path under the scan root | `media_playlists.id`, `media_playlist_entries.playlist_id` |
| one line of a playlist | `media_playlist_entries.id`, `<playlist path>#<position>` |
| the scan root, as the config names it | `media_scan_meta.root` |
| the source's id (its group) | `media_scan_meta.id` |

**What is in the library:**

```sql
SELECT media_class, container, count(*) AS items, sum(size_bytes) AS bytes
  FROM media_items
 GROUP BY media_class, container
 ORDER BY items DESC;
```

**Music by artist and album**, one row per file:

```sql
SELECT f.id, a.artist, a.album, a.track_no, a.title, i.duration_ms
  FROM media_files f
  JOIN media_items i ON i.blake3 = f.blake3
  LEFT JOIN media_audio a ON a.blake3 = f.blake3
 WHERE i.media_class = 'audio'
 ORDER BY a.artist, a.album, a.disc_no, a.track_no;
```

**Photos and videos with a location**, in capture order:

```sql
SELECT f.id, v.captured_at, v.camera_model, v.gps_lat, v.gps_lon
  FROM media_visual v JOIN media_files f ON f.blake3 = v.blake3
 WHERE v.gps_lat IS NOT NULL
 ORDER BY v.captured_at;
```

**One recording under several byte versions** (retagged, or with a re-rendered preview):

```sql
SELECT i.payload_scheme, i.payload_blake3, count(DISTINCT i.blake3) AS versions,
       group_concat(f.id, ' | ') AS paths
  FROM media_items i JOIN media_files f ON f.blake3 = i.blake3
 WHERE i.payload_blake3 IS NOT NULL
 GROUP BY i.payload_scheme, i.payload_blake3
HAVING count(DISTINCT i.blake3) > 1;
```

**How much of each playlist is still on disk:**

```sql
SELECT p.id, p.title, p.entry_count,
       sum(f.blake3 IS NOT NULL) AS present,
       p.entry_count - sum(f.blake3 IS NOT NULL) AS missing
  FROM media_playlists p
  JOIN media_playlist_entries e ON e.playlist_id = p.id
  LEFT JOIN media_files f ON f.id = e.resolved_path
 GROUP BY p.id
 ORDER BY missing DESC;
```

### Is the copy complete?

`media` keeps no record of anything owed: every scan walks the whole folder. What a scan could not do is in `problems`, and each row is replaced by the next scan's verdict:

```sql
SELECT scope_key, severity, sample
  FROM problems
 WHERE scope_key LIKE 'record:%' OR scope_key LIKE 'listing:%'
    OR scope_key LIKE 'skipped:%'
 ORDER BY scope_key;
```

- `listing:files`: the walk could not read part of the folder. That scan deleted nothing, so files deleted since may still be in the copy.
- `files:<path>`: a file that could not be opened to hash it (severity `error`), or one over `max_bytes` and not read (severity `warning`).
- `media_files:<path>`: a file hashed but whose item could not be read. It has no `media_files` row unless an earlier scan wrote one, and is tried again every scan.
- `media_playlists:<path>`: a playlist that would not read (`error`) or is over 16 MiB (`warning`); it keeps the row an earlier scan wrote.
- `skipped:cloud_placeholders:<hash>`, severity `warning`: one row for all the online-only files not read; the sample gives the count and names one.

The newest `sync_runs` row says when the last scan ran and how it ended. A scan commits once, at its end; the newest commit (`SELECT date, message FROM dolt_log() LIMIT 1`) has the message `download <source id>: …` followed by the scan's counts, `dataless_skipped=…`, `removed=…` and `errors=…` among them.

### `media_items`

One row per distinct file content (by blake3) that some path in the folder holds and that could be read.

| column | what it holds |
|---|---|
| `blake3` | the blake3 hash of the file's bytes, lowercase hex; the item's id |
| `size_bytes` | the file's size in bytes |
| `media_class` | `audio`, `image` or `video`, from the container where it decides, else from the extension |
| `container` | the format the first bytes show: `mp3`, `flac`, `wav`, `avi`, `bmff` (MP4, M4A, MOV, HEIC, AVIF), `jpeg`, `png`, `tiff` (DNG and other raw files built on TIFF), `gif`, `webp`, `aiff`, `ogg`, `matroska`, or `unknown` |
| `codec` | a short name for the main stream's codec, else the container's name |
| `duration_ms` | the length in milliseconds, for audio and video, when known |
| `payload_blake3` | a blake3 over the file's audio or image data with tags, EXIF, XMP, ICC profiles and embedded previews left out, lowercase hex; NULL where the format has no recipe, the file could not be parsed, or it is over `payload_max_bytes` |
| `payload_scheme` | which recipe made `payload_blake3` (`mp3.frames.v1`, `jpeg.scan.v1`, `bmff.samples.v1`, …); NULL with it |

### `media_audio`

One row per item whose tags were read: every audio file, and a video or image only when it carries real tags.

| column | what it holds |
|---|---|
| `blake3` | the item, `media_items.blake3` |
| `title` | the title tag |
| `artist` | the artist tag |
| `album` | the album tag |
| `album_artist` | the album artist tag |
| `composer` | the composer tag |
| `genre` | the genre tag |
| `date` | the recording, year or release date as tagged, free text (`1997`, `1997-08-25`, `08/25/1997`) |
| `track_no` | the track number |
| `track_total` | the number of tracks |
| `disc_no` | the disc number |
| `disc_total` | the number of discs |
| `bitrate_kbps` | the audio bitrate, kbit/s |
| `sample_rate_hz` | the sample rate, Hz |
| `channels` | the number of channels |
| `bit_depth` | bits per sample, where the format has one |

### `media_visual`

One row per item for which any capture metadata, dimensions or video codec was found: images and videos, and an audio file only if it carries capture fields.

| column | what it holds |
|---|---|
| `blake3` | the item, `media_items.blake3` |
| `width` | the width in pixels of the full image (for a DNG, its crop size, not the preview's) |
| `height` | the height in pixels, the same way |
| `orientation` | the EXIF orientation, 1 to 8, not applied to `width` and `height` |
| `captured_at` | when it was taken, `YYYY-MM-DDTHH:MM:SS`, with an offset only when the file gave one |
| `camera_make` | the EXIF camera maker |
| `camera_model` | the EXIF camera model |
| `lens_model` | the EXIF lens model |
| `iso` | the EXIF ISO speed |
| `exposure_time` | the EXIF exposure time as written (`1/250`) |
| `f_number` | the EXIF f-number |
| `focal_length_mm` | the EXIF focal length, mm |
| `gps_lat` | latitude in decimal degrees, negative for south |
| `gps_lon` | longitude in decimal degrees, negative for west |
| `gps_altitude_m` | altitude in metres |
| `title` | the EXIF `ImageDescription` |
| `caption` | the EXIF `UserComment` |
| `frame_rate` | a video's frames per second |
| `video_codec` | a video's video codec |
| `audio_codec` | a video's audio codec |

### `media_files`

One row per media file in the folder whose item is in `media_items`, as of the last complete scan (a file the last scan found and did not read keeps the row an earlier scan wrote).

| column | what it holds |
|---|---|
| `id` | its path relative to the scan root, `/`-separated |
| `blake3` | the hash of its bytes when the scan read it, joining to `media_items.blake3` |

### `media_playlists`

One row per `.m3u` or `.m3u8` playlist in the folder, keyed by path: two identical playlists in two folders are two rows.

| column | what it holds |
|---|---|
| `id` | its path relative to the scan root |
| `blake3` | the blake3 hash of the playlist file's bytes |
| `format` | `m3u` or `m3u8`, from the extension |
| `title` | the `#PLAYLIST:` line, when there is one |
| `entry_count` | how many entries it has |

### `media_playlist_entries`

One row per entry line of a playlist, in order, duplicates and broken targets included.

| column | what it holds |
|---|---|
| `id` | `<playlist path>#<position>` |
| `playlist_id` | the playlist, `media_playlists.id` |
| `position` | the entry's place in the playlist, counting from 0 |
| `target_raw` | the line as written |
| `target_kind` | `relative`, `absolute` (a leading `/`, a drive letter or a UNC path) or `url` (a scheme such as `http:` or `file:`) |
| `resolved_path` | for a `relative` entry that stays inside the scanned folder, the path under the scan root it names, with `\` read as `/`; NULL otherwise. Join it to `media_files.id` to see whether the file is there |
| `ext_title` | the title from the `#EXTINF` line before it |
| `ext_duration_s` | the duration in whole seconds from that `#EXTINF` line; NULL when it was `-1`, fractional or absent |

### `media_scan_meta`

One row: where this source scans.

| column | what it holds |
|---|---|
| `id` | the source's id |
| `root` | the scan root, as the config names it with `~` expanded: relative to the library when the config names it so; symbolic links in it are not resolved |

`media_items_bookkeeping.fetched_at_utc` is when an item was first seen (its `id` is the item's `blake3`); `media_files_bookkeeping` and `media_playlists_bookkeeping` do the same for paths. Later scans do not change them.
