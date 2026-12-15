# lightroom — versioned backup of a SQLite-backed application

Adobe Lightroom Classic keeps its library in a `.lrcat`, which is an
ordinary SQLite database. So does a lot of other desktop software
(Apple Photos, Quicken for Mac, Things, …). This provider mirrors such a
database, table for table, into a doltlite store and lets doltlite's
content-addressed prolly trees do the deduplication.

The engine is
[`datalib_etl_sqlite_mirror`](/datalib/backend/etl/sqlite_mirror/),
shared with `apple_photos`, `apple_messages`, `beeper` and `whatsapp`;
this provider is the config that points it at a `.lrcat`, with
`id_global` as the preferred key and the `skip_xmp` preset. This
document is where the engine is explained.

The result is an incremental, versioned backup that costs one pass over
the catalog per run and stores only what actually changed, with every
prior state still queryable. What becomes of a photo, and which table
holds which of its facts, is in
[`../lightroom_render/TRANSLATE.md`](../lightroom_render/TRANSLATE.md).

A source reads `catalog.path`, a `.lrcat` or one backup `.zip`,
mirrored again on every run; `backups.path`, a folder of Lightroom's
backups, replayed as the catalog's history; or both, the backups first
and the catalog on top — see [A folder of backups](#a-folder-of-backups).

## The model

```text
drop EVERY table in the mirror
for each SOURCE table:  CREATE TABLE main.t (…);
                        INSERT INTO main.t SELECT … FROM src.t;
dolt_commit
```

The drop is unconditional: every mirror table, not just the ones the
source still has, so a table the catalog *removed* disappears from HEAD
instead of sitting there indistinguishable from a live one.

It looks wasteful and isn't: a table dropped and refilled with the same
schema and rows is no change to doltlite
([doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)), so mirroring an
unchanged catalog changes **no row at all**
(`sqlite_mirror/tests/mirror_roundtrip.rs::unchanged_source_produces_no_commit`).
The sync's commit then holds its own `sync_runs` row and nothing else.
The ingester never has to know how Lightroom marks rows dirty.

### The copy runs inside SQLite

doltlite reads plain SQLite files
([doltlite.md § Plain SQLite files](/docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)),
so the mirror `ATTACH`es the catalog and moves rows with
`INSERT … SELECT`. No value crosses into Rust, so SQLite's dynamic typing
survives the hop: a Lightroom column with no declared type holds an
integer in one row and a blob in the next, and both arrive intact.

### A source with nothing in it is refused

SQLite opens a 0-byte file as an empty database, so a catalog truncated
or replaced by a placeholder reads as one with no tables, and the drop
above would empty the mirror. The engine refuses any source that leaves
it no table to mirror — no tables at all, or filters that match none —
before it drops anything (`NothingToMirror`). It refuses a source
table named like one the store keeps for itself, `problems` or a
provider's sidecar, the same way (`TableCollides`); the fix is to
exclude that table. Run through `mirror::run_or_report` inside a
download's problem collector, as every source's own file is, either
refusal is a `phase:source` row and the run seals with the mirror as it
was; through `mirror::run`, it fails the run. A file that is not SQLite
at all fails at the `ATTACH` the same way.

### A source that evicts: `append_only`

Some sources keep only a window: Messages with "Keep messages" set to
30 days deletes older messages from `chat.db`. Dropping and refilling
would delete them from HEAD too, when keeping them is the reason to
mirror the file. With `MirrorOptions::append_only` the engine instead
upserts each table: `INSERT OR REPLACE` by its key, so an edit is a
`modified` and a row the source dropped stays; a keyless table adds
only the rows it does not already hold whole, so an edited keyless row
is kept in both versions. No table is dropped, a column the source
gained is added (nullable, since the rows already kept have no value
for it), and one it dropped stays, holding NULL in new rows. A table
whose key would change fails the run before anything is written: the
rows kept are keyed by the old key, and nothing can re-key them.
`apple_messages` and `beeper` set it.

## What gets mirrored

Tables and their rows. Deliberately not mirrored:

| Dropped | Why |
| --- | --- |
| The source's indexes | A secondary index costs space in every commit and buys a backup nothing. A provider whose tables are read by a column that is not the key names that one index itself (`MirrorOptions::indexes`), and the mirror makes it each time it fills the table: WhatsApp's `message.chat_row_id`, and Lightroom's and Apple Photos' tables by the column that names a photo (`schema_raw.rs`). |
| Shadow tables | The backing storage of a virtual table (`<name>_node`, `_content`, …): an index's pages as blobs. The virtual table itself is mirrored, as rows, when the engine has its module (rtree does); one it lacks is skipped with a warning. `PRAGMA table_list` is what tells a shadow table from a real one — `sqlite_master` calls both `table`. A Lightroom catalog has none; a Photos library has an R-tree. |
| Triggers, views | Behavior, not data. The mirror is never written to by an application. |
| CHECK / FOREIGN KEY, collations | `PRAGMA table_info` doesn't surface them, and enforcing the source's integrity rules on a copy of already-valid data buys nothing. |
| Generated columns | No stored value to copy. |
| Column `DEFAULT`s | A rule for writes, and nothing writes to the mirror. See below. |

The schema is rebuilt from `PRAGMA table_xinfo` rather than replayed from
the source's `sqlite_master` text, because the ingester has to drop a
column and choose a different primary key, which from the source text
would be surgery on arbitrary SQL.

Two things introspection hands back are SQL text out of the `.lrcat`, a
file we did not write: the column's declared **type**, and its
**DEFAULT**. Neither is treated as trustworthy.

The type is **quoted**, exactly as the table and column names are.
SQLite's grammar lets a type name be a quoted name — `CREATE TABLE t(a
"my type")` is legal — and `PRAGMA table_xinfo` reports it back with the
quotes gone, so a catalog can declare a type of `INTEGER); DROP TABLE x;
--` and have that text land in the middle of our `CREATE TABLE`. Quoting
closes it, and costs nothing: a quoted type keeps its affinity and a
quoted `"INTEGER"` primary key stays a rowid alias
([doltlite.md § Plain SQLite files](/docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)).
The mirror's DDL therefore reads `"id_local" "INTEGER"`, which looks
unusual and is exactly equivalent.

A column's `DEFAULT` is not carried across at all. It could never apply,
since the mirror names every column on both sides of its
`INSERT … SELECT`, and reproducing it would mean trusting SQL text out of
the `.lrcat`.

## When the primary key changes

Lightroom keys nearly every table on `id_local INTEGER PRIMARY KEY` — a
rowid alias, which Lightroom is free to renumber on a catalog upgrade or
optimize. Beside it sits `id_global UNIQUE NOT NULL`, a stable UUID. Key
the mirror on `id_local` and a renumbering reads as *every row deleted
and re-added*: a huge, meaningless commit that also costs real space.

So the mirror prefers a **stable key**: a column named in
`stable_key_columns` (default `["id_global"]`) wins over the declared
primary key when the source has a single-column UNIQUE index on it — or,
failing that, when this run finds it distinct and non-NULL in every row
of the table, which is checked with one `COUNT` query per table and
falls back to the declared key with a warning. The second path exists
for Apple Photos, which indexes `ZUUID` without ever declaring it
unique; on a Lightroom catalog the first path always fires. `id_local`
is still mirrored — it is data, just not identity. A renumbering then
reads as one modified column per row.

(`sqlite_mirror/tests/mirror_roundtrip.rs::id_local_renumbering_is_a_modification_not_a_churn`).

### Every table's outcome, and why

Counts below are measured on the four test catalogs `tests/real_catalogs.rs`
fetches (113 tables each), so you can reproduce them. A different
Lightroom version has a different table count — what carries across is
the rule, not the numbers.

| mirror key | tables | why |
| --- | --- | --- |
| `id_global` | 26 | the source has a single-column UNIQUE index on it, so the rewrite fires |
| `id_local` | 53 | the table has no `id_global` column, and `id_local` is its declared key |
| another declared column | 12 | `image`, `collection`, `fileId`, `version`… — whatever the source declared |
| a UNIQUE index | 20 | the source declares no `PRIMARY KEY`, but a UNIQUE index says what the key is (below) |
| **keyless** | 2 | no `PRIMARY KEY` and no UNIQUE index: `AgLibraryCollectionStackData`, `AgLibraryFolderStackData` |

The 22 tables with no `PRIMARY KEY` are mostly the Adobe cloud-sync
bookkeeping (`AgOzSpaceIds`, `AgPendingOzAssets`, `Migrated*`, …), plus
two stack tables and `AgLibraryImageSyncedAssetData`.
Without a key, a table diffs by position, not content
([doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)): the mirror copies
it in the source's scan order, so an unchanged table is no change, but
a row added or deleted in the middle reads as a run of `modified` rows.

But Lightroom does declare those tables' keys, not as a `PRIMARY KEY`
but as a composite UNIQUE index: `index_<Table>_primaryKey` on
`(image, payloadKey)` for `AgLibraryImageSyncedAssetData`, on
`(ozCatalogId, ozSpaceId)` for `AgOzSpaceIds`, and a `UNIQUE (localId,
ozCatalogId)` constraint on `MigratedImages`. So the mirror engine keys
a table that declares no key on its only UNIQUE index, for every source
(Apple Messages' join tables are the same shape). It does so only when
every column of the index is mirrored and no row holds a NULL in it,
since a UNIQUE index lets NULLs repeat and a key does not; a table with
NULLs there stays keyless and the run warns. A table with two UNIQUE
indexes stays keyless too, since neither is more its key than the
other; none of the test catalogs has one. A `primary_keys` entry
or an `id_global` still wins.

Set `stable_key_columns = []` to mirror declared keys verbatim, or use
`primary_keys = { Table = ["a", "b"] }` to pin one explicitly (an empty
list forces keyless). The override is also the way to give a table a
key the source declares nowhere — but unlike a UNIQUE index it is not
checked: a wrong entry fails the whole run rather than that one table,
because `rebuild_table` creates the table with the key and then does
`INSERT … SELECT`, so a duplicate aborts the ingest.

## The XMP question

`Adobe_AdditionalMetadata.xmp` holds a serialized XMP packet per image
and is routinely the single largest column in a catalog. `AgMetadataSearchIndex`
holds flattened search strings rebuilt from the harvested EXIF/IPTC
tables.

The search strings are wholly derived from columns that stay. The XMP
mostly is too, but not entirely: a photo's title and headline, and the
UTC offset of the time it was taken, are only there. `skip_xmp = true`
drops both. The column is **absent** from the mirrored table, not
blanked.

It is **off by default**: a backup should be a faithful mirror unless you
say otherwise. Turn it on when catalog size matters more than being able
to reconstruct the `.lrcat`.

Arbitrary `Table.column` globs work too, via `exclude_columns`.

## How Lightroom keeps a capture time

Measured on Lightroom Classic 15.6 (catalog version 1504001) with about
80 made-up photos and videos, each with its date written a different
way; the cases and what each did are in
[`tests/capture_time/RESULTS.md`](tests/capture_time/RESULTS.md).

### The sort: the clock time, then the file name

`Adobe_images.captureTime` is free text (the column has no declared
type), almost always the camera's clock reading with no UTC offset:
`2024-07-01T14:00:00.000`. **Lightroom sorts on the clock part of it,
with any offset dropped, then on the file name**, even where an offset is
stored. The clock part sorts like text: subseconds in order, and a bare
date (`2024-08-01`, below) as midnight.

So photos line up in Lightroom when their clocks *read* the same, not
when they were taken at the same moment: a phone that sets its own zone
and a camera left on home time drift apart by the difference between the
zones, though each recorded its moment correctly.

### What the Metadata panel shows

| field | shows |
|---|---|
| Capture Date, Capture Time | Lightroom's own reading of the metadata, usually `captureTime`'s clock time; but for a file with no date, its modified date in the computer's zone (where `captureTime` has it in UTC); for C04's 02:30, which never happened, 03:30; and for a `captureTime` written straight into the catalog, the XMP's time |
| Capture Date/Time, Date Time Original | `exif:DateTimeOriginal` in the catalog's XMP (the file's, until something changes it); with none, a video's `xmp:CreateDate`, as written; else the file's modified date (`AgLibraryFile.modTime`, to the millisecond) |
| Date Time (and Date, Time) | the modify date: EXIF's tag for it is named `DateTime` |

These are drawn from a cache beside the catalog,
`<catalog> Helper.lrdata/metadatahelper.db` (`AgImagesMetadata`), which
Lightroom fills when it opens a catalog without one and refreshes for a
photo it edits, reads metadata for or exports. A time written into the
catalog directly did not show until then, and did once the cache was
deleted and Lightroom built it again.

**No field shows an offset or applies one.** A photo at 05:00 −07:00
shows 05:00 everywhere. The Capture Date/Time fallback means a photo
with no `DateTimeOriginal` shows its file's date while it sorts by its
capture time.

### The offset

**Lightroom keeps a file's offset only in the catalog's XMP**
(`Adobe_AdditionalMetadata.xmp`), as part of the time in
`exif:DateTimeOriginal`, `photoshop:DateCreated`, `xmp:CreateDate` or
`xmp:ModifyDate`. It never shows it, never sorts on it, and nothing in
Lightroom can change one.

**Two sources put an offset into `captureTime` itself**, so a reader
takes both forms, and neither is a time the camera recorded:

- **a file whose only date is a modify date with an offset**, EXIF
  `ModifyDate` + `OffsetTime` or XMP `xmp:ModifyDate`: the offset is
  copied, negative or positive. The time is when software last saved
  the file, in that computer's zone.
- **an AVI, MPG or VOB with no date: the time of the import**, in the
  importing computer's zone with its offset, also written as
  `xmp:ModifyDate`.

**Where an offset comes from**, then, is one of three places, and only
the first says where a photo was taken:

1. **the file**, at import: whatever offset the camera or software wrote
   (EXIF `OffsetTime*`, an XMP or IPTC time that carries one, an
   iPhone-style video date, QuickTime's implied `Z`), copied as written.
   Lightroom never works one out, from GPS or anything else.
2. **the importing computer's zone**, which Lightroom adds itself: the
   import time above, every video's `xmp:ModifyDate` (also set to the
   import time) and `xmp:MetadataDate` (when the metadata was last
   saved). So offsets from this source follow wherever the computer was.
3. **nowhere new on an edit**: Edit Capture Time keeps an offset in
   the XMP and removes one in `captureTime` (below).

No other table holds a photo's offset, and there is no zone column. The
Library filter's Date column reads its own year, month and day columns
(`AgHarvestedExifMetadata.dateYear` and so on), not `captureTime`.

**Read Metadata from Files puts the file's times back**, after a
warning that it will replace the catalog's metadata: `captureTime`
and the XMP's dates become what the file says, and an offset the
catalog had and the file lacks is gone. So a time fixed in the catalog
alone lasts only until someone reads metadata from that file.

A HEIC is read like a JPEG (its `OffsetTimeOriginal` kept in the XMP),
and Convert Photo to DNG keeps `DateTimeOriginal` and
`OffsetTimeOriginal` in the DNG it writes.

### Where the time comes from at import

| what the file holds | `captureTime` | offset in the XMP |
|---|---|---|
| EXIF `DateTimeOriginal` and `OffsetTimeOriginal` | the clock time | yes |
| EXIF `DateTimeOriginal` alone | the clock time | none |
| EXIF and the file's own XMP disagree | the XMP's | the XMP's |
| only XMP `exif:DateTimeOriginal`, or only `photoshop:DateCreated` | that | yes |
| only EXIF `CreateDate` (digitized), with `OffsetTimeDigitized` | that | in `xmp:CreateDate` |
| only XMP `xmp:CreateDate` with an offset | the clock time | yes |
| only IPTC date and time with an offset (as scanners write) | the clock time | as `photoshop:DateCreated` |
| only a modify date with an offset (EXIF or XMP) | the time **with its offset** | yes |
| `DateTimeOriginal` with no offset, and a modify date with one | the `DateTimeOriginal` | none |
| only `xmp:MetadataDate` | not used: the file's date, as below | |
| only the GPS date and time stamp | not used: the file's date, as below | none (kept as `exif:GPSTimeStamp`) |
| a time with no seconds | `:00` added | |
| subseconds | kept (`…:00.100`) | |
| no date at all (JPEG, PNG, TIFF) | the file's modified date, **converted to UTC**, daylight saving applied | none |
| AVI, MPG or VOB with no date | **the import time**, with the computer's offset | as `xmp:ModifyDate` |
| AVI with a RIFF creation date and no time | **the bare date**, `2024-08-01` | `xmp:CreateDate`, the date alone |
| video, QuickTime `CreateDate` | as written, **not converted**: the format defines it as UTC, so this is a UTC clock | `xmp:CreateDate=…Z` |
| video, iPhone-style `Keys:CreationDate` with an offset | its clock time | `xmp:CreateDate`, with the offset |
| video, QuickTime `CreateDate` empty | 1904-01-01, QuickTime's zero, even over the file's own `xmp:CreateDate` or `xmp:ModifyDate` | |
| video with an XMP `DateTimeOriginal` | that, over an empty QuickTime date | yes |
| any video | | `xmp:ModifyDate` is set to the import time |

So one catalog mixes local clock times (photos) with UTC ones (videos
whose camera kept to the QuickTime format, and files with no date), and
nothing in `captureTime` says which. A camera that writes its local time
into QuickTime's UTC field looks right in Lightroom and leaves no trace
of having done so.

### What a real catalog holds

In one real catalog of about 220,000 photos, written by many versions of
Lightroom:

- **About 2.5% had an offset in `captureTime`**, none of them edited. Most
  are JPEGs whose XMP holds no date at all, which an older version of
  Lightroom probably wrote; the time is a fallback, not one the photo
  records. The rest are the two sources above.
- **`captureTime` is spelled a dozen ways**: zero to seven fractional
  digits, and on some videos no seconds at all (`…T14:00`,
  `…T14:00-07:00`).
- **About 2% have an edited capture time**, mostly shifts of whole hours
  under a day.

### Edit Capture Time

**It moves the clock time, keeps an offset kept in the XMP, and removes
one kept in `captureTime`.** `originalCaptureTime`
keeps the time from before the first edit, and so does `xmp:ModifyDate`;
several edits leave only the first time and the last. For a file with no
date, `originalCaptureTime` is the import's fallback (the file's
modified date in UTC), not a time the file ever held.

- **A shift moves the whole time**: 14:00 +02:00 shifted by +1 hour is
  15:00 +02:00, a moment an hour later.
- **"Adjust to a specified date and time" keeps the old offset**: 05:00
  −07:00 set to 14:00 becomes 14:00 −07:00.
- **A video's edit adds `exif:DateTimeOriginal` with the new clock time
  and no offset**, and leaves `xmp:CreateDate`, with its `Z`, as it was.
- **An offset in `captureTime` is removed**, even one Lightroom put there
  itself: D05's `2024-07-03T14:00:00+02:00`, from the file's modify date,
  shifted +3 hours with "time zone adjust", became `17:00:00.000` with
  no offset, and the edit added `exif:DateTimeOriginal` and
  `photoshop:DateCreated` at 17:00 with none either. Only the file still
  says +02:00 (`RESULTS.md` §"Round 7").

**Whether the kept offset is still right depends on what the edit was
for**, and the catalog does not record that:

- **an edit that fixed the camera's clock** (wrong time or drift, right
  zone) leaves an offset that still belongs: clock and offset together
  name the corrected moment;
- **an edit that moved the time into another zone** (a camera left on
  home time, shifted to match local clocks, or a time typed in as it
  read where the photo was taken) leaves an offset that belongs to the
  old zone: the photo lines up in Lightroom, and anything that reads the
  offset puts it off by the shift.

### Save Metadata to Files

**It rewrites every JPEG and no video**, and makes no sidecar for one: a
video's edits live only in the catalog. Into a JPEG it writes the
catalog's time as EXIF `DateTimeOriginal`, keeping `OffsetTimeOriginal`
as it was, so the file can end up with an offset that does not belong to
its time. Where the file's EXIF and XMP disagreed, the camera's EXIF
value is replaced by the XMP's. EXIF `ModifyDate` keeps the time from
before the edit. Each file's modified date becomes the time of the save.

## Schema evolution

There is nothing to reconcile: every run drops every mirrored table and
recreates it from the source, so a table or column that appears, moves
or goes does so in HEAD, at no cost for what did not change (§"The
model"). A keyed row edited in the source still reads as `modified` in
`dolt_diff_<table>`, and `dolt_history_<table>` keeps every prior version
across the drop, schema changes included.

Nothing compares the mirror's shape with the source's, and nothing can:
doltlite makes a non-`INTEGER` primary key `NOT NULL` where SQLite
reports it nullable
([doltlite.md § Plain SQLite files](/docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)),
so the two shapes never compare equal.

### Reading a column HEAD no longer has

When the source drops a column, HEAD stops having it, and
`dolt_history_<table>` / `dolt_diff_<table>` project rows through HEAD's
schema — so it is missing from those views too. It is **not** lost.
Open any earlier commit by path and the old schema and values read
straight back
([doltlite.md § Opening a revision by path](/docs/dev/doltlite.md#opening-a-revision-by-path)):

```sh
doltlite -readonly '<db>/<commit-hash>' \
  "SELECT parentId FROM AgLibraryFolder;"   # the column HEAD no longer has
```

`a_dropped_columns_values_survive_at_their_commit` pins both halves.

## Large values

`large_values_round_trip_byte_for_byte` compares every XMP packet
against the source byte for byte: doltlite has corrupted large values in
this shape of write before
([doltlite.md § Versions](/docs/dev/doltlite.md#versions-the-storage-format-and-what-each-pin-brought)),
and `hack/doltlite_blob_bug/run.sh` re-checks upstream.

## Reading a live catalog

Lightroom holds its catalog open, in WAL mode, while running. So by
default each run takes a `VACUUM INTO` snapshot first: that runs inside a
read transaction on the source and includes the WAL's rows
([doltlite.md § Plain SQLite files](/docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)),
so what lands is one coherent point-in-time copy. It also drops the
freelist, so the snapshot is usually a little smaller than the catalog.

If the read-only open fails — the classic case being a WAL catalog whose
`-shm` file we're not allowed to touch — it falls back to copying the
catalog and its `-wal` / `-shm` / `-journal` sidecars, warns, and carries
on. That copy can be torn if Lightroom writes mid-copy. **Close Lightroom
for a guaranteed-clean backup.**

`snapshot = false` reads the file in place.

## Verified against four real catalogs

`tests/real_catalogs.rs` stacks four real `.lrcat` files onto one store.
They come from
[`thadd3us/lightroom_db_diff`](https://github.com/thadd3us/lightroom_db_diff),
fetched by Bazel rather than vendored (see
[`docs/dev/testing.md`](/docs/dev/testing.md) §"Bazel-fetched test data"),
and they are a chronological progression of one library. The tests assert
the row counts each step changes, per table, so the diffs have to keep
agreeing with what the catalogs' own filenames say happened: `fresh`,
`gps_captions_collections_keywords`, `two_more_photos_and_edits`,
`more_face_tags_gps_edit`. Re-running the last catalog produces no
commit, and the stacked store is smaller than the four catalogs side by
side.

## A folder of backups

Lightroom Classic writes each backup into a folder named for when it was
taken, holding a zip of the catalog:
`Backups/2026-09-27 1650/Lightroom Catalog-v13-3.zip` (older versions
name it `<catalog>.lrcat.zip`). Point `backups.path` at `Backups/` and
each sync mirrors every backup the store does not hold yet, oldest
first, **one commit per backup**. Each backup is mirrored exactly as a
catalog is; any two commits then diff like any two runs.

**HEAD always ends on the newest state.** Every sync ends by mirroring
it again, under the filters it was given, as its last commit: the live
catalog when `catalog.path` is set too, so the backups are the history
and the catalog is HEAD; otherwise the newest backup. When HEAD already
is that state the mirror changes nothing, and the sync commits only its
`sync_runs` row, so nothing has to be recorded about whether HEAD is
behind. That keeps
things simple when a backup turns up late, older than what is already
committed: it is replayed like any other, the history detours back to
it for one commit, and the next commit returns to the present. A run
that fails or is stopped before that last commit leaves HEAD behind, and
the next sync puts it right.

When the newest backup the store holds is no longer in the folder, it
cannot be mirrored again, and mirroring an older one on top would take
its state out of HEAD; so HEAD stays where the last sync left it, and
that backup is a `problems` row until a newer one arrives.

- **Which file is a backup.** The folder is scanned with `file_changes_scan`. A
  backup is known by its hash (below), so every run needs every
  backup's hash; the host's fingerprint cache answers that with a
  `stat` for a file it has hashed before. Each entry in the folder is
  one backup: a folder with a catalog in it, or a catalog file on its
  own. Its time comes from the start of its name (`YYYY-MM-DD HHMM`),
  so a note added after it (`2019-12-14 0731 - Before restoring
  captions`) is fine. When a folder has both the `.zip` and an unpacked `.lrcat`, the
  zip is used: it is what Lightroom wrote, and the unpacked copy may
  have been opened since. An entry with no catalog in it is ignored; a
  folder holding two catalogs, or one whose name does not start with a
  date, is a `problems` row.
- **A backup is known by its bytes, not its name.** Renaming a backup's
  folder by hand — adding a note — changes nothing: its hash is already
  in the store. A backup whose file changed after it was committed is
  new bytes, so it is replayed.
- **Each commit names its file and is dated when its backup was taken.**
  The message's first line is the backup's file, relative to the folder
  (`download lightroom: backup 2026-09-27 1650/Lightroom Catalog-v13-3.zip`),
  and the mirror's counts follow below it. The date is the folder's time
  (`dolt_commit('--date', …)`) read in this machine's time zone, so
  `dolt_history_<table>.commit_date` reads as the catalog's own history.
  The catalog's commits, a backup mirrored again to go back on top, and
  the store's own bookkeeping commits are dated when they were made.
- **`lightroom_snapshots` lists the backups the store holds**: `snapshot`
  (the entry's name), `taken_at` (from the name, local time), `file`
  (relative to the folder) and `blake3` (the file's hash), each row
  landing in the commit that mirrored it.
- **A changed filter reaches HEAD without waiting for a backup.**
  `include_tables`, `exclude_tables`, `exclude_columns`, `skip_xmp`,
  `stable_key_columns` and `primary_keys` shape every mirror from then
  on, and the sync's last commit is the newest state mirrored under
  them. Earlier commits keep the filters they were made with.
- **A folder with no backups fails the run**, as does one that cannot
  be read (a backup drive that is not mounted), and so does a
  `catalog.path` that is not there. An entry inside the folder the walk
  could not read is a `listing:backups` row, a backup it found and could
  not open a `backups:<path>` row, and the rest is mirrored.
- **A backup that will not mirror is a problem on that backup**, keyed
  `lightroom_snapshots:<entry name>` — a zip that will not open,
  a catalog that is not one — and the backups after it are still
  mirrored. It is not in `lightroom_snapshots`, so every sync tries it
  again, replaying it like a late backup once it mirrors, and HEAD ends
  on the newest backup that did mirror. The exception is a failure
  after the mirror engine has emptied the mirror's tables: committing
  anything on top of that would publish half a catalog, so that fails
  the run, and the next run's open discards the half-written state.
- **A stopped run clears no problems**, so the last complete run's
  stand; a backup that would not mirror before the stop is still
  recorded.

A zip is unpacked into a temporary directory for the length of its
mirror, so a run needs free space for one catalog at a time; the
unpacked copy is read without a snapshot, since nothing else has it
open.

`tests/backups_folder.rs` checks these against zipped copies of the TNG
catalog.

## Store size and `gc`

An uncollected store grows every run, a no-op run included
([doltlite.md § Disk space and `dolt_gc`](/docs/dev/doltlite.md#disk-space-and-dolt_gc)).
A folder of ten backups (0.9 to 6.0 GB each, about 32 GiB in all) made a
12.4 GiB store, which `dolt_gc()` took to 7.9 GiB in under three minutes.

`gc = true` runs it at the start of each run, which collects the
*previous* run's garbage. Same steady-state result, and it happens while
the working tree is provably clean, before the run has written anything —
but it does mean a brand-new store isn't collected until its second run.
It is **off by default** because gc rewrites the whole file, which is
time a routine no-op run shouldn't spend. It runs once per sync, before
the sync's first mirror, and every sync mirrors at least the newest
state, so with `gc = true` every sync collects. Running it by hand
periodically, with no sync running, is a fine alternative:

```sh
bazelisk build //third-party/doltlite:doltlite
bazel-bin/third-party/doltlite/doltlite <root>/lightroom/ingest/entities.doltlite_db "SELECT dolt_gc();"
```

## Why a re-ingest grew the store

A newer catalog adds a commit, and the file grows by the rows that commit
had to store again. `dolt_diff_stat('<old>', '<new>')` says which tables
those are without showing a value
([doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)). What catalogs from
different Lightroom versions showed:

- **A new photo is cheap**: one added row in every per-image table and a
  few modified ones.
- **A Lightroom upgrade can rewrite a whole column once.**
  `Adobe_libraryImageDevelopHistoryStep.text` went from `text` to a
  shorter `blob` in every row between two versions; later catalogs in the
  same format stored no rewrite.
- **A new face model rewrites the face tables** (`AgLibraryFace`,
  `AgLibraryFaceData`, `Adobe_libraryImageFaceProcessHistory`).
- **Comparisons by position are noise, not size.** Keying the sync tables
  on their unique index cut the rows modified between weekly backups by
  about 97% and changed the file by under 0.01%.

## Running it

As a DAG step — see the `lightroom` stanza in
[`docs/user/config_examples/all_sources.toml`](/docs/user/config_examples/all_sources.toml):

```toml
[[groups]]
id = "lightroom"
type = "lightroom"

[[steps]]
id = "lightroom/ingest"
command = "datalib-step run ingest lightroom"
network = "any"
[steps.params.catalog]
path = "~/Pictures/Lightroom/Lightroom Catalog-v14.lrcat"
```

and, for a folder of backups beside it or instead of it,
`[steps.params.backups]` with `path = "~/Pictures/Lightroom/Backups"`.

To run it with no config, run `datalib-step run ingest lightroom` by
hand with those params as JSON in `DATALIB_DAG_PARAMS`; [`first_time_dev.md`](/docs/dev/first_time_dev.md) §"One
source's download, with no config" has this exact case. The backup is
then `<root>/lightroom/ingest/entities.doltlite_db`.

## Reading the backup

Use the doltlite shell ([`docs/dev/doltlite.md`](/docs/dev/doltlite.md)
has where to get it and the general recipes):

```sh
bazelisk build //third-party/doltlite:doltlite
dl=bazel-bin/third-party/doltlite/doltlite
db=~/lr-root/lightroom/ingest/entities.doltlite_db

# What has this backup captured?
$dl -readonly $db "SELECT commit_hash, date, message FROM dolt_log;"

# Which photos were re-rated?
$dl -readonly $db "SELECT to_id_global, from_rating, to_rating FROM dolt_diff_Adobe_images
         WHERE diff_type = 'modified' AND to_commit = 'abc123…';"

# Every value a photo's row has ever held.
$dl -readonly $db "SELECT commit_date, rating, pick FROM dolt_history_Adobe_images
         WHERE id_global = '49AFB3AB-…' ORDER BY commit_date;"

# A photo deleted from the catalog months ago.
$dl -readonly $db "SELECT * FROM dolt_history_Adobe_images WHERE id_global = '…';"
```

`dolt_history_<table>` carries the full row at every commit, which is
how a deleted photo's metadata is recovered. One table as it was at a
commit is `dolt_at_<table>('<commit-ish>')`.

To see a whole catalog as it was — including columns or tables that HEAD
no longer has — open that commit by path; it is read-only and writes
nothing to the store:

```sh
$dl -readonly "$db/abc123…" "SELECT COUNT(*) FROM Adobe_images;"
```

## Scaling caveat

Each table is filled inside its own transaction and each catalog
mirrored is one commit, made once its last table is filled (a run that
replays backups makes one per backup, then one for the newest state), so
a crash mid-mirror leaves HEAD on the last commit and a dirty working set
that the next open discards
([doltlite.md § A writer's open discards the working set](/docs/dev/doltlite.md#a-writers-open-discards-the-working-set));
the next run refills from the source as every run does.

Peak memory is about twice the rows copied
([doltlite.md § What a write costs](/docs/dev/doltlite.md#what-a-write-costs)).

## The previews

The mirror holds the catalog only. These are the facts of the pictures
Lightroom keeps beside it, which
`datalib/backend/lightroom_previews` reads.

A **preview** is a JPEG Lightroom rendered from the original with the
person's edits applied. It is kept in the `<name> Previews.lrdata`
folder beside `<name>.lrcat`. A **smart preview** is something else, a
small DNG for editing offline.

**The file names.** A newer catalog (test catalog 03, version 1504001)
keeps one JPEG per size, `<a>/<abcd>/<uuid>-<digest>_<long edge>`, such
as `…-3219a2e1…_320` and `_756`. An older one (the 2020 catalogs in
the test repository's history) keeps every size in one `<uuid>-<digest>.lrprev`, each JPEG a section behind a short `AgHg`
header naming its level (`level_3`). `<uuid>` is the file's
`AgLibraryFile.id_global`, not the image's (all seven photos of catalog
03), and `<a>` and `<abcd>` are its first one and four characters
(`lightroom_previews/src/lib.rs`).

**Which render is current is said by `previews.db`**, in the same
folder. `ImageCacheEntry(imageId, uuid, digest, orientation)` gives one
render per photo, `imageId` being `Adobe_images.id_local`;
`PyramidLevel(uuid, digest, level, longDimension, …)` lists that
render's sizes. The folder alone cannot say: catalog 03's holds up to
five digests for one photo, older renders Lightroom has not yet thrown
away. Its 19 current sizes are all on disk, and every file in the folder
has a `PyramidLevel` row. `Pyramid.quality` (`thumbnail`, `smallRender`,
`standard`, `final`) says how far a render got.

**The current render can be smaller than the original**, since
Lightroom renders a size when something asks for it: in a large catalog
most photos have none, or only small ones (160 to 640 px for a photo
seen only in the grid).

**A preview is stored unturned.** `ImageCacheEntry.orientation` names
how to show it, as the stored picture's corners the shown top edge runs
between (`AB` upright, `BC` a quarter turn, the commonest in a real
library).

**A preview's path does not last.** Its name carries a digest that moves
on every edit, and Lightroom deletes and rebuilds previews on its own
schedule, so look the current render up each time.

`previews.db` in the test catalog is in rollback-journal mode, not WAL,
so a read-only open needs no `-shm` file. Whether Lightroom keeps it so
while it runs, and how long it holds a write lock, has not been tried.

