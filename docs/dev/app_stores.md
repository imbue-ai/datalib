# The stores under a data root, and who owns each

```
<data_root>/<group>/ingest/entities.doltlite_db   per-source entities + sync bookkeeping
<data_root>/<group>/ingest/blobs.sqlite           content-addressed blobs (plain SQLite)
<data_root>/<group>/render_markdown/…             its render store: every document + its rows
<data_root>/<group>/<function>/problems.sqlite    the problems of a step with no store of
                                                  its own (plain SQLite; `etl/README.md`
                                                  § "Problems stay in the step that found them")
<data_root>/<group>/render_time_series/time_series.doltlite_db
                                                  a source's time series and their points,
                                                  as encoded chunks (`docs/dev/time_series.md`)
<data_root>/<group>/render_occurrences/occurrences.doltlite_db
                                                  a calendar's occurrences in a window of
                                                  days, one row each, replaced whole by each
                                                  run (`calendar_render/src/occurrences/`)
<data_root>/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite   datalib_nodes / documents / edges / problems /
                                                  step_problems (every step's problems, copied) /
                                                  filings, and each node of the tree the rows sit
                                                  in, as its own datalib_nodes row /
                                                  contact_records (one per card, by its
                                                  document), their handles and numbers
                                                  (who each handle is, per source, and how much
                                                  they wrote in each document);
                                                  the search terms: every id, handle, title,
                                                  label and name each row answers to, each
                                                  row named by its `datalib_nodes` rowid, indexed
                                                  by word and by every three characters (so
                                                  `from:ike` is a lookup), and the names each
                                                  handle went by (`etl/render/src/search_terms.rs`); plain
                                                  SQLite in WAL mode, its version the
                                                  `store_generation` row. Beside them the
                                                  search index's `search_*` tables: each
                                                  message's keyword postings, no text
                                                  (`datalib/backend/search_index`)
<data_root>/unified_grid_and_search_index/search_index/inference_cache.sqlite
                                                  each embedded document's chunks, their
                                                  places and prompt hashes, which the
                                                  sources' `embed` steps cut, and each
                                                  chunk's slot in its model's vectors file under
                                                  its model and prompt hash; each picture an
                                                  `embed_images` step embedded and the hash of
                                                  what it read (plain SQLite); a file
                                                  of its own so a reset of the grid index keeps it
<data_root>/unified_grid_and_search_index/search_index/vectors.<model>.<n>.f16
                                                  every chunk or picture one model embedded, as a unit
                                                  vector in half precision, end to end;
                                                  `<model>` the model's file and a hash of its
                                                  pin, `<n>` the generation the cache names for
                                                  it. Written by the cache's
                                                  writers, mapped read-only by search
<data_root>/unified_grid_and_search_index/embedding_map/embedding_map.json
                                                  every embedded document's place on
                                                  the map card; replaced whole by
                                                  each run, deleted by a reset
<data_root>/unified_time_series_index/time_series_index/time_series.doltlite_db
                                                  every source's time series rows, and the
                                                  store and commit to read each source's
                                                  points from; no points
<data_root>/datalib_curated/datalib_contacts/contacts.doltlite_db
                                                  contacts a person made, the handles
                                                  linked to them and the photo they put
                                                  on one; written only by the
                                                  `datalib_contacts` applet
<data_root>/datalib_curated/datalib_annotations/annotations.doltlite_db
                                                  the labels a person made and what a
                                                  person or an agent said about things:
                                                  filings, stars, picks, comments; written
                                                  only by the `datalib_annotations`
                                                  applet, read by the contacts applet
                                                  and the grid applet
<data_root>/datalib_curated/datalib_problem_mutes/mutes.doltlite_db
                                                  the problem rows a person muted; written
                                                  only by the `unified_grid_and_search_index`
                                                  applet, read by `datalib-http`, which
                                                  leaves them out of the Manage counts
<data_root>/datalib_curated/datalib_home/home.doltlite_db
                                                  the folders a person made under Home in
                                                  the Library tree and the links in them;
                                                  written and read only by the
                                                  `unified_grid_and_search_index` applet
<data_root>/system/disk_stats.sqlite              bytes on disk, and free space on
                                                  the disk, over time (plain SQLite;
                                                  any sqlite3 opens it)
<data_root>/system/remote_media.doltlite_db       what remote media a person let a document
                                                  load, and the URLs the server's retired
                                                  proxy fetched
<data_root>/system/remote_media/<sha256>          the bytes that proxy kept, read by a
                                                  source's download; on most roots absent
<data_root>/system/map_tiles.json                 whether the places map may fetch
                                                  OpenStreetMap's tiles: `{"on": bool}`,
                                                  on when absent
<data_root>/system/map_tiles/<z>/<x>/<y>.png      the OpenStreetMap tiles the places map
                                                  drew, fetched by `datalib-http` and
                                                  fetched again once a week old; not a
                                                  store, and safe to delete
<data_root>/system/runs/runs.sqlite               every run's step states, log lines and
                                                  metrics, plus the app server's own log;
                                                  every process — runner, step attempt,
                                                  server launch, page of the app — a
                                                  row in `processes`
                                                  (plain SQLite; any sqlite3 opens it).
                                                  Its own directory, so the journal beside
                                                  it counts with it on the Manage screen,
                                                  as does each `runs.bak_<stamp>.sqlite`: the
                                                  old file, copied aside when a new build
                                                  or a torn file made it start over
<data_root>/system/supervisor.sqlite              requests (every sync anyone asked for,
                                                  and how it ended), steps turned off and
                                                  jobs (a reset, a purge, a compaction;
                                                  the loop's own prepare pass is
                                                  one too): the tables anyone may write and
                                                  the loop reads; and the loop's own
                                                  tables — each step's state now, its
                                                  last run and last success, each
                                                  sink's version,
                                                  the run in flight, every process it
                                                  started (plain SQLite; only the process
                                                  holding `runner-lock` writes the loop's
                                                  own tables; every commit is announced)
<data_root>/system/supervisor-listeners/          a FIFO per process waiting on the loop's
                                                  store: how it hears a commit
                                                  (`dag/README.md` § What wakes the loop)
<data_root>/system/api-token, lock, runner-lock   the server's token and the two flocks
                                                  (the server holds both while it is up)
<data_root>/system/applet-secret                  what the server's applets require of a
                                                  request (`applets.md`)
<data_root>/system/secrets/<name>                 a secret a person pasted for a step, one
                                                  file each, 0600; the server writes it
                                                  (`PUT /api/secrets/<name>`), the step
                                                  its params name reads it
                                                  (`step_protocol.md`)
<data_root>/system/tmp/                           a protected library's temp files; the
                                                  server empties it at start
<data_root>/system/server-output.log               what the desktop app's server wrote to stdout
                                                  and stderr; .previous.log is the run before.
                                                  Only the desktop shell writes these
<data_root>/system/ui-state/<name>.json            JSON the UI keeps in the library: the
                                                  browser's tabs and widths
                                                  (`browser`); opaque to the server
                                                  (`http/src/ui_state.rs`)
<data_root>/system/bin/                           the library's own programs: a step's or
                                                  applet's bare `command` is looked up here
                                                  after `binary_dir` (`applets.md`)
<data_root>/system/packages/<pin>/                 the packages config.toml lists, one
                                                  unpacked build each, by the first 16
                                                  hex digits of the manifest's sha256
                                                  (`packages.md`)
<data_root>/system/latchkey/                      a protected library's sign-ins, latchkey's
                                                  own files (`datalib/tauri/README.md`)
<data_root>/system/library-id                     the library's uuid, minted by the first
                                                  server to open it and never changed; a
                                                  copied `datalib:` link carries it
                                                  (`datalib/backend/uri/README.md`)
<data_root>/system/library-summary.json           source count, bytes on disk and the last
                                                  sync's end, for the desktop app's list of
                                                  libraries; datalib-http rewrites it when
                                                  it answers the manage rows and a figure
                                                  moved (`http/src/manage/summary.rs`)
```

Every store above but the JSON files carries a `_datalib_meta` table — which Datalib and
git commit wrote it, the doltlite it was written with, a hash of the
DDL it was opened with, and its kind — written by the owner on open
and committed with the schema (`datalib_store_meta`;
[`etl/README.md`](../../datalib/backend/etl/README.md) § "`_datalib_meta`:
which build wrote this store"). A reader that wants to
know what it is looking at reads that before its first query — and
every owner does, refusing a store a newer `major.minor` of Datalib
wrote (`datalib_store_meta::guard`; the app server then boots only to
show the screen that says so, and `datalib-pipeline` refuses the root).

`datalib_curated/` holds what a person curates by hand, one directory
per app, so each can be managed or deleted on its own. Nothing can
rebuild it: no reset or source deletion touches it, and its store
refuses a schema it cannot reach rather than rebuilding
(`doltlite_raw::open_curated`). No group or step may claim the name
(`datalib_config::CURATED_DIR`). An app built outside Datalib may
keep a directory of its own here too, so a store found here need not be
ours.

One writer per file ([`etl/README.md`](../../datalib/backend/etl/README.md)
§ "Connection pools" has the rule and why):

- the `ingest` step owns its group's two stores;
- `render_markdown` owns its render store;
- `unified_grid_and_search_index` owns the grid index's tables and the
  search index's `search_*` tables in the same file;
- `datalib-http` owns disk stats and remote media.

The `unified_grid_and_search_index` applet only reads, each request inside one read transaction on a
read-only connection (`DoltRepo::pinned` in
`unified_grid_and_search_index/src/dolt_repo.rs`). The grid index is plain
SQLite in WAL mode, and its step writes one source per transaction, so
that transaction reads one state of it and a source the step is
still writing is never served; a request also reopens the file when a reset
has replaced it. The `-wal` can keep the size a large transaction
gave it ([`doltlite.md`](doltlite.md) §
"Plain SQLite files and SQLite compatibility"), so the step truncates
it at the end of every run (`grid_index::close_index`). The grid's
load and the search index's writes are two parts of the one step, each
with its own connection; each write transaction starts with `BEGIN
IMMEDIATE`, and the search index writes in batches of a few hundred
documents, so a reader never waits long. When either part's shape
changes it drops only its own tables. Deleting the file by hand deletes
the search index's rows with it; `unified_grid_and_search_index` puts them back on its
next run. `runs.sqlite` is the other exception to doltlite: plain
SQLite in WAL mode, written by whoever runs the loop (its
runs) and the server (its own log) — the server and its runner child
while the server is up — which SQLite's own locking
makes ordinary; `runs_two_process_test` is the measurement.

Who writes which line of it, how to add one, and how to read it is
[`logging.md`](logging.md).

## The two stores `datalib-http` owns

Remote media (`system/remote_media.doltlite_db`) is doltlite; disk
stats (`system/disk_stats.sqlite`) is plain SQLite. The files under
`system/remote_media/`, named by their sha256, are what the server's
retired proxy fetched, and are not a store. `datalib-http` opens each through `sqlx::sqlite::SqlitePool` and wraps
them in `AppStore` (`datalib/backend/core/src/app_store.rs`), the
implementation of the `AppRepo` trait in `repo.rs`. The same pool serves
reads and writes.

**Disk stats** is plain SQLite, because nothing ever committed it: it
is a timeseries — `datalib-http` walks the root every five seconds
*while a run is open*, or once when asked (`POST
/api/pipeline/storage/refresh` or `/api/manage/rows/refresh`; a GET
never walks), and appends a row per tree whose size moved, one
transaction per walk — so the rows *are* the history. Between runs nothing writes the root, so the series
deliberately has no samples there, and a change made from outside
Datalib carries the instant it was next *measured*. Reading it is
`SELECT path, measured_at_utc, bytes FROM disk_usage`; it is compacted
(no repeated value, nothing closer than five seconds), so carry the last
value forward rather than assuming a fixed interval. Beside it,
`disk_free` holds the free space on the root's disk, looked at every ten
seconds whether or not a run is going and recorded when it moves by
10 MB or more (`SELECT measured_at_utc, available_bytes, total_bytes
FROM disk_free`).

Both tables keep `disk_usage_days` from `[run_history]` (default 30,
the same as `max_age_days`, so every run the dashboard still lists
keeps its disk chart). `datalib-http` drops older samples when it
starts and whenever a run ends, except each series' newest one at or
before the cutoff: the series is compacted, so that row is what an
unmoved tree still weighs, and a later range opens with it. Plain
SQLite reuses the freed pages, so the file stops growing once the
window is full.

**Remote media.** A rendered document's images on remote
hosts are not loaded by the UI until a person lets them load, because
loading one tells its host who opened the document and when. A
decision is a row in `remote_media_allow` — its `scope` is `url`,
`document`, `host` or `source` and its `key` the thing named, or
`record` and `<source id>/<file id>` for one file a source skipped for
its size. One function judges what a row covers,
`app_schema::remote_media::covering`, and two readers ask it. Every
ingest run reads the rows read-only (`datalib_core::asked_for`): a
source fetches a `record` file despite its limit, and email fetches the
remote images its rows cover into its own blob store, where its
documents then link them (`etl/providers/email/INGEST.md`), as Notion,
Claude, ChatGPT, Claude Code, Codex, GitHub and GitLab do theirs
(`datalib/backend/etl/README.md` §"A document's remote media"). The
document view asks the server which of a document's keyed references
the rows let load (`POST /api/remote_media/check`, with the document's
`document_uuid` and source id, since a `document` or `source` row
covers only what is loaded for it), and shows those as waiting for the
source's next download. The server fetches nothing: a remote image a
document names only by its URL is one no source keeps, and the page
never loads it.

The `remote_media` table and the files beside it are what the server's
proxy fetched before a source's download did. Nothing writes them now.
A download reads them read-only (`datalib_core::asked_for::kept`) and
takes a URL it owes from there before asking its host, so what the
proxy kept survives its host deleting it. A later release deletes the
table and the folder.

The allow rows are committed per write, are served as a typed table at
`/api/remote_media/allow`, and a row is deleted through `DELETE
/api/remote_media/allow/{uuid}` — the document banner offers that for
the rows in effect.

## Inspecting a store

**Stock `sqlite3` cannot open a `.doltlite_db`.** Use `datalib-doltlite`
(in the release tarball) or the Bazel-built shell, or turn any store
into plain SQLite with one pipe — `docs/dev/doltlite.md` has the
recipes and the warning about running anything against a store a sync
is writing.
