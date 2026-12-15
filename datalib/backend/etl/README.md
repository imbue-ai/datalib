# `datalib-etl` — shared ingest machinery

Everything a provider needs but should not re-invent: the doltlite-backed
raw store (`doltlite_raw.rs`, `bulk.rs`), the blob CAS (`blob_cas.rs`), the
diff scan a render cursor drives (`doltlite_raw::scan_render_units`), the
content-line grammar iCalendar and vCard share (`content_line.rs`:
unfolding, quoted parameters, TEXT unescaping, splitting a structured
value on its unescaped `;`). The render side's shared code is `render/`.
A source that reads local files also takes `files/` (`datalib_etl_files`),
which learns what changed on disk; one that reaches a web service takes
`web/` (`datalib_etl_web`): every request through `latchkey curl`, HTTP
playback, DAV, and the "listed minus held" bookkeeping.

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
the record, stays until the record fetches, and reaches the screen.
The two stamps are UTC and `tz_offset` is the offset the writer's clock
was in — the pair every stamp we mint is stored as (AGENTS.md,
"Timestamp convention").

The split keeps `dolt diff` over the data tables reflecting upstream change
only, not re-fetch churn — which is what makes the reset-then-resync
"did anything actually change?" assertion mean anything, and what
keeps a render from re-doing every document on every run: render
diffs the tables a document declared as inputs, and a `last_seen_at_utc`
on one of them is a change every time. That includes a scan's
`*_scan_meta` row, which every document of a file-backed source reads
its root from. A provider that opts out of the sidecar for scale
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

Render's own are nodes too: its store files each as a row of
`datalib_nodes` under what it is about, which the grid index copies with
the rest (`docs/dev/data_architecture_parse_and_render.md` §4). The table
below is what the Manage counts, the problems list and a document's
banner still read, for every step; `docs/dev/plans/problems_as_nodes.md`
is the way from one to the other.

Every store a step owns holds a `problems` table (`datalib_problems`,
in every raw store's `SHARED_DDL`): one row per thing the step could
not fully do to one record, with a severity, a deterministic id and a
sweep key. The owner sweeps it — per document in a render store, per
entity in a raw store — and only the grid index copies it (reader 2
below). Raw and render stores
index it as `problems_by_scope` (`scope_kind, scope_key`), and a lookup
for one record's rows names that index. A problem's
id names the record, the field and the reason but not where in the
record, which moves when the record is edited. Where a record can hold
several things that each go wrong, name the one by upstream's id for it
(`Problem::about`), and each is a problem of its own: every image a deck
lacks. Problems that still share an id are folded into one as the store
writes them (`datalib_problems::one_per_id`): the row says how many times
and quotes the first few. A reader finds a step's
problems in the stores directly in its folder, each read as its `main`
commit has it, which is what the step last sealed
(`datalib_step_problems::of_step`); a step with no store of its own
keeps a `problems.sqlite` there instead (`docs/dev/step_protocol.md`
§"Problems: what you could not do"). So a download's problem is seen at
its next seal, whether or not the source's render runs. Stamps are the
row's own.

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
table needs a reason"). A download's problem names
only its raw entity (`<table>:<id>`, `ProblemKey::record`) and, where it knows them, the
upstream record (`upstream_entity_kind`, `upstream_id`,
`upstream_account`); the node it is about is not stored on it.

Render files each as a node (`IndexedMarkdownStore::file_download_problems`),
at the raw commit it rendered from. What the key is about
(`download_problems::Subject`) says where:

- **A record** goes under the first node its processors name for it that
  the store holds. `RenderProcessor::nodes_of_record` names them nearest
  first: the node the record is, then what holds it or would, such as a
  message, its channel, its workspace. None held, and it goes under the
  source's data.
- **A listing, a phase, a config entry upstream lacks, a source gone
  silent** go under the download's step: they are about a run.
- **Something skipped for having no identity** goes under the source's
  data.

The whole set is compared with what was filed before and only what
differs is written, so a library with thousands of files over a size
limit pays for them once. An `info` row makes no node. Where a record was
filed under a node, the pair is also in the store's `entity_items`, from
which the grid index's copy of the `problems` rows fills in `item_uuid`
(`datalib_step_problems::link`): the problem opens that node's document,
and its banner lists it. Until render has run, a download's problem is no
node and its row shows unlinked.

Two steps besides the render keep problems of their own, each under a
stage no other step writes (`datalib_problems::OWN_STORE_STAGES`):
`render_time_series`, a file whose time series could not be read
(`time_series`), and `render_occurrences`, an event whose occurrences
could not be listed (`occurrences`). Each finds every one of them again
on each run, so its rows replace the store's whole
(`datalib_step_problems::replace`), keeping the stamps of the
unchanged. `unified_grid_and_search_index` keeps only its own rows, about a render store
it could not read, and drops a source's when it reads that store again.

Two readers read problems:

1. **The Manage counts** (`datalib_step_problems::counts_of_steps_but_writing`)
   count each store's error and warning rows with one `COUNT … GROUP BY`,
   less the ones a person muted; no row is read. Which step a row
   counts toward, and why a count opens exactly the rows it counted, is
   [`problem_mutes/README.md`](../problem_mutes/README.md). A count
   keeps what it read of each file until the file changes, so a refresh
   reopens only what moved. It opens no `.doltlite_db` whose step is
   running (`steps.state` in `system/supervisor.sqlite`): such a store
   changes at every seal, so each refresh would reopen it, and reopening
   a large store during a sync has taken seconds
   ([`doltlite.md`](/docs/dev/doltlite.md#not-yet-measured)). A step
   reports whole-store counts of the rows it found itself as
   `problems{severity=…}` metrics — a download at each seal, a render at
   each checkpoint, every step at its end — and those are what a running
   step's count is, and what a step that writes no rows (a package's own
   program) is drawn from, in grey.
2. **The grid index** copies every step's rows into its `step_problems`
   table, each with the group it came from, at the end of each
   `unified_grid_and_search_index` run
   (`datalib_etl_render::grid_index::step_problems::copy`). It opens a
   group's stores again only when one of them has moved since the copy
   last read them (their modification times and sizes, kept in
   `step_problem_reads`), and replaces that group's rows with what it
   read, linked. The problems grid and a document's banner read this
   copy, by index, and open no store. So they show every step's problems
   as of the index's last run: a step the index does not read as an
   input (a source's `render_time_series`, `render_occurrences` or
   `embed`, a package's step) shows a new problem in them only after the
   index next runs, while its Manage count shows it at once.

A test of any of these reads seeds problems the request has no business
with and checks the request's statements against a
`datalib_sql_work::Budget`: the rows they walked and how often each ran
(`unified_grid_and_search_index_tests/problems_work.rs`).

## Volatile fields: split them out, don't diff them

Some payloads carry per-fetch fields that describe the fetch rather than the
object — Slack bumps a channel's `updated` millis spuriously. Left in the
content payload they make `dolt_diff_<table>` report a change on every
re-download, which defeats incremental render.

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
`SELECT typeof(payload)` must be `blob`. Six providers' tests do
(email, github, gitlab, google_drive, notion, slack); a new one should
too.

## Naming the file to open

**A store opens by its literal path: `datalib_sqlite_open::file(path)`, or
`::revision(path, rev)` for `<file>@<rev>`.** sqlx's URL form,
`SqliteConnectOptions::from_str("sqlite://…")`, percent-decodes the path and
cuts it at the first `?`. So a data root under `x%41y` wrote its stores under a
sibling `xAy` if one existed, and failed to open them if not, and a root with a
`?` in its path failed every open. `//:lint_repo` refuses a URL or a bare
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

sqlx also drops the connection when an `acquire` is cancelled while it
pings the idle connection before handing it out, which happens whenever
a request is dropped mid-read (the gateway hangs up on a search the
person typed past). So a reader's pool (`datalib_pin`) turns that ping
off, and session state is set up on whichever connection a read holds,
never once at open: a writer's branch in `after_connect`.

Every *other* sqlx pool in the tree turns them off too, for a second
reason: either setting gives the pool a maintenance task, and in sqlx
0.9.0 that task can spin forever. It loops `for _ in
0..pool.num_idle()`, and `num_idle` is an unsigned counter that
`release` increments only after it has handed back the permit, so a
concurrent `acquire` can decrement it first and wrap it to
`usize::MAX` (sqlx issue
[#3645](https://github.com/launchbadge/sqlx/issues/3645), fixed after
0.9.0 by #4289). The task never leaves that poll, and dropping the tokio
runtime waits on its worker forever — a step that has reported its
outcome and will not exit. `lint_repo.py` check 12 refuses a pool
built any other way.

### One writer per file, by construction

Doltlite does not refuse a second writer; it only makes it wait its
turn. Two writers on one branch would then commit each other's rows.
So `open`, `open_derived` and `open_curated` (a store a person
writes by hand, which refuses a schema break like a raw store) are the
only ways to a handle that can commit, and each takes the file's writer lock — `flock(2)` on the
sibling `<store>.doltlite_db.lock`, `datalib_flock` — and gives it to
the connection, which holds it until it closes. A second writer on the
same file, in another process or in this one, is refused at open with
the holder named (`<program> (pid N)`).

The kernel releases the lock when the holder dies, so a killed run
leaves no stale claim; the next `open` finds its dirty rows and
**discards them**, so the store starts at its last commit
([a writer's open discards the working set](/docs/dev/doltlite.md#a-writers-open-discards-the-working-set)).
Those rows were never at a seal boundary — a row whose blobs are still
in flight, half a channel — and no reader was promised them: readers
pin commits. The delta since the last seal is refetched from the
cursor, which is what idempotency is for. The same rule holds on
Ctrl-C: nothing commits on the way out; the last seal stands.

The lock lives exactly as long as the connection: `close().await` waits
for the connection to close, and that is the moment the store is free.
A dropped-but-never-closed handle keeps its connection, and so the lock,
until sqlx's worker thread gets to it a moment later — the window the
rule "close, not drop" has always been about. A writer that finds its
own process still holding the lock waits up to two seconds for that
close and logs that it had to, so a stray drop is a warning rather than
a refusal that depends on the machine's speed; a second *live* writer in
the same process is refused after the wait.

Per file, not per root, so two sources with nothing in common can be
written by two runners at once: the lock says who owns *this*
store, and nothing about the others.

`datalib-file-inventory` writes through `RawDb::open`, so it takes the
lock; `datalib-dirtree-diff` reads the
stores it is given through `datalib_pin::open_reader` and writes only
its own scratch. `datalib-doltlite` is the raw shell and takes no lock
of *ours*: run it `-readonly` against a store a sync may be writing.
Doltlite's own lock sidecar, `.<name>.doltlite_db-lock`, is a different
file and only makes writes take turns.

### A writer works on its own branch and publishes when it seals

A reader on the writer's branch would see its uncommitted batch,
including tables the writer has created and not committed. So a writer
does not work on `main`. `connect_pool` puts every connection on
`WRITER_BRANCH` (`datalib_writer`) in `after_connect`, not once at
open: sqlx replaces a connection that breaks, and a replacement starting
on the default branch would put half-finished work where every reader
can see it.

It gets there with **`dolt_connect_branch`, never `dolt_checkout`**,
because `dolt_checkout` writes a few hundred bytes on every call and
`dolt_connect_branch` writes nothing, so an untouched store stays
byte-identical (`reopening_an_untouched_store_does_not_grow_it`).
`dolt_checkout('-b', …)` still creates the branch, once per file.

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
so a merge would be a fast-forward anyway. That force-move is also why a branch per writer is no way
around the one-writer rule: it is right only while one process moves
`main`.

A process that only *moves a ref* is a writer too — a reader that keeps
a branch of its own and fast-forwards it with `dolt_merge('main')`
writes to the file on every refresh and waits behind the real writer's
transactions ([locks and writers](/docs/dev/doltlite.md#locks-and-writers)).
Read a commit instead (below).

A crash between the commit and the publication leaves the branch ahead
of `main`; that commit is a seal the last run meant to make, so the
next `open` finishes it.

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

**A reader lands on the file's stored default branch**, which is `main`
because seeding set it there and nothing moves it. That is the rule;
"a connection starts on `main`" is only its consequence. Nothing here
calls `dolt_default_branch`, and if anything did, every reader would
silently start on a writer's branch.
`a_fresh_connection_starts_on_main` asserts the default itself for that
reason.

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
and the next writer's open discards. The step's processor goes
through `RunCtx::run_store`, which hands `fetch` a `Sealer`, commits on
`Ok` and closes on every path; a test that drives `fetch` itself calls
`commit_all` before it closes. There is no other caller: to run one
download outside a sync, run `datalib-step` by hand
([`docs/dev/first_time_dev.md`](../../../docs/dev/first_time_dev.md)
§"One source's download, with no config").

### A reader opens read-only and pinned

`open_reader(path, commit)` is the read path. It resolves the commit —
the one the caller names (the render driver's) or HEAD — and opens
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
  `"{metric}#{date}"`, and the time-prefixed ids `datalib_id` mints (a
  message's `datalib_nodes.uuid` starts with its `created_at`, so a sync's
  new rows land at the tree's right edge). Random keys — uuidv4s,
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
  its whole history: the grid index records each cursor's tree beside
  its commit, and it and every reader of what it read (the document
  viewer) find the folded commit by that tree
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
  can fill from what it already holds, which a store then climbs to in
  its step's `--prepare` rather than rendering again; a table on the
  ladder is left out of what the render step folds into its params.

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
(`copy_into_declared`). The test is the owner ladder's shape, once per kind
of store (`the_shared_ladder_carries_problems_across_its_rename`).

**A rung that moves a record** to another table or key moves its
`problems` rows with it: each is keyed `<table>:<id>`, and
`ProblemRow::rekeyed` mints its id again from the new key
(`account::carry_into_account` and `account::rekey_me`).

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

`declared_columns` learns a DDL's columns by parsing it into a probe table in
an **in-memory** database. Never against the store being opened: a
create+drop there still appends chunks to the file
([what a write costs](/docs/dev/doltlite.md#what-a-write-costs)), so
every `open` would cost bytes whether or not anything was ingested.

## `_datalib_meta`: which build wrote this store

`open` writes its rows into `_datalib_meta` before the schema commit:
`datalib_version`, `git_hash`, `doltlite_version`, `schema_hash`
(`recorded_shape`: blake3 over `_datalib_meta`'s DDL and the DDL the
store was opened with), `index_hash` (blake3 over the lookup indexes,
which change no row, so adding one costs making it rather than a
rebuild: those `open_derived_indexed` was handed, and on a raw store
`SHARED_LOOKUP_INDEXES`), `schema_version` (the
migration ladder position, `0` until there is a ladder),
`shared_schema_version` (the shared ladder's, above) and
`store_kind`. Only a row whose value moved is rewritten, so an
unchanged store costs no commit, and a schema commit that did move
one is titled `schema: apply DDL (Datalib <version>)`. The table is in
`SHARED_TABLES`, so it is neither mirrored nor diffed nor counted.
`datalib_store_meta::read` is how anyone asks. **Every reader checks the
whole recorded shape before it reads a row, and refuses a store in any
other shape, or in none** (`datalib_store_meta::require`;
`datalib/backend/store_meta/README.md` lists each store's shape and the
reader-open that checks it). Nothing probes for a table or a column:
`unified_grid_and_search_index` opens a render store through
`IndexedMarkdownStore::open_for_reading`, which refuses one in another
shape, and leaves that source as the index had it, with a warning
naming the step to run; a render refuses a raw store the launch's
prepare pass could not migrate.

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

`insert_sql` exists for the one path where upserting would be wrong. In
`unified_grid_and_search_index`, a primary-key collision is a *finding* — two sources minting
the same `datalib_nodes.uuid` is a correctness emergency — so that path wants the
generated column list and binds without the `ON CONFLICT` clause, and lets
the error surface so it can name the other document.

`BulkUpsertable` itself is defined in `datalib_table` (`backend/table/`, a
crate of its own with only `sqlx` beneath it) and re-exported as
`datalib_etl::bulk::BulkUpsertable`, because the render-schema structs
implement it too and this crate must not reach `datalib_schema`.

## Binding a set of values: one JSON array

SQLite refuses a statement that binds more than 32,766 values
(`bulk::SQLITE_MAX_VARIABLES`; doltlite keeps the default). A query that
writes one `?` per id of a whole load set (`WHERE thread_id IN (?,?,…)`)
passes every test, because test sets are small, and fails for the person
with the big mailbox: email render did, on a full render (#1156).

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
  501st is refused ("too many terms in compound SELECT"). The places
  map's tiles once counted their rows with one `SELECT` per range of
  cells, and a tile at a fine resolution needed more than 500.
- **One expression nests at most 1,000 deep**, so a filter of 999 `OR`ed
  conditions runs and one of 1,000 is refused ("Expression tree is too
  large"). The `place:`, `near:` and `bbox:` terms write their ranges
  that way, and each stays in the low hundreds.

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
under any plan. A real store is not:

- **#1165.** `email_keywords` and `email_mailboxes` had no index on
  `email_id`, the column every lookup uses, so each email written
  scanned both tables: a full sync quadratic in the mailbox's size.
- **#1679.** A migration rung asked, for each email,
  `EXISTS (… k.email_id = e.id AND k.keyword = '$seen')`. The planner
  answered it from the *keyword* index and walked every `$seen` row once
  per email: over an hour, unfinished, on 276k emails. Written as a set,
  `e.id IN (SELECT email_id FROM email_keywords WHERE keyword = '$seen')`,
  the same statement takes a few seconds.
- **A source's data nodes.** The grid index asked, once per source on
  every pass, for that source's nodes that have no row. `data_nodes` had
  no index on `source_id`, so the planner started from every document
  row in the index (`nodes_by_is_document`, an index on a column
  with two values) and filtered to the source last: 11–20 s per source
  on a 1.2M-row index, whether one document had changed or none. The
  plan held no `SCAN`, so a test that refuses one would have passed it.
  The index now keeps no `data_nodes`: it writes a node's row with the
  document or the node it comes from, and asks a source for nothing.
- **The vector sweep.** Deleting the vectors no chunk names read the
  whole `vectors` table when every page of it held a 3 KB vector: 150 s
  cold on a 2.7 GB cache. The vectors have since moved into a file of
  their own, and the table holds only keys and slots.

So:

- **Match a set as a set.** A statement over every row of one table that
  asks whether each row is in another (has a keyword, has a label) is
  `x IN (SELECT … WHERE …)`, which SQLite builds once. An `EXISTS` or
  scalar subquery that names the outer row runs once per row, and its
  plan is the planner's guess.
- **A lookup that has to run per row** goes by the primary key, or by an
  index whose columns cover every equality in the `WHERE`, so there is
  only one good choice to make.
- **Name the index with `INDEXED BY`** in every statement that runs
  per row, per document or per source, or reads a wide table for a few
  of its columns. SQLite then uses exactly that index, and it errors if
  the index has been renamed or dropped instead of quietly picking
  another: it fails loudly. On the store in #1679, the old statement
  with `INDEXED BY email_keywords_by_email` took 6.6 s instead of hours.
  It does not check that the index fits the `WHERE`: one that does not
  is walked whole, without an error, so the plan test below still
  applies. A named index has to exist wherever the statement runs: make
  it on every open, outside the store's shape hash when it changes no
  row (`grid_index::AUTHORS_INDEX`, `data_nodes::NODE_ROWS_INDEX`,
  `datalib_problems::BY_SCOPE_INDEX`). A statement shared by many
  tables takes the index from its caller: a prune's
  `prune::Scope::By` and `prune::OwnedBy` (an edge table's is its
  `CasEdgeRow::OWNED_BY`), the projection a source hands
  `BlobBundle::load_many`, `SessionRender::records_by_transcript`. A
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
  a statement needs is known when it is written; say so in the SQL. What
  it did to the grid's searches, measured, is in
  [`search.md`](/docs/dev/search.md) §"Why not `ANALYZE`", and what the grid
  index tells the planner instead is there too.
- **Test the plan, not the time.** Run `EXPLAIN QUERY PLAN` on the
  statement over the table's real DDL and assert the index it must
  start from, not only what it must not do: a plan with no `SCAN` can
  still walk most of the table through an unselective index. Templates:
  `search_index`'s `the_sweep_reads_the_keys_not_the_vectors` names the
  index it expects; in `providers/email/src/ingest/schema_raw.rs`,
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
are built on them. A CAS filled before this is corrected once, by the
next download's open: the store's recorded shape counts the one-time
passes it has had, and pass 1 re-derives every stored type from its
blob's first bytes. A page already rendered keeps its old file name
until it is rendered again, and at render a type the provider's edge
projection names still comes before the CAS's (`BlobBundle::load_many`).

The bundle is the common vocabulary at both ends. Download adds bytes as they
arrive and drains the bundle at end of render unit; parse loads the documents'
bundles with `BlobBundle::load_many`; render then consumes an
already-loaded bundle — no SQL, no `block_in_place`, no dyn blob reader.
Parse reads the edge table in one query for every document it loads,
not one per document. Every render that has attachments loads them a
batch of documents at a time, cut by bytes, just before the batch
renders (`datalib_etl_chat_common::blobs` for the chat-shaped ones;
`docs/dev/data_architecture_parse_and_render.md` §"Memory: a page at a
time").

**A page links an attachment where the CAS holds it, and render never
copies it.** The CAS's shape is a contract `datalib-http` reads
(`datalib/backend/blob_store/README.md`): a page links a file by its
key, `/data/<group>/<function>/ref/<edge table>/<name>`, held or not, or,
for a source not on keys yet, at `/data/<group>/<function>/blob/<hash>`
(`BlobBundle::href_for`), and the server answers either from the file.
So `load_many` reads each blob's hash, size and type and leaves its
bytes where they are; a blob remembers which step's CAS holds it
(`Blob::held`, from where the file sits). Email alone reads the bytes
(`load_many_with_bytes`), to render each message from its `.eml`. An
attachment or inline image is a MIME part of that `.eml`, and the page
links it inside the stored message by the message's key,
`/data/<group>/<function>/ref/email_blobs/<blob id>/part/<part hash>`
(`BlobBundle::add_part`), where the part hash is the blake3 of the part's
decoded bytes. A bundle holds only what a CAS holds, so render writes no
file beside a page.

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
that are gone, and the download will not refetch them. A render reports
each such attachment as a `blob_missing` problem on its message rather
than calling it unfetched. For the same reason `BlobCas::open` converts
a `blobs.doltlite_db` an older build left: it copies every blob into a
temporary plain file, checks the row count and byte total, renames it
into place and deletes the old store. A crash part-way leaves the old
store whole and the next open starts over.

**A render opens the CAS through `open_cas_for_render`**, never by
testing for `blobs.sqlite` itself. Each start of the loop brings every
source's CAS to this build's shape before any render runs, since an
ingest's `--prepare` opens its raw store and its CAS with it when the
store is older than this build, a `blobs.doltlite_db` is beside it, or
the CAS records another shape than this build's; a render that still
finds one refuses it, naming the step to run, rather than reading rows
in an older shape (`datalib/backend/blob_store/README.md`). The same
open runs the CAS's one-time passes and records its shape in the same
transaction, `_datalib_meta`'s `schema_version` counting the passes
(`datalib_blob_store::SHAPE_VERSION`): pass 1 re-derived each blob's
type from its bytes, pass 2 renamed `byte_len` to `size_bytes`. A CAS
an older build left counted them in its `user_version`, which the open
reads when the store records no shape.

**A page names one payload one way, chosen by its content hash**
(`BlobBundle::filename_for`). A blob's name has a content-addressed stem
and an extension derived from *this ref's* metadata, so one payload
reaching the bundle under two refs with different metadata derives two
names — a Google Calendar invite arrives once as an inline
`text/calendar` part and once as a named `.ics` attachment. Collapsing
on `blake3` generalizes where collapsing on the derived name does not:
an `application/octet-stream` ref paired with a `report.pdf` ref
collapses too. The winner is picked by a total order over the candidate
names (prefer one with an extension, then lexicographically smallest),
never by `HashMap` iteration order, which would make the rendered page
nondeterministic.

## A document's remote media

An image a document loads from another host is fetched into its
source's own blob store only once a person lets it load, and the page
names it by its key either way. A source takes part with four pieces,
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
   `Text::MarkdownUnder(base)` reads it as an address under `base`. `whole` says the list is everything the owner loads, so an
   edge it no longer names goes; a body Notion cut short passes false.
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

The render points each reference at
`ref_address(blob_step, Edge::TABLE, url)` with
`remote_media::rewrite`. It may only name what the download listed, or
the page shows a key nothing will fetch: Notion's render rewrites only
the URLs `remote_urls` finds in the same stored body, and a chat
source's sets `RenderProfile::remote_media`, which rewrites a message's
markdown, every string of which the download read.

An image the source's own service holds, uploaded to a body (GitHub's
and GitLab's), is read the same way but is the source's own file: it
goes on `<source>_attachments`, an edge of the same shape, and the
download fetches every one it does not hold with
`remote_media::fetch_own::<Edge>(options, files)`, with no allow row.
`files` is the source's `OwnFiles`, which says how one is fetched as
the source's account; the listing's split between the two edges is
`datalib_etl_forge_ingest_common::media::Hosts`.

## Event store: order is part of the contract

`load_latest_by_key` returns a `Vec` in **first-seen order** — the order
records appear in `created/`, with an `updated/` record replacing its
predecessor in place rather than moving it to the end. For an append-only
stream that is document order, which is what a synthesizer replaying a
listing endpoint has to reproduce: notion's replayed `/children` listing
decides `blocks.page_order`, and so the order of the rendered page.

Not a `HashMap`: its order is Rust's per-process hash seed, so a replay
comes back shuffled — and invisibly, because the seed is fixed within one
process and a "render twice and compare" test passes against it. Not a
`BTreeMap` either: sorting by key is not document order and would silently
reshape the page.

**An unkeyable record is an error, not a skip.** Every `key_of` in this tree
is built from `unwrap_or_default()` over a few field lookups, so a record
whose fields don't match yields `""`. Tolerating that loses data twice — every
unkeyable record collapses onto one entry, and callers then skip the empty
key, so a whole entity stream reads as "no records". A fixture that spells a
field the old way (`project_path` for gitlab's `project_full_path`) would
otherwise contribute zero rows with no failing test.
