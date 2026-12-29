# Apple Photos (`apple_photos`)

## Apple Photos (Local)

`type = "apple_photos"` — reads an Apple Photos `.photoslibrary`
bundle (`library.path`). Mirrors the library's database — every asset,
album, person, face, keyword and edit — as a versioned backup, and
puts every photo and video in the grid, where the `photos` applet
shows it.

On macOS the library is `~/Pictures/Photos Library.photoslibrary` and
it is a protected location: in the app, choose it with the picker
rather than typing the path, and if a sync still reports "Operation not
permitted", grant Datalib Full Disk Access in System Settings → Privacy
& Security. `library.path` may also name the `database/Photos.sqlite`
inside the bundle.

`include_tables` (every table unless set), `exclude_tables` and
`exclude_columns` take globs that narrow what is copied; `skip_history`
(on) leaves out what Photos writes while nobody uses it;
`stable_key_columns` (`["ZUUID"]`) and `primary_keys` choose each
table's key; `snapshot` (on) reads a `VACUUM INTO` copy of the live
file; `gc` (off) runs `dolt_gc()` at the start of each sync. The render
step's `library_path` names the bundle again, for the pictures.

### Limitations

- **The photos and videos themselves are not copied, only the library's
  database.** Cause: Datalib's implementation. The source reads
  `database/Photos.sqlite` inside the `.photoslibrary` bundle and no
  other file in it, so the originals under `originals/` and the edited
  versions under `resources/renders/` are not in the copy. A
  [local media](media.md#media-local) source pointed at `<library>/originals`
  reads the files' metadata and hashes.
- **A photo shows no picture unless the render step names the
  library.** Cause: Datalib's implementation. The pictures are read
  live from the bundle, and the copy of the database does not say where
  the bundle is. The "Add source" form writes `library_path`; a config
  written by hand, or by an older build, needs the line added to the
  `render_markdown` step's params.
- **Only people you named are in a photo, and a face on an edited
  photo may be drawn out of place.** Cause: Datalib's implementation. A
  face Photos grouped with others but nobody named is nobody here. The
  card draws a box round each named person's face where Photos recorded
  it, which we have checked on photos never cropped or turned in Photos
  and on no other.
- **Place names and edits are not read.** Cause: Datalib's
  implementation. Photos' place names are not read, so a city's name does not find a
  photo; its location does (`near:`, `h3:`, `bbox:`); and a photo's edit shows only where Photos has drawn a picture
  of it. Photos in Recently Deleted are left out. Nothing changes it.
- **A favourite is shown on the photo's card and is no search key.**
  Cause: Datalib's implementation.
- **A search by meaning looks at a photo's picture only once
  `embed_images` is on, and at its edits only where Photos drew them.**
  Cause: Datalib's implementation. The step reads the JPEG Photos keeps
  in the library (the photo as Photos shows it, else a small picture of
  the original), found through the render step's `library_path`. Where
  Photos drew neither, it reads the original itself, as the file is, on
  a mac only. A photo with none of the three is a problem on its
  document.
- **A photo deleted from the library leaves the current copy at the next
  sync, and only the store's history keeps it.** Cause: Datalib's
  implementation. Each sync empties the mirror and fills it again from
  `Photos.sqlite`, so the current tables are the library as it is now; a
  row that is gone is still in `dolt_history_<table>` and every earlier
  commit. `when_deleted_upstream` is not offered. Nothing changes it.
- **By default, Core Data's change log, the Photos daemons' work queue
  and counters, and every row's `Z_OPT` column are left out.**
  `skip_history` leaves out the tables listed under "The raw store".
  Cause: Datalib's implementation; the daemons write these even when
  nobody uses Photos, so with them in, every sync makes a commit and the
  store grows each time. The store's own history records every change
  instead. Turning `skip_history` off keeps them.
- **The Memories and highlight columns of `ZASSET` change often without
  anyone touching a photo, so diffs of `ZASSET` are noisy.** Cause: the
  database format: Photos reshuffles them as it builds Memories. They
  are kept; `exclude_columns = ["ZASSET.*HIGHLIGHTBEING*"]` drops them.
- **The table and join-table names depend on the macOS version.**
  Cause: the file format. Core Data numbers its entities, so the album
  join table is `Z_33ASSETS` on one version and another number on the
  next, and the table count differs. A query written against one Mac's
  schema may fail on another's. Nothing changes it.
- **A photo's identity is `ZUUID` only where every row of the table has
  one.** Elsewhere a table keys on Photos' `Z_PK` (see "Keys" under "The
  raw store"), which Photos renumbers on a library repair or an iCloud
  re-sync; a renumbering then shows in that table's history as rows
  removed and added. The join tables have no `ZUUID` and always key on
  `Z_PK` pairs. Cause: the file format (Photos never declares `ZUUID`
  unique). `stable_key_columns` and `primary_keys` change it.
- **The R-tree location index is copied as rows; its storage tables are
  not, and a virtual table Datalib cannot read is skipped with only a log
  line.** Cause: Datalib's implementation. Such a skip is counted in the
  run's commit message (`virtual_tables_skipped`) but recorded in no
  problem row.
- **If the snapshot of the live database fails, the copy may be torn,
  and only the log says so.** Photos' daemons keep `Photos.sqlite` open
  in WAL mode at all times, so Datalib reads a `VACUUM INTO` copy; when
  that fails it falls back to copying the file with its `-wal`/`-shm`
  files, which can be caught mid-write. Cause: Datalib's
  implementation. `snapshot = false` reads a file that is always being
  written to; leave it on.
- **Dates are Core Data's: seconds since 2001-01-01 UTC, with the zone
  the photo was taken in kept apart.** Cause: the file format. The zone
  is in `ZADDITIONALASSETATTRIBUTES.ZTIMEZONENAME` and `ZTIMEZONEOFFSET`;
  nothing combines them for you.
- **An uncollected store grows on every sync.** Cause: the storage
  engine (doltlite keeps garbage until collected). Turning `gc` on
  collects it.

### Reading the copy

Each photo and video is a node with the search keys every photo
source has (`keyword:`, `pictured:`, `collection:`, `caption:`,
`title:`) and is found by its location (`near:`, `h3:`, `bbox:`), filed under the albums, keywords and people it has
in the Library tree. Its card is the `photos` applet's. There is no
markdown and no time series.

## The raw store

The store holds a copy of an Apple Photos library's database,
`<library>.photoslibrary/database/Photos.sqlite`, **table for table,
with no tables of its own**. Every table in it is mirrored under its own
name with its own columns, as Core Data laid them out on the Mac it was
read from: about ninety tables, whose number and join-table names
change between macOS versions. `.tables` and `.schema <table>` in
`datalib-doltlite` list them. There is no `payload` column: each row is
the row `Photos.sqlite` had. Besides the mirrored tables the store has
only the shared `problems`, `sync_runs` and `sync_scope_state`.

The tables that matter most: `ZASSET` (one row per photo or video), its
one-to-one side tables (`ZADDITIONALASSETATTRIBUTES` for the original
file name, title and time zone, `ZEXTENDEDATTRIBUTES` for EXIF),
`ZGENERICALBUM` for albums with a `Z_<n>ASSETS` join table, and
`ZPERSON`, `ZDETECTEDFACE`, `ZFACECROP` for people and faces. There is
no "me": the library is one person's.

What is not copied: indexes, triggers and views; the R-tree's backing
tables (`Z_RT_Asset_boundedByRect_node`, `_parent`, `_rowid`), while
`Z_RT_Asset_boundedByRect` itself is copied as a plain table of rows;
any virtual table this build cannot read; generated columns; column
defaults and CHECK or foreign key rules. With `skip_history` on, the
tables `ACHANGE`, `ATRANSACTION`, `ATRANSACTIONSTRING`,
`ZBACKGROUNDJOBWORKITEM`, `Z_PRIMARYKEY`, `Z_METADATA`, `Z_MODELCACHE`
and every `Z_OPT` column are left out.

**Each sync replaces the whole copy.** The mirror drops every table and
fills it again from the library; the storage engine stores only what
changed, so a sync of an unchanged library commits only its `sync_runs`
row. A table the
library no longer has is gone from the current copy. Earlier states stay
readable: `dolt_history_<table>` holds every version of each row,
`dolt_diff_<table>` what each commit changed, and `<file>@<commit>`
opened read-only is the whole library as it was.

**Keys.** A table with a `ZUUID` column that is distinct and non-NULL
in every row is keyed on `ZUUID`; others keep their declared `Z_PK`. A
table with no declared key and exactly one UNIQUE index with no NULLs in
it is keyed on that index; with neither it is keyless and diffs by row
position. The commit message of each sync records `stable_keys=<n>`,
how many tables were keyed on `ZUUID`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a photo's or video's UUID (the name of its file in `originals/`) | `ZASSET.ZUUID` |
| an asset's row number in Photos | `ZASSET.Z_PK`, which other tables reference (`ZADDITIONALASSETATTRIBUTES.ZASSET`, the join tables); Photos can renumber it, so join through it at one commit |
| the file | `originals/<ZASSET.ZDIRECTORY>/<ZASSET.ZFILENAME>` under the bundle |
| its name when imported | `ZADDITIONALASSETATTRIBUTES.ZORIGINALFILENAME` |
| an album | `ZGENERICALBUM.Z_PK`, its title `ZGENERICALBUM.ZTITLE` |

The column names above are from a macOS 26 library; check them with
`.schema` on yours.

Photos favourited or un-favourited by the latest sync:

```sql
SELECT to_ZUUID, from_ZFAVORITE, to_ZFAVORITE
  FROM dolt_diff_ZASSET
 WHERE diff_type = 'modified' AND to_commit = 'HEAD'
   AND from_ZFAVORITE IS NOT to_ZFAVORITE;
```

Every asset with its file and capture time (Core Data seconds since
2001-01-01 UTC):

```sql
SELECT ZUUID, ZDIRECTORY || '/' || ZFILENAME AS file,
       datetime(ZDATECREATED + 978307200, 'unixepoch') AS created_utc,
       ZFAVORITE, ZHIDDEN, ZTRASHEDSTATE
  FROM ZASSET
 ORDER BY ZDATECREATED;
```

Every album a photo has been in, ever (the join table's digits are
those of a macOS 26 library):

```sql
SELECT h.commit_date, a.ZTITLE FROM dolt_history_Z_33ASSETS h
  JOIN ZGENERICALBUM a ON a.Z_PK = h.Z_33ALBUMS
 WHERE h.Z_3ASSETS = (SELECT Z_PK FROM ZASSET WHERE ZUUID = :uuid);
```

A photo the library no longer has, as it last was:

```sql
SELECT commit_hash, commit_date, ZFILENAME
  FROM dolt_history_ZASSET
 WHERE ZUUID = :uuid
 ORDER BY commit_date DESC LIMIT 1;
```

### Is the copy complete?

This source keeps no record of what is owed: each sync reads the whole
of `Photos.sqlite`. The copy is as complete as the last sync that ended
without a problem.

1. **Problems the download recorded.** A `phase:source` row means the
   last sync read nothing: the file held no table, the filters matched
   none, or a table in it is named like one the store keeps for itself.
   The copy is then as the sync before left it.

   ```sql
   SELECT scope_key, severity, sample, changed_at_utc
     FROM problems
    ORDER BY changed_at_utc DESC;
   ```

   A sync that failed outright (no access to the library, a path that is
   not a Photos database) records nothing here and commits nothing; it
   shows as a failed step on the Manage row.

2. **When the copy last changed, when the last sync ran, and what it
   skipped.** The newest commit of the branch `datalib_content` is the last sync that
   changed anything. Every sync, one that found nothing included,
   commits its `sync_runs` row to `main`, so the newest row there is the
   last sync that finished:

   A commit's message carries its run's counts, among them
   `virtual_tables_skipped` (tables that could not be read and are not
   in the copy):

   ```sql
   SELECT commit_hash, date, message FROM dolt_log('datalib_content') LIMIT 1;
   SELECT started_at_utc, status FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

   A sync that failed outright commits no row; the step's row in
   `<data_root>/system/supervisor.sqlite` says how it ended
   (`SELECT last_status, last_success_at_utc, last_error FROM steps WHERE step = '<source id>/ingest'`).
