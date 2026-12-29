# apple_photos — versioned backup of an Apple Photos library's database

Apple Photos keeps everything it knows about a library — every asset,
album, person, face, keyword, edit and iCloud state — in
`<library>.photoslibrary/database/Photos.sqlite`, an ordinary SQLite
database with a Core Data schema. This provider mirrors that file into
a doltlite store with the engine `lightroom` uses,
[`datalib_etl_sqlite_mirror`](/datalib/backend/etl/sqlite_mirror/), and
so inherits everything
[`lightroom/INGEST.md`](../lightroom/INGEST.md) says about the model:
drop and refill every table each run, let doltlite's content-addressed
storage keep only what changed, and get `dolt_log` /
`dolt_history_<table>` / `dolt_diff_<table>` over the result. **Read
that document first.** This one covers only what is Photos-shaped. The
options, what the copy leaves out and the tables that matter are on the
source's page,
[`docs/user/sources/apple_photos.md`](../../../../../docs/user/sources/apple_photos.md)
(`datalib-step help apple_photos`); the config stanza is in
[`all_sources.toml`](/docs/user/config_examples/all_sources.toml). What
a photo's node is made from is in
[`TRANSLATE.md`](../apple_photos_render/TRANSLATE.md).

## What a library looks like

Measured on an 11-photo library written by macOS 26 (`LibrarySchemaVersion`
5001 in `database/DataModelVersion.plist`):

| | |
| --- | --- |
| tables | 89, plus 434 indexes and 22 triggers |
| `ZASSET` | 135 columns |
| more 1:1 side tables of `ZASSET` | `ZMEDIAANALYSISASSETATTRIBUTES`, `ZPHOTOANALYSISASSETATTRIBUTES`, … |
| the geo index | `Z_RT_Asset_boundedByRect`, an R-tree virtual table over each asset's latitude/longitude |
| a file | `originals/E/EE1CACED-….jpeg` |

A different macOS version has a different table count and different
join-table digits (Core Data's entity numbers). The mirror does not
care: every run discovers the schema afresh, which is the engine's whole
design.

## Keys: `Z_PK` is a rowid, `ZUUID` is the identity

Core Data keys every entity table on `Z_PK INTEGER PRIMARY KEY` — a
rowid alias, which Photos renumbers on a library repair or an iCloud
re-sync. Beside it, 32 tables carry `ZUUID`, the stable identifier
Photos itself uses (it is the name of the file under `originals/`).

The engine keys on a stable column when the source declares a
single-column UNIQUE index on it, as Lightroom does for `id_global`.
**Photos never declares `ZUUID` UNIQUE** — `ZASSET` has a plain
`Z_Asset_byUuidIndex` and nothing more — so the engine checks instead:
on each run, for every table where a `stable_key_columns` entry is
present but not declared UNIQUE, it counts rows, distinct values and
non-NULL values, and keys on the column when all three agree. Where they
do not (a table whose `ZUUID` is NULL for some rows) it keeps the
declared key and says so with a warning.

The reason it matters is the same as for Lightroom: a `Z_PK`
renumbering then reads as one modified column per row instead of every
row removed and re-added, and a photo's history stays one line in
`dolt_history_ZASSET` across it.
`tests/photos_roundtrip.rs::a_z_pk_renumbering_is_a_modification_not_a_churn`
asserts this, and `zuuid_is_the_key_wherever_it_holds` asserts the
NULL fallback against a fixture table built to need it.

## `skip_history`: what moves when nothing happened

Photos is never idle. `photolibraryd` and `photoanalysisd` keep the
database open and keep writing to it, and Core Data records every save
in its persistent history. Measured across one editing session on the
sample library (two favourites toggled, three imports, one album):

| table | rows changed | what it is |
| --- | --- | --- |
| `ACHANGE` | +86 | Core Data persistent history: one row per changed object per save |
| `ATRANSACTION` | +16 | one row per save |
| `ZBACKGROUNDJOBWORKITEM` | +24, −1 | the daemons' work queue |
| `Z_PRIMARYKEY` | 18 modified | Core Data's per-entity high-water marks |
| every touched row | `Z_OPT` bumped | Core Data's optimistic-locking version counter |

Against that, the edit itself was `ZFAVORITE` and `ZMODIFICATIONDATE`
on two `ZASSET` rows, three new assets with their side-table rows, and
one album.

`skip_history` excludes the tables in `HISTORY_TABLE_PATTERNS` and the
columns in `HISTORY_COLUMN_PATTERNS` (`apple_photos_config`).
The persistent history is a change log; the mirror's `dolt_log` *is* a
change log, with the actual before-and-after values rather than
Core Data's tombstones. The rest says nothing about a photo.

It defaults **on**, unlike lightroom's `skip_xmp`, because with those
tables in, a library nobody has opened still changes between any two
runs, and every run commits.
`a_favorite_toggle_is_one_modified_row_and_daemon_churn_is_nothing` pins
both halves: daemon writes alone commit nothing, and the favourite is
then exactly one modified row.

What is deliberately **not** excluded: the auto-curation relationship
columns (`ZASSET.Z*HIGHLIGHTBEING*`, `ZDAYGROUPHIGHLIGHT…`), which
Photos reshuffles as it builds Memories. They are noisy — five of the
six `ZASSET` rows modified in the session above moved only in those —
but they are real state of the library rather than bookkeeping;
`exclude_columns` drops them.

## The R-tree, and why shadow tables are skipped

`Z_RT_Asset_boundedByRect` is `CREATE VIRTUAL TABLE … USING RTREE`.
R-tree is compiled into doltlite
([doltlite.md § Plain SQLite files](/docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)),
so the engine reads it like any table and writes its rows to a plain
table of the same name.

Under it sit three **shadow tables** — `_node`, `_parent`, `_rowid` —
holding the R-tree's pages as opaque blobs. `sqlite_master` calls them
`table`; `PRAGMA table_list` calls them `shadow`, and the engine reads
the latter and skips them (`shadow_tables_skipped` in the run summary).
Mirrored, they would be the geo data stored twice, one copy of it
churning on every location edit.

FTS3/4/5 are compiled in too; a virtual table from a loadable extension
is one the engine lacks, and is skipped with its shadow tables.

## Reading a live library

Photos keeps `Photos.sqlite` in WAL mode and does not checkpoint it:
between two snapshots of the sample library the main file did not
change size while the `-wal` file went from 1.5 to 3.7 MB. Anything
that copies `Photos.sqlite` alone sees a stale library. The engine's
`VACUUM INTO` snapshot includes the WAL's rows; the daemons hold the
file open whether or not Photos.app is running, so there is no moment
when reading the live file is safe. When the snapshot fails, the engine
copies the file with its `-wal` and `-shm` sidecars
(`sqlite_mirror/src/mirror.rs`).

## macOS permissions

`~/Pictures/Photos Library.photoslibrary` is a location macOS protects.
A process without access gets `Operation not permitted` on a plain `ls`
of the bundle — not a prompt, and not a message that mentions
permissions. The wizard's field is `picks: "file"`, because a folder
chooser shows a `.photoslibrary` as a file and cannot select it. What was
measured, and Full Disk Access as the fallback for a terminal:
[`wizard_file_pickers.md`](/docs/dev/wizard_file_pickers.md#what-the-picker-buys-us-in-macos-permissions).
