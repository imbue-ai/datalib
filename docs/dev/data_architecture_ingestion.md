# Data architecture: ingestion

Every source's `ingest` step downloads records from one upstream and keeps them: each record as the JSON the service sent, in a versioned doltlite store, and attachment bytes in a content-addressed store (CAS), a plain SQLite file beside it. That copy is the **raw store**. This document is the principles for it: how raw data is kept, what shape it has, what is still owed, what happens when upstream deletes something, and how a reader asks what changed. Judge a new provider or table against it, and justify or fix a divergence.

What we optimize for that other data pipelines (Airflow, Beam, Prefect) don't:

- Single user, single laptop: no cluster, no scheduler service.
- Easy to install, configure, run and monitor: one config file, one binary that runs the pipeline (`datalib-pipeline`), one local data directory.
- The person owns their data: it is in files they can open and inspect themselves.

## Related documents

- [`data_architecture_ingestion_practices.md`](data_architecture_ingestion_practices.md): testing, adding a provider, schema evolution, open questions.
- [`etl/README.md`](/datalib/backend/etl/README.md): the shared code and its rules (keys, sidecars, the doltlite pool rules, schema changes). A source that reads local files also needs [`etl/files/README.md`](/datalib/backend/etl/files/README.md); one that reaches a web service, [`etl/web/README.md`](/datalib/backend/etl/web/README.md).
- [`raw_stores.md`](/docs/user/raw_stores.md) and each source's page in [`docs/user/sources/`](/docs/user/getting_your_data.md#sources): what every source's tables and columns hold, for someone reading them.
- [`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md): the next layer, which reads the raw store.

# The ingest step

Each source's ingest runs as a subprocess of the `datalib-pipeline` runner, an invocation of `datalib-step` ([`dag/README.md`](/datalib/backend/dag/README.md) has the runner's rules, [`step_protocol.md`](step_protocol.md) the step's contract). It pulls from upstream and upserts into the tree its id names, `<data_root>/<group>/ingest/`.

The download is one crate at [`datalib/backend/etl/providers/<name>`](/datalib/backend/etl/providers), `datalib_etl_<name>`, with its config schema in another, `datalib_etl_<name>_config` (serde structs, nothing else). The download crate owns its integration tests and the sample fixtures they run against, which also document what the provider's wire format looks like.

## Layering of concerns: download is downstream-agnostic

- **A download owns the bytes at rest and nothing else.** It must not depend on anything that reads the raw store: `datalib_schema`, a `_render` crate, the grid index. Its `schema_raw.rs` does not describe how the tables are used.
- **Whatever reads the raw store reads only the raw store, never the original source**: not the API, and not a file-backed method's `path` (the `.mbox`, the Takeout export). It shows what we captured, not what is live at the source.

A download is useful by itself: a person can run it, stop, inspect the store and have a backup, whatever reads it or doesn't. And the raw store is the boundary between the outside world and our copy. Once the bytes are captured, everything made from them can be made again offline with the same result: the export can be deleted, the token can expire, the phone backup can be wiped.

# Schemas first, but also simple
> *"Show me your flowchart and conceal your tables, and I shall continue to be mystified. Show me your tables, and I won't usually need your flowchart; it'll be obvious."* -- Fred Brooks, The Mythical Man Month (1975)

**The schema is the design.** When we add a new data source, or sketch a new feature, the **first** artifact is the table — its columns, its primary key, its uniqueness constraints, its foreign-key relationships, and inline comments explaining what each row and column *means* and why it is there.

Concretely, when starting any non-trivial piece of work in this codebase:

1. **Write the DDL first.**
2. **Document each table in the same file as the DDL.** Per-provider `schema_raw.rs` files (`etl/providers/<p>/src/ingest/schema_raw.rs`) are the canonical home for both the `CREATE TABLE` text and the prose commentary on it. Tables without their prose are half-finished.

## Download schemas must be simple: mostly PK + payload as JSONB
We don't want our DB schema tightly coupled to upstream schemas, so we don't try to translate upstream data into a complete set of SQL columns.

Rule: a download table is often just a stable primary key and a JSONB payload column holding the JSON as it arrived off the wire, with enough indexing that related payloads can be updated and grouped together.

A few cases justify more schema:

- When the JSON payload is missing contextual data the requester knew (account_id, say), it can be stored alongside the payload as extra columns in the table.
- If the payload returned by the data source includes fields that always change regardless of the object's state, like a fetch time, then we move those fields into the bookkeeping sidecar so that they don't churn the main payload table ([`etl/README.md` §"Volatile fields"](/datalib/backend/etl/README.md)).
- For attachments (which are stored separately in a BLOB CAS), we need to know which attachments belong with which payloads. A dedicated edge table links payloads and BLOBs many-to-many.

### Consider keying a child table by its parent first

Doltlite stores a table's rows in primary-key order. A table keyed by an upstream id that is random, like a uuid, scatters the children of one parent (the records of one transcript, the messages of one conversation) all over the file, so reading one parent's children is one random page read per child. When a table is mostly read by parent (a whole transcript, a whole conversation), key it `(parent_id, id)` instead, and keep the id unique with an index, so writes still land by id. `#[wire_payload_row(table = "…", cluster_by = "parent_id")]` declares exactly that ([`macros/README.md`](/datalib/backend/etl/macros/README.md#wirepayloadrow)).

Claude Code's `records` and Claude's `cowork_events` are keyed this way; on a real store, reading transcripts whole is about 13 times faster with that key than with the id alone. Decide it when the table is new: changing the key of a table that already holds data is a rung on the store's migration ladder that rewrites the whole table, and because the old rows stay in the store's history, the file grows by about one copy of the table until someone folds that history away (4.55 GB to 6.8 GB for that `records`).

## Object identity: Ship of Theseus on UUIDs
We lean **heavily** on upstream-provided UUIDs to establish permanent object identity.

- Every raw-store entity table keys by the upstream provider's identifier — no surrogate `AUTOINCREMENT`. That's what makes `dolt diff` stable across re-fetches, what makes `ON CONFLICT(id) DO UPDATE` work, and what makes cross-table references (e.g. `messages.conversation_id`) mean something ([`etl/README.md` §"Raw stores: the primary key is the upstream id"](/datalib/backend/etl/README.md)).
- When an upstream doesn't expose a stable UUID, we **synthesize one via UUIDv5** from a per-provider namespace and the most stable available fields, in a recipe function in the data source's `schema_raw.rs`.
- We do **not** use row autoincrement or hashes-of-content as identity for objects. Both break the Ship-of-Theseus property: autoincrement isn't deterministic across re-ingest; content hashes change every time the content does.
- **Sanctioned divergence: a content-hash id when the export carries no stable field at all.** Facebook's export gives most records — posts, comments, the profile — no `fbid` or any other id, so `facebook` mints `uuidv5(table, canonical JSON)` for those. The cost is named and accepted: an edit to such a record is a delete plus an add in `dolt_diff`, never a modification. Reach for this only after confirming there is no stable field; a synthesized UUIDv5 over stable fields is always preferred.
- **A raw key is a function of the download, never of the config.** Nothing under `<group>/ingest/` may embed the source's group id, its display name, or anything else from `config.toml` that says *which configured source* fetched the row: two roots that download the same account under different group ids must produce byte-identical raw stores. The raw store is the backup; the config is how we asked for it. What a raw key may embed is what the upstream gave: its own ids (a Matrix event id, a profile URL), a join of them (`{team}#{channel}#{ts}`), the bytes' hash. A node's uuid, which does name the source, is minted later from the raw key ([`entity_ids.md`](entity_ids.md)) and is never stored here. (yolink's `yolink_devices.id` is the device's config *name*, because the ids YoLink issues are secrets; that is config in a raw key, though not the source's identity, and its config doc says renaming re-keys history.)

### `schema_raw.rs`: Per-provider schema layout
Within each provider crate the bytes-at-rest schema is its own file, deliberately declarations-only: **`providers/<name>/src/ingest/schema_raw.rs`** holds the raw-store schema — the row structs and their table derives ([`etl/macros/README.md`](/datalib/backend/etl/macros/README.md)) or DDL constants, one per table / index / bookkeeping sidecar; any migration ladder; any synthesized-PK recipe functions; and a small `full_ddl()` composer that splices in `dr::bookkeeping_ddl_for(table)` for each entity. **No manipulation code** — `RawDb`, UPSERTs, SELECTs, and parameter binding stay in `ingest/db.rs` and import from `schema_raw`.

Each entity table has a JSONB `payload` column holding the raw upstream wire payload, plus a small number of typed columns the writer must populate at insert time (synthesized-PK components, FKs into parent tables that aren't in the payload, namespace discriminators). On disk `payload` is stored as JSONB, an encoding and nothing more: [`etl/README.md` §"JSONB payloads"](/datalib/backend/etl/README.md#jsonb-payloads).

### More details

**Fields derivable from the payload** (`updated_at`, `state`, `name`, `html_url`, `display_name`) — even when we want to query or index them — should **not** be duplicated as stored columns. Use either a `CREATE INDEX … ON t(payload->>'$.path')` expression index or a `VIRTUAL` generated column plus an index over it. Neither scans the table ([query plans](/docs/dev/doltlite.md#query-plans-and-indexes)); the VIRTUAL+index variant also restores `SELECT col FROM t`. Either way, `ALTER TABLE ADD COLUMN … VIRTUAL` (or a new expression index) is a no-refetch additive change against existing user data. See [Schema evolution](/docs/dev/data_architecture_ingestion_practices.md#schema-evolution).

### Events vs bookkeeping: where each column lives
Every entity table `<t>` is paired with a sidecar `<t>_bookkeeping`. Three kinds of column, and where each goes:

1. **Upstream payload data** (a Slack `text`, a GitHub `state`, a Notion `last_edited_time`) → lives inside `payload`. If we need to query or index it, use a VIRTUAL generated column + index or an expression index over `payload->>'$.path'`. Do **not** copy it into a stored column.
2. **Writer-supplied identity / joins** (synthesized-PK components, FK references to parent entities the walker knows but the payload doesn't, namespace discriminators) → stored typed columns on `<t>`.
3. **Writer-supplied per-fetch state** (`fetched_at_utc`, `attempt_count`, `last_attempt_at_utc`, `last_error`, `volatile_payload`) → the `<t>_bookkeeping` sidecar.

A per-row resume cursor is the one kind of writer state that lives on the entity table: AirVisual's `<device>.last_ts_ms`, an address book's `ctag` / `sync_token`, a contact's `etag`. Each is a typed column advanced by its own `UPDATE` once the work it vouches for is stored, and left out of the upsert's column list so a re-fetch of the row cannot clobber it.

Why the split matters (`<t>` then changes only when upstream did, so a diff over it means something) is [`etl/README.md` §"Bookkeeping lives in a sidecar table"](/datalib/backend/etl/README.md#bookkeeping-lives-in-a-sidecar-table).

**Sanctioned divergence: no sidecar for a snapshot input read whole every run.** `facebook`, `claude_code`, `codex` and `airvisual` read a local export or tree from the start every run; there is no per-row fetch to record, so a sidecar would only churn `last_attempt_at_utc` on every row for nothing. Those tables have no `<t>_bookkeeping`. A provider that fetches records one at a time from a service keeps the sidecar — it is what makes a partial run resumable and a failed row visible.

### Blobs and the CAS split

Attachment bytes are kept out of the entity database, in a sibling content-addressed store, because:

- A `dolt diff` over the entity db stays small enough to read; one new attachment doesn't add a many-MB row to it.
- A row of the CAS never changes, so the CAS needs no history.
- A doltlite store is (purposefully) difficult to erase from: a deleted row stays reachable from the commits before it, so even `dolt_gc()` keeps it ([disk space](/docs/dev/doltlite.md#disk-space-and-dolt_gc)).

A source with attachments has `<group>/ingest/entities.doltlite_db` (entities, and an edge table of the provider's own mapping `(owner_id, name) → blake3`, e.g. `slack_attachments`) and `<group>/ingest/blobs.sqlite` (`cas_objects`, keyed by blake3). The edge table is per provider so that two sources using the same upstream id format don't collide. Its columns are the same everywhere: `id` (`{owner_id}#{name}`), `owner_id` (the row or folder that owns the file), `name` (the owner's name for it) and a nullable `blake3`, declared with `#[derive(CasEdgeRow)]` ([`etl/macros/README.md`](/datalib/backend/etl/macros/README.md)).

Whether we already have a file is asked by its **upstream identifier**, which is known before the fetch, not by its hash, which is known only after. A source that reads files loads that map once at the start of a run (`blob_cas::load_blake3_index`), gathers a batch's files and edges in a `CasEdgeAccumulator`, and calls its `flush`. Why the bytes always commit before the rows naming them: [`etl/README.md` §"Blob CAS and per-provider edge tables"](/datalib/backend/etl/README.md#blob-cas-and-per-provider-edge-tables).

## [Doltlite](https://github.com/dolthub/doltlite) is our primary raw store

A source's directory, `<data_root>/<group>/ingest/`, is the same for every source, and its id fixes where it is; a symlink there moves it to a bigger disk. This is distinct from a file-backed method's `path` (`[steps.params.mbox] path = …`), which says where the data is read *from*.

We use doltlite because:

- It behaves as SQLite (JSONB included), with a file format of its own that needs a differently compiled binary. [`doltlite.md`](doltlite.md) has everything the engine does.
- It versions data: commits, branches, merges. SQL operations, even `DROP TABLE`, do not delete what earlier commits hold, and versions share their unchanged pages.
- It can list what changed between any two commits. A reader uses that to do only the new work, and it answers a question a plain mirror can't: [what did the upstream change or delete since we last looked?](#noticing-when-the-upstream-loses-data)

The risks we accept: it is young and changes quickly, and versioning costs some space and time.

## Wire-event tape (JSONL)

Slack's download can also write a **plain-text, append-only JSONL log of what came off the wire, for debugging**. It is the only provider that does, and only when its config writes the `common.event_tape` table. Deleting the `events/` directory breaks nothing: the pipeline never reads it.

```
<data_root>/<group>/ingest/events/
  <table>.jsonl                       # one line per upserted row, in the order seen
```

```
{
  "_recorded_at": "2026-06-10T14:22:31.041203-07:00",
  "table": "messages",
  "id": "C0123:1717982351.000200",
  "payload": { ... }     // the wire bytes
}
```

A line is written after the commit of the upsert it copies, from the same payload. A tape write that fails is logged and does not fail the upsert. Only a table whose rows came off a wire has a tape: an edge table, a sidecar or an imported file has no upstream event to write down.

# Operational principles

## Monitorable

The first sync of a source is often very long (hours to days, many GB, subject to rate limits), so a download must report something visible every few seconds; one that walks 100k items silently for an hour is a bug. Where each log line, counter and span goes: [`logging.md`](logging.md).

## Stoppable and resumable
A sync that gets interrupted — ^C, OOM, laptop sleep, upstream 5xx — must be able to make forward progress on the next run. We **do not require runs to complete to be useful**.

The store *is* the resume point:

- Provider-side dedup keys every UPSERT on the upstream identifier, so re-walking already-fetched items is cheap and correct.
- There are no checkpoint files and no stored position in a walk. What is left is worked out from what upstream listed and what the store holds: see [What is left to fetch](#what-is-left-to-fetch-listed-minus-held).

## Efficiently incremental

A later sync picks up as close as possible to where the last one left off: it walks what the upstream API forces it to walk, and a bit of overlap is safe, since an unchanged row upserted again is a no-op and the run's commit finds no content to commit. Different upstreams expose different surfaces for "what changed since X": a delta token, an enumeration, a search over a range. Each becomes a listing, and what is owed is the same query over it ([What is left to fetch](#what-is-left-to-fetch-listed-minus-held)).

**This rests on a record that is unchanged upstream serializing identically to itself, byte for byte, on every fetch.** A write that touches every row produces a diff the size of the table, and every reader then does all its work again for nothing. The symptom is not an error but a pipeline that quietly stops being incremental. So:

- **Give a set an order before storing it.** An API that returns capabilities, permissions or tags in a different order each time would manufacture a diff out of nothing. Sort by the rendered string.
- **Move a stamp that carries no information into the sidecar** (`VolatilePath`, [`etl/README.md` §"Volatile fields"](/datalib/backend/etl/README.md#volatile-fields-split-them-out-dont-diff-them)).

The two look interchangeable and are not: sorting keeps the signal and removes the noise; declaring a field volatile throws the signal away too.

### What a commit hash buys a reader

A raw store answers one question by itself: **what changed since this commit?** A reader its producer never heard of keeps one hash and gets correct incremental reads, with no registration and no separate change feed. Two properties make that work:

- **The diff costs what changed, not what is there.** Two commits share their unchanged subtrees by identity, so `dolt_diff` descends only where hashes differ. A `WHERE updated_at > ?` scan costs the whole table every time.
- **The rows and the change feed are one object.** With a table and a separate log of changes, a reader can see an event whose row is not there yet, or a row no event announced. `dolt_diff` and `SELECT` read one structure, so neither can happen.

The recipe, for anything that derives from a raw store: read it pinned at a commit, record that commit beside the output in the same transaction, and on the next run diff from there. No reader keeps fingerprints of its own.

What it costs is that a commit keeps every row it ever reached. On a raw store that is the point ([below](#noticing-when-the-upstream-loses-data)).

## Wire-fidelity of the raw store
The raw store preserves the **semantic content** of upstream responses verbatim — every field, every value, with no loss and no pre-shaping into our internal model. The on-disk *encoding* of that content is a separate question; we pick whichever encoding is human-readable and inspectable. Concretely:

- **JSON-shaped sources** (HTTP API responses from Slack, Claude, Notion, GitHub, etc.) store the response JSON verbatim, as JSONB.
- **Binary-protocol sources** (Signal's encrypted protobuf backup, future binary feeds) are **decoded** at download time into JSON of equal semantic content. Encryption layers, compression, binary wire encodings, and other transport-level packaging are artifacts of how the data got to us, not part of the wire data itself. Storing them raw on disk would be "too raw" — the point of the raw store is that a human can `grep`/`jq` it without a decoder in the loop.
- **File-imported sources** (mbox `.eml` bytes, vCard `.vcf` files) promote the *semantic* content (typed columns, JSONB payloads) into the entity tables. **File-tree imports go through download** just like API-backed sources: a directory of `.vcf` files lands in the same raw-store row shape CardDAV produces, an mbox lands in the same shape JMAP produces. One provider has one raw-store shape, whether the data came over the wire or off disk. An application's own SQLite file (WhatsApp's `msgstore.db`, Beeper's `index.db`, Apple Messages' `chat.db`) is the exception: it is already queryable, so it is mirrored table for table (`datalib/backend/etl/sqlite_mirror/`).

The rationale: **if all we wanted was a copy of the upstream bytes, we'd just use `cp`.** The raw store earns its keep by being *queryable and human-inspectable* in a way the original bytes aren't — JSONB rows, typed columns, predictable structure across providers. That's the criterion for "is this decoding step OK at download time?" If the alternative to decoding is asking the user to install a special tool to see their own data, the decoding belongs in download.

Two rules follow:

- **Don't normalize at download time.** Decoding a binary wire encoding to JSON of the **same** semantic content is **not normalization** — every field upstream sent us is still present, with the same values. Normalization means pre-shaping into our internal model (renaming fields, collapsing shapes, dropping subtrees), which is for whoever reads the store.
- **Don't pollute payloads with downloader-synthesized keys.** `_fetched_at`, `_listing_update_time` etc. are bookkeeping, not upstream data; promote them to real columns on the entity table (or its `_bookkeeping` sidecar), not into the JSON.

One upstream field moves out of the payload rather than staying in it: whether the person has read something, and on mail whether its thread is muted. It changes often and on its own, so it lives in the store's narrow `read_marks` table (`datalib_etl::read_marks`), still in the same store, and the payload leaves it out (SMS's `read`, Signal's `IncomingMessageDetails.read`). A mark is on a whole conversation or thread (`read_through`, the last item read: Slack) or on one item (`read`: email, SMS, Signal), never both, which the table's CHECK holds. A chat source marks only what someone else sent (SMS, Signal); email keeps the server's flag on every message it holds, since a mailbox flags sent mail too.

Corollary: **the raw store is the source of truth.** Anything made from it can be made again without touching the network.

## Verifiable via a reset
A long chain of incremental syncs can in principle silently drop data (an upstream that doesn't surface a deletion, a cursor that skipped a page on a 5xx, a bug in our delta logic). One check is to empty the store, refetch from scratch, and **let dolt's diff tell you what was missing**.

Reset and sync are two operations, and no provider knows about the first: `datalib-pipeline reset <data_root> <source>/ingest` empties every table of the raw store and commits, so the rows (the run log included) stay in history; the loop replaces the step's row in `system/supervisor.sqlite` with one that has never succeeded; the next sync finds empty tables with no cursor and walks from the start, exactly as a new source does. The CAS edge table goes with the rest, so every attachment is fetched again, but its bytes hash to what the CAS already holds and no disk grows. Nothing resets the CAS itself ([`etl/README.md` §"Blob CAS and per-provider edge tables"](/datalib/backend/etl/README.md#blob-cas-and-per-provider-edge-tables) says how to reclaim its space). `datalib_etl::doltlite_raw::reset_store` is the whole of it.

### A 200 can be wrong, and nothing in the store says so

The quieter way to hold bad data is not a dropped row but a **degraded
read**: the upstream answers `200` with a well-formed record that is
missing something. A manual e2e bake caught one — ChatGPT's
`/backend-api/me` returned `first_name: null` on one fetch and the
account's real first name five minutes later, with every other field
byte-identical. Not a profile change; a bad read on their side. To the
pipeline the first response was a success: the row was written, the
commit recorded it, and no error, no `problems` row, no sidecar field
marks it as suspect, because there is nothing to detect it on. A
partial record is indistinguishable from a record that really looks
like that. It is not a one-off: another bake had claude.ai return a
conversation with `files[].size_bytes` null on one fetch and populated
on the fetches either side of it.

Incrementality then preserves the mistake. A [listed-minus-held
provider](#what-is-left-to-fetch-listed-minus-held) re-fetches a record
only when its listing stamp moves, and a degraded detail fetch does not move the
stamp, so the stale field sits until the upstream edits that record for
some other reason — possibly never. The `me` row was corrected on the next run
only because it is one of the few fetched unconditionally every time.

There is no signal to gate on, so the only check is to fetch again and
let the diff say what changed: **a reset and a resync, run now and
then rather than only when something looks wrong**. A field that
"changes" across a reset on a record the upstream did not touch is the
signature; the run-3 stability check in the manual e2e bake
([`testing.md`](testing.md) §"Manual e2e live-sync golden") is the same
test applied deliberately.

## Noticing when the *upstream* loses data

A versioned raw store answers a question a plain mirror cannot:
**what did the provider quietly change or delete since we last looked?**

A "download the latest state" mirror overwrites itself, so an upstream
deletion is indistinguishable from a row that was never there. Here
every sync is a commit, so a row that vanished upstream is a `removed`
in `dolt_diff` with its last value still on disk. That is close to the
point of the project: the reason to keep your own copy is that the
provider's copy is not under your control.

### What is on disk

The commits are the durable record: `dolt_diff` between any two refs
answers this for any window, for every provider.

There is also a precomputed per-run summary, and it is narrower than it
looks. Every download runs inside a problem collector
(`run_problems::collecting`), and the collector opens the run's
`sync_runs` row before the download starts
([`download_run.rs`](/datalib/backend/etl/src/download_run.rs)). Its
`config` is the step's params, which the step driver hands every
collector inside it (`download_run::scope`); a download may add its own
counts to the `summary` with `RunProblems::summarize_run`. The
collector closes the row once it has written the run's problems: it
counts `dolt_diff_<table>` by
`diff_type` for every table in the store, `problems` included, and
writes `{table: {added, modified, removed}}` to
`sync_runs.summary.deltas`, with the status the download's own result
decides. It comes last because the rest of a run's problems are
written only when the run ends.

The diff runs from the HEAD the run *started* at, which the collector
captures before the provider writes anything. That has to be the
anchor, and it is the one thing to preserve if you touch this code:
a provider that seals part-way through leaves those earlier batches
clean and gone from `dolt_status`. Measured from the store's last commit instead,
the summary reports only the final batch — silently, since a smaller
number looks like a smaller run. `deltas_span_a_mid_run_commit` in
`download_run.rs` is the guard.

**Every download writes its row**, so every run that succeeds makes a
commit, one that found nothing included. The store's version, the
`datalib_content` branch, moves only when content did, so a run that
found nothing wakes no consumer. The one collector that opens no row is
`run_problems::collecting_after_the_run`: `datalib_etl_web::remote_media`
fetches the files a download listed with it, after the download's row
has closed, so what that fetch writes is in no run's `deltas`.

One thing `removed` does *not* mean: it counts rows **our downloader
deleted**, not rows the provider stopped serving. Those coincide only
for a provider that deletes on absence.

### Local inputs: what a complete input licenses

A local source reads files on disk, and something missing from them was
either deleted or never in this input. The provider decides which, per
**unit of completeness** it names: the whole input for a snapshot (a
lightroom catalog, a Signal backup, an Apple Photos library), each part
of an export (a Takeout product, a LinkedIn CSV, a Facebook table, a
`.vcf` or `.ics` file), a whole folder of overlapping files after a
clean read of all of them (mbox, SMS backups), or nothing for a cache
that evicts (beeper, Claude Code and Codex sessions, Apple Messages).

Each run, a unit present and read cleanly is replaced: what it no
longer holds is deleted, in the transaction and the seal that rewrite
it. A unit absent from the input deletes nothing, because "not
exported" and "emptied" look alike. A unit present but unreadable, or
recognizably nothing (0 bytes, a corrupt header, a layout the reader
does not know), deletes nothing and is a `problems` row; only a
well-formed input that lists nothing empties its unit. The old rows
stay in history, so `dolt_diff` still says what went. The person is
never asked: there is no setting for it.

A Takeout feed read from one file (Maps reviews and saved places,
YouTube, Gemini) treats that file as its whole table: re-read, it
replaces the table and deletes what it no longer lists
(`file_checkpoint::ingest_snapshot`).

Every Takeout feed draws the line at what the request form lets a person
leave out. A product missing from the export entirely (no `Google Chat/`,
no `Voice/`, no `Maps/Photos and videos/`, or a single-file feed's file)
deletes nothing and keeps its cursor, because an export requested without
it looks the same as one whose product was emptied. Inside a product that
is there, what is missing was deleted. A single-file feed's product is
its file, not its folder: YouTube's `history/` can hold search history
without watch history when only one was ticked. What this cannot see is
a product split across the zips of a large Takeout and unpacked from
only some of them; a source pointed at the zips themselves reads every
part in the folder.

### What limits it

**Detection needs a re-enumeration.** What each source re-enumerates, and
therefore what it can see:

| source | re-enumeration | prunes |
| --- | --- | --- |
| `email` (JMAP) | `Email/changes` / `Mailbox/changes` tombstones | emails, mailboxes, and the label joins |
| `email` (Gmail) | `history.list` deletions; a whole-account walk whenever the account is not listed whole | emails, via the same cascade |
| `contacts` (CardDAV), `calendar` (CalDAV) | RFC 6578 sync-collection `404`/`410`; a whole listing on a first sync or after the server calls the token invalid, and every run for a windowed calendar; the home listing of address books or calendars, whole by nature | contacts or events a whole listing does not name, once it reaches its end: a listing the server cut short (a 507 it would not page past, or 50 pages) deletes nothing until a later run carries it to the end (`dav_unconfirmed`); an address book or calendar the home listing no longer names, with everything stored for it. A home listing that names nothing, not even the home itself (a 200 with an empty body), fails the run and deletes nothing (`dav::list_members`); `datalib_etl_web::dav` |
| `contacts` (Google) | `metadata.deleted` and `previousResourceNames` in a sync-token listing; a whole listing on a first sync or after the token expired; the label listing, whole every run | contacts a whole listing does not name, once it reaches its end, each with its photo; labels the label listing does not name; another account's contacts, when the login changes. A listing with an entry it could not identify deletes nothing it did not name |
| `contacts` (`.vcf` folder), `calendar` (`.ics` folder) | the folder's scan, and each re-read file | a gone file's address book or calendar; cards or events a re-read file dropped. Nothing is deleted when the walk reported an error. A file that is nothing deletes nothing and is a `listing:` problem: a `.vcf` with no card or cut off inside one, an `.ics` with no `VCALENDAR`, cut off before `END:VCALENDAR`, or whose events all lack a `UID`. Only a whole `VCALENDAR` with no events empties its calendar; a book is emptied by deleting its file |
| `google_takeout` Chat, Maps photos | the export's scan, and each re-read `messages.json` | a gone file's user, group, messages or photo; messages a re-read file dropped. A missing `Google Chat/` or photos folder deletes nothing, nor does a `messages.json` listing entries none of which has a `message_id`. Deletions land in the transaction that stamps the files |
| `google_takeout` Maps reviews and saved places, YouTube, Gemini | each re-read file, which is the feed's whole table | records the file no longer lists, and a Gemini activity's attachment edges. A missing file deletes nothing, and so does one in a layout the reader does not know (no list, or entries none of which it could read): that fails the feed as a `phase:` problem. A Gemini log really emptied upstream cannot prune: no empty layout has been seen to tell it from one the reader does not know |
| `email` (mbox), `sms_backup_restore`, `google_takeout` Voice | a read of every file: every run for mbox, and for the others whenever one was removed or rewritten | records no file holds any more, in the transaction that writes what was read. Nothing is deleted when the walk or any file's read failed (an mbox with no message, an SMS backup with no XML element or cut off before its root closes, a Voice thread with no message, a call with no time, a `Bills.html` with no table each count as a failed read), or when Takeout's `Voice/` is missing. After a clean read of the mbox folder, everything under an account other than the configured one is deleted |
| `slack` | the trailing `refresh_window_days` re-walk, and each `conversations.replies` thread | top-level messages inside the walked range, each with its thread's replies; replies on a re-fetched thread |
| `discord` | the trailing `refresh_window_days` re-read of each conversation that holds a message that new | messages inside the stretch read that it did not return, with their files' edges. A conversation that leaves its listing keeps what it holds |
| `google_chat` | each space's change feed (`spaceEvents`, 28 days back); where it cannot be read, a re-read of the space's messages from a week before where its changes were last read; each space's member listing | a message the feed names deleted, with its files' edges; messages inside a re-read stretch that it did not return, with theirs; members a whole listing does not name. A space that leaves its listing keeps what it holds |
| `github` / `gitlab` | every PR's / MR's whole child list, per fetch | deleted comments, reviews, discussions |
| `claude` (`api`) | `/chat_conversations`, one org at a time | that org's conversations |
| `chatgpt` | `/conversations`, when the walk reached `total` | conversations |
| `calendar` (Google) | `events.list` `cancelled` items; a whole listing on a first sync, after a `410`, and every run for a window; the account's calendar list | events a whole listing does not name. Nothing when that listing held an event with no `id`, which could be any stored one. A calendar the list no longer names, with its events; nothing when the list held a calendar with no `id`, and a list reply with no `items` fails the run |
| `media` | the scan; a file evicted to the cloud, over `max_bytes` or that will not open is present (`Scan::present_unread`) | path rows of files the scan did not find; then the items no path names, with their audio and visual rows. Nothing after a walk that reported errors |
| `file_inventory` | every run's walk | rows the walk did not write. An entry it found and could not read (a folder that will not list, a file that will not hash) keeps its rows and its subtree's |
| `pdf` | the scan; a file over `max_bytes` is present | path rows of files the scan did not find, then documents no path names. Nothing after a walk that reported errors |
| `markdown` | the scan; a file over `max_bytes` is present | the note of each path the scan did not find, and a moved note's old path once its new one is stored. Nothing after a walk that reported errors, or while a file that changed could not be read |
| `facebook` | each table's chunk files, read whole | rows a table no longer holds, only when every chunk file it was last read from is there and read, with the deleted records' media edges and edges to a `uri` a record of that table stopped naming. A missing chunk (a partial unpack), a file that will not parse, or a walk error deletes nothing in that table, edges included; a table none of whose files is present was left out |
| `claude` (`export`) | `users.json`, `conversations.json` and `projects/`, each read whole | rows a present file no longer lists. A missing `users.json` or `projects/` deletes nothing, nor does a file whose entries are there but none has a uuid (a `phase:<file>` problem) |
| `signal` | each snapshot read, when every frame decodes | recipients, chats, messages and attachment edges it no longer holds, in that snapshot's commit. A frame that would not decode, a snapshot that will not open, a missing snapshot folder or an unset passphrase deletes nothing |
| `linkedin` | each CSV, read whole | rows its table no longer lists. A CSV left out of the export, one that will not read, or one with no header row (0 bytes, or only the Notes preamble) deletes nothing; articles prune only after a clean walk |
| `lightroom`, `apple_photos`, `whatsapp` (msgstore) | the database file, dropped and refilled | structurally. A source with no table to mirror (0 bytes, no tables, filters matching none) drops nothing: a `phase:source` problem, or for lightroom a backup problem or a failed step |
| `apple_messages` | — | nothing: append-only, since `chat.db` evicts |
| `google_drive` | — | nothing: a backup, so a file that leaves the listing keeps its rows and captures |
| `yolink` | — | nothing; append-only telemetry |
| `linear` | — | nothing: an archived record is listed with its `archivedAt`, and one Linear deletes outright stays as last fetched |
| `todoist` | — | nothing: `/sync` sends a deleted record with `is_deleted: true`, which is stored as sent |
| `notion`, `beeper` | — | not wired (rework; poorly supported) |

**Prefer the full re-read.** A provider that syncs forward from a cursor
(an API `conversations.history` bounded by `oldest`) brings in what is
newer and never sees a deletion until something re-walks the range. One
that reads a whole export or file each time sees deletions on every
sync.

**The hard part is not the deletion, it is establishing the
enumeration was complete.** Every gate above exists because some
ordinary condition makes absence meaningless: a `since` cutoff or page
cap that stopped the walk early, a label filter narrowing it
server-side, an org whose listing `403`'d, a request that simply
failed. That last one is the sharpest — a failed list request yields an
empty list, which is byte-identical to "everything was deleted", so
`unwrap_or_default` on a listing is a correctness bug, not a
convenience.

**The gate is the whole safety story; nothing second-guesses how much a
prune deletes.** A prune is a commit, so the previous commit still has
the rows: `dolt_diff_<table>` names them and
`dolt_at_<table>('HEAD^1')` reads them back
([`doltlite.md`](doltlite.md)). Nothing is lost, so a veto on a large
prune would protect nothing — and it would leave the store holding rows
upstream no longer has, with nothing recording the divergence and a full
re-download as the only remedy.
`prune::record` WARNs on an unusually large prune — a signal to
investigate, not a veto.

**False positives track canonicalization.** An unchanged record that
serializes differently from itself manufactures a `modified` (see
[Efficiently incremental](#efficiently-incremental)); claude.ai
returning a project's `permissions` in a different order on different
fetches is the worked example.

`sync_runs` records no commit hashes, so to diff a past run find its
commits in `dolt_log`.

## Timestamps: one clock, no fabrication

A stamp we mint goes in an `<x>_at_utc` column in UTC, with one `tz_offset` column per table for the offset the clock was in. A stamp that belongs to the record stays as the source wrote it.

### Single source of truth: `datalib-time`
Mint every `now` and parse every inbound RFC 3339 string through the `datalib-time` crate (`datalib/backend/time/`). The instant inside is a jiff `Timestamp`, and arithmetic on instants, days and durations uses jiff's types (`Timestamp`, `civil::Date`, `SignedDuration`). The crate exposes:

- `IsoOffsetTimestamp::now_local()` — the wall clock with the **generating system's local-tz offset** (e.g. `2026-06-10T14:23:00-07:00`). An offset-bearing timestamp is strictly more information than the same instant in UTC: you can recover UTC from `-07:00`, but you can't recover the originating offset once it's been normalized away. `to_utc_and_offset()` splits a value into the stored pair, `split_stamp` does the same for one that arrived as a string, and `bulk_upsert_bookkeeping` does it for the sidecar.
- **Every stamp a download writes is the run's now**, not `now_local()`: `RunCtx::run_now()` reads `DATALIB_DAG_NOW`, which the runner sets for every invocation of a step, the processor puts it in its `FetchOptions`, and `run_problems::collecting` hands it to the run's `RunProblems`, whose `now()` every write below takes as its `now` argument (`bulk_upsert_in_tx`, `record_object_*`, `owed::hold`, `record_file`, `flush_cas_edges`). One run's stamps are then one instant, and a library synced with a pinned now (the TNG one) has the same stamps every build. The wall clock stays where an order inside one run matters (Signal's `ingested_backups`), in a migration rung, in `_datalib_meta`, and in the event tape.
- `parse_strict(s)` — accepts only strings that already carry an explicit offset. Most parse callsites should use this.
- `parse_with_assumed_utc(s)` — **the single function in the whole repo** where "the upstream string lacked an offset, assume UTC" is allowed. Reach for it only after auditing an upstream feed and confirming naive-means-UTC. Any other fallback (local time, midnight, run start, epoch) is fabrication.
- `IsoOffsetTimestamp::bump_micros(n)` — the canonical sub-item synthesized-stamp recipe.
- `IsoOffsetTimestamp::known_offset_secs()` — the clock the stamp was written on, `None` for one in `Z` or `-00:00` and for one made from Unix millis. The type holds instants up to 9999-12-30T22:00Z (jiff's range, which it is built on): a stamp past that does not parse, and `checked_add` past it gives `None`.
- `parse_day(s)` — a `YYYY-MM-DD` day read, the one place that is done. A day is written by jiff's own `Date` display (`d.to_string()`), which spells it the same way.

## Commit lifecycle
**Providers do not call `dolt_commit` or `commit_run` themselves.** `RawStoreSession` ([`raw_store.rs`](/datalib/backend/etl/src/raw_store.rs)) commits for them: a `checkpoint <name>: entities` seal on the `Checkpointer`'s cadence, and `finish` at the end (`download <name>: <stats>`). The blob CAS is plain SQLite and has no seal: each `put_many` commits itself before the edge rows naming its bytes are written. A run that touches N upstream pages / windows / items produces one `download` entry in `dolt_log()`, plus its checkpoints, not N. A `finish` whose commit fails fails the step: the next `open` discards what was never committed, so "logged and returned Ok" would have been work done for nothing.

Two consequences:

- The commits since the previous `download` entry are exactly what this sync run pulled.
- Provider authors don't have to think about commit boundaries. If you find yourself reaching for `commit_run` inside a provider, you almost certainly want UPSERT instead.

The other commits a raw store carries are the store's own: `open`'s schema commit (`schema: apply DDL …`), a migration rung's (`migrate v<n>: …`) and a reset's. Nothing ever commits what a crashed or interrupted writer left behind; the next `open` discards it.

## One writer per row

**Each write to a raw entity row is complete as of that write.** The writer assembles everything it knows about the row (`payload` plus all writer-supplied identity columns) and emits it in one UPSERT. There are no partial writes that leave NULL columns the writer chose not to populate, and no multi-pass enrichment where writer A fills some columns and writer B the rest.

- **One `ON CONFLICT(id) DO UPDATE` shape, everywhere.** Every column but `id` is updated with `excluded.<col>`, never `COALESCE(excluded.<col>, <table>.<col>)`, which only exists to protect a known value from an incomplete write. Per-column policies would make the UPSERT differ per table and "which writer last touched this row?" ambiguous.
- **One writer per table, normally.** If two producers can write the same id, the semantics are **last writer wins, not merged**. Two that meet on purpose (email's Gmail API and a Takeout of the same account) are one step that decides which writes what.

## Bulk-upsert as the standard write path

**Every provider's download uses the shared chunked multi-row helpers for the entity-table UPSERT, its `<t>_bookkeeping` upsert and the CAS write**, one entity transaction and one CAS transaction per batch. Per-row UPSERTs are an anti-pattern outside ad-hoc maintenance code: 25k emails dropped from many minutes to about 75 seconds when the mbox reader moved to batches of 2,000.

The generic write is `bulk::bulk_upsert_in_tx(tx, rows, now)`, for any row the table derives made. The variant for a source that reads its whole input every run (`bulk_upsert_first_seen_in_tx`), and why a transaction is the unit of cost, are in [`etl/README.md`](/datalib/backend/etl/README.md#writes-one-upsert-shape-everywhere).

## What is left to fetch: listed minus held

A network source stores three facts and works out the rest each run.
Nothing is marked done, and no position in a walk is stored.

- **Listed.** What upstream named, each at a version: an update time,
  an etag, a newest-reply stamp, or no version for a record that only
  has to exist. A listing can be a table the provider keeps, the rows
  of an enumeration it re-reads every run (chatgpt, claude), or results
  that are themselves the content (Notion's search, Google Calendar's
  events, Google's contacts). A kept listing is named
  `listed_<things>` (email's `listed_messages`, the forges'
  `listed_change_requests`, Notion's `listed_pages`, DAV's
  `listed_dav_resources`) and made by `datalib_etl_web::listing_ddl!`:
  `id`, then `version`, upstream's own text for the version whatever
  upstream calls it, then any column a fetch needs to find the record.
- **Held.** The version each record's content satisfies, in
  `held_version` on that table's `_bookkeeping` sidecar, written in the
  transaction that writes the content. A failed attempt leaves a
  sidecar row too, and never reads as held. A record whose parts can
  fail on their own gets a table per part (Slack's `threads`), so
  rewriting one part never clears another's failure. A part that is a
  listing read whole is `<things>_listings`, one row per scope keyed
  `id` (Notion's `page_comments_listings`, claude's
  `project_docs_listings`, email's `messages_listings`, which has no
  sidecar since a scope's listing is not held at a version).
- **Looked at.** For a range that does not divide into listable items
  (a channel's history, a search over `updated_at`, a device's
  readings, an activity list by date), the spans already walked, in
  `coverage`, written in the transaction that stores what the walk
  found, an empty stretch included
  ([`coverage.rs`](/datalib/backend/etl/web/src/coverage.rs)).

What is **owed** is the listing minus what is held, plus the gaps in the
range wanted. [`owed.rs`](/datalib/backend/etl/web/src/owed.rs) asks the
store for it and fetches it: in batches, as many requests at once as
the provider allows (and never more than the source's
`download_params.maximum_requests_at_once`, 8 unless set, which every
request through `latchkey_curl` waits on), a flush per transaction by
count or by bytes, a
stop that writes what was answered, and one outcome per record (got;
got but partly or wholly unusable, held with a warning for each loss; gone; failed, owed with
an error; skipped by our rule, owed with a warning). A provider says
how it lists, how it fetches a batch and how it stores one; how a stop,
a failure, a skip or a give-up is handled is in `owed.rs`, once. A
provider whose next request depends on the last answer (Slack's
newest-first walk) makes its own requests and writes each answer
through `owed::write_answer`, which writes it as `drain` would. Both
have an `_into` form that writes into the caller's `raw_store::Batch`,
one transaction between two seals, instead of a transaction per flush.

The one position kept is upstream's own **delta token** (JMAP `state`,
Gmail `historyId`, RFC 6578 `sync-token`, Google's `syncToken`,
Todoist's `sync_token`),
written in the transaction that stores the page it covers, and a
**sweep marker** (`datalib_etl::sweep`) that only schedules when to list again (Slack's
user list, claude's orgs and project docs).

| Source | Listed | Held at | Range in `coverage` |
|---|---|---|---|
| slack | channels, threads (by `latest_reply`), file edges, the authors of stored messages | `messages`, `threads`, `slack_attachments`, `users` sidecars | each channel's history; each conversation's searched reply time |
| discord | channels, threads and direct messages, each with its newest message; file edges | `discord_attachments` sidecar | each conversation's message ids; each channel's thread listing, by newest message |
| google_chat | spaces, each with its `lastActiveTime`; file edges | `google_chat_attachments` sidecar | each space's message times; each space's change feed, by time |
| github, gitlab | `listed_change_requests`, from each scope's search | the PR / MR sidecar, at `updated_at` | each scope's `updated_at` |
| email (JMAP, Gmail) | `listed_messages`, from the delta or an enumeration; under a label filter, also the rest of each kept thread, from `thread_members` | `emails` sidecar, then the `.eml` edge | — |
| notion | search results are the `pages` rows; in roots mode, `listed_pages` (written by the walk down from the roots on a first sync, by the search after), and the pages `tree` puts under a root | `pages` (roots mode), `page_markdown`, `page_comments_listings`, attachment edges | the page's `last_edited_time`, as the search or the walk lists it |
| linear | each walked connection's pages are the rows | the sidecar of each of the five tables walked page by page, at `updatedAt` | each connection's `updatedAt`, per selection |
| todoist | `/sync` sends only what changed since its token, which is kept in `sync_state`; completed tasks, each page | `completed_items` sidecar, at `updated_at` | completion time, from `since`, else the account's `joined_at` |
| garmin | days, activities, files | each table's sidecar | activity dates |
| baby_connect | the home page's children and each day's answer are the content | — | the days read whole, less the last two, which every run reads again |
| contacts, calendar (DAV) | `listed_dav_resources`, at each href's etag | `listed_dav_resources` sidecar | — |
| calendar (Google) | the events page is the content | — | — |
| contacts (Google) | the connections page is the content; each contact's photo link | `google_photos` sidecar, at its link | — |
| calendar (Calendly) | the scheduled-events listing, at each event's `listing_hash` | `calendly_invitees` sidecar | — |
| google_drive | the file listing, at each file's Drive `version`; each stored revision's export links. The folder and shared-drive listings, and each listed file's `parents`, are the content (`folders`, `drives`, `file_parents`) | `files` sidecar, written with the whole capture; `revision_exports` sidecar, at no version | — |
| chatgpt, claude | the conversation enumeration, at `update_time` / `updated_at` | `conversations` sidecar, its attachment edges, claude's `projects` and `project_docs_listings` | — |
| yolink | — | — | each device's readings |

Local sources (files on disk) are read whole each run in one seal and
need none of this.

**A span's top may not be a time.** On slack, linear and notion it is the
newest stamp the walk saw, deliberately, so that what appears late below
"now" is still asked for; it says nothing about when the walk was. On the
forges, todoist and yolink it is the run's own now, and on garmin the
run's last day. What a reader wants to know, "as of when is there nothing
newer", is the start of the newest `sync_runs` row that says `ok`. Slack's
conversations can fall behind one another, so each also has its row in
`coverage_checked`, written when a walk reaches the open top or
`client.counts` shows nothing newer
([`building_on_datalib.md`](../user/building_on_datalib.md) § "How fresh
is the mirror?"). It is its own narrow table because it moves every run: in
`sync_scope_state` each move would also land in the run's `summary`.

### A claim of completeness is written only by a walk that completed

Two things a download writes are not data but **claims about how far
it got**: a state token ("everything up to here is mirrored") and the
authority a prune needs ("this enumeration was complete, so absence
means deletion"). Each is read by the *next*
run as permission to skip work. A claim written by a walk that did
not finish is therefore a silent data loss: the next run believes it,
does less, and nothing anywhere reports the gap. `sync_runs.status = 'ok'`
and `coverage_checked` are claims of the same kind, made to whoever reads
the store rather than to the next run.

The trap is that a walk ends early far more often than it fails.
Every one of these is an `Ok` return with the marker's write still
ahead of it, or already behind it:

- an error on one unit that the loop tolerated and moved past;
- a budget (`message_budget`, `limit`, a page cap) reached;
- a `since` cutoff or a label filter that stopped the walk server-side;
- a listing request that failed and yielded an empty list;
- **a stop** — Ctrl-C, or the UI's cancel — which ends the run at the
  next unit boundary by design ([`step_protocol.md` § Signals](step_protocol.md)).

So the rule has two halves:

1. **Gate the write on one predicate computed at the end, from what
   actually happened** — not on reaching the end of the function, not
   on `result.is_ok()`. Better still, have nothing to gate: email
   advances its token with the listing, in the transaction that stores
   what the listing named, and what is not yet fetched is owed
   (`email/src/ingest/listed.rs`).
2. **Take the token early, store it late.** A live state token is
   often only available on the first response of a walk; hold it in a
   local and write it when the walk completes. Writing it where it was
   obtained turns "I have the token" into "I have everything the token
   covers", which is the claim.

**The test that catches it** is the same for every marker: end the run
early on purpose — the stop flag, raised from the progress sink after
the first unit, is the deterministic way — and assert the marker was
*not* written. A test that only checks the happy path checks the
write, not the gate. Every source on listed minus held is tested the
other way round as well: cut the run off at every request, from an
empty store and from one an earlier run wrote against a moved
upstream, and require that running it again ends where an
uninterrupted run does
([`interrupt.rs`](/datalib/backend/etl/web/src/interrupt.rs); each
provider's `tests/*/interrupt.rs`). Nothing mechanical catches a claim
written too early, which is why the rule is written here.

### When a config change widens what is wanted

A cursor answers "where do I start?" from stored data alone, so it
stops consulting the config that set it, and *widening* that config is
a silent no-op. Listed minus held cannot have that bug: the config is
read every run to say what is wanted, and what is wanted but not held
or not covered is owed. An earlier `since` is a gap below the spans
held; a new label or mailbox is a listing that names more; a raised
size cap makes a held record with no bytes owed. A narrowed config
leaves an on-disk superset, and nothing deletes it.

| Provider | Widening a knob |
|---|---|
| slack | An earlier `since` is a gap below the spans held; `media` turned on makes every stored file edge without bytes owed |
| discord | An earlier `since` is a gap below the spans held; a server or channel newly named has no spans; `media` turned on makes every stored file edge without bytes owed |
| google_chat | An earlier `since` is a gap below the spans held; a space newly named has no spans; `media` turned on makes every stored file edge without bytes owed |
| github, gitlab | A wider `refresh_window_days` is a gap below each scope's `coverage` |
| email (JMAP, Gmail) | An admitted mailbox or label with no `messages_listings` row is enumerated until an enumeration of it finishes, and so, on Gmail, is one whose last walk began after the `since` now set; a raised `blob_size_limit_bytes` makes a held message with no `.eml` owed; `whole_threads` turned on lists the rest of every kept thread |
| garmin | An earlier `since` leaves days with no row and dates with no `coverage`, and the next run fetches exactly those |
| notion | A wider `refresh_window_days` lowers where the search stops |
| yolink | An earlier `devices[].start` is a gap below the spans the device holds |
| contacts, calendar | A newly selected collection has no token and is listed whole; Calendly's meetings are listed whole every run, so an earlier `since` is read on the next |
| chatgpt, claude | The enumeration is re-read every run, so a moved `since` admits what it now covers |
| google_drive | A new kind, a wider `file_ids` or `owned_only` turned off is a listing that names more, and what it names that is not held is owed. A new `revision_exports` format makes every stored revision's export in it owed. A new `exports` format does not reach the versions already captured: that export is only of the current version |

No source records the config it ran under: a local source reads its
whole input every run under the config it has now (email's mbox
folder, a lightroom catalog or its newest backup), so a widened filter
needs nothing remembered.

## Auth and credentials

A provider's request goes out as `latchkey curl`, and the provider never sees the token; latchkey picks a service by the request's URL and an account within it ([`latchkey.md`](latchkey.md)). A URL that carries its own authority, such as YoLink's signed CSV links, goes out as a plain request ([`etl/web/README.md`](/datalib/backend/etl/web/README.md#a-plain-request)). A provider with a new auth shape should extend latchkey upstream before adding a third way.

## Error handling

Two goals: the process makes progress within a certain amount of time or it stops, and a run whose last requests have all failed stops.

- **Per-item failures are tolerated.** A transient failure on one window / page / blob — 5xx, network blip, timeout, parse error, transient permission denied, rate-limit response — should not kill the run. Log a `warn!`, increment an error counter, **leave durable evidence in the row** (next bullet), advance the cursor, keep going. The run's `FetchSummary` reports the count.
- **A failure about a record is a `problems` row, not only a `warn!`.** Record a per-record fetch failure through `record_object_error` / `record_object_attempt` in [`doltlite_raw.rs`](/datalib/backend/etl/src/doltlite_raw.rs): besides the sidecar's `last_error`, it writes the entity's `problems` row (`Reason::FetchFailed`), in the transaction that writes the record. Where the rows live and how they clear: [`etl/README.md` §"Problems stay in the step that found them"](/datalib/backend/etl/README.md#problems-stay-in-the-step-that-found-them).
- **Everything else a run could not do goes into its collector.** A download's `fetch` runs inside [`run_problems::collecting`](/datalib/backend/etl/src/run_problems.rs), which hands it one `RunProblems` and writes it when `fetch` returns, whichever way it returns. Nothing else writes these rows, so there is no report call to forget, to make twice, or to make after a stop. A listing, a phase, or one container's walk (a channel, a mailbox) that fails while the rest can still be fetched is `.listing(..)` / `.phase(..)`, and the run goes on; `.run_phase(name, fut)` runs one phase so that its error or panic costs only that phase. A local file's parse goes through `run_problems::catching_panics(|| ..)`, so a parser that panics on one malformed file fails that file, through its usual error arm, and not the step; the file is tried again next run. A configured entry upstream does not have (a label, a channel, a conversation id) is `.config(..)`. A record that failed before there was a row to pin it to is `.record_failed(..)`. When the failed part is one record's (a thread, a file), record it on that record (above) instead.
- **A web source that could not read a listing or a phase is not done, whatever its provider does about it.** `collecting` tells the step every `.listing(..)` and `.phase(..)` row of a run that returned `Ok`, and the step driver ends a source that reaches a service `incomplete` once the store is committed, naming them. There is nothing for a provider to remember to call. A listing that *was* answered and still is not the whole (the service cuts it off however it is asked, or the config limits it) is `.listing_cut_off(..)`, a warning, and the step succeeds: asking again gets the same. So are a refusal (`RunProblem::forbidden`) and a call not made (`not_asked`). A source that reads local files keeps its error rows and succeeds, since a file that will not parse fails the same way until someone changes it.
- **A row clears only when the same thing was tried again and worked, so every report says what the run covered.** Adding a row needs no coverage; clearing one does, and the collector clears exactly what the run vouches for:

  | Kind | Key | Cleared when |
  |---|---|---|
  | listing, phase | `listing:<name>`, `phase:<name>` | `fetch` returned `Ok`, was not stopped, and did not call `.cut_short()` (or `.gave_up(…)`, which cuts short): then this run's set replaces the last run's. A run that was cut short or returned `Err` adds its rows and clears none. A failure reported after a stop is dropped, since every request after a stop fails at once. |
  | config | `config:<setting>:<value>` | the run called `.config(set)`, an empty set included, and was not stopped. Call it once every entry has been looked up, and not at all in a run that could not look. |
  | record | `<table>:<id>` | the run said which records of the table it tried: `.records_tried_all(table)` (ignored after a stop), or `.records_tried_all_but(table, untried)` for a run that knows what it did not reach: paths under a folder it could not list (`file_changes_scan::Scan::unseen`), ids a budget left for next time. With neither, failures are added and nothing clears. |
  | skipped | `skipped:<part>:<hash>` | the part (a feed, a file) called `.skipped(part, set)`: it read its input this run. A part that read nothing says nothing. |
  | silent | `silent:<name>` | the run called `.silent(set)`. |

  Two reports on one key are one row. Anything the cursor moves past still needs a retry: read the failed ids back (`doltlite_raw::failed_ids`, the sidecar's `last_error`) and ask for them next run, or hold the cursor. What a stamped file held that could not be used (a record that would not parse, one with no key) goes on the file's stamp through `file_checkpoint::record_file_with_problem`: the file is not read again until it changes, so its row stands until the next stamp of it or `delete_file_stamp`. A pruned record takes its row with it (`prune.rs`).
- **What a run leaves out on purpose is a row too**, so a person can tell it is absent. A warning per record where there are few (a file over `max_bytes`); where a single folder could hold thousands, one row with the count and one example, through `.skipped(part, set)` with a set of one or none (the PDFs with no text, media's cloud placeholders). Name the example by a stable order, or an unchanged tree rewrites the row and commits.
- **A checkpoint carries the problems found so far.** A download that seals as it goes uses `run_problems::collecting_sealed` with its `Sealer`: each seal first writes the collector as it stands, then publishes the store's `problems` metric, so a checkpoint says what could not be fetched for the rows it publishes. Only the clearing of listing and phase rows waits for the end of the run, because only then is it known that every one of them ran.
- **Part of a walk that failed deletes nothing.** A walk or listing with errors cannot tell "gone" from "not seen": hold back the prune for what it could not read, and say so (`file_changes_scan::Scan::deletions_held_back`). How a local scan reports a file it could not open or would not read: [`files/README.md`](/datalib/backend/etl/files/README.md) §"Answering "did it change?" for a file-backed source".
- **A store that will not take a write fails the step.** Swallowing it (`warn!`, `.ok()`, `unwrap_or_default()`) commits a run that says it wrote what it did not.
- **Fail the step only when the run can do nothing useful.** A workspace-wide 401 / 403 from the auth provider before anything was fetched, or a listing with nothing stored from an earlier run to fall back on, should return `Err` from `fetch(...)`, which fails the step. The final commit does not happen ([`RawStoreSession::run`](/datalib/backend/etl/src/raw_store.rs) closes the store uncommitted): what the run sealed at its last checkpoint, a point it called consistent, stands, and the rest is discarded at the next `open`. Sealing at the error instead would make durable a state nothing vouched for, such as a conversation stamped current before its attachments were stored, which the next run would skip.
- **A give-up keeps what the run fetched.** When the shared retry loop gives up, a rate limit holds, or N back-to-back per-item failures trip a budget, stop asking, record one `phase:` row, call `.gave_up(said)`, hold the cursor, and return `Ok`, so the commit at the end of the run keeps what landed and the next run resumes. `owed::drain` does all of this when it gives up. `.gave_up` cuts the run short and tells the step, which ends `incomplete` once the store is committed, and its dependents still read what it got. A run that covers less on purpose (one page, one conversation) calls only `.cut_short()`, and succeeds. Returning `Err` instead discards everything since the last seal — for a provider that never seals mid-run, the whole run. A test's helper must commit only when `fetch` returns `Ok`, as the processor does, or it cannot see the loss.

The yolink provider's `CONSECUTIVE_FAILURE_BUDGET = 30` is a template for a failure budget.

The shared HTTP layer enforces some of these rules, but not all can be generically enforced (Slack's HTTP-200 `error:"ratelimited"` body; GitHub's `403 + x-ratelimit-remaining:0`).

### What the shared HTTP layer does about it

`latchkey_curl` retries a rate limit, a 502 to 504 and a request that got no answer, honoring `Retry-After`, until the source's give-up bounds (`download_params`) are spent. It sends a request that met an unexpected failure (a 500, an unassigned 5xx, a 2xx that should be JSON and is not) up to two more times. Anything else it hands back as it came. The rules, and how a provider says that one request may fail by itself, are in [`etl/web/README.md`](/datalib/backend/etl/web/README.md#retries-and-giving-up). What only the body says is the provider's to read: Slack's HTTP-200 `error:"ratelimited"`, GitHub's `403` with `x-ratelimit-remaining: 0`.

## Transient vs non-transient
The retry mechanism is for *transient* failures. Some signals deserve a different mark:

- **Confirmed-deletion (404 on a known-existed thing).** The upstream is telling us "this is gone," and a retry will only ever return 404 again. No row carries a mark for it: a provider either deletes the row, keeping the fact only in history, or keeps retrying. Whether a record a complete listing no longer names is kept is the person's choice where a source offers it ([`deleted_upstream.md`](deleted_upstream.md)).
- **Workspace-wide auth failures.** Per [Error handling](#error-handling) above, these are fatal and bail the run; per-row retry doesn't apply.
- **An optional call this credential may never make.** A refusal that says what the token is (Slack's `unknown_method` or `missing_scope`, a latchkey permission's `Upstream::NotPermitted`) comes back the same every run until someone changes the token. A warning every sync about it reads as something broken, so remember the refusal (a sweep marker), skip the call for a while, and report it as `RunProblem::not_asked`: one `info` row, which is in no count. Slack's `client.counts` and `saved.list` are the worked example ([`slack/INGEST.md`](/datalib/backend/etl/providers/slack/INGEST.md#a-call-this-token-may-not-make)).
