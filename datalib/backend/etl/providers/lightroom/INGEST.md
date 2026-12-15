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
document is where the engine is explained;
[`apple_photos/INGEST.md`](../apple_photos/INGEST.md) and
[`whatsapp/INGEST.md`](../whatsapp/INGEST.md) cover only what differs
there.

The result is an incremental, versioned backup that costs one pass over
the catalog per run and stores only what actually changed, with every
prior state still queryable. Its `render_markdown` step makes a node
per photo and video, and a document summarizing it that search
reads; see [Rendering](#rendering).

[`CASE_STUDY.md`](CASE_STUDY.md) tells the story of this provider with
measurements, from first principles: what Lightroom and doltlite are,
what the diffs of real backups showed, and where the space goes.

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

That's the whole thing. The drop is unconditional — every mirror table,
not just the ones the source still has. That is what makes a table the
catalog *removed* disappear from HEAD instead of sitting there frozen and
indistinguishable from a live one, and it leaves no "is this one stale?"
question to compute or get wrong.

It looks wasteful and isn't: a table dropped and refilled with the same
schema and rows is no change to doltlite
([doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)), so mirroring an
unchanged catalog changes **no row at all** — asserted by
`sqlite_mirror/tests/mirror_roundtrip.rs::unchanged_source_produces_no_commit`,
which was watched failing against a deliberately broken build. The
sync's commit then holds its own `sync_runs` row and nothing else.

It also means the ingester never has to know how Lightroom marks rows
dirty. Whatever the catalog says today becomes HEAD; history
accumulates behind it.

### The copy runs inside SQLite

doltlite reads plain SQLite files
([doltlite.md § Plain SQLite files](/docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)),
so the mirror `ATTACH`es the catalog and moves rows with
`INSERT … SELECT`. No value crosses into Rust.

That is much faster (a 3.3 MB, 133-table catalog mirrored in ~220 ms on
doltlite 0.11.50), but the reason it's the right design is fidelity:
SQLite's dynamic typing
survives the hop. A Lightroom column with no declared type holds an
integer in one row and a blob in the next, and both arrive intact.
Marshalling through Rust would force a decision about what such a column
"is" — and getting it wrong would silently corrupt the backup.

The test fixture is minted by `//tests/fixtures:make_lightroom_catalog.py`
in a genrule rather than by Rust, so the input stays independent of the
engine under test.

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
| The source's indexes | A secondary index costs space in every commit and buys a backup nothing. A provider whose render reads a table by a column that is not its key names that one index itself (`MirrorOptions::indexes`), and the mirror makes it each time it fills the table: WhatsApp's render reads a chat's messages by `message.chat_row_id`, and Lightroom's and Apple Photos' read a photo's rows by the column that names it (`schema_raw.rs`). |
| Shadow tables | The backing storage of a virtual table (`<name>_node`, `_content`, …): an index's pages as blobs. The virtual table itself is mirrored, as rows, when the engine has its module (rtree does); one it lacks is skipped with a warning. `PRAGMA table_list` is what tells a shadow table from a real one — `sqlite_master` calls both `table`. A Lightroom catalog has none; a Photos library has an R-tree. |
| Triggers, views | Behavior, not data. The mirror is never written to by an application. |
| CHECK / FOREIGN KEY, collations | `PRAGMA table_info` doesn't surface them, and enforcing the source's integrity rules on a copy of already-valid data buys nothing. |
| Generated columns | No stored value to copy. |
| Column `DEFAULT`s | A rule for writes, and nothing writes to the mirror. See below. |

The schema is rebuilt from `PRAGMA table_xinfo` rather than replayed from
the source's `sqlite_master` text. Replaying verbatim does work — doltlite
0.11.50 parsed all 133 of a stock catalog's table definitions unchanged —
but it forecloses the two things this ingester needs to do to the
schema: drop a column, and choose a different primary key. Both are
textual surgery on arbitrary SQL if you start from the source text, and
neither is if you start from introspection.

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

A column's `DEFAULT` is not carried across at all. A default only ever
applies to a row inserted without a value for that column, and no such
insert happens here: the mirror names every column on both sides of its
`INSERT … SELECT`, so every mirrored value comes from the source row it
was copied from. A mirrored default could never fire — it would be
decoration on a backup — and reproducing it would mean either trusting
or parsing SQL text out of the `.lrcat`. So it goes the way of the CHECK
constraints and the foreign keys, for the same reason: the mirror copies
data, not the source's rules about writing.

## When the primary key changes

This is the one genuinely tricky part, and it has a clean answer here.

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

`sqlite_mirror/tests/mirror_roundtrip.rs::id_local_renumbering_is_a_modification_not_a_churn`
asserts this, and was watched producing
`["added" ×4, "removed" ×4]` against a build with the rewrite disabled
before being believed.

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

The middle two rows are the declared-key fallback, and it is *complete*
rather than best-effort: **79 tables carry an `id_local` column, and in
every one of them `id_local` is already the sole declared `PRIMARY
KEY`.** So there is no table where a stable-looking column sits unused —
26 of those 79 also have `id_global` and prefer it, the other 53 keep
`id_local`, and the fallback reaches all of them without a special case.

The 22 tables with no `PRIMARY KEY` are mostly the Adobe cloud-sync
bookkeeping (`AgOzSpaceIds`, `AgPendingOzAssets`, `Migrated*`, …), plus
two stack tables and `AgLibraryImageSyncedAssetData`. Most have no
`id_local` either; their columns are things like `(ozCatalogId,
ozSpaceId)`. Without a key, a table diffs by position, not content
([doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)): the mirror copies
it in the source's scan order, so an unchanged table is no change, but
a row added or deleted in the middle reads as a run of `modified` rows.
On a real set of weekly backups, `AgLibraryImageSyncedAssetData` showed
121,114 of 224,500 rows modified between two of them although the
payload column differed in fewer than 20,000.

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
and is routinely the single largest column in a catalog — 486 KB of a
3.3 MB sample, with individual rows up to 72 KB. `AgMetadataSearchIndex`
holds flattened search strings rebuilt from the harvested EXIF/IPTC
tables.

The search strings are wholly derived from columns that stay. The XMP
mostly is too, but not entirely: a photo's title and headline, and the
UTC offset of the time it was taken, are only there, so a source with
`skip_xmp` renders photos with no title and, for most of them, no known
time zone, and says so on its Manage row. `skip_xmp = true` drops both. The column is **absent** from the mirrored table, not blanked
— so it costs nothing in the store and never appears in a diff.

It is **off by default**: a backup should be a faithful mirror unless you
say otherwise. Turn it on when catalog size matters more than being able
to reconstruct the `.lrcat`.

Arbitrary `Table.column` globs work too, via `exclude_columns`.

## How Lightroom keeps a capture time

Measured on Lightroom Classic 15.6 (catalog version 1504001), on a Mac
set to Berlin time: 80 black test photos and videos, each with its date
written a different way by exiftool, imported into a new catalog; six of
them changed with Edit Capture Time, everything written back with Save
Metadata to Files, then 20 more imported to find where an offset in
`captureTime` comes from. Where a fact here is about a real catalog
rather than the test, it says so.

### The sort: the clock time, then the file name

`Adobe_images.captureTime` is free text (the column has no declared
type), almost always the camera's clock reading with no UTC offset:
`2024-07-01T14:00:00.000`. **Lightroom sorts on the clock part of it,
with any offset dropped, then on the file name.** That one rule placed
all 80 test files.

- **An offset is dropped even where it is stored.** A photo whose
  `captureTime` is `2024-07-03T14:00:00+02:00` sorts among that day's
  other 14:00s by name. A plain text sort would put it first (`+` sorts
  before `.`); its moment, 12:00 UTC, would put it two hours earlier.
  Two at `14:00:00-07:00` (21:00 UTC) sort with the 14:00s, not with a
  file at `21:00:00`.
- **The clock part sorts like text**, since every value is written the
  same way: subseconds in order (`.100` before `.900`), and a bare date
  (`2024-08-01`, below) as midnight. Whether Lightroom compares the text
  or parses it without a zone, the test cannot tell.
- **Ties go by file name, not import order:** two files imported hours
  later sorted before an earlier one at the same 1904 time.

So photos line up in Lightroom when their clocks *read* the same, not
when they were taken at the same moment. A photo at 14:01 +02:00 sorts
after one taken a minute later at 05:02 −07:00; the two 02:30s of the
night the clocks go back tie; a phone that sets its own zone and a
camera left on home time drift apart by the difference between the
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
shows 05:00 everywhere, not the 14:00 that moment was in Berlin. The
Capture Date/Time fallback means a photo with no `DateTimeOriginal`
shows its file's date while it sorts by its capture time: after Save
Metadata to Files rewrote one, it showed that day, and still sorted in
2024.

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
  `xmp:ModifyDate`. It is neither the file's modified nor its created
  date (both a year earlier in the test).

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

No other table holds a photo's offset. Searching every text column of
the test catalog for a time with one found, besides `captureTime`, only
Lightroom's own clocks: `AgLibraryImport.importDate` (the computer's
zone) and `AgLibraryImageChangeCounter.changedAtTime` (UTC). There is no
zone column; the year, month and day columns behind the Library
filter's Date column (`AgHarvestedExifMetadata.dateYear` and so on)
carry none. That filter reads those columns, not `captureTime`.

**Read Metadata from Files puts the file's times back**, after a
warning that it will replace the catalog's metadata: `captureTime`
and the XMP's dates become what the file says, and an offset the
catalog had and the file lacks is gone. So a time fixed in the catalog
alone lasts only until someone reads metadata from that file; Synchronize
Folder, with the files unchanged on disk, left such times alone.

A HEIC is read like a JPEG (its `OffsetTimeOriginal` kept in the XMP),
and Convert Photo to DNG keeps `DateTimeOriginal` and
`OffsetTimeOriginal` in the DNG it writes. Not yet measured: which
older version of Lightroom gave a dateless JPEG an offset (below).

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
of having done so. An AVI with an MPEG-4 Part 2 stream was refused at
import as unrecognizable; one with Motion JPEG and PCM sound, as old
cameras wrote, was taken.

### What a real catalog holds

One real catalog of about 220,000 photos, read for counts only:

- **5,820 had an offset in `captureTime`**, all `-07:00` in summer or
  `-08:00` in winter (one zone's two offsets) and none edited. 748 equal
  their `xmp:ModifyDate`: the two sources above, 590 of them AVI, MPG,
  VOB and MOV videos, whose "capture time" is then most likely when they
  were imported. The other 5,072 are JPEGs whose XMP holds no date at
  all. Lightroom 15.6 gives such a file its modified date in UTC with no
  offset, so an older version probably wrote these; either way the time
  is a fallback, not one the photo records.
- **`captureTime` is spelled a dozen ways**: zero to seven fractional
  digits, and on 157 videos no seconds at all (`…T14:00`,
  `…T14:00-07:00`), copied from an `xmp:CreateDate` or `xmp:ModifyDate`
  with none. Lightroom 15.6 adds the seconds instead, so these are
  probably an older version's too. 675 have none.
- **About 4,700 have an edited capture time**, two-thirds of them DNGs
  (the test had none). 4,004 shifts are whole hours under a day; 360 are
  hours plus seconds to about 20 minutes; 313 move more than a day. Which
  were zone changes and which clock fixes, the catalog does not say; its
  owner used whole hours for zones and minutes for drift.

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
  −07:00 set to 14:00 becomes 14:00 −07:00. The one trace in the
  Metadata panel is Date Time, the modify date, still showing 05:00
  beside a Capture Time of 14:00: the file had no modify date, so
  Lightroom copied the capture time into `xmp:ModifyDate` at import, and
  Save Metadata to Files wrote it into the file.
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

Lightroom treats both alike, and since it never shows the offset, both
look right there.

Someone who knows how they used Edit Capture Time can read the edit back.
The camera's moment is `originalCaptureTime` with the old offset. If
whole hours of a shift were always a change of zone, and any leftover of
minutes and seconds a fix to the clock, then **Lightroom's edited clock
time with the old offset plus the shift's whole hours** is the time
Lightroom shows, in the zone it was taken in, at the camera's moment
moved only by the fine-tune. That is an assumption about one person's
habits, true of one real catalog's owner and not of everyone: a shift of
an hour can just as well fix a clock left off daylight saving. It also
needs an old offset, a clock right to the hour, and a zone shift that
lands on a real offset (−12:00 to +14:00); a shift of more than a day put
a wrong date right, and says nothing about the zone.

### Save Metadata to Files

**It rewrites every JPEG and no video**, and makes no sidecar for one: a
video's edits live only in the catalog. Into a JPEG it writes the
catalog's time as EXIF `DateTimeOriginal`, keeping `OffsetTimeOriginal`
as it was, so the file can end up with an offset that does not belong to
its time. Where the file's EXIF and XMP disagreed, the camera's EXIF
value is replaced by the XMP's. EXIF `ModifyDate` keeps the time from
before the edit. Each file's modified date becomes the time of the save.

### What the render makes of it today

`lightroom_render/src/photo.rs::capture_time` takes `captureTime` whole
when it carries an offset, and the photo says the offset came from
`captureTime` (`offset_from: capture_time`); otherwise its clock time,
with the offset from `exif:DateTimeOriginal`, else
`photoshop:DateCreated`, else `xmp:CreateDate`, else
`capture_time_zone`, else UTC. Each photo read as UTC carries a
`capture_time_assumed_utc` warning naming `capture_time_zone`, which
fixes them all. That is right for an unedited photo whose
camera recorded an offset, and for an unedited video whose camera wrote
true UTC, where `captureTime` and the `Z` are both UTC. For a photo or
video whose time was edited, it uses the offset from before the edit (a
shifted video's new `DateTimeOriginal` has none, so it takes the `Z`
from `CreateDate`), which is right only when the edit fixed the clock
rather than the zone. It is wrong for:

- **an offset copied from a modify date or an import time**, which is
  the zone a file was saved or imported in, not necessarily the one the
  photo was taken in; and once such a photo's time is edited, it has no
  offset at all, and is read in `capture_time_zone` or as UTC;
- **a time with no seconds, or a bare date**, which it cannot parse, so
  the photo gets no capture time (157 videos in the real catalog);
- **a camera that wrote local time into QuickTime's UTC field**, which
  nothing in the catalog reveals.

## Schema evolution

There is no schema-reconciliation logic, because there is nothing to
reconcile: **every run drops every mirrored table and recreates it from
the source.** Discovery is unconditional and per-run, so a growing
catalog needs no configuration at all.

| Source changed | Mirror does | Cost |
| --- | --- | --- |
| New table | creates it | none |
| New column | rebuilds the table with it | none |
| Column removed / retyped / renamed | rebuilds the table without it | none |
| Primary key moved | rebuilds the table on the new key | none |
| Table gone | drops it, so HEAD means "the catalog as it is now" | none |

"None" is the accurate answer in every row, and that is the whole point
of the design: rebuilding is free for the reason in §"The model", so a
rebuild from an unchanged catalog leaves `dolt_status` clean and produces
no commit — which `unchanged_source_produces_no_commit` asserts, for
schema stability as well as row stability.

Diff quality and history are untouched by the rebuild: a keyed row
edited in the source still reads as `modified` in `dolt_diff_<table>`,
and `dolt_history_<table>` keeps every prior version across the drop,
schema changes included.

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

Both halves — the absence from `dolt_history_`, and the recovery at the
old commit — are pinned by
`a_dropped_columns_values_survive_at_their_commit` (which recovers by
branching, in one sqlx session).

## Large values

The mirror's `id_global` rewrite is an `INSERT … SELECT` into a table
keyed by text, the shape doltlite corrupted large values in before
0.11.53
([doltlite.md § Versions](/docs/dev/doltlite.md#versions-the-storage-format-and-what-each-pin-brought)).
`large_values_round_trip_byte_for_byte` compares every XMP packet
against the source byte for byte. `hack/doltlite_blob_bug/run.sh`
re-checks upstream: it fetches the doltlite CLI at `MODULE.bazel`'s pin,
or at `DOLTLITE_VERSION`, or runs `DOLTLITE_BIN`, and prints the
`dolt_version()` of the binary it ran.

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
and they are a chronological progression of one library. What each run
touches, out of 113 tables:

| Catalog | Tables changed | The diff, in words |
| --- | --- | --- |
| `fresh` | 38 | first ingest — the tables that have rows (Lightroom creates all 113 up front; the rest are empty, and an empty table is no data change) |
| `gps_captions_collections_keywords` | 32 | +4 keywords, +2/−1 collections, 2 photos' EXIF modified (the GPS), **0 photos added** |
| `two_more_photos_and_edits` | 46 | **+2 photos**, with their EXIF and IPTC rows |
| `more_face_tags_gps_edit` | 23 | +4 face tags, 3 EXIF rows modified, **0 photos added or removed** |

The tests assert those counts per table, so the diffs have to keep
agreeing with what the catalogs' own filenames claim happened. Re-running
the last catalog rewrites all 358 rows and produces no commit, and the
stacked store is smaller than the four catalogs side by side.

These catalogs are also a **second Lightroom schema version** — 115
`sqlite_master` tables against the 133 of the catalog the design was
first checked on — and `stale_tables_dropped == 0` holds across all
four, since no table disappears between them.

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
that backup is a problem on the Manage row until a newer one arrives.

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
  date, is reported as a problem on the Manage row.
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
catalog:

- the order, dates and messages of the commits;
- the `lightroom_snapshots` rows;
- a late older backup;
- a changed filter;
- the live catalog on top;
- an unchanged catalog committing nothing;
- a HEAD left behind, put right;
- a deleted newest backup;
- backups known by their bytes;
- a backup that will not mirror;
- a stopped run.

## Store size and `gc`

An uncollected store grows every run, a no-op run included
([doltlite.md § Disk space and `dolt_gc`](/docs/dev/doltlite.md#disk-space-and-dolt_gc)).
Measured on a real 3.1 MB catalog (133 tables, 1949 rows, 50 images),
after a few runs' history, on doltlite 0.11.50:

| | Size |
| --- | --- |
| The `.lrcat` itself | 3.1 MB |
| Mirror, collected | **1.4 MB** |
| Mirror, collected, `skip_xmp` | **812 KB** |
| Mirror, *not* collected | 4.0 – 5.2 MB, growing per run |

The same holds at scale. A backups folder of ten catalogs (0.9 to 6.0 GB
each, about 32 GiB in all; the newest 135 tables and 5.4 million rows),
ingested in date order and never collected:

| | Size |
| --- | --- |
| Mirror, *not* collected | **12.38 GiB** (13,293,589,085 bytes) |
| Same file after `dolt_gc()` | **7.86 GiB** (8,443,844,496 bytes) |
| Chunks removed | 783,443 of 1,756,444 (45%) |
| Time to collect, Apple Silicon laptop | 2 min 41 s |

That is a third of the file, taking the store from about 0.4 of the
source's size to about 0.25. Collecting a copy of the file is a safe way to
measure it without touching the store.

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

## Why a re-ingest grew the store, and how to find out

A second ingest of a newer catalog adds a commit, and the file grows by
the rows that commit had to store again. Which tables those are can be
read from the store's metadata alone, without looking at a single row's
contents. Take the two `download` commits from `dolt_log`, then:

```sh
D=datalib-doltlite   # or the doltlite build from the section above
DB=<root>/lightroom/ingest/entities.doltlite_db
$D -readonly $DB "SELECT commit_hash, substr(message,1,140), date FROM dolt_log ORDER BY date;"

# which tables changed, and how much (counts only)
$D -readonly $DB "SELECT table_name, rows_unmodified, rows_added, rows_deleted, rows_modified, cells_modified
                    FROM dolt_diff_stat('<old>', '<new>')
                   ORDER BY rows_added+rows_deleted+rows_modified DESC LIMIT 40;"

# for one table with lots of modified rows: which column changed, and did its storage type change?
$D -readonly $DB "SELECT count(*), sum(from_c IS NOT to_c), sum(typeof(from_c) IS NOT typeof(to_c))
                    FROM dolt_diff_<table>('<old>', '<new>') WHERE diff_type = 'modified';"
```

`cells_modified / rows_modified` is the quickest signal: near 1.0 means
one column changed in every row. `pragma_table_info('<table>')` lists
the columns without reading data. The row-level diff is a per-table
vtab, `dolt_diff_<table>('<from>', '<to>')`, not the three-argument
`dolt_diff(...)`
([doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)).

What three catalogs from different Lightroom generations (2016, 2018,
2019) showed:

- **New photos are cheap and honest.** Each new image is one added row
  in every per-image table (`Adobe_images`, `AgLibraryFile`,
  `Adobe_imageDevelopSettings`, …) and a few modified ones. The row
  counts add up exactly: old rows + added − deleted = new rows.
- **A change of storage type rewrites every row of that column.**
  Between the first two catalogs, `Adobe_libraryImageDevelopHistoryStep.text`
  went from `text` to `blob` in every row while its `digest` and `name`
  stayed the same, and the values got shorter. That fits Lightroom
  compressing the value in newer versions; the format was not identified.
  The mirror copies what the source holds, so the whole column is stored
  again once. The next catalog with the same format stored no rewrite.
- **Reprocessing rewrites rows too.** The face tables
  (`Adobe_libraryImageFaceProcessHistory`, `AgLibraryFace`,
  `AgLibraryFaceData`) had nearly every row modified in one column when
  the face model changed. That is real change in the source, not churn.
- **A stable key is why this reads as an edit.** `id_global` keys most
  tables, so a changed column is a modified row rather than a delete and
  an add ([When the primary key changes](#when-the-primary-key-changes)).
  Keyless tables compare by position, so they show as wholly modified
  whenever rows are added; `AgLibraryImageSyncedAssetData` did before the
  mirror keyed it on its unique index.
- **The size ratio is not the diff.** A catalog that shrank in the source
  still grew the store, because a store keeps every version. And a
  quieter diff is not a smaller file: keying the sync tables cut the
  rows modified between weekly backups by about 97% and changed the file
  by under 0.01%, because those tables are small. On the ten-catalog
  store above the size was history plus uncollected garbage, and
  `dolt_gc` (above) reclaimed a third of it.

The counts say *what* changed; only the values say *why*, and this
recipe deliberately does not read them. The causes above are inferences
from column names, types and lengths.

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

# What changed in the latest run, and in which tables?
$dl -readonly $db "SELECT table_name FROM dolt_diff WHERE commit_hash = 'abc123…';"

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
A multi-hundred-GB database would want the copy chunked by primary-key
range; a Lightroom catalog (tens of MB) is nowhere near that.

## Rendering

`lightroom_render` makes one node per image, a document whose
one section lists its title, caption, file, time taken, keywords,
people, albums, place and rating; the keyword index and the embeddings
read that section, and the `photos` applet draws the picture. How a photo's time gets its
offset: [How Lightroom keeps a capture
time](#how-lightroom-keeps-a-capture-time). What it reads: [Where a
photo's facts are](#where-a-photos-facts-are) below, and the crate's
`src/read.rs`. Render reads only the mirror and fills a
`NormalizedPhoto` (`datalib_photo_schema`) for each image, which is all
the `photos` applet reads of a source; the applet reads the previews
itself, live ([The previews](#the-previews)). The photo's
`original.shown` is how Lightroom turns and crops the file, for drawing
it where there is no preview ([A photo with no large
preview](#a-photo-with-no-large-preview)).

A photo sits in its folder, under its root folder and the catalog's
Folders section, and is filed under each keyword and collection it has,
each under the Keywords or Collections section, and under each person in
it, under the People section (`src/tree.rs`). Every container is emitted
once, from the catalog's own tables, as the Library panel lists it: the
catalog and its four sections, each root folder and folder, each keyword,
each person keyword (a place under People rather than Keywords, as
Lightroom's People view shows them), and each collection and set — an
empty one too. A smart collection sits among them and holds nothing: the
catalog keeps its rules (`AgLibraryCollectionContent`), not its members.

Each container keeps its node through a rename or a move inside
Lightroom, because its uuid comes from the catalog's id for it rather
than its name or path:

- **A keyword or collection** by its table's `id_local`. A collection
  has no `id_global`.
- **A folder** by its `AgLibraryFolder.id_global`.
- **A root folder** by its own `AgLibraryFolder` row, the one whose
  `pathFromRoot` is empty, not by its `AgLibraryRootFolder` row. Test
  catalogs 02 and 03 each have a new `AgLibraryRootFolder` row, a new
  `id_local` and `id_global` for the same `absolutePath`, made when the
  copied catalog was pointed at the photos, while the folder row under
  it kept its `id_global` in all four.
- **A folder level or a root with no `AgLibraryFolder` row** by its
  path, so renaming it makes a new node.

A photo's keywords are `keyword:` terms, the people tagged on its faces
or by person keywords `pictured:` terms (which `with:` reads too), its
stars a `rating:` term, and every collection it is a member of a
`collection:` term. Lightroom keeps collections in two trees of the same
shape: `AgLibraryCollection` (collections, their sets, the quick
collection, which is the one `systemOnly` collection read, and saved
books, slideshows, prints and web galleries) and
`AgLibraryPublishedCollection` (each publish service's collections),
each with its `…Image` table of members. A smart collection has no
member rows (its rules are in `AgLibraryCollectionContent`), so no photo
is a `collection:` member of one. Keywords, people and collections are
`label:` terms as well. A photo whose time was read as UTC, for want of
an offset in the photo and of `capture_time_zone`, is a
`time_zone:unknown` term.

### Where a photo's facts are

**One photo or video is one `Adobe_images` row**, named everywhere else
by its `id_local`, mostly in a column called `image`; its `id_global` is
a UUID, which the mirror keys the table on. Each photo is a render unit
of its own, keyed by that `id_global` and read 500 at a time, so a sync
that changed one photo renders that one ([photo-common §"A
pass"](/datalib/backend/etl/photo-common/README.md#a-pass)). A row of a
table keyed by `image` (`schema_raw.rs::IMAGE_TABLES`), or a face's
keyword, is mapped back to its photo; a keyword, collection, folder or
interned name it names is one of its declared inputs, so renaming one
renders the photos under it. The catalog's folders, keywords and
collections, and `Adobe_variablesTable`, are read whole, as one more
unit that lays out the tree. The test catalog named
below is catalog 03 of the [four](#verified-against-four-real-catalogs),
`more_face_tags_gps_edit`, which Bazel also fetches with its previews
and originals (`@lightroom_catalog_03_previews`, for
`lightroom_render:catalog_03` and `applets:photos_catalog_03`).

| what | where |
| --- | --- |
| capture time | `Adobe_images.captureTime`, a clock reading with no offset; the offset only in the XMP ([The offset](#the-offset)) |
| title, headline | only in the XMP: `dc:title`, `photoshop:Headline` |
| the XMP | `Adobe_AdditionalMetadata.xmp`: a 4-byte big-endian length, then the packet, zlib-compressed (`xmp.rs`) |
| last edited | `Adobe_images.touchTime`, seconds since 2001-01-01 UTC, so an instant |
| rating, pick, color label, size | `Adobe_images.rating`, `.pick`, `.colorLabels`, `.fileWidth`, `.fileHeight` |
| a virtual copy | `Adobe_images.copyName`, empty on the master |
| caption, copyright | `AgLibraryIPTC.caption`, `.copyright` |
| GPS | `AgHarvestedExifMetadata.gpsLatitude`, `.gpsLongitude`, where `.hasGPS = 1` |
| camera, lens, exposure | the same row: `cameraModelRef` → `AgInternedExifCameraModel`, `lensRef` → `AgInternedExifLens`; `isoSpeedRating`, `focalLength`, and `shutterSpeed` and `aperture` as APEX values |
| place names, creator | `AgHarvestedIptcMetadata` → `AgInternedIptcCity`, `…State`, `…Country`, `…Location`, `…Creator`. The test catalog's were filled by Lightroom from the GPS (`locationDataOrigination = 'gps'`). |
| keywords | `AgLibraryKeywordImage` → `AgLibraryKeyword`, a tree by `parent` whose root has no name |
| people | a keyword with `keywordType = 'person'`. A face is an `AgLibraryFace` row, its corners `tl_x`, `tl_y`, `br_x`, `br_y` as fractions of the picture turned but not cropped (render moves them onto the cropped picture; [A photo with no large preview](#a-photo-with-no-large-preview)), named through `AgLibraryKeywordFace.tag`; a face counts once a person confirmed it (`userPick = 1`, `userReject` not set) |
| collections | above |
| a video's length | `AgVideoInfo.duration` |
| the file | `Adobe_images.rootFile` → `AgLibraryFile` (`id_global`, `baseName`, `extension`) → `AgLibraryFolder` (`pathFromRoot`, `rootFolder`) → `AgLibraryRootFolder` (`absolutePath`, and `relativePathFromCatalog` for a library that moved with its catalog) |
| where the catalog is | `Adobe_variablesTable`'s `Adobe_lastScannedCatalogPath`, where Lightroom last opened it; a source's `catalog_path` wins, for a catalog moved or read from another machine |

Not in any test catalog yet: a virtual copy, a RAW original, a photo
with no preview.

### The previews

A **preview** is a JPEG Lightroom rendered from the original with the
person's edits applied. It is kept in the `<name> Previews.lrdata`
folder beside `<name>.lrcat`, which is how the photos applet and the
`embed_images` step find it from the catalog's path. Both read it
through one crate, `datalib/backend/photo_pictures`, which reads
Lightroom's layout through `datalib/backend/lightroom_previews`. A **smart preview** is something else, a small DNG for
editing offline that a browser cannot show, and nothing here reads it.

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
Lightroom renders a size when something asks for it: photo 87's goes up
to 756 px of a 1,200 px original, while an older render of it has a
1,200 px level. The photo card says so.

**A preview is stored unturned.** `ImageCacheEntry.orientation` names
how to show it, as the stored picture's corners the shown top edge runs
between (`AB` upright, `BC` a quarter turn, the commonest in a real
library); the applet writes the matching EXIF Orientation into the JPEG
it serves.

**Render stores no preview path.** A preview's name carries a digest
that moves on every edit, and Lightroom deletes and rebuilds previews on
its own schedule, so a path written at render would go stale between
syncs. The applet looks the current render up on each request: it opens
`previews.db` read-only, takes the smallest size at least 320 px across
for a thumbnail and the largest for the full view, reads the loose file
or else the `.lrprev`'s level, and builds every path from a uuid and a
digest it checked the shape of, never from the request. With no preview
large enough it draws the original ([A photo with no large
preview](#a-photo-with-no-large-preview)), and says which in
`X-Datalib-Image-From` (`preview` or `original`).

`previews.db` in the test catalog is in rollback-journal mode, not WAL,
so a read-only open needs no `-shm` file. Whether Lightroom keeps it so
while it runs, and how long it holds a write lock, has not been tried.

**`embed_images` embeds a preview where there is one large enough.** A
source's `embed_images` step reads `previews.db` once a run, takes each
photo's current render at the smallest size at least 1,024 px long, and
hands the model its bytes with the turn `ImageCacheEntry.orientation`
names, so the vector is of the picture as Lightroom shows it, edits and
crop included. Where no size is that long it embeds the original drawn
as below, else the largest preview. A photo is read again only when its
render, size or turn moves, or its original or its crop does. A photo
with neither a preview nor its original here is a `no_picture`
problem on its document, and is read again once one appears; a catalog
whose previews folder is not on this computer is one problem for the
run, and its photos keep what was filed for them
(`datalib_step/lib/src/embed_images.rs`).

### A photo with no large preview

Lightroom draws a preview when something asks for one, so in a large
catalog most photos have none, or only small ones (160 to 640 px for a
photo seen only in the grid). For a photo, not a video, whose largest
preview is under 1,024 px, both the applet and `embed_images` draw the
original instead, on a mac (`datalib/backend/photo_pictures`):

1. The file is found where `AgLibraryRootFolder.absolutePath` and the
   folder say, else at `relativePathFromCatalog` beside the catalog.
2. Apple's ImageIO decodes it, so a JPEG, a HEIC, a PNG, a DNG and
   other cameras' raw files are read alike
   (`datalib/backend/image_decode`).
3. It is cropped as `Adobe_imageDevelopSettings.text` says, then turned
   as `Adobe_images.orientation` says, and written as a JPEG no longer
   than the size asked (at most 2,560 px).

Both the crop and the orientation are of the file's stored pixels,
before the turn. `CropLeft`, `CropTop`, `CropRight` and `CropBottom`
are 0–1 fractions of the stored width and height, and (`CropLeft`,
`CropTop`) and (`CropRight`, `CropBottom`) are opposite corners of the
kept rectangle, whose sides are turned `CropAngle` degrees clockwise.
Lightroom leaves out a value at its default (a `CropTop` of 0, a
`CropRight` of 1). The orientation is the same code `previews.db` gives
a preview; a catalog's `orientation` and `ImageCacheEntry.orientation`
agreed for all 52,802 photos with a preview in one real catalog. The
kept rectangle's size matches `Pyramid.croppedWidth` and
`croppedHeight` to the pixel, with an angle and on a turned photo
(`image_decode/src/develop.rs`'s tests take one such photo's numbers).

**A face is kept on the turned picture before the crop**, and before
Upright. Matched against the faces Apple's face detector found in 180
tagged photos of a real catalog, none with Upright: a tag on a photo
with no crop sat on a face in the preview 92 times of 97; on a cropped
photo 37 of 185 sat on one as they are, and 136 of the 151 inside a
straight crop once carried through it. So render places each face through the crop
(`datalib_photo_schema::shown::face_as_shown`), on a preview and on an
original drawn alike; a face the crop drops leaves the person without
one. Upright is not applied to a face either, so on a preview with
Upright a face can sit a little off; on an original drawn here, which
has no Upright, it sits where the drawn picture has it.

What is not applied: Upright, a manual perspective, lens corrections
and every tone and colour edit. Drawn small beside Lightroom's own
preview, 88 photos of every format and turn in that catalog came out the
same size, and alike but for the photos with Upright or a perspective
rotation. The photo card says the picture is the original, cropped and
turned, without its colour and tone edits.

**`file_inventory` as a companion**, if you want to know whether the files the
catalog points at are still there.
