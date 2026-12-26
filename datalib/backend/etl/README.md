# `datalib-etl` — shared ingest machinery

Everything a provider needs but should not re-invent: the doltlite-backed
raw store (`doltlite_raw.rs`, `bulk.rs`), the blob CAS (`blob_cas.rs`), the
content-line grammar iCalendar and vCard share (`content_line.rs`:
unfolding, quoted parameters, TEXT unescaping, splitting a structured
value on its unescaped `;`). A source that reads local files also takes `files/` (`datalib_etl_files`),
which learns what changed on disk; one that reaches a web service takes
`web/` (`datalib_etl_web`): every request through `latchkey curl`, HTTP
playback, DAV, and the "listed minus held" bookkeeping
([`web/README.md`](web/README.md)).

Provider-specific code does **not** belong here. A provider crate lives in
`providers/<name>/` and describes only its own tables and its own upserts.

The rules below are the ones you cannot recover by reading the code, and
which break things quietly when ignored.

Three words are used throughout in a narrow sense:

- **Seal**: `commit_run` commits what a writer wrote on its own branch,
  `datalib_writer`, then moves `main` to that commit, which is the
  moment readers see it (§"A writer works on its own branch and
  publishes when it seals").
- **Ladder** and **rung**: a store's ordered list of migrations, and one
  migration on it (§"The migration ladder").

## Raw stores: the primary key is the upstream id

Every object table's PK is the **upstream identifier**, stored as TEXT. No
surrogate autoincrement integers, no ROWID-as-PK tricks.

- `dolt diff` compares rows by PK, so a re-fetch of the same upstream row
  has to land on the same row for the diff to mean "content changed".
- `ON CONFLICT(id) DO UPDATE` is only meaningful when `id` is the upstream
  id.
- Pre-seeding `(id, NULL payload)` — recording that something exists before
  fetching its body — needs both writers to know the PK up front.
- Cross-table references (`blocks.parent_id`, `messages.conversation_id`)
  only mean something if they point at upstream ids.

A table read mostly by its parent may lead its key with the parent's
id, `(parent_id, id)`, with a unique index on `id` alone: `id` stays the
upstream id and `ON CONFLICT(id)` still lands on it, and one parent's
rows sit together in the file (`cluster_by`,
[`macros/README.md`](macros/README.md#wirepayloadrow)).

Ordering within a parent is a separate concern from identity: carry an
explicit integer column for it. Never borrow the PK, and never
`ORDER BY rowid`: on a table keyed by text, doltlite's rowid is a hash
of the key and carries no order
([query plans](/docs/dev/doltlite.md#query-plans-and-indexes)).

`sync_runs` is the one exception, and uses `AUTOINCREMENT INTEGER`: a sync
invocation is a local event with no upstream identity.

**The account a source signs in as** is one table every such source
shares, `account` (`account.rs`): one row keyed by upstream's id for
the account, its payload what upstream answered, written by
`account::write`, which deletes any other, and read by `account::load`.
A source keeps no account table of its own. A table of every mail or
server account a source reads (email's, calendar's and contacts'
`accounts`) is not this: it can hold several.

## Bookkeeping lives in a sidecar table

`payload` is content and stays on the object table. `fetched_at_utc`,
`attempt_count`, `last_attempt_at_utc`, `last_error`, `volatile_payload`
and `tz_offset` go in `<table>_bookkeeping` (see `bookkeeping_ddl_for`).
`attempt_count` counts the syncs that tried a record, not the writes:
a write adds one only when the sidecar's `last_attempt_at_utc` is not
already this sync's now, so a fetch whose content, held version and
loss are three writes counts once (`attempt_count_after`).
A failed attempt is also a row in the store's `problems` table (next
section), keyed `<table>:<id>`, an error when the record has never
fetched and a warning when an earlier fetch left a copy; a successful
attempt — through `record_object_attempt` or the bulk path — clears
it. **Report a per-record failure through `record_object_error`**, not
only through `warn!`: a log line is about a run, a problem row is about
the record, stays until the record fetches, and is shown to a person.
The two stamps are UTC and `tz_offset` is the offset the writer's clock
was in — the pair every stamp we mint is stored as (AGENTS.md,
"Timestamp convention").

The split keeps `dolt diff` over the data tables reflecting upstream change
only, not re-fetch churn — which is what makes the reset-then-resync
"did anything actually change?" assertion mean anything, and what keeps
a reader from re-doing everything on every run: a `last_seen_at_utc` on
a content table is a change every time. That includes a scan's
`*_scan_meta` row. A provider that opts out of the sidecar for scale
(`bulk_upsert_entity_in_tx`, file_inventory's entry tables) keeps no stamp
at all on those rows. `content_tables_changed` is the check: ingest
the same input twice under two nows and it must name no table — each
file-backed provider's tests do exactly that.

Every object row gets a sidecar row in the same transaction; use
`ensure_object_row` to seed both. Two kinds of table keep none, since a
file read whole has no per-record fetch to stamp: a table the mirror
engine copies from a SQLite file (`etl/sqlite_mirror`), and an export's
per-file tables (`datalib_etl_files::export_files`).

## Problems stay in the step that found them

**A person sees a problem as a node** (its kind is `Problem`), filed
under what it is about: the document, the source's data, or the step that
found it. A severity is `error` or `warning`. What lost nothing is no
problem: a page says what it leaves out of itself (`blocks::note`), and a
download logs what it skipped on purpose.

Who writes the node depends on who found the problem:

1. **A render** writes its own problems only as nodes: a row of
   `datalib_nodes` and one of `problem_nodes` beside it (severity, code,
   step, sweep key). Its store has no other record of them. A problem
   about a document is keyed by the document's uuid (`Scope::Markdown`),
   which is what files it under the document's node and what the
   document's next render clears it by. A walk that renders every
   document then drops the render's problems it did not find again,
   but for those of a document whose last render stands
   (`IndexedMarkdownStore::drop_problems_not_found_again`).
2. **A download** knows no node's uuid, so it writes a row of its raw
   store's `problems` table, and the source's render files a node for it.
3. **Any other step** writes rows of the same table, in its own store or a
   `problems.sqlite`, and the `unified_grid_and_search_index` step files
   the nodes.

### The `problems` table

It is `datalib_problems`' table, in every raw store (`SHARED_DDL`) and in
each of the stores in 3: one row per thing the step could not fully do to
one record, with a severity, a deterministic id and a sweep key. The step
that found a problem clears it, per record in a raw store. The table's
index is `problems_by_scope` (`scope_kind, scope_key`), and a lookup for
one record's rows names it. A problem's id names the record, the field
and the reason but not where in the record, which moves when the record
is edited. Where a record can hold several things that each go wrong,
name the one by upstream's id for it (`Problem::about`), and each is a
problem of its own. Problems that still share an id are folded into one
as the store writes them (`datalib_problems::one_per_id`): the row says
how many times and quotes the first few.

A download mints its rows under its source's id, which `datalib-step`
names once from its group (`datalib_problems::step_source`); a run first
mints again, under it, the rows an older build wrote naming none
(`doltlite_raw::adopt_sourceless_problems`). A download writes its rows
only through this crate: `record_object_*`, `RunProblems`, the file
checkpoint, and `download_problems::delete_record_problems` when records
go. Each keys its rows with a `download_problems::ProblemKey`, which only
`download_problems` makes, so a source cannot spell a key its own way;
`//tests/fixtures:sql_scans_test` fails on a statement from any other
package that writes a store's `problems` table
([`testing.md`](/docs/dev/testing.md) §"A statement that walks a whole
table needs a reason"). A download's problem names only its raw entity
(`<table>:<id>`, `ProblemKey::record`) and, where it knows them, the
upstream record (`upstream_entity_kind`, `upstream_id`,
`upstream_account`).

`render_time_series` and `render_occurrences` each find every one of
their problems again on each run, so their
rows replace the store's whole (`datalib_step_problems::replace`),
keeping the stamps of the unchanged.

### Where a problem is filed

Render files a download's (`IndexedMarkdownStore::file_download_problems`).
What its key is about (`download_problems::Subject`) says where:

- **A record** goes under the first node its processors name for it that
  the store holds. `RenderProcessor::nodes_of_record` names them nearest
  first: the node the record is, then what would hold it. None held, and
  it goes under the source's data.
- **A listing, a phase, a config entry upstream lacks, a source gone
  silent** are about a run, and go under the download's step.
- **An entry skipped for having no identity** goes under the source's data.

Only what differs from the
last filing is written.

The `unified_grid_and_search_index` step files a node for each problem no
render store does (`render/src/grid_index/problem_filing.rs`): those kept
in a `problems.sqlite`, by the runner, in a time-series or occurrences
store, in the raw store of a source whose render the index has not read,
and those it finds itself, a render store it cannot read. It copies the
rows of the first four into its `step_problems` table at the end of each
run (`render/src/grid_index/step_problems.rs`), which only this filing
reads. Each goes under the node its `item_uuid` or its document names,
else the one that carries its `upstream_*` names, else its source's data;
one about a run, and one of a group with no data of its own, goes under
its step. `problems_filed_here` lists the ones the index filed, which is
how it knows which to take out, and which to leave when it reads a render
store again.

A test of any read of problems seeds problems the request has no
business with and checks the request's statements against a
`datalib_sql_work::Budget`: the rows they walked and how often each ran
(`unified_grid_and_search_index_tests/problems_work.rs`).

### How problems are counted

A red or yellow number is **how many problems a search finds**, and
double-clicking it opens that search (`ui/src/cards/problems.ts`):

- on a source, `kind:Problem source:<its id> muted:no`: the problems in
  its data, whichever step found them;
- on a step, `kind:Problem step:<its id> muted:no`: the problems it found.

The UI asks `GET /search/groups` once for how many problems each source,
step and severity has, and adds them up for every row and chip; a second
ask, for the muted ones, is what the hover says. The applet turns a
`muted:` term into the nodes filed in the Annotations app's label for
them ([muting](../annotations/README.md#muting-a-problem),
`applets/src/unified_grid_and_search_index/mutes.rs`), so every search
takes it. `every_count_is_the_problems_its_search_lists` there checks
that each number is the rows its search lists.

The nodes are the index's, so both the number and the list are as of the
last time the index ran: a problem a download finds is counted once its
render, and then the index, have read it. A mute is a commit to a store
under `datalib_curated/`, which the app's watch reports as `curated`;
that, and the index moving, make the counts and every open search read
again. A config that runs no index applet shows no count: a source's
status and its log say how its sync went, and what one record could not
be fetched for is in its raw store's `problems` table.

What is no problem is in neither. A step's process that failed and was
started again in the same run is a grey number beside them, counted from
the run's metrics (`http/src/manage/problems.rs`).

## Volatile fields: split them out, don't diff them

Some payloads carry per-fetch fields that describe the fetch rather than the
object — Slack bumps a channel's `updated` millis spuriously. Left in the
content payload they make `dolt_diff_<table>` report a change on every
re-download, and every reader does its work again.

Declare them per-provider as `VolatilePath`s next to the table definition;
`split_volatile` moves them into the sidecar's `volatile_payload`, and
`overlay` reconstructs the wire object exactly. A path is object keys,
plus `*` (`EVERY_ELEMENT`) to reach into each element of an array or
each value of an object:
`["blocks", "*", "block_id"]` takes the id Slack mints on every read out
of each block, and the sidecar keeps them in order
(`{"blocks": [{"block_id": …}, {}, …]}`, `{}` for a block without one).
Under an object the sidecar is keyed like the object and names only the
values that had the field: ChatGPT's
`["mapping", "*", "message", "metadata", "model_switcher_deny"]` keeps
`{"mapping": {"<node id>": {"message": …}}}`.

Writing the sidecar replaces it. When two endpoints return one record
with different volatile fields, as Slack's history and replies copies of
a thread root do, `merge_volatile_payloads_in_tx` replaces only the
top-level keys the new copy carries, so the other copy's fields survive.

This is different from sorting an unordered array (see AGENTS.md): volatile
means *the value carries no information*. If losing the value would lose
signal, sort it instead.

## JSONB payloads

`payload` columns store JSON as SQLite JSONB, a BLOB on disk; the Rust
side still binds and reads text. Inserts wrap the bound text in
`jsonb(?)`; reads select `json(payload)` so `serde_json` gets text, and
an ad-hoc CLI query needs `json(payload)` too. Three things are easy to
get wrong:

- `ON CONFLICT … DO UPDATE SET payload = excluded.payload` carries the
  JSONB through the upsert already: don't wrap it again.
- `dr::load_payloads()` unwraps for you; a hand-written SELECT that
  returns `payload` calls `json()` itself.
- `sync_runs.config` / `summary` stay plain TEXT — tiny, single-row, and
  worth being greppable.

Dropping the `jsonb()` wrapper falls back to text storage with no other
visible difference, so a provider's tests assert the encoding:
`SELECT typeof(payload)` must be `blob`. A new provider's should too.

## Naming the file to open

**A store opens by its literal path: `datalib_sqlite_open::file(path)`, or
`::revision(path, rev)` for `<file>@<rev>`.** sqlx's URL form,
`SqliteConnectOptions::from_str("sqlite://…")`, percent-decodes the path and
cuts it at the first `?`, so under a data root whose path holds a `%` or
a `?` it opens another file, or none. `//:lint_repo` refuses a URL or a bare
`.filename(…)` outside a test. The one URI is
`datalib_runtime::plain_sqlite::uri`, which makes a new plain SQLite file and
escapes its path.

## Connection pools: one writer per file, readers pinned

Doltlite gives each *connection* its own active branch and HEAD, and
keeps each *branch's* uncommitted rows in the file, shared by every
connection on that branch in any process
([branches, HEAD and the working set](/docs/dev/doltlite.md#branches-head-and-the-working-set)).
The rules below follow from those two facts, and each is built into
`doltlite_raw` rather than left to convention.

### Every pool is size 1 and never recycled

A pool bigger than one lands statements on connections that disagree
about the tree ([locks and writers](/docs/dev/doltlite.md#locks-and-writers)).
So every open here pins `max_connections(1)` and disables
`idle_timeout` and `max_lifetime`: sqlx would otherwise retire the very
connection whose session state is load-bearing, and its replacement
starts on the default branch — a file_inventory scan on a non-`main` branch
would silently start writing to `main` after 30 minutes and report
success.

The grid index is not a doltlite store but plain SQLite, where each
connection reads the same file, so the search applet opens several
(`datalib_pin::open_plain_readers`, which refuses a doltlite store).

sqlx also drops the connection when an `acquire` is cancelled while it
pings the idle connection before handing it out, which happens whenever
a request is dropped mid-read (the gateway hangs up on a search the
person typed past). So a reader's pool (`datalib_pin`) turns that ping
off, and session state is set up on whichever connection a read holds,
never once at open: a writer's branch in `after_connect`.

Every *other* sqlx pool in the tree turns them off too, and
`lint_repo.py` check 12 refuses a pool built any other way. Either
setting gives the pool a maintenance task, and dropping the tokio
runtime waits on that task's worker. In sqlx 0.9.0 the task could spin
forever on a wrapped idle count, leaving a step that had reported its
outcome unable to exit
([launchbadge/sqlx#3645](https://github.com/launchbadge/sqlx/issues/3645));
the sqlx 0.9.1 the tree locks has the fix.

### One writer per file, by construction

Doltlite lets a second writer in and only makes it wait its turn
([locks and writers](/docs/dev/doltlite.md#locks-and-writers)), so
refusing one is ours. `open`, `open_derived` and `open_curated` (a store
a person writes by hand, which refuses a schema break like a raw store)
are the only ways to a handle that can commit. Each takes the file's
writer lock, `flock(2)` on the sibling `<store>.doltlite_db.lock`
(`datalib_flock`), and gives it to the connection, which holds it until
it closes. A second writer on the same file, in another process or in
this one, is refused at open with the holder named (`<program> (pid
N)`). The lock is per file, not per root, so two runners may write two
unrelated sources at once.

The kernel releases the lock when the holder dies, so a killed run
leaves no stale claim, and the next `open` discards what it wrote since
its last seal
([a writer's open discards the working set](/docs/dev/doltlite.md#a-writers-open-discards-the-working-set)).

**Close, not drop.** The lock lives as long as the connection:
`close().await` returns once it is free, while a dropped handle holds it
until sqlx's worker thread closes the connection a moment later. A
writer that finds its own process still holding the lock waits up to two
seconds and logs a warning; a second *live* writer in the same process
is refused after the wait.

`datalib-file-inventory` takes the lock through `RawDb::open`;
`datalib-dirtree-diff` only reads, through `datalib_pin::open_reader_on_main`.
The `datalib-doltlite` shell takes no lock of ours, so run it
`-readonly` against a store a sync may be writing. Doltlite's own
`.<name>.doltlite_db-lock` is another file.

### A writer works on its own branch and publishes when it seals

A reader on the writer's branch would see its uncommitted batch,
including tables the writer has created and not committed. So a writer
does not work on `main`. `connect_pool` puts every connection on
`WRITER_BRANCH` (`datalib_writer`) in `after_connect`, not once at
open: sqlx replaces a connection that breaks, and a replacement starting
on the default branch would put half-finished work where every reader
can see it.

It gets there with **`dolt_connect_branch`, never `dolt_checkout`**,
which writes to the file on every call
([branches, HEAD and the working set](/docs/dev/doltlite.md#branches-head-and-the-working-set)),
so an untouched store stays byte-identical
(`reopening_an_untouched_store_does_not_grow_it`);
`dolt_checkout('-b', …)` creates the branch, once per file.

**Then it asks the connection back which branch it is on, and a wrong
answer fails the open.** A selection that quietly did nothing is the one
failure this construction cannot survive: the writer stays on the
default branch and every row it writes is visible to every reader the
moment it lands rather than when it is sealed — and nothing else would
notice, because the rows are all there and the commits all happen.
`a_writers_pool_is_on_the_writer_branch` is the guard.

**The seal is the commit *and* its publication.** `commit_run` does
`dolt_commit` on the branch and then `dolt_branch('-f', 'main', …)`.
A force-move rather than a `dolt_merge`, because one writer per file
means `main` only ever moves there: the branch is always a descendant,
so a merge would be a fast-forward anyway. The force-move is right only
while one process moves `main`, which is why a branch per writer is no
way around the one-writer rule. A crash between the two halves leaves a
commit the next `open` publishes.

A reader that keeps a branch of its own and fast-forwards it moves a
ref, so it is a writer too
([locks and writers](/docs/dev/doltlite.md#locks-and-writers)). Read a
commit instead (below).

**A raw store's version is a third branch, `datalib_content`**
(`CONTENT_BRANCH`). Every sync commits its own record and stamps, so
`main` moves on every run; this branch moves, at the same publish, only
when a table a reader reads changed its rows or its shape
(`moves_version`: every content table, `problems`, `ingested_files`;
not a `*_bookkeeping` sidecar, `sync_runs`, the cursors, `coverage` or
`coverage_checked`).
An ingest reports the commit it names, so a sync that found nothing new
wakes no consumer. A raw store gets the branch at its first open by a
build that knows it, at `main`, before that open's own schema commit,
so the version it last reported stands. **A value a reader must see
belongs in a table that moves the version**, not in a sidecar: a
consumer is woken by the version, and a change only a sidecar holds
reaches it at the next content change, not before.

Two things deliberately stay off this path. `file_inventory` keeps one branch
per scan root and publishes none of them — the reserved branch name is
the signal, so a connection on any other branch seals without touching
`main`. And the app stores in `core` open plain sqlx pools
(`core/src/store.rs`), so they never enter the scheme at all.

`publish_to_main` is public for the one shape `commit_run` cannot
express: a commit needing an argument of its own, such as the `--date`
the yolink fixture generator pins so `dolt_log()` does not report build
time. That caller commits by hand and then publishes — a commit nobody
can see is not a seal.

**A reader lands on the file's stored default branch, `main`**, and
nothing here may move it: every reader would silently start on a
writer's branch
([branches, HEAD and the working set](/docs/dev/doltlite.md#branches-head-and-the-working-set)).

### Drafts: a record's unsaved edits on a branch of their own

A store a person edits at length (the contacts app) keeps each record's
unsaved edits on a branch `draft/<key>`, cut from the writer's last
seal, as uncommitted rows that outlive the connection (`draft.rs`).
`OnDraft` moves the writer's one connection onto the draft and back;
dropped without leaving, it closes the connection rather than return
one to the pool still on a draft. `save` commits the draft, squashes
it into the writer's branch with `--no-commit`, resolves every conflict
cell by cell with the draft's value winning wherever the draft changed
it, seals with the caller's message, and deletes the branch. The
doltlite facts it rests on are in `docs/dev/doltlite.md` § "Merging a
branch". Nothing but the store's writer touches a draft.

### A download takes the store; it never opens one

Every provider's `FetchOptions` carries `pub db: RawDb` — a live handle,
not a path and not an `Option`. **Whoever opens a store closes it**, and
for a download that is always the caller: the step's processor or the
test. `fetch` borrows it for the
run and returns. A `fetch` that opened its own store while the caller
held one would now be refused at open rather than failing the caller's
commit later.

**Whoever opens it also seals it.** `fetch` never commits, so a caller
that closes without `commit_run` leaves a store a reader sees as empty
and the next writer's open
[discards](/docs/dev/doltlite.md#a-writers-open-discards-the-working-set).
The step's processor goes
through `RunCtx::run_store`, which hands `fetch` a `Sealer`, commits on
`Ok` and closes on every path; a test that drives `fetch` itself calls
`commit_all` before it closes. There is no other caller: to run one
download outside a sync, run `datalib-step` by hand
([`docs/dev/first_time_dev.md`](../../../docs/dev/first_time_dev.md)
§"One source's download, with no config").

### A reader opens read-only and pinned

`open_reader(path, commit)` is the read path. It resolves the commit —
the one the caller names or HEAD — and opens
`<store>@<hash>` read-only: a detached connection on which every plain
table name reads that commit and nothing a writer has in flight, the
schema is that commit's, and "a reader must not write" is the engine's
rule (`attempt to write a readonly database`). It never creates the file
and takes no lock. It hands back a `Reader`, or `None` when the store
has nothing readable committed, which the caller must decide about (a
consumer does nothing in that run) rather than fall through to the
working set. **A commit holding no table counts as nothing committed.**
That is the shape an owner's `open` leaves behind between creating the
file and its first commit, and under streaming a consumer opens there
often enough to matter. The `pin.rs` `Pin` refuses `HEAD` by name.

This is the detached open, one of
[three ways to read one commit](/docs/dev/doltlite.md#three-ways-to-read-one-commit),
and the one every reader of a doltlite store here uses.

**The allowlist.** The two-process test measures what a reader may do
beside a live writer — `dolt_hashof`, `sqlite_master`,
reads through `dolt_at_` modules,
`dolt_diff_*`, `dolt_log()`, `dolt_commit_ancestors`,
`dolt_diff_summary`, `dolt_diff_stat`, `dolt_status`, a `COUNT(*)` per
table, `BEGIN`/`COMMIT` around plain reads (the held read transaction),
`dolt_branches`, a read-only open of `<file>@<hash>` with a
`COUNT(*)`, a `_datalib_meta` read and the rows of a key range with
their blobs, at a commit the writer has since moved past (the
time-series applet's read), and on a detached open, any `SELECT`
`datalib_sql_guard` lets through (the search applet's `/sql`) — and
that list is the allowlist. Any other
statement a reader adds is presumed guilty until
`doltlite_two_process_test` has run with it. Looking like a read is not
enough: a read-only `dolt_status` once failed the writer's commit and
lost its rows
([what a read-only connection may do](/docs/dev/doltlite.md#what-a-read-only-connection-may-do)),
and `a_reader_asking_dolt_status_never_makes_the_writers_commit_fail`
is what now says it is safe.

A reader that holds its connection across another process's commits
has one engine fact to respect, in
[what a read-only connection may do](/docs/dev/doltlite.md#what-a-read-only-connection-may-do):
`pragma_module_list` is no census of what a commit holds, so ask by
reading.

Open the store once per pass — a stage that needs to load rows, run a
`dolt_diff` scan and probe for ids does all three on one pool — and
`close().await` before the next open, on the error path too. And never
run a store call on a runtime you are about to drop: sqlx returns a
checked-out connection from a task spawned at drop, and a per-call
`Runtime::new().block_on(..)` dies before that task runs, leaving the
next open a second handle on the same file (`indexed_markdown::blocking`
keeps one process-wide runtime for the no-runtime case).

## What a write costs: the transaction is the unit, and the key decides the size

A write rewrites every page its keys fall in, a SQL transaction writes
each page once at `COMMIT`, and a commit keeps what its transaction
wrote for good
([what a write costs](/docs/dev/doltlite.md#what-a-write-costs),
[disk space and `dolt_gc`](/docs/dev/doltlite.md#disk-space-and-dolt_gc)).
What that means here:

- **Batch writes in one transaction.** A render store's transaction is
  one checkpoint interval, the grid index's is one source, a SQLite
  mirror's is one table, and the Linear, Todoist and Slack downloads
  write through a `raw_store::Batch`, one transaction between two
  seals; within one of those the order rows arrive in does not matter.
  `datalib_etl_web::owed` writes into a batch with `drain_into` and
  `write_answer_into`. The downloads that go through plain `owed::drain`
  still commit a transaction per flush, and their stores keep each
  one's pages until something runs gc. A `Batch` holds the store's one
  connection while it is open, so a download that adopts one has to
  read through it too. A download that can write more between two
  seals than it should hold in memory sets a `byte_limit`, past which
  the batch commits without sealing (Slack's is 32 MB).
- **Key for adjacency where the key is ours.** Rows a run writes
  together should sort together: `(device_id, ts_ms)`,
  `"{metric}#{date}"`, and the time-prefixed ids `datalib_id` mints.
  Random keys — uuidv4s,
  uuidv5s, content hashes — touch one page per row, and every run's
  commit keeps those pages. See
  `docs/dev/data_architecture_ingestion_practices.md` § "Key a table
  for what one run writes together" and `docs/dev/entity_ids.md`
  § "The layout".
- **Commit cadence is free until something runs `dolt_gc()`.** A sync
  runs it only in `sqlite_mirror` and `file_inventory`; every other store
  keeps every transaction's pages until a person frees disk
  (`datalib-pipeline compact`, which hands each step `--collect`,
  `doltlite_raw::collect_garbage`, or `--compact`:
  [`step_protocol.md`](../../../docs/dev/step_protocol.md) §"Compact and
  collect").
- **A squash deletes commit hashes.** Folding old commits into one
  (`dolt_reset('--soft', <base>)` then `dolt_commit`) lets the next gc
  reclaim what only they reached, but a consumer whose cursor named one
  falls back to a full pass, and a reader pinned at one loses it. Squash
  only commits older than every consumer's cursor, with the writer lock
  held. The one exception is a render store's `--compact`, which folds
  its whole history: a reader that recorded its cursor's tree beside its
  commit finds the folded commit by that tree
  (`doltlite_raw::open_reader_at_cursor`).

## Rules every store keeps, and what enforces each

`tests/fixtures/check_store_shapes.py` reads every store the TNG
library's build makes (raw, render, index, blob and app stores) and
fails `//tests/fixtures:ingested_tng` naming each table that breaks one
of these rules. The tables a mirror copies from upstream
(`etl/sqlite_mirror/`) keep upstream's declarations and are left out,
and so are FTS5's virtual tables and the tables it makes for itself.

| rule | what else enforces it |
|---|---|
| a column is declared `TEXT`, `INTEGER`, `REAL` or `BLOB` | the table derives refuse another type at compile time |
| `payload` and `volatile_payload` are `BLOB` and hold JSONB | the derives declare them; the writers bind `jsonb(?)` |
| a kept listing is `listed_<things>`: `id`, then `version`, upstream's own text for the version, then what a fetch needs | `datalib_etl_web::listing_ddl!` makes every one |
| a listing read whole is `<things>_listings`, keyed by `id` | — |
| a record whose table has a sidecar has a sidecar row, but a remote-media reference nobody let load | every fetch writes one: `record_object_attempt`, `owed::hold` |
| a read mark is `read_through` or `read`, never both or neither | `read_marks`' `CHECK` |
| a byte count is `<what>_bytes` (`size_bytes` for the record's own); a count of time units ends `_ms` or `_s` and is `INTEGER`; no column ends `_ts`; a `*_uuid` column holds uuids | — |

A table a rung renames takes its sidecar and its problems' keys with it:
`doltlite_raw::rename_record_table`. `check_store_shapes_test` makes a
small store breaking each rule and checks the rule still fires.

## Schema self-healing: additive changes and value-preserving retypes land, anything else refuses

`open` plans every declared table against the file before it touches
anything (`plan_table_schema`), then applies the plans, then the indexes.
A table is compared on its whole shape — each column's name, declared
type, nullability, default, place in the primary key and whether it is
generated — not on its column names.

- **Absent**: created. If the store already had other tables, its
  cursors are cleared (below), because the new table is as empty as a
  recreated one.
- **Additive** — every difference is a declared column the file lacks,
  and each can go through `ALTER TABLE … ADD COLUMN` (no key, no
  `NOT NULL` without a default, no STORED generated column; a VIRTUAL
  generated column is fine): added, with the clause verbatim from the
  DDL. Rows and cursors are kept.
- **A retype that changes no value** — every stored column is still
  declared, and each one whose type differs moves to a type with the
  same SQLite affinity (`VARCHAR(255)` → `TEXT`, `INT` → `INTEGER`) or
  to `BLOB`, which stores every value as it is; any declared column the
  file lacks could have been added: the table is copied into the
  declared DDL (`datalib_store_meta::retype::copy_into_declared`:
  rename it aside, create it, `INSERT … SELECT` every column, drop the
  old one). Doltlite's diff follows the copy, so the commit shows no
  changed rows, and `sqlite_master` then holds the declared DDL. Rows
  and cursors are kept. A retype that would convert a value
  (`INTEGER` → `TEXT`) is not one of these: it is a rung that calls the
  same copy, as GitHub's rung 5 does.
- **Anything else** — a column removed or renamed, a retype that
  converts values, a key or a
  `NOT NULL` changed: the open **refuses** (`SchemaBreak`, naming every
  such table and what differs) and the file is exactly as it was. A raw
  store's rows may be the only copy — an export whose source is gone, a
  window upstream no longer serves — so nothing is dropped on the way
  in. The refusal names the two ways out: a rung on the provider's
  migration ladder (below) or `datalib-pipeline reset <data_root> <source>/ingest`,
  which empties every table without needing the DDL; an empty table
  has nothing to lose, so the next open rebuilds it to the new shape and
  the sync refills it. Derived stores (`open_derived`:
  render, index, CAS) always rebuild, since every row is a function of
  another store. The render store also keeps a ladder
  (`open_derived_laddered`, `indexed_markdown::LADDER`) for a table it
  can fill from what it already holds, no longer wants, or copies into a
  new shape (`RESHAPED`: `sections` and `folds` keyed by order key, not
  position), which a store then climbs to in its step's `--prepare`
  rather than rendering again.
  A rung is found by the tables and versions a store records; its indexes
  are made and dropped on the way.

### The migration ladder

A non-additive change that has to reach existing stores is a rung
(`datalib_store_meta::Migration`) on the provider's ladder, passed to
`open_migrating(path, ddl, LADDER)` instead of `open`. Rungs are
numbered densely from 1; `_datalib_meta.schema_version` is how many
have run; an open runs the rest in order before it compares the DDL,
each in one transaction with the version bump and then its own commit
(`migrate v<n>: <name>`), so a crash between two rungs is resumed by
the next open. A store above the ladder's top is refused: a newer
build migrated it. The DDL still has to match once the rungs have run
— a rung that leaves the shape wrong is a bug in the rung, and the
open refuses on it like any other break.

```rust
pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "messages.body becomes messages.text",
    apply: |conn| Box::pin(async move {
        sql!("chat.migrate_body_to_text", "ALTER TABLE messages RENAME COLUMN body TO text")
            .query()
            .execute(&mut *conn).await?;
        Ok(())
    }),
}];
```

**A long rung says which statement it is on.** A rung that touches
every row of a big store can run for many minutes, and a person
watching has only the step's status to go on. The open already says
which rung, from which version to which, and the store's size; a rung
of several statements runs them through `doltlite_raw::run_statements`,
each a `Statement { what, sql }`, so the status also says which one
(email's `SEEN_INTO_READ_MARKS`).

A rung may read the old shape through `dolt_at_<table>('HEAD')` and
write the new one, and it clears a cursor table itself (`DELETE FROM
sync_scope_state`) when the change alters what the cursor means. A
rung that renames columns calls `doltlite_raw::rename_columns`, which
renames in order each column the table still has under its old name, and drops its
indexes for the open to make again. The
test for a rung is always the same shape: build the store at
`version - 1` by hand, open with the ladder, assert the rows —
email's `ingest/listed.rs`
`the_third_rung_carries_what_was_held_into_the_sidecar` is the
template. A provider's `RawDb` takes its ladder as the third
argument of `raw_db!` (email's `schema_raw::LADDER`); contacts, which
opens by hand, passes it to `open_migrating`. The contacts app's store
(`datalib_contacts::LADDER`) passes its own to `open_curated`: a rung
there is how a change to the handle rules reaches the links a person
made, and its test fails until one is added. The app stores
`AppStore::open` opens (disk stats, remote media) have no ladder yet:
it refuses one that records a schema version above 0, as it refuses one
a newer build wrote.

**The shared ladder.** A table every store holds rather than one an
owner declares — `problems`, in every raw and render store, a raw
store's `_bookkeeping` sidecars, and the columns every blob edge table
shares — is
migrated by the framework's ladder, `doltlite_raw::SHARED_LADDER`,
counted by `_datalib_meta.shared_schema_version`. Every store
`doltlite_raw` opens runs that ladder's rungs from the version it
records to the top, before its owner's ladder, each rung committed as
`migrate shared v<n>: <name>`. A curated store (`open_curated`) holds
none of those tables: it never climbs the shared ladder and records 0. A rung checks the shape it changes,
since a store may not hold the table; a new store is created at the
top. Its first rung renamed `problems.last_seen_at_utc` to
`changed_at_utc`; its sixth gave `read_marks` the CHECK that a mark is
`read_through` or `read`, by copying the table
(`copy_into_declared`); its seventh dropped the columns of `problems`
nothing read (`stage`, `outcome`, `render_version`) and its `info` rows,
in every store but a render store, whose owner takes the table out. The test is the owner ladder's shape, once per kind
of store (`the_shared_ladder_carries_problems_across_its_rename`).

**A rung that moves a record** to another table or key moves its
`problems` rows with it: each is keyed `<table>:<id>`, and
`doltlite_raw::rekey_problems_of` mints its id again from the new key
(`rename_record_table`, `account::rekey_me`).

A rung that adds a table the download fills from upstream creates the
table itself and fills it from what the store already holds (contacts'
`contact_group_members`). Left to the DDL, the new table would clear
the store-wide cursors, but not a per-row one like an address book's
sync-token, and the table would stay empty until upstream changed.

Applying every table's plan before any index (`open`'s order, above)
is load-bearing. An index over a column introduced by a later schema
change cannot be created against an older store, so creating tables
and indexes in one pass fails with `no such column` before the column
it needs is added — leaving every older store unopenable.

A cursor is only valid under the schema that set it. A recreated or
newly created table is empty, and a cursor that says "read through
here" would let the next run resume past rows the table does not have,
and the table would stay empty until upstream changed, with nothing
saying why. So either clears every store-wide cursor
(`sync_scope_state`, `ingested_files`) and logs
that it did; the next run walks from the start, and the tables that kept
their rows absorb it as no-op upserts. Per-row state — an address
book's sync token, a sidecar's `held_version` — lives on the table that
holds it and goes with it. A value a download works out once and keeps
for good is not a cursor and does not go in `sync_scope_state`: it goes
in a table of the source's own, which a schema change leaves alone
(Garmin's `garmin_kept_values`, its default window and the record of a
one-time repair).

Not checked: a table in the file that no DDL declares. The mirror
engine writes exactly such tables, so "undeclared" is normal in a store
and cannot be a warning. A renamed table is therefore an orphan plus a
new empty table — and the new table clears the cursors, which is what
keeps the rename from being silent.

A render store holds nothing a render cannot make again, so there the
orphan goes: its owner's open drops every table `store_tables` does not
name (`IndexedMarkdownStore::drop_tables_of_earlier_builds`). Retiring
one is deleting it from that list. The file gets smaller once its
history is folded (`datalib-pipeline compact
--drop-old-versions-on-derived-data`).

`declared_columns` learns a DDL's columns by parsing it into a probe table in
an **in-memory** database. Never against the store being opened: a
create+drop there still appends chunks to the file
([what a write costs](/docs/dev/doltlite.md#what-a-write-costs)), so
every `open` would cost bytes whether or not anything was ingested.

## `_datalib_meta`: which build wrote this store

`open` writes the store's `_datalib_meta` rows before its schema commit.
The keys, and the check every reader makes before it reads a row, are in
[`store_meta/README.md`](../store_meta/README.md#what-a-store-records).
What this crate puts in two of them: `schema_hash` is `recorded_shape`,
blake3 over `_datalib_meta`'s own DDL and then the DDL the store was
opened with, and `index_hash` covers the lookup indexes
`open_derived_indexed` was handed, or on a raw store
`SHARED_LOOKUP_INDEXES`. A schema commit that moved a row is titled
`schema: apply DDL (Datalib <version>)`. The table is in
`SHARED_TABLES`, so it is neither mirrored nor diffed nor counted.

## Writes: one UPSERT shape, everywhere

Every entity table is written the same way — `INSERT INTO <t> (id, …cols)
VALUES (…) ON CONFLICT(id) DO UPDATE SET <every non-id col> = excluded.<col>`.
No `COALESCE`-style per-column policies: each write is complete, and the
newest upstream state is by definition the truth
([`data_architecture_ingestion.md`](../../../docs/dev/data_architecture_ingestion.md)
§"One writer per row" has the argument).

A provider declares its row struct and its `BulkUpsertable` impl next to the
DDL in `schema_raw.rs`, then calls `bulk_upsert_in_tx`, which chunks the rows,
emits one multi-row statement per chunk, and stamps `<table>_bookkeeping` for
every id in the same transaction. The caller commits.

A source that reads its whole input every run (a local file or folder)
calls `bulk_upsert_first_seen_in_tx` instead: a row's sidecar is stamped
the first time it is written, or when it so far records only a failure,
and left alone after. Re-stamping every row would make every run a
commit, and the store grow, with nothing changed. The CAS-edge flush
(`flush_cas_edges`, `CasEdgeAccumulator::flush`) always works this way,
since every caller reads local files, and records a failure through
`record_not_fetched_first_seen`, which leaves a sidecar alone when the
same failure comes again. A `problems` row recorded again unchanged keeps
its stamps everywhere (`ProblemRow::stamped`). Each such source has a
test that reads an unchanged input twice and asserts the second
`commit_run` returns `None`.

`insert_sql` is the one exception, for a table where two rows with one
key are a bug to report (`datalib_nodes`): the same columns and binds
without the `ON CONFLICT` clause, so the collision is an error.

`BulkUpsertable` itself is defined in `datalib_table` (`backend/table/`, a
crate of its own with only `sqlx` beneath it) and re-exported as
`datalib_etl::bulk::BulkUpsertable`, because the render-schema structs
implement it too and this crate must not reach `datalib_schema`.

## Binding a set of values: one JSON array

SQLite refuses a statement that binds more than 32,766 values
(`bulk::SQLITE_MAX_VARIABLES`; doltlite keeps the default). A query that
writes one `?` per id of a whole load set (`WHERE thread_id IN (?,?,…)`)
passes every test, because test sets are small, and fails for the person
with the big mailbox (#1156).

So a set to match is bound as **one JSON array**:

```rust
sql!("email.list_emails_of_threads", "SELECT … FROM emails WHERE thread_id IN (SELECT value FROM json_each(?))")
    .query()
    .bind(serde_json::to_string(&thread_ids)?)
```

It has no size limit, the SQL text is fixed (a `sql!`, not `Sql::dynamic`), and the
planner still searches the column's index. Checked with `EXPLAIN QUERY
PLAN` on doltlite: the plan is the same as for a literal `IN` list, with
or without `ANALYZE`.

A pair of columns matches a set of pairs the same way, an array of
two-element arrays: `(input_table, input_id) IN (SELECT value ->> 0,
value ->> 1 FROM json_each(?))`. A fixed set of two is no exception
(`severity IN (SELECT value FROM json_each(?))`), so there is one way to
write it and one rule to check: `sql_scans_test` refuses any statement the
fixture sync runs whose `IN (…)` holds more than one `?`.

SQLite has two more limits that only a long list reaches, each a test in
`unified_grid_and_search_index_tests/planner_facts.rs`:

- **One statement joins at most 500 `SELECT`s** by `UNION ALL`; the
  501st is refused ("too many terms in compound SELECT").
- **One expression nests at most 1,000 deep**, so a filter of 999 `OR`ed
  conditions runs and one of 1,000 is refused ("Expression tree is too
  large").

So a set of ranges, any number of them, is bound as one JSON array of
`[first, last]` pairs, read as a table of its own and joined first, so
that each range is one search of the column's index:

```sql
WITH spans(span_first, span_last) AS (
  SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]') FROM json_each(?))
SELECT count(*) FROM spans CROSS JOIN t WHERE stamp BETWEEN span_first AND span_last
```

The pairs get column names of their own: `json_each`'s `key`, `value`
and `path`, joined beside a table's own columns, would make a bare
column name ambiguous. The fact's test binds 5,000 ranges and checks the
plan (`unified_grid_and_search_index::db::cell_counts_sql` is the one
statement written this way).

A `?` run is still right for a multi-row `VALUES`, sized from `chunk.len()`
in a `.chunks(SQL_CHUNK)` loop (`push_placeholders`). `lint_repo.py`
check 16 refuses a `?` run sized by anything other than `chunk.len()`. A helper that takes a slice
and trusts its callers to chunk it counts as unsized, because nothing
checks that they do.

## Indexes: the planner has no statistics, so test the plan

No store here runs `ANALYZE`, so SQLite's planner knows nothing about
how many rows match a value (the grid index, which is told a rank for
each index, is the exception: [`search.md`](/docs/dev/search.md) §"What
the planner is told"). When a lookup could use either of two
one-column indexes, it rates them the same, and which one it takes
depends on the order they were created in, not on which is selective.
Every test passes either way, because a fixture of a few rows is fast
under any plan; a real store is not. So:

- **Index the column a lookup filters on.** A table read by its
  parent's id has an index on that id, or every write of a parent scans
  it, and a full sync takes time quadratic in the store's size (#1165).
- **Match a set as a set.** A statement over every row of one table that
  asks whether each row is in another (has a keyword, has a label) is
  `x IN (SELECT … WHERE …)`, which SQLite builds once. An `EXISTS` or
  scalar subquery that names the outer row runs once per row, and its
  plan is the planner's guess: hours against seconds on a large mailbox
  (#1679).
- **A lookup that has to run per row** goes by the primary key, or by an
  index whose columns cover every equality in the `WHERE`, so there is
  only one good choice to make. An index on a column with a handful of
  values is no better than a scan, and its plan shows no `SCAN`.
- **Name the index with `INDEXED BY`** in every statement that runs
  per row, per document or per source, or reads a wide table for a few
  of its columns. SQLite then uses exactly that index, and it errors if
  the index has been renamed or dropped instead of quietly picking
  another: it fails loudly. It does not check that the index fits the
  `WHERE`: one that does not is walked whole, without an error, so the
  plan test below still applies. A named index has to exist wherever
  the statement runs: make it on every open, outside the store's shape
  hash when it changes no
  row (`grid_index::AUTHORS_INDEX`). A statement shared by many
  tables takes the index from its caller: a prune's
  `prune::Scope::By` and `prune::OwnedBy` (an edge table's is its
  `CasEdgeRow::OWNED_BY`). A
  table's own key is named the way SQLite names it,
  `sqlite_autoindex_<table>_1`.
- **Drop an index nothing reads.** Every index costs a write on every
  row it covers, and one that no statement names is easy to forget
  is there. Dropping it changes the store's shape, so it takes a
  `DROP INDEX IF EXISTS` rung on the provider's ladder (below).
  `//tests/fixtures:sql_scans_test` checks both rules against the
  statements the fixture sync runs: a search by an index the statement
  does not name fails, and so does an index no statement reads, unless
  `tests/fixtures/sql_scans_allowed.toml` says what reads it
  ([`testing.md`](/docs/dev/testing.md) §"A statement that walks a whole
  table needs a reason").
- **Don't reach for `ANALYZE`.** Its statistics are a guess drawn from
  whatever rows a store held when it ran, so two libraries can plan one
  statement two ways, and a plan can change as the rows do. Which index
  a statement needs is known when it is written; say so in the SQL
  (measured on the grid index: [`search.md`](/docs/dev/search.md) §"Why
  not `ANALYZE`").
- **Test the plan, not the time.** Run `EXPLAIN QUERY PLAN` on the
  statement over the table's real DDL and assert the index it must
  start from, not only what it must not do: a plan with no `SCAN` can
  still walk most of the table through an unselective index. Templates:
  in `providers/email/src/ingest/schema_raw.rs`,
  `the_email_id_lookups_are_searched_by_index` refuses a `SCAN` of the
  table, and `the_read_mark_rungs_never_search_a_table_per_email`
  refuses a table searched under a `CORRELATED` subquery. Keep the
  statements in a constant the code runs and the test reads.
- **Then test the work.** A plan test checks the statements someone
  thought to check. `grid_index::work_tests` records every statement of
  a pass that re-reads one small source, alone and beside a large one,
  and fails on any whose work grew
  ([`testing.md`](/docs/dev/testing.md) §"A statement's work does not
  grow with the rest of the store"). It caught a reader that read every
  document of each unchanged source on every pass.

## Blob CAS and per-provider edge tables

A source that keeps attachment bytes has two files in its raw directory:
`entities.doltlite_db` (entities plus that provider's CAS edge table) and
`blobs.sqlite` (pure CAS). Bytes are keyed by their blake3
hash and stored exactly once in `cas_objects`; each provider declares its
own edge table, `(id, owner_id, name, blake3)`, with `#[derive(CasEdgeRow)]`
([`macros/README.md`](macros/README.md)): `owner_id` is the row or folder
that owns the file and `name` the owner's name for it, which is its key
in the blob store's `refs`. A raw store's edge tables are the ones whose
DDL has the `blake3` check that derive writes and that have the index
`<table>_by_name` (`blob_cas::edges_of`).

**The CAS names bytes itself.** `BlobCas::put_many` takes bytes and the
caller's own id for them (`CasInsert`), hashes each, and returns, for each id,
the key its bytes went in under; an edge takes its hash from that
return value. No caller hands the CAS a key, so no key can name other bytes. A
hash a caller already had (a scan's, a stored edge's) only decides what
to skip reading, never what read bytes are called.

**The bytes name their own type, too, where they can.** A caller passes
the type it was told — a response header, an upstream field, a guess
from the file name — and those can be wrong: pictures pasted into
claude.ai as `*.png` have come back as JPEG bytes. `put_many` stores
the type the bytes' leading signature names instead (`sniff.rs`: JPEG,
PNG, GIF, WebP, PDF, HEIC, AVIF), and logs the disagreement at debug.
Bytes it does not recognize keep the declared type; TIFF, ZIP and RIFF
are left out on purpose, because a camera raw file, a `.docx` and a WAV
are built on them.

**A reader takes a file's address, never a copy of it.** The CAS's shape
and its addresses are a contract of their own
([`blob_store/README.md`](../blob_store/README.md)). `Reader::bytes` gives
each blob's hash, size and type; email alone reads the bytes
(`Reader::bytes`), to draw each message from its `.eml`.

**The CAS is plain SQLite, not doltlite**, created through the
`doltlite_engine=sqlite` URI parameter like the run store. A
content-addressed table is its own history — a hash is present or it is
not, and a row never changes — so nothing ever read its doltlite log,
diffs or pins, while every checkpoint's pages stayed in the file: on
two real stores a doltlite CAS was 2.1× and 4.7× its payload. So the one-writer
lock, the writer branch, the seal and the pin do not apply here.

**Bytes commit before the rows that name them, by construction.**
`BlobCas::put_many` commits its own transaction, and the edge rows are
built from the keys it returns, so they are written after it
(`CasEdgeAccumulator::flush` does both; `flush_cas_edges` writes only the
edges). A reader pinned at any entities
commit therefore finds every blob that commit names, and a reader of the
CAS sees committed transactions only, so there is nothing to pin. The
connection runs `synchronous=FULL` so that order survives a power cut.
`RunCtx::run_store` is handed the CAS only so the session closes it,
whichever way the run ends.

**Bytes leave the CAS only when the store can make them again.** A
download that drops an edge row whose bytes it can rebuild from what the
store keeps hands the key to `Sealer::forget_once_sealed`; the session
deletes it from `refs`, with the bytes no other key holds
(`blob_cas::forget`), after the next seal has filled the keys, so no
reader of the sealed store finds a row naming bytes that are gone. The
one such download is mbox's, for a `.eml` an older build stored with
Gmail's labels header (`providers/email/INGEST.md`). Every other byte
the CAS was given stays, named or not.

**Nothing resets the CAS.** Delete `blobs.sqlite` and reset the ingest
step together; deleting the file alone leaves edge rows naming bytes
that are gone, and the download will not refetch them. For the same reason `BlobCas::open` converts
a `blobs.doltlite_db` an older build left: it copies every blob into a
temporary plain file, checks the row count and byte total, renames it
into place and deletes the old store. A crash part-way leaves the old
store whole and the next open starts over.

**A reader of the CAS opens it through `open_cas_for_render`**, never by
testing for `blobs.sqlite` itself. Each start of the loop brings every
source's CAS to this build's shape first, since an
ingest's `--prepare` opens its raw store and its CAS with it when the
store is older than this build, a `blobs.doltlite_db` is beside it, or
the CAS records another shape than this build's; the reader refuses one
still in another shape, naming the step to run. The same
open runs the CAS's one-time passes and records its shape in the same
transaction, `_datalib_meta`'s `schema_version` counting the passes
(`datalib_blob_store::SHAPE_VERSION`): pass 1 re-derived each blob's
type from its bytes, pass 2 renamed `byte_len` to `size_bytes`. A CAS
an older build left counted them in its `user_version`, which the open
reads when the store records no shape.

## A document's remote media

An image a record loads from another host is listed when the record is
stored, and fetched into its source's own blob store only once a person
lets it load. A source takes part with four pieces,
all shared:

1. **An edge table**, `<source>_remote_media (id, owner_id, name,
   blake3)`, a `#[derive(CasEdgeRow)]`, in `full_ddl` with its
   bookkeeping sidecar. The owner is whatever the source writes a text
   with: a page, a conversation, a transcript; the name is the URL.
2. **A listing where the text is written**, in the same transaction:
   `remote_media::list::<Edge>(tx, owner, &urls, whole)`. `urls` comes
   from `remote_media::urls(Text::Markdown | Text::Html, text)` for a
   text, or `list_json` for an owner stored as JSON records, whose
   every string is read. Where a body's path from the root names a
   file on the source's own site (GitLab's `/uploads/…`),
   `Text::MarkdownUnder(base)` reads it as an address under `base`.
   `whole` says the list is everything the owner loads, so an edge it no
   longer names goes; a body Notion cut short passes false.
3. **A rung** that adds the table to a store that has data and lists
   what it already holds: `remote_media::add_tables::<Edge>`, then the
   listing, or `add_and_list_stored::<Edge>(conn, sql)` over `(owner,
   payload)` rows. Left to the DDL, a new table clears every store-wide
   cursor.
4. **A fetch after the download**:
   `datalib_etl_web::remote_media::fetch_allowed::<Edge>(Options::of_run(pool,
   cas, ctx, &allows, sealer), document_of)`, where `document_of` names
   the document an owner renders as, which a `document` allow row is
   judged by. A URL the app server's retired proxy kept a copy of
   (`RunCtx::kept`, read by `datalib_core::asked_for::kept`) is taken from
   that copy rather than from its host.

A reader of the record may only name a URL the download listed, or it
names a key nothing will fetch.

An image the source's own service holds, uploaded to a body (GitHub's
and GitLab's), is read the same way but is the source's own file: it
goes on `<source>_attachments`, an edge of the same shape, and the
download fetches every one it does not hold with
`remote_media::fetch_own::<Edge>(options, files)`, with no allow row.
`files` is the source's `OwnFiles`, which says how one is fetched as
the source's account; the listing's split between the two edges is
`datalib_etl_forge_ingest_common::media::Hosts`.
