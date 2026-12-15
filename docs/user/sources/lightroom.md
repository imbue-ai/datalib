# Lightroom (`lightroom`)

## Lightroom (Local)

`type = "lightroom"` — an Adobe Lightroom Classic catalog, the `.lrcat`
file (`catalog.path`). Mirrors every table of the catalog as a
deduplicated, versioned backup with full history; download-only,
nothing is rendered.

The catalog is wherever Lightroom keeps it — by default
`~/Pictures/Lightroom/Lightroom Catalog-v14.lrcat` or similar. It is
safe to run while Lightroom has the catalog open: a `VACUUM INTO`
snapshot is taken before reading. Only changed rows are stored on each
run, every prior state stays queryable through `dolt_history_<table>`
and `dolt_diff_<table>`, and an unchanged catalog produces no commit.
Query the raw store directly with `datalib-doltlite`.

`catalog.path` can also be one of Lightroom's backup `.zip` files. And
`backups.path`, beside the catalog or instead of it, is the folder
Lightroom writes its backups into (by default a `Backups` folder beside
the catalog): each backup becomes one commit, oldest first and dated
when it was taken, so the store holds the catalog's history from before
you started syncing it. Every later sync adds the backups taken since,
then mirrors the catalog on top.

### Limitations

- **The photo and video files are not copied, only the catalog.** Cause:
  Datalib's implementation. The source reads the `.lrcat` (and backup
  `.zip` files) and nothing else; the pictures the `photos` applet shows
  are read live from the `<catalog name> Previews.lrdata` folder beside
  the catalog, so they are missing when that folder is not reachable
  from this machine.
- **A photo with no large preview is shown, and searched by meaning,
  from its original, cropped and turned as Lightroom shows it but
  without its colour and tone edits, Upright or lens corrections.**
  Cause: Datalib's implementation. Lightroom draws a preview only when
  something asks for one, so most photos in a large catalog have none,
  or only small ones; where none is at least 1,024 px long, Datalib
  reads the original file where the catalog says it is, on a mac only.
  To have Lightroom's own picture instead, select the photos and choose
  Library › Previews › Build Standard-Sized Previews, with the standard
  preview size at least 1,024 px. `catalog_path` on the render step tells it where the
  catalog is now when Lightroom's own record of it is out of date.
- **A photo removed from the catalog leaves the library at the next sync;
  only the store's history keeps it.** Cause: Datalib's implementation.
  Each sync empties the mirror and fills it again from the catalog, so
  the current tables, and the grid rendered from them, are the catalog
  as it is now. Every earlier version of each row stays in
  `dolt_history_<table>`. `when_deleted_upstream` is not offered.
  Nothing changes it.
- **History starts at the first sync, unless you point it at Lightroom's
  backups.** Cause: the file format: a catalog holds only its present
  state. `backups.path` (unset unless given) replays each backup in that
  folder as one commit, oldest first and dated when it was taken. A
  backup is only as detailed as Lightroom's backup schedule.
- **With a backups folder and no `catalog.path`, the copy is only as new
  as the newest backup.** Cause: the file format. If the newest backup
  the store holds is later removed from the folder, the copy stays on it
  and a problem says so until a newer backup arrives.
- **A photo whose camera recorded no time zone is shown as if taken in
  UTC.** Cause: the file format: most older cameras record none, and the
  offset Lightroom keeps lives only in each photo's XMP. The source
  carries one warning saying how many photos were read as UTC, and
  `time_zone:unknown` finds them. `capture_time_zone` on the render step
  (unset unless given) names the zone to use instead.
- **A capture time edited in Lightroom keeps the offset from before the
  edit, and a time with no seconds or a bare date gives the photo no
  capture time at all.** Cause: Datalib's implementation: the render
  reads `captureTime` and borrows the offset from the XMP's
  `DateTimeOriginal`, else `CreateDate`, and it parses only full
  date-times. Nothing changes it.
- **`skip_xmp` removes every photo's title and, for most photos, the time
  zone.** `skip_xmp` (off unless set) leaves out the per-image XMP packet
  and the search-index strings, the bulkiest columns. Cause: the file
  format (the XMP is the only place Lightroom keeps a title and the
  capture offset). The render then reports one problem on the source
  saying so.
- **Every change to the catalog renders every photo again.** Cause:
  Datalib's implementation: all photos are one render unit over 25 whole
  tables, so a sync that changed any of them redoes the whole grid.
  Nothing changes it.
- **A smart collection holds no photos.** It is in the Library tree among
  the collections, empty, and is not a collection on the photo. Cause:
  the file format: a smart collection is stored as rules, with no member
  rows, and Datalib does not evaluate them.
- **Tables Lightroom declares no key for diff by position.** Two stack
  tables (`AgLibraryCollectionStackData`, `AgLibraryFolderStackData` in
  the measured catalogs) have no key and no unique index, so a row added
  in the middle shows as many modified rows. Cause: the file format.
  `primary_keys` names a key for a table; a wrong one fails the whole
  sync.
- **If the snapshot of an open catalog fails, the copy may be torn, and
  only the log says so.** Datalib reads a `VACUUM INTO` copy; when that
  fails it copies the file with its `-wal`/`-shm`/`-journal` files, which
  can be caught mid-write while Lightroom runs. Cause: Datalib's
  implementation. Closing Lightroom before a sync avoids it.
- **An image with no file record in the catalog is left out of the
  Library's tree without a problem.** Cause: Datalib's implementation (the render
  joins each image to its `AgLibraryFile` row).
- **An uncollected store grows on every sync, a sync that changed
  nothing included.** `gc` (off unless set) runs `dolt_gc()` at the
  start of each sync; measured on ten real backups, collection removed
  about a third of the file. Cause: the storage engine.

### Reading the copy

Each photo or video is a node of kind `Photo` or `Video`, a document; a virtual copy is a document of its own. A document has no
markdown body beyond a one-line summary; the `photos` applet draws it.
Its search terms are its keywords (`keyword:`), the people tagged on its
faces or by person keywords (`pictured:`, which `with:` reads too), its
rating (`rating:`) and each collection it is in (`collection:`). Nothing
is rendered as time series or occurrences.

The raw store, `<data_root>/<source id>/ingest/entities.doltlite_db`, is
the catalog table for table, under Lightroom's own names: `Adobe_images`
(one row per image), `AgLibraryFile`, `AgLibraryFolder` and
`AgLibraryRootFolder` (where its file is), `AgHarvestedExifMetadata`,
`AgLibraryKeyword` with `AgLibraryKeywordImage`, `AgLibraryCollection`
with `AgLibraryCollectionImage`, and `Adobe_AdditionalMetadata` (the
XMP).

- **A photo's identity** is `Adobe_images.id_global`. The other tables
  point at it by `id_local`, which Lightroom may renumber; join on
  `id_local` within one commit.
- **History** is the store's: `dolt_log()` lists the syncs and replayed
  backups that changed something, `dolt_history_Adobe_images` every
  version of a photo's row. A replayed backup's commit is dated when the
  backup was taken, so commit dates do not follow commit order.
- There is no "me": the catalog is one person's.

## The raw store

The store holds a copy of an Adobe Lightroom Classic catalog (a
`.lrcat`, an ordinary SQLite file), **table for table, with no tables of
its own** in its schema record. Every catalog table is mirrored under
its own name with its own columns, as that Lightroom version laid them
out (113 to 135 tables in the catalogs measured); `.tables` and
`.schema <table>` in `datalib-doltlite` list them. There is no `payload`
column: each row is the row the catalog had. Values keep the catalog's
own types, so a column with no declared type can hold an integer in one
row and a blob in the next. Besides the mirrored tables the store has the
shared `problems`, `sync_runs` and `sync_scope_state`. A source with
`backups.path` also has the backups ledger below.

What is not copied: indexes, triggers and views; generated columns;
column defaults and CHECK or foreign key rules. `exclude_columns` drops
columns, and `skip_xmp` drops `Adobe_AdditionalMetadata.xmp`,
`AgMetadataSearchIndex.searchIndex` and the `AgMetadataSearchIndex`
columns ending in `SearchIndex`. `include_tables` and `exclude_tables`
choose tables.

**Each sync replaces the whole copy.** The mirror drops every table and
fills it again from the catalog; the storage engine stores only what
changed, so a sync of an unchanged catalog commits only its `sync_runs`
row. A table the
catalog no longer has is gone from the current copy, and a dropped
column is gone from `dolt_history_<table>` too; opening an earlier
commit read-only (`<file>@<commit>`) reads it back.

**Commits.** A sync with `backups.path` first mirrors each backup the
store does not hold, oldest first, one commit each, dated when the
backup was taken (its folder's name, read in this machine's time zone),
with the message `download <source id>: backup <file>`. It then mirrors
the newest state on top: the live catalog when `catalog.path` is set
(`download <source id>: catalog <path>`), otherwise the newest backup
again. A backup is known by the hash of its file, so renaming its folder
does not replay it.

**Keys.** A table with a single-column UNIQUE index on `id_global` is
keyed on it, so a renumbered `id_local` reads as an edit; other tables
keep their declared key (usually `id_local`). A table with no declared
key and exactly one UNIQUE index with no NULLs in it is keyed on that
index; with neither it is keyless and diffs by row position.
`stable_key_columns` (`["id_global"]` unless set) and `primary_keys`
change this.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a photo's Lightroom UUID | `Adobe_images.id_global`; the node's `upstream_id` |
| an image's row number | `Adobe_images.id_local`, which `AgLibraryKeywordImage.image`, `AgLibraryCollectionImage.image` and others reference |
| its file | `Adobe_images.rootFile` → `AgLibraryFile.id_local` (`baseName`, `extension`, `folder`) → `AgLibraryFolder.id_local` (`pathFromRoot`, `rootFolder`) → `AgLibraryRootFolder.id_local` (`absolutePath`) |
| a keyword | `AgLibraryKeyword.id_local`, joined to images by `AgLibraryKeywordImage` |
| a collection | `AgLibraryCollection.id_local`, joined by `AgLibraryCollectionImage` |

Each image with its file's full path, rating and capture time:

```sql
SELECT i.id_global, rf.absolutePath || fo.pathFromRoot || f.baseName
         || coalesce('.' || f.extension, '') AS path,
       i.rating, i.captureTime
  FROM Adobe_images i
  JOIN AgLibraryFile f ON f.id_local = i.rootFile
  LEFT JOIN AgLibraryFolder fo ON fo.id_local = f.folder
  LEFT JOIN AgLibraryRootFolder rf ON rf.id_local = fo.rootFolder;
```

`captureTime` is a clock time, usually without an offset; the rendered
node's `created_at` has the offset Datalib worked out.

Every value one photo's row has held, in commit order:

```sql
SELECT h.commit_hash, l.date, h.rating, h.pick
  FROM dolt_history_Adobe_images h
  JOIN dolt_log() l ON l.commit_hash = h.commit_hash
 WHERE h.id_global = :id_global;
```

`dolt_log()` lists commits newest first along the branch, which is the
order to trust; `date` and `commit_date` are backup times for replayed
backups.

### The backups ledger: lightroom_snapshots

One row per backup the store holds, written in the commit that mirrored
it. It exists only in a store that has read a backups folder, and is not
in the store's schema record.

| column | what it holds |
|---|---|
| `snapshot` | the backup's entry name in the folder (`2026-09-27 1650`, maybe with a note after it) |
| `taken_at` | when it was taken, from the name, as local `YYYY-MM-DDTHH:MM:SS` |
| `file` | the file mirrored, relative to the backups folder |
| `blake3` | the hash of that file, lowercase hex; how a renamed backup is recognized |

### Is the copy complete?

This source keeps no record of what is owed for the catalog: each sync
reads the whole of it. For a backups folder, `lightroom_snapshots` is the
record of which backups are held.

1. **Problems the download recorded.**

   ```sql
   SELECT scope_key, severity, sample, changed_at_utc
     FROM problems
    ORDER BY changed_at_utc DESC;
   ```

   - `phase:source`: the live catalog was refused (no table in it, the
     filters matched none, or a table named like one the store keeps);
     the copy is as the sync before left it.
   - `lightroom_snapshots:<entry name>`: a backup that would not
     mirror (a zip that will not open, a folder holding two catalogs, a
     name that does not start with a date), or the newest held backup is
     gone from the folder. Every sync tries it again.
   - `listing:backups`: part of the backups folder could not be walked;
     `backups:<path>`: a file in it could not be read.

   A sync that failed outright (a missing `catalog.path`, a backups
   folder that is not mounted or holds no backups) records nothing here
   and commits nothing; it shows as a failed step on the Manage row.

2. **Which backups are held.** Compare the folder with the ledger:

   ```sql
   SELECT snapshot, taken_at, file FROM lightroom_snapshots ORDER BY taken_at;
   ```

3. **When the copy last changed, and when the last sync ran.** The
   newest commit of the branch `datalib_content` is the last sync that
   changed anything. Every sync, one that found nothing included,
   commits its `sync_runs` row to `main`, so the newest row there is the
   last sync that finished:

   ```sql
   SELECT commit_hash, date, message FROM dolt_log('datalib_content') LIMIT 1;
   SELECT started_at_utc, status FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

   A sync that failed outright commits no row; the step's row in
   `<data_root>/system/supervisor.sqlite` says how it ended
   (`SELECT last_status, last_success_at_utc, last_error FROM steps WHERE step = '<source id>/ingest'`).

4. **What render left out** is in the render step's own store: a
   `capture_time_assumed_utc` warning counting the photos read as UTC
   (`time_zone:unknown` lists them), and one `skip_xmp` problem when the
   XMP is not mirrored.
