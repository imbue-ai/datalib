# Data architecture: ingestion

# Introduction and Context
We have an incremental, resumable, layered ETL-shaped architecture that downloads raw data from many upstream sources and stores it as **JSON API responses preserved** in versioned doltlite tables, with attachment **BLOBs in a content-addressable store** (CAS, a plain SQLite sibling database per source), then applies transformations (rendering, indexing) and presents the rendered data in a UI. The raw stores and each source's render store are doltlite. The CAS is plain SQLite, because a content-addressed table is its own history, and so is the grid and search index, which is rebuilt from the render stores and keeps no history ([`app_stores.md`](app_stores.md) maps every store).

Parts of this are not novel — the data pipeline aspect shares shape with Flume / Apache Beam / Dask / Prefect / Airflow ETL pipelines. What we optimize for that those tools don't:

- Single user, single laptop
    - No cluster, no scheduler service, no DAG server
- Easy to install, configure, run, and monitor
    - One config file, one binary that runs the pipeline (`datalib-pipeline`), one local data directory
- User can "own" their data
    - It exists in files they can see and inspect themselves in non-proprietary formats.

This document describes the principles for the **ingestion (download) side**: how raw data lands on disk, what shape it has at rest, and the operational properties (monitorable, stoppable, resumable, incrementally cheap, verifiable) the download stage aims for. A new provider, table, or transformation should be judged against it, and divergences should be either justified or fixed.

## Related documents
The **parse and render stage** — deserializing a stored payload, projecting it to `DatalibNode` + markdown, its data-quality rules, its incrementality, and the `DatalibNode.created_at` policy — is [`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md). The tables render writes into are covered by [`datalib_nodes.md`](datalib_nodes.md) and [`edges.md`](edges.md). The practitioner's companion — testing, adding a provider, schema evolution, open questions — is [`data_architecture_ingestion_practices.md`](/docs/dev/data_architecture_ingestion_practices.md). The shared code and its rules — keys, sidecars, the doltlite pool rules, schema changes — are in [`etl/README.md`](/datalib/backend/etl/README.md).

# General pipeline structure

The pipeline has three stages, each running as a **subprocess step under the `datalib-pipeline` DAG runner** ([`datalib/backend/dag`](/datalib/backend/dag)) — one process per step, each step an invocation of the `datalib-step` binary ([`datalib/backend/datalib_step`](/datalib/backend/datalib_step)); see [`datalib/backend/dag/README.md`](/datalib/backend/dag/README.md) for the runner's rules and [`step_protocol.md`](step_protocol.md) for the step contract:

1. **Download** — pull from upstream, UPSERT into `<data_root>/<group>/ingest/entities.doltlite_db` (entities) and `<data_root>/<group>/ingest/blobs.sqlite` (a single `cas_objects` table keyed by blake3 hash).
2. **Render** — derive that source's render store (`<group>/render_markdown/indexed_markdown.doltlite_db`), every document's markdown and rows, from the raw store, deterministically.
3. **Index** — `unified_grid_and_search_index` reads every source's render store into the one `datalib_nodes` table the UI's grid reads, and into the keyword search; a source's `embed` step then fills the vectors for search by meaning.

Each provider (data source) is **three** crates at [`datalib/backend/etl/providers/`](/datalib/backend/etl/providers): `datalib_etl_<name>_config` is the config schema (serde structs, nothing else), `datalib_etl_<name>` downloads, and `datalib_etl_<name>_render` renders. The download crate owns its bins, its integration tests, and the sample fixtures the tests run against — keeping sample data next to the code under test serves as documentation of "what this provider's wire format looks like." The split is what keeps the render schema off the download side; see AGENTS.md §"Ingest and render are separate crates".

## Layering of concerns: download is downstream-agnostic
The per-stage modules within a provider crate form a strict layer with a single allowed dependency direction:

```
upstream → download → render → unified_grid_and_search_index
```

- **`download`** owns the bytes-at-rest. It fetches from upstream and persists into `<data_root>/<group>/ingest/entities.doltlite_db`, and nothing else. It must NOT depend on `render`, `datalib_schema::datalib_nodes::DatalibNode`, the render store, or the search index. The per-provider `schema_raw.rs` rustdoc deliberately avoids describing how render consumes the tables.
- **`render`** depends on `download` (it reads the raw store and projects to the normalized POD + `DatalibNode` shape). `ingest::schema_raw` is part of the contract render consumes. **Render reads only the raw store, never the original source.** Its sole input is `<data_root>/<group>/ingest/` (`RenderCommon::raw_path`); it must never reach back into upstream (the API) or into a file-backed method's `path` (the `.mbox`, the Takeout export, …). Render shows us **what we have captured and internalized**, not what is currently live at the source.
- **`unified_grid_and_search_index`** is provider-agnostic; it lives at [`render/src/grid_index.rs`](/datalib/backend/etl/render/src/grid_index.rs) (`build_grid_index`) and depends on no provider's download or render. Its input contract is the per-source render store, so a new provider needs no index-side change.

Why the discipline matters: download is its own deliverable — a user can run it, stop, inspect the raw store, and have something useful (a backup, or mirror, at the very least) even if render has bugs or hasn't been written yet. Render can then be re-implemented or extended without touching download, and disabling a render path for one provider doesn't disturb that provider's download.

Why render's read-only-from-the-raw-store rule matters: the raw store is the boundary between "the outside world" and "our copy." Once download has captured the bytes, everything downstream is reproducible offline and stable — re-rendering yields the same result whether or not the upstream still exists, has changed, or is reachable. The original export can be deleted, the API token can expire, the phone backup can be wiped: render still produces exactly what we hold. The store's location is fixed by the ingest step's id (`<group>/ingest`), and a symlink there is how it moves to a bigger disk; the renderer reads the directory its input names and nothing else, so it follows without caring.

# Schemas first, but also simple
> *"Show me your flowchart and conceal your tables, and I shall continue to be mystified. Show me your tables, and I won't usually need your flowchart; it'll be obvious."* -- Fred Brooks, The Mythical Man Month (1975)

The single most load-bearing principle of this whole document is that **the schema is the design**. When we add a new data source, or sketch a new feature, the **first** artifact is the table — its columns, its primary key, its uniqueness constraints, its foreign-key relationships, and inline comments explaining what each row and column *means* and why it is there.

Concretely, when starting any non-trivial piece of work in this codebase:

1. **Write the DDL first**
2. **Document each table *in the same file as the DDL***. Per-provider `schema_raw.rs` files (`etl/providers/<p>/src/ingest/schema_raw.rs`) are the canonical home for both the `CREATE TABLE` text and the prose commentary on it. Tables without their prose are half-finished.

## Download schemas must be simple: mostly PK + payload as JSONB
We don't want our DB schema tightly coupled to upstream schemas, so we don't try to translate upstream data into a complete set of SQL columns.

Rule: download schemas should often be extremely simple — often just a stable primary key and a JSONB payload column.

The download portion of our system captures raw data from sources in its native format with as little translation as possible: typically JSON payloads as they arrived off the wire, with enough indexing that related payloads can be updated and grouped together.

A few cases justify more schema:

- When the JSON payload is missing contextual data the requester knew (account_id, say), it can be stored alongside the payload as extra columns in the table.
- If the payload returned by the data source includes fields that always change regardless of the object's state, like a fetch time, then we move those fields into the bookkeeping sidecar so that they don't churn the main payload table ([`etl/README.md` §"Volatile fields"](/datalib/backend/etl/README.md)).
- For attachments (which are stored separately in a BLOB CAS), we need to know which attachments belong with which payloads. A dedicated edge table links payloads and BLOBs many-to-many.

### Consider keying a child table by its parent first

Doltlite stores a table's rows in primary-key order. A table keyed by an upstream id that is random, like a uuid, scatters the children of one parent (the records of one transcript, the messages of one conversation) all over the file, so reading one parent's children is one random page read per child. When a table is mostly read by parent — a render that draws a document from all of one parent's rows is the usual case — key it `(parent_id, id)` instead, and keep the id unique with an index, so writes still land by id. `#[wire_payload_row(table = "…", cluster_by = "parent_id")]` declares exactly that ([`macros/README.md`](/datalib/backend/etl/macros/README.md#wirepayloadrow)).

Claude Code's `records` and Claude's `cowork_events` are keyed this way, and loading a page's records is about 13 times faster with that key than with the id alone on a real store. Decide it when the table is new: changing the key of a table that already holds data is a rung on the store's migration ladder that rewrites the whole table, and because the old rows stay in the store's history, the file grows by about one copy of the table until someone folds that history away (4.55 GB to 6.8 GB for that `records`).

## Object identity: Ship of Theseus on UUIDs
We lean **heavily** on upstream-provided UUIDs to establish permanent object identity.

- Every raw-store entity table keys by the upstream provider's identifier — no surrogate `AUTOINCREMENT`. That's what makes `dolt diff` stable across re-fetches, what makes `ON CONFLICT(id) DO UPDATE` work, and what makes cross-table references (e.g. `messages.conversation_id`) mean something ([`etl/README.md` §"Raw stores: the primary key is the upstream id"](/datalib/backend/etl/README.md)).
- When an upstream doesn't expose a stable UUID, we **synthesize one via UUIDv5** from a per-provider namespace and the most stable available fields, in a recipe function in the data source's `schema_raw.rs`. Such a key is the raw store's own; the rendered id is minted from it by `datalib_id`, and it becomes that row's `upstream_id`.
- We do **not** use row autoincrement or hashes-of-content as identity for objects. Both break the Ship-of-Theseus property: autoincrement isn't deterministic across re-ingest; content hashes change every time the content does.
- **Sanctioned divergence: a content-hash id when the export carries no stable field at all.** Facebook's export gives most records — posts, comments, the profile — no `fbid` or any other id, so `facebook` mints `uuidv5(table, canonical JSON)` for those. The cost is named and accepted: an edit to such a record is a delete plus an add in `dolt_diff`, never a modification. Reach for this only after confirming there is no stable field; a synthesized UUIDv5 over stable fields is always preferred.
- **A raw key is a function of the download, never of the config.** Nothing under `<group>/ingest/` may embed the source's group id, its display name, or anything else from `config.toml` that says *which configured source* fetched the row: two roots that download the same account under different group ids must produce byte-identical raw stores. The raw store is the backup; the config is how we asked for it. What a raw key may embed is what the upstream gave — its own ids (a Matrix event id, a profile URL), a join of them (`{team}#{channel}#{ts}`), the bytes' hash — and nothing in a raw store mints an entity id; the render mints one from the raw key. The one place a configured source belongs in an id is the *rendered* side, where it is a component of every id precisely so two sources can never overlap — [`entity_ids.md`](entity_ids.md) § "The rule". (yolink's `yolink_devices.id` is the device's config *name*, because the ids YoLink issues are secrets; that is config in a raw key, though not the source's identity, and its config doc says renaming re-keys history.)
- The **projection** side of identity — `DatalibNode.uuid`, the `upstream_*` backpointers, `source_url`, and the per-provider cross-references the UI links sideways through — is in [`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md#identity-and-backpointers-are-first-class-in-the-projection).

### `schema_raw.rs`: Per-provider schema layout
Within each provider crate the bytes-at-rest schema is its own file, deliberately declarations-only: **`providers/<name>/src/ingest/schema_raw.rs`** holds the raw-store schema — the row structs and their table derives ([`etl/macros/README.md`](/datalib/backend/etl/macros/README.md)) or DDL constants, one per table / index / bookkeeping sidecar; any migration ladder; any synthesized-PK recipe functions; and a small `full_ddl()` composer that splices in `dr::bookkeeping_ddl_for(table)` for each entity. **No manipulation code** — `RawDb`, UPSERTs, SELECTs, and parameter binding stay in `ingest/db.rs` and import from `schema_raw`. Opening the `schema_raw.rs` files at the same fixed path answers "what does the world look like at rest?" without opening anything else.

Each entity table has a JSONB `payload` column holding the raw upstream wire payload, plus a small number of typed columns the writer must populate at insert time (synthesized-PK components, FKs into parent tables that aren't in the payload, namespace discriminators). On disk `payload` is stored as JSONB — purely a storage encoding; the principle is wire-fidelity (see [Wire-fidelity of the raw store](#wire-fidelity-of-the-raw-store)).

How a `payload` is written and read as JSONB, and the test that keeps it so: [`etl/README.md` §"JSONB payloads"](/datalib/backend/etl/README.md#jsonb-payloads).

### More details

**Fields derivable from the payload** (`updated_at`, `state`, `name`, `html_url`, `display_name`) — even when we want to query or index them — should **not** be duplicated as stored columns. Use either a `CREATE INDEX … ON t(payload->>'$.path')` expression index or a `VIRTUAL` generated column plus an index over it. Neither scans the table ([query plans](/docs/dev/doltlite.md#query-plans-and-indexes)); the VIRTUAL+index variant also restores `SELECT col FROM t`. Either way, `ALTER TABLE ADD COLUMN … VIRTUAL` (or a new expression index) is a no-refetch additive change against existing user data. See [Schema evolution](/docs/dev/data_architecture_ingestion_practices.md#schema-evolution).

### Events vs bookkeeping: where each column lives
Every entity table `<t>` is paired with a sidecar `<t>_bookkeeping`. The split is load-bearing — three buckets to think about when adding a column:

1. **Upstream payload data** (a Slack `text`, a GitHub `state`, a Notion `last_edited_time`) → lives inside `payload`. If we need to query or index it, use a VIRTUAL generated column + index or an expression index over `payload->>'$.path'`. Do **not** copy it into a stored column.
2. **Writer-supplied identity / joins** (synthesized-PK components, FK references to parent entities the walker knows but the payload doesn't, namespace discriminators) → stored typed columns on `<t>`.
3. **Writer-supplied per-fetch state** (`fetched_at_utc`, `attempt_count`, `last_attempt_at_utc`, `last_error`, `volatile_payload`) → the `<t>_bookkeeping` sidecar.

A per-row resume cursor is the one kind of writer state that lives on the entity table: AirVisual's `<device>.last_ts_ms`, an address book's `ctag` / `sync_token`, a contact's `etag`. Each is a typed column advanced by its own `UPDATE` once the work it vouches for is stored, and left out of the upsert's column list so a re-fetch of the row cannot clobber it.

Why the split matters — `<t>` then changes only when upstream did, so a diff over it means something and render redoes nothing — is [`etl/README.md` §"Bookkeeping lives in a sidecar table"](/datalib/backend/etl/README.md#bookkeeping-lives-in-a-sidecar-table).

**Sanctioned divergence: no sidecar for a snapshot input read whole every run.** `facebook`, `claude_code`, `codex` and `airvisual` read a local export or tree from the start every run; there is no per-row fetch to record, so a sidecar would only churn `last_attempt_at_utc` on every row for nothing. Those tables have no `<t>_bookkeeping`. A provider that fetches records one at a time from a service keeps the sidecar — it is what makes a partial run resumable and a failed row visible.

### Blobs and the CAS split
Attachment bytes are split out of the entity database into a sibling content-addressable store. We do this because:

- `dolt diff` over the entity db stays small and human-grep-able. A re-fetch that picks up one new attachment doesn't drown the commit in a many-MB BLOB row.
- The CAS by nature is append-only.
- Attachments can be big, and a doltlite store is (purposefully) difficult to erase from: a deleted row stays reachable from the commits before it, so even `dolt_gc()` keeps it ([disk space](/docs/dev/doltlite.md#disk-space-and-dolt_gc)).
- Someday we might want to share a BLOB store across multiple data sources (Perkeep-style).

A source with attachments has both `<group>/ingest/entities.doltlite_db` (entities + a per-provider edge table mapping `(owner_id, name) → blake3`, e.g. `slack_attachments`) and `<group>/ingest/blobs.sqlite` (`cas_objects` keyed by blake3). The code is [`blob_cas.rs`](/datalib/backend/etl/src/blob_cas.rs); why the bytes always commit before the rows naming them is in [`etl/README.md` §"Blob CAS and per-provider edge tables"](/datalib/backend/etl/README.md).

**Per-provider CAS edge tables**

Every provider with attachments owns a small four-column edge table that maps `(owner_id, name) → blake3`. Bytes live in the shared `cas_objects`; the edge table is provider-specific so providers that happen to use the same upstream id format don't collide, and so per-provider semantics (refetch policies, dolt_diff fanout) don't bleed across sources.

The four-column shape is universal — `id` (synth PK `{owner_id}#{name}`), `owner_id` (the row or folder that owns the file), `name` (the owner's name for it) and a nullable `blake3` — so the declaration in `schema_raw.rs` is a single `#[derive(CasEdgeRow)]` struct ([`etl/macros/README.md`](/datalib/backend/etl/macros/README.md)). The render side of the same edge — how a document's attachments are loaded and materialized — is in [`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md).

The skip-check ("do we already have these bytes?") is keyed by the **upstream identifier** (known before fetch), not by content hash (only known after). The per-provider edge table is the cache index over the CAS.

### Shared attachment-flush primitives
Per-bucket attachment-fetch flow is consolidated into three shared pieces in `datalib_etl::blob_cas`:

- **`load_blake3_index(pool, table, ref_id_column)`** — one SQL scan at fetch entry produces the run-scoped `(ref_id → blake3)` map. The per-file dedupe check is a HashMap hit, not a SQL round trip per file.
- **`CasEdgeAccumulator`** — per-bucket walker. Add paths: `add_fetched` (bytes, unhashed), `add_again` (another record naming a ref already fetched), `add_known` (bytes the CAS holds, by hash), `add_failed`, `add_skipped`. Tracks the fetched bytes by ref, the `(owning, ref)` edge list, and per-`ref_id` errors. Dedupes by `(owning, ref)`. Its `flush` puts the bytes through `put_many`, builds each edge from the key the CAS returned via a provider-supplied row-builder closure, hands the rows to `flush_cas_edges`, and returns `ref → key` for a caller that meets a ref again after the flush.
- **`flush_cas_edges(pool, rows, errors, now)`** — the canonical end-of-bucket edge write, for bytes already in the CAS: one transaction that upserts the edge rows with first-seen sidecar stamps and records each failed or deliberately skipped ref through `record_not_fetched_first_seen`, which writes the sidecar and the `problems` row and leaves both alone when the same failure comes again → commit. Every caller reads local files, so an unchanged input commits nothing.

## [Doltlite](https://github.com/dolthub/doltlite) is our primary raw store

For raw ingestion, each data source owns a directory `<data_root>/<group>/ingest/` holding up to two DBs:

- entities.doltlite_db: Event payloads and metadata, attachment edges
- blobs.sqlite: a CAS of BLOB data specific to that source.

That directory is the ingest step's tree, `<data_root>/<group>/ingest`,
identically for every source: the step writes only the tree its id
names. A config that still carries the retired `common.raw_path` key is
refused, and the refusal says to move the store with a symlink instead.
One resolver serves both sides (`SourceCommon::resolve_paths`,
`RenderCommon::resolve_paths`): the downloader writes there and the
renderer reads there, the latter through its `inputs`. The filenames
inside it (`entities.doltlite_db`, `blobs.sqlite`, `events/`) are
the constants in `datalib_etl::raw_layout`, the one place the layout is
defined. This is distinct from a file-backed method's `path`
(`[steps.params.mbox] path = …`), which says where the data is read
*from* (a `.mbox`, a Takeout export, …).

We use doltlite because:

- At the API level, it effectively "is-a" sqlite, supporting all sqlite behavior (JSONB, etc.)
    - Except it has its own binary format and thus needs a differently compiled sqlite binary ([`doltlite.md`](doltlite.md), which is also where everything the engine does is written down).
- It supports data versioning (commit, branch, merge, tag, etc.)
    - Different versions of the data are stored space-efficiently.
    - SQL operations (even DROP TABLE) do not actually delete anything.
    - It can enumerate deltas between any two versions of the data (including "DROP TABLE" and recreate with new schema), enabling incremental processing ("what changed since commit X (the last I saw)?")
    - The same deltas answer a question a plain mirror can't: **what did the upstream quietly change or delete since we last looked?** See [Noticing when the *upstream* loses data](#noticing-when-the-upstream-loses-data).
- Thad believes it is the future for local-first software: "skate to where the puck is going to be."

We acknowledge these risks:

- It is very young technology and changing quickly.
- There's a small space and time penalty for the versioning.

If we had to, we could return to plain-old-sqlite, with these options:

- Drop support for data versioning and incremental data processing (always rerender)
- Implement "what changed since moment X" ourselves

## Wire-event tape (JSONL)
But doltlite is also a binary file you need a tool to open. So alongside the doltlite raw store, Slack's download can also write a **plain-text, append-only JSONL log of what came off the wire, for debugging. It can be safely deleted.** It is the only provider that does, and only when its config asks: the tape is off unless the ingest step's params set `common.event_tape.enabled = true`. An `events/` directory an earlier run left behind stays where it is until you delete it.

This is the simplest view of the raw data: one event per line, in the order the downloader saw it. No schema, no migrations — just a tape you can `tail -f`, `grep`, `jq`, or open in any editor.

Layout — one file per entity table:

```
<data_root>/<group>/ingest/events/
  <table>.jsonl                       # one line per upserted row
```

Each line is a small JSON object:

```
{
  "_recorded_at": "2026-06-10T14:22:31.041203-07:00",
  "table": "messages",
  "id": "C0123:1717982351.000200",
  "payload": { ... }     // the wire bytes
}
```

Rules:

- **The pipeline never reads it.** Render, the index step, resume, retry — all of those go through doltlite. Deleting the `events/` directory does not break anything.
- **Same bytes as the upsert.** The tape is written next to the `ON CONFLICT(id) DO UPDATE`, after its commit, so it carries the same wire-fidelity payload that the doltlite row gets. No second parse, no second normalize. A tape write that fails is logged and does not fail the upsert.

# Operational principles
## Monitorable
The first sync from a given source is often very long (hours to days, many GB, subject to rate limits). Every stage must surface progress the user can watch in real time.

- Every binary flattens [`obs::ObsArgs`](/datalib/backend/obs/src/lib.rs) into its clap parser, so every stage takes the same logging / OTLP flags. On a TTY, pretty log lines on stderr; otherwise JSON. Log emissions route through an `IndicatifWriter` coordinating with the shared `MultiProgress` (`datalib_obs::shared_multi()`) so progress bars don't get stomped by log lines. Where each log line goes and how to read it: [`logging.md`](logging.md).
- `GET /metrics` on `datalib-http` serves every step's counters and gauges in Prometheus's text format, for any scraper ([`logging.md`](logging.md) §"From outside the app").
- `--otlp-endpoint http://host:4317` exports spans + events via OTLP, so a single Tempo/Jaeger collector can ingest every stage. (See [the privacy-boundary unresolved question](/docs/dev/data_architecture_ingestion_practices.md#observability-and-the-privacy-boundary) for the contract that constrains what may be in those spans.)
- Long-running operations must report something visible every few seconds; a download that walks 100k items silently for an hour is a bug.

## Stoppable and resumable
A sync that gets interrupted — ^C, OOM, laptop sleep, upstream 5xx — must be able to make forward progress on the next run. We **do not require runs to complete to be useful**.

The store *is* the resume point:

- Provider-side dedup keys every UPSERT on the upstream identifier, so re-walking already-fetched items is cheap and correct.
- There are no checkpoint files and no stored position in a walk. What is left is worked out from what upstream listed and what the store holds: see [What is left to fetch](#what-is-left-to-fetch-listed-minus-held).

## Efficiently incremental
Any subsequent sync should pick up as close as possible to where the last one left off: walk what the upstream API forces us to walk, although it should also be safe to fetch with a bit of overlap, too.

Two layers do the work:

- **Provider-side dedup**: every UPSERT uses the upstream identifier as PK with `ON CONFLICT(id) DO UPDATE`; unchanged rows are no-op writes, and the run's closing commit finds nothing to commit.
- **Render-side dedup**: render diffs the raw store from the commit its `render_cursor` row names and renders only the render units that moved; every document it renders is written, and an unchanged one writes an identical row, which doltlite's content-addressed tables store as no change. The `unified_grid_and_search_index` step reaches a document at all only when that store's `dolt_diff` surfaced it (see `source_cursors`).

Different upstreams expose different surfaces for "what changed since X": a delta token, an enumeration, a search over a range. Each becomes a listing, and what is owed is the same query over it (see [What is left to fetch](#what-is-left-to-fetch-listed-minus-held)).

**Both layers rest on writes being surgical, and that is easy to break by accident.** The diff is cheap because it is proportional to what actually changed; a write that touches every row produces a diff the size of the table, and every consumer downstream re-does all its work for nothing. So a record that is *unchanged* upstream must serialize *identically* to itself, byte for byte, on every fetch.

That is what makes [`AGENTS.md`'s "give a bag an order before storing it"](/AGENTS.md) an architectural rule rather than a tidiness one: an API that returns a set in a different order each time will, left alone, manufacture a diff out of nothing — and the symptom is not an error but a pipeline that quietly stops being incremental. The same reasoning covers volatile paths (`VolatilePath`, which drops a per-fetch stamp that carries no information into the sidecar) and any future rule of that shape: canonical field order, stable number formatting, excluded bookkeeping. When you add one, say which of the two it is — **sorting keeps the signal and removes the noise; declaring a field volatile throws the signal away too** — because the two look interchangeable and are not.

### What a commit hash buys a reader

Every raw store and render store answers one question by itself: **what changed since this commit?** A reader its producer never heard of keeps one hash and gets correct incremental reads, with no registration, no change feed and no schema for one. Two properties make that work:

- **The diff costs what changed, not what is there.** Two commits share their unchanged subtrees by identity, so `dolt_diff` descends only where hashes differ. A `WHERE updated_at > ?` scan or a hash tree computed in Rust costs the whole table every time.
- **The rows and the change feed are one object.** With a table and a separate log of changes, a reader can see an event whose row is not there yet, or a row no event announced. `dolt_diff` and `SELECT` read one structure, so neither can happen.

The contract is not new: Hudi's incremental queries, Iceberg's snapshots and Delta Lake's change feed make the same one, Datomic had it in 2012, and the prolly tree comes from Noms. Those assume a cluster and a catalog; here it is one file and a library linked into the binary.

What it costs is that a commit keeps every row it ever reached. On a raw store that is the point ([below](#noticing-when-the-upstream-loses-data)). On a derived store it is growth, which `--compact` gives back ([`step_protocol.md`](step_protocol.md)).

## Wire-fidelity of the raw store
The raw store preserves the **semantic content** of upstream responses verbatim — every field, every value, with no loss and no pre-shaping into our internal model. The on-disk *encoding* of that content is a separate question; we pick whichever encoding is human-readable and inspectable. Concretely:

- **JSON-shaped sources** (HTTP API responses from Slack, Claude, Notion, GitHub, etc.) store the response JSON verbatim, as JSONB.
- **Binary-protocol sources** (Signal's encrypted protobuf backup, future binary feeds) are **decoded** at download time into JSON of equal semantic content. Encryption layers, compression, binary wire encodings, and other transport-level packaging are artifacts of how the data got to us, not part of the wire data itself. Storing them raw on disk would be "too raw" — the point of the raw store is that a human can `grep`/`jq` it without a decoder in the loop.
- **File-imported sources** (mbox `.eml` bytes, vCard `.vcf` files) promote the *semantic* content (typed columns, JSONB payloads) into the entity tables. **File-tree imports go through download** just like API-backed sources: a directory of `.vcf` files lands in the same raw-store row shape CardDAV produces, an mbox lands in the same shape JMAP produces. Render has exactly one input contract per provider regardless of whether the data came over the wire or off disk. An application's own SQLite file (WhatsApp's `msgstore.db`, Beeper's `index.db`, Apple Messages' `chat.db`) is the exception: it is already queryable, so it is mirrored table for table (`datalib/backend/etl/sqlite_mirror/`) and render reads its rows directly.

The rationale: **if all we wanted was a copy of the upstream bytes, we'd just use `cp`.** The raw store earns its keep by being *queryable and human-inspectable* in a way the original bytes aren't — JSONB rows, typed columns, predictable structure across providers. That's the criterion for "is this decoding step OK at download time?" If the alternative to decoding is asking the user to install a special tool to see their own data, the decoding belongs in download.

Two rules follow:

- **Normalize at render time, not download time.** Decoding a binary wire encoding to JSON of the **same** semantic content is **not normalization** — every field upstream sent us is still present, with the same values. Normalization means pre-shaping into our internal model (renaming fields, collapsing shapes, dropping subtrees, projecting), which we defer to render.
- **Don't pollute payloads with downloader-synthesized keys.** `_fetched_at`, `_listing_update_time` etc. are bookkeeping, not upstream data; promote them to real columns on the entity table (or its `_bookkeeping` sidecar), not into the JSON.

One upstream field moves out of the payload rather than staying in it: whether the person has read something, and on mail whether its thread is muted. It changes often and on its own, so it lives in the store's narrow `read_marks` table (`datalib_etl::read_marks`), still in the same store, and the payload leaves it out (SMS's `read`, Signal's `IncomingMessageDetails.read`). A mark is on a whole conversation or thread (`read_through`, the last item read: Slack) or on one item (`read`: email, SMS, Signal), never both, which the table's CHECK holds. A chat source marks only what someone else sent (SMS, Signal); email keeps the server's flag on every message it holds, since a mailbox flags sent mail too.

Corollary: **the raw store is the source of truth; downstream stages are rebakeable.** Anything we render, project to `datalib_nodes`, or put in the search index can be recomputed from raw without re-touching the network. A provider's `RENDER_VERSION` is the explicit lever for "force a rebake of every document even when payloads are unchanged."

## Verifiable via a reset
A long chain of incremental syncs can in principle silently drop data (an upstream that doesn't surface a deletion, a cursor that skipped a page on a 5xx, a bug in our delta logic). One check is to empty the store, refetch from scratch, and **let dolt's diff tell you what was missing**.

Reset and sync are two operations, and no provider knows about the first: `datalib-pipeline reset <data_root> <source>/ingest` empties every table of the raw store and commits, so the rows (the run log included) stay in history; the loop replaces the step's row in `system/supervisor.sqlite` with one that has never succeeded; the next sync finds empty tables with no cursor and walks from the start, exactly as a new source does. The CAS edge table goes with the rest, so every attachment is fetched over the wire again; the re-fetched bytes hash to the same blake3, `INSERT OR IGNORE` into `cas_objects` is a no-op, no disk grows. Nothing resets the CAS itself ([`etl/README.md` §"Blob CAS and per-provider edge tables"](/datalib/backend/etl/README.md#blob-cas-and-per-provider-edge-tables) says how to reclaim its space). `reset` stops there; a sync after it does the rest. `datalib_etl::doltlite_raw::reset_store` is the whole of it.

Nothing garbage-collects `cas_objects`: bytes are byte-stable and nothing in the tree deletes them. See [Removing a source](/docs/dev/data_architecture_ingestion_practices.md#removing-a-source) for the open design.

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

The versioned raw store is usually argued for on incrementality — "what
changed since commit X" is how render and the grid index avoid redoing
work. The same property answers a question a plain mirror cannot answer
at all: **what did the provider quietly change or delete since we last
looked?**

A "download the latest state" mirror overwrites itself, so an upstream
deletion is indistinguishable from a row that was never there. Here
every sync is a commit, so a row that vanished upstream is a `removed`
in `dolt_diff` with its last value still on disk. That is close to the
point of the project: the reason to keep your own copy is that the
provider's copy is not under your control.

It is also the good side of a property we criticize elsewhere.
That a commit keeps every row it ever reached
([disk space](/docs/dev/doltlite.md#disk-space-and-dolt_gc)) is a real cost for
derived stores, which we could always rebuild. On the raw store it is the feature.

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
decides. The order is the collector's, not the download's: a seal
writes the problems found so far and the rest are written when the
run ends, so a count taken any earlier would hold a run's problems
only when a seal happened to follow them.

The diff runs from the HEAD the run *started* at, which the collector
captures before the provider writes anything. That has to be the
anchor, and it is the one thing to preserve if you touch this code:
a streaming provider commits part-way through so the render step can
start on what has landed, which leaves those earlier batches clean and
gone from `dolt_status`. Measured from the store's last commit instead,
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
| `todoist` | — | nothing: `/sync` sends a deleted record with `is_deleted: true`, which is stored as sent, and render leaves it out |
| `notion`, `beeper` | — | not wired (rework; poorly supported) |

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
re-download as the only remedy. This is the concrete payoff of a
version-controlled raw store: we can act on our best reading of an
ambiguous signal and let the history be the safety net, where a plain
mirror would have to choose between guessing and freezing.
`prune::record` WARNs on an unusually large prune — a signal to
investigate, not a veto.

**A deletion the download notices reaches the grid** — see
[parse and render § "The sweep"](data_architecture_parse_and_render.md#the-sweep).
Keep the two apart when reading a bug report: "we never noticed" (this
section) and "we noticed and the grid still shows it" (that one) look
identical from the UI.

Every provider that records deltas can also detect a deletion, and
`media` / `file_inventory` / `pdf` / `markdown`, which detect one by set
difference, record theirs in their run's deltas too.

**False positives track canonicalization.** An unchanged record that
serializes differently from itself manufactures a `modified` (see
[Efficiently incremental](#efficiently-incremental)); claude.ai
returning a project's `permissions` in a different order on different
fetches is the worked example. A spurious re-render wastes CPU; a
spurious "your provider changed this" wastes trust.

### The gap

Nothing reads `summary.deltas` back — nothing in `datalib/backend/http`
or `datalib/ui` does. The only place any of it reaches a human is
`file_inventory`'s standalone CLI printing `vs last scan: N added, M modified,
K removed, U unchanged`, which is one provider's local convenience
rather than a product surface. `sync_runs` also records no commit
hashes (its columns are `run_id`, `started_at_utc`, `finished_at_utc`,
`tz_offset`, `config`, `status`, `summary`), so recovering the exact
commit range for a past run means reading `dolt_log` by hand.

Detection is available; delivery is partial. The part that is
delivered is the delta itself, as a thing a person can read — see the
next section. The rest — `summary.deltas` read back, a run's commit
range recorded in `sync_runs` — is #513.

### The delta as a source: diff groups

The commits answer "what changed?" at the level of rows; a person asks
it at the level of the things the rows make up. A **diff group**
(`type = "diff"`, reading `<source>/ingest`, two raw commits under
`params.diff`) is the source's own render step run at both commits and
subtracted, written as an ordinary render tree — documents with the
changes marked, `datalib_nodes` with `diff_status` set — so everything that
serves a source serves the difference. "Compare two versions…" on a
Manage row opens its commit history, where one is written; [`config_model.md`](config_model.md) has the
shape and [parse and render § "Rendering the delta itself"](data_architecture_parse_and_render.md#rendering-the-delta-itself) how it is computed.

What a diff can show is bounded by what the ingest carried into the
store. A provider that syncs forward from a cursor — an API
`conversations.history` bounded by `oldest` — brings in what is newer
and never sees a deletion, so a diff over such a source shows adds and
edits but not removals until something re-walks the range. A provider
that reads a whole export or file each time (the `.vcf` address books,
a Takeout tree) sees deletions on every sync. When you build a
provider, this is one more reason to prefer the full re-read.

## Timestamps: one clock, no fabrication

What goes in `DatalibNode.created_at` — the global-ordering policy, the
microsecond-bump recipe for sub-items, no-fabricated-timestamps, and
which entity kinds legitimately have none — is a projection concern and
lives in [`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md#6-timestamps).
How a stamp is stored (`<x>_at_utc` plus `tz_offset`) is AGENTS.md
§"Timestamp convention". What stays here is the crate every stage
shares, including download for its own `fetched_at_utc` stamps.

### Single source of truth: `datalib-time`
Mint every `now` and parse every inbound RFC 3339 string through the `datalib-time` crate (`datalib/backend/time/`). The instant inside is a jiff `Timestamp`, and arithmetic on instants, days and durations uses jiff's types (`Timestamp`, `civil::Date`, `SignedDuration`). The crate exposes:

- `IsoOffsetTimestamp::now_local()` — the wall clock with the **generating system's local-tz offset** (e.g. `2026-06-10T14:23:00-07:00`). An offset-bearing timestamp is strictly more information than the same instant in UTC: you can recover UTC from `-07:00`, but you can't recover the originating offset once it's been normalized away. `to_utc_and_offset()` splits a value into the stored pair, `split_stamp` does the same for one that arrived as a string, and `bulk_upsert_bookkeeping` does it for the sidecar.
- **Every stamp a download writes is the run's now**, not `now_local()`: `RunCtx::run_now()` reads `DATALIB_DAG_NOW`, which the runner sets for every invocation of a step,, the processor puts it in its `FetchOptions`, and `run_problems::collecting` hands it to the run's `RunProblems`, whose `now()` every write below takes as its `now` argument (`bulk_upsert_in_tx`, `record_object_*`, `owed::hold`, `record_file`, `flush_cas_edges`). One run's stamps are then one instant, and a library synced with a pinned now (the TNG one) has the same stamps every build. The wall clock stays where an order inside one run matters (Signal's `ingested_backups`), in a migration rung, in `_datalib_meta`, and in the event tape.
- `parse_strict(s)` — accepts only strings that already carry an explicit offset. Most parse callsites should use this.
- `parse_with_assumed_utc(s)` — **the single function in the whole repo** where "the upstream string lacked an offset, assume UTC" is allowed. Reach for it only after auditing an upstream feed and confirming naive-means-UTC. Any other fallback (local time, midnight, run start, epoch) is fabrication.
- `IsoOffsetTimestamp::bump_micros(n)` — the canonical sub-item synthesized-stamp recipe.
- `IsoOffsetTimestamp::known_offset_secs()` — the clock the stamp was written on, `None` for one in `Z` or `-00:00` and for one made from Unix millis. The type holds instants up to 9999-12-30T22:00Z (jiff's range, which it is built on): a stamp past that does not parse, and `checked_add` past it gives `None`.
- `parse_day(s)` and `format_day(d)` — a `YYYY-MM-DD` day read and written, the one place either is done.

## Commit lifecycle
**Providers do not call `dolt_commit` or `commit_run` themselves.** `RawStoreSession` ([`raw_store.rs`](/datalib/backend/etl/src/raw_store.rs)) commits for them: a `checkpoint <name>: entities` seal on the `Checkpointer`'s cadence, and `finish` at the end (`download <name>: <stats>`). The blob CAS is plain SQLite and has no seal: each `put_many` commits itself before the edge rows naming its bytes are written. A run that touches N upstream pages / windows / items produces one `download` entry in `dolt_log()`, plus its checkpoints, not N. A `finish` whose commit fails fails the step: the next `open` discards what was never committed, so "logged and returned Ok" would have been work done for nothing.

Two consequences:

- The commits since the previous `download` entry are exactly "what this sync run pulled" — a clean unit of analysis for incremental delta UI surfaces and audits.
- Provider authors don't have to think about commit boundaries. If you find yourself reaching for `commit_run` inside a provider, you almost certainly want UPSERT instead.

The other commits a raw store carries are the store's own: `open`'s schema commit (`schema: apply DDL …`), a migration rung's (`migrate v<n>: …`) and a reset's. Nothing ever commits what a crashed or interrupted writer left behind; the next `open` discards it.

## One writer per row
**Each write to a raw entity row is complete as of that write.** The writer's job is to assemble everything it knows about the row — `payload` plus all writer-supplied identity columns — and emit it in one UPSERT. We do not have a notion of "partial" writes that leave NULL columns the writer chose not to populate, and we do not have multi-pass enrichment where writer A populates some columns and writer B fills in the rest. Both are anti-patterns.

Consequences:

- **One `ON CONFLICT(id) DO UPDATE` shape, everywhere.** Every column in the upsert's column list (other than `id`) is updated with `excluded.<col>`. No `COALESCE(excluded.<col>, <table>.<col>)` — that pattern only exists to protect a stale-but-known value from being clobbered by a fresh-but-incomplete write, and we don't allow incomplete writes. The uniform shape is what lets one generic bulk-upsert helper (see [Bulk-upsert as the standard write path](#bulk-upsert-as-the-standard-write-path)) cover every table.
- **One writer per row, normally.** Typically each raw entity table has a single producing downloader. If two producers can in principle write the same id (e.g. a JMAP API downloader and an mbox file-import both targeting the `emails` table), it is a configuration error to enable both for the same destination, and the semantics if you did are **last-writer-wins, not merged**. The system is not built to maintain a hodgepodge of two writers' partial knowledge of the same row.

Why the discipline matters: the alternative is per-column conflict policies (COALESCE on some columns, replace on others), which makes the UPSERT shape diverge per table, makes the chunked-multi-row helper proliferate variants, makes `dolt diff` harder to read, and makes "which writer last touched this row?" an ambiguous question.

## Bulk-upsert as the standard write path
Every download is shaped the same at the bottom: for some entity table `<t>`, upsert N rows of `(id, payload, …extras)`, paired with N rows on `<t>_bookkeeping`, and (if the source produced blobs) M rows on the CAS of `(blake3, size_bytes, content_type, bytes)`. A SQL transaction rewrites each prolly-tree page it touched once, at `COMMIT` ([`etl/README.md` §"What a write costs"](/datalib/backend/etl/README.md#what-a-write-costs-the-transaction-is-the-unit-and-the-key-decides-the-size)), so the right shape is **one entity-pool tx + one CAS-pool tx per batch** (the CAS is plain SQLite, where a transaction per batch is what keeps the fsyncs down), each containing chunked multi-row `INSERT … ON CONFLICT(id) DO UPDATE` statements. Email's mbox downloader measured it: 25k emails dropped from many minutes to ~75 seconds at `FLUSH_BATCH = 2000`.

The principle: **every provider's download uses the shared chunked-multi-row helpers for the entity-table UPSERT, the `<t>_bookkeeping` upsert, and the CAS write.** Per-row UPSERTs are an anti-pattern outside ad-hoc maintenance code.

Because those statements are built at runtime, they go through `Sql::dynamic` — see [`AGENTS.md`](/AGENTS.md) §"Dynamic SQL needs a reason".

### The shared pieces, all in `datalib_etl`:

- **`bulk::bulk_upsert_in_tx(tx, rows, now)`** — the generic write, for any `T: BulkUpsertable` (which the table derives emit); [`etl/README.md` §"Writes: one UPSERT shape, everywhere"](/datalib/backend/etl/README.md).
- **`bulk::SQL_CHUNK` + `bulk::push_placeholders`** — chunking utilities for a provider's own multi-row `INSERT` builders. An `IN` list over a set binds one JSON array instead ([`etl/README.md` §"Binding a set of values"](/datalib/backend/etl/README.md)).
- **`bulk::bulk_upsert_bookkeeping(tx, table, ids, now)`** — the `<t>_bookkeeping` UPSERT alone, for a hand-built entity write.
- **`bulk::bulk_upsert_first_seen_in_tx` / `bulk::bulk_stamp_first_seen`** — the same, for a source that reads its whole input every run: a sidecar is stamped the first time its row is written and left alone after, so an unchanged input commits nothing ([`etl/README.md` §"Writes: one UPSERT shape, everywhere"](/datalib/backend/etl/README.md)).
- **`bulk::EventBatch<'a>`** — the per-table `(table, &[(id, &payload)])` shape the tape primitives share.
- **`blob_cas::BlobCas::put_many`** — chunked multi-row `INSERT OR IGNORE` over `cas_objects`, one tx per call. It hashes the bytes itself and answers each caller-named item with its key, which is the only place an edge's hash comes from ([`etl/README.md` §"Blob CAS and per-provider edge tables"](/datalib/backend/etl/README.md)). The per-doc `blob_cas::BlobBundle` is loaded at parse and consumed at render.
- **`doltlite_raw::bulk_upsert_events(tx, tape, &[EventBatch], now)`** and **`doltlite_raw::bulk_upsert_with_tape(pool, tape, rows, payloads, now)`** — the same writes plus the [wire-event tape](#wire-event-tape-jsonl): the caller's entity UPSERTs (or `bulk_upsert_in_tx`), the sidecar stamp, the commit, then one JSONL line per row via `EventTape::append_batch` when a tape is attached. Tape errors log but don't fail the upsert — doltlite is the source of truth.

The tape variants are the right tool **only for tables whose rows came off a wire**. For everything else — CAS edge tables, sidecars, file-imported entities like mbox or vcf where there is no upstream "event" — use `bulk_upsert_in_tx` and skip the tape. Synthesizing a fake wire payload just to feed the tape would be making up data we don't have.

The `ON CONFLICT` clause is **the same shape on every table**; only the column list varies (see [Events vs bookkeeping](#events-vs-bookkeeping-where-each-column-lives) for which extras belong on the entity table vs the sidecar vs as VIRTUAL+index over payload), and the derive supplies it from the row type.

## dolt_diff supersedes per-render-unit fingerprints
Render decides what changed with **`dolt_diff_<table>` from the raw-store commit its render cursor names**, not with fingerprints of its own: doltlite's prolly-tree diff answers "what changed since last render?" directly, and rewriting an identical row to a content-addressed table is no change, so nothing downstream ever sees it. The mechanism — the cursor, the reverse lookup through `render_inputs`, a provider's forward `scan_render_units` — is [parse and render §5](data_architecture_parse_and_render.md#5-incrementality-and-deletion).

**Rule for new stages.** Any new derivation added to the pipeline follows the same recipe: read its input pinned at a commit, record that commit beside its output in the same transaction, and on the next run diff the input from there. The grid index does the same over every render store (`source_cursors`). The compare-and-skip loop is what makes the system feel responsive on a laptop with months of accumulated data.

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
got but partly unusable, held with a warning; gone; failed, owed with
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

Render has the same failure mode and resolves it differently —
wholesale invalidation rather than a proportional reaction: a change to
the render params a processor declares re-renders everything. See
[`data_architecture_parse_and_render.md`](data_architecture_parse_and_render.md#how-a-run-decides-what-to-render).

## Auth and credentials
Two patterns:

- **Most providers**: shell out to `latchkey curl` ([`latchkey.md`](latchkey.md)). Auth lives in the latchkey keyring, under a service picked by the request's URL and an account within it. The provider's HTTP transport never sees the bearer token.
- **Yolink**: latchkey doesn't know about `us.yosmart.com`, and the consumer download path isn't bearer-authed — the URL itself is signed (`window_request` in [`providers/yolink/src/ingest/mod.rs`](/datalib/backend/etl/providers/yolink/src/ingest/mod.rs)), so each request goes through the shared HTTP layer as a plain `curl`, bypassing latchkey. Per-device secrets live in config (REDACT before publishing).

If you add a new provider with a new auth shape, prefer extending latchkey upstream before adding a third pattern.

### Which stored credential latchkey sends

How a source's `latchkey_settings.account` picks a credential, and
what happens when it names none: [`latchkey.md`](latchkey.md#accounts-who-names-them).

## Error handling
We want enough transient error handling that syncs "usually" work. The goals are:

- The process must make progress within a certain amount of time, or it should stop.
- If more than X count of your last requests have errored, you better stop.

Distinctions every provider should try to follow.

- **Per-item failures are tolerated.** A transient failure on one window / page / blob — 5xx, network blip, timeout, parse error, transient permission denied, rate-limit response — should not kill the run. Log a `warn!`, increment an error counter, **leave durable evidence in the row** (next bullet), advance the cursor, keep going. The run's `FetchSummary` reports the count.
- **A failure about a record is a `problems` row, not only a `warn!`.** Record a per-record fetch failure through `record_object_error` / `record_object_attempt` in [`doltlite_raw.rs`](/datalib/backend/etl/src/doltlite_raw.rs): besides the sidecar's `last_error`, it writes the entity's `problems` row (`Reason::FetchFailed`), in the transaction that writes the record, which the Manage row counts and the record's document shows once render has linked it. Where the rows are read: [`etl/README.md` §"Problems stay in the step that found them"](/datalib/backend/etl/README.md#problems-stay-in-the-step-that-found-them).
- **Everything else a run could not do goes into its collector.** A download's `fetch` runs inside [`run_problems::collecting`](/datalib/backend/etl/src/run_problems.rs), which hands it one `RunProblems` and writes it when `fetch` returns, whichever way it returns. Nothing else writes these rows, so there is no report call to forget, to make twice, or to make after a stop. A listing, a phase, or one container's walk (a channel, a mailbox) that fails while the rest can still be fetched is `.listing(..)` / `.phase(..)`, and the run goes on; `.run_phase(name, fut)` runs one phase so that its error or panic costs only that phase. A local file's parse goes through `run_problems::catching_panics(|| ..)`, so a parser that panics on one malformed file fails that file, through its usual error arm, and not the step; the file is tried again next run. A configured entry upstream does not have (a label, a channel, a conversation id) is `.config(..)`. A record that failed before there was a row to pin it to is `.record_failed(..)`. When the failed part is one record's (a thread, a file), record it on that record (above) instead, so it reaches its document.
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
- **What a run leaves out on purpose is a row too**, so a person can tell it is absent. A warning per record where there are few (a file over `max_bytes`); where a single folder could hold thousands, one row with the count and one example, through `.skipped(part, set)` with a set of one or none (the PDFs with no text, media's cloud placeholders). Name the example by a stable order, or an unchanged tree rewrites the row and commits. When each dropped thing belongs to a document that does render, the row goes on that document at `info`, where its banner shows it, rather than as thousands of warnings on the Manage row (Slack's cards).
- **A checkpoint carries the problems found so far.** A download that seals as it goes uses `run_problems::collecting_sealed` with its `Sealer`: each seal first writes the collector as it stands, then publishes the store's `problems` metric, so a consumer reading a checkpoint, and the Manage row, see what could not be fetched for the rows that checkpoint publishes. Only the clearing of listing and phase rows waits for the end of the run, because only then is it known that every one of them ran.
- **Part of a walk that failed deletes nothing.** A walk or listing with errors cannot tell "gone" from "not seen": hold back the prune for what it could not read, and say so (`file_changes_scan::Scan::deletions_held_back`). How a local scan reports a file it could not open or would not read: [`files/README.md`](/datalib/backend/etl/files/README.md) §"Answering "did it change?" for a file-backed source".
- **A store that will not take a write fails the step.** Swallowing it (`warn!`, `.ok()`, `unwrap_or_default()`) commits a run that says it wrote what it did not.
- **Fail the step only when the run can do nothing useful.** A workspace-wide 401 / 403 from the auth provider before anything was fetched, or a listing with nothing stored from an earlier run to fall back on, should return `Err` from `fetch(...)`, which fails the step. The final commit does not happen ([`RawStoreSession::run`](/datalib/backend/etl/src/raw_store.rs) closes the store uncommitted): what the run sealed at its last checkpoint, a point it called consistent, stands, and the rest is discarded at the next `open`. Sealing at the error instead would make durable a state nothing vouched for, such as a conversation stamped current before its attachments were stored, which the next run would skip.
- **A give-up keeps what the run fetched.** When the shared retry loop gives up, a rate limit holds, or N back-to-back per-item failures trip a budget, stop asking, record one `phase:` row, call `.gave_up(said)`, hold the cursor, and return `Ok`, so the commit at the end of the run keeps what landed and the next run resumes. `owed::drain` does all of this when it gives up. `.gave_up` cuts the run short and tells the step, which ends `incomplete` once the store is committed: the Manage row says the download is not done, and its dependents still read what it got. A run that covers less on purpose (one page, one conversation) calls only `.cut_short()`, and succeeds. Returning `Err` instead discards everything since the last seal — for a provider that never seals mid-run, the whole run. A test's helper must commit only when `fetch` returns `Ok`, as the processor does, or it cannot see the loss.

The yolink provider's `CONSECUTIVE_FAILURE_BUDGET = 30` is a template for a failure budget.

The shared HTTP layer enforces some of these rules, but not all can be generically enforced (Slack's HTTP-200 `error:"ratelimited"` body; GitHub's `403 + x-ratelimit-remaining:0`).

A rate limit is not slept through. The shared HTTP layer ([`http.rs`](/datalib/backend/etl/web/src/http.rs)) honours `Retry-After` and backs off exponentially until the source's give-up guard ([`retry.rs`](/datalib/backend/etl/web/src/retry.rs)) says the run has gone too long without progress, or has failed too many requests in a row (`download_params`, 30 minutes and 50 by default); then the provider stops cleanly with what it committed, and the next run resumes from the cursor. ChatGPT's `RateLimited` error is the worked example.

A network that is not there is the same case. A request that got no answer (a timeout, or curl failing in any way but the few that go the same every time: a malformed URL, a certificate it will not trust, a body past the limit, a fault on this machine) is retried like a 429, so a laptop waking from sleep keeps going through its first seconds without DNS. Only an answer counts as progress. When the guard gives up, the request that tripped it fails as itself, for its caller to report, and the source's next request stops the whole source instead of leaving (`StopFlag::give_up`): every loop ends at its next boundary as on a stop, sealed, and `datalib-step` ends the ingest `incomplete`, saying why, even when the provider took the failure in its stride. A provider needs no failure budget of its own for an outage; it needs one only for failures the shared HTTP layer does not retry, such as a run of 404s.

One request can fail by itself while its service is fine: a file whose link always breaks. Retried until the guard gave up, it would hold the source for the guard's thirty minutes and then cost it every record after it. A request whose failure costs one record says so with `HttpRequest::attempts(n)`: after `n` failures that are about it alone (no answer, or a 5xx with no `Retry-After`) it is handed back as that failure, for its caller to record as the record's. A rate limit does not use up its attempts. Its failures still count toward the source's streak, and the next request's backoff starts from that streak (`RetryGuard::backoff_now`), so in an outage the guard still takes its full time to give up. Set it only where the caller records a failure as one record's (`Outcome::Failed`): a fetcher that turns any error into `BatchError::Abort` would end the run on one bad record instead. Discord's files are the worked example.

An answer no service documents as transient may still be: an HTTP 500, an unassigned 5xx (509, or 512 and above), or, from an API that answers only JSON, a 2xx whose body is not JSON (a proxy's HTML error page). A classifier returns `Retryability::Unexpected` for it. `default_retryability` does so for those 5xx; `json_api_retryability` adds the body that is not JSON, and the classifiers of Slack, Linear, Gmail, Discord, Todoist and Calendly build on it. A provider adds what its service says in the body: Linear's `extensions.type: "internal error"` under any status. The shared loop sends such a request again up to `UNEXPECTED_RETRIES` (2) more times, waiting the guard's first backoff (2 s) and then twice that, each less a random part of up to half, and at most `MAX_UNEXPECTED_WAIT` (30 s) in all; a stop ends the wait as `Interrupted`. These sends do not count toward the guard's limits, and a request with `attempts(n)` is sent at most `n` times in all. When the last send meets the same failure, the loop hands that answer back unchanged, so the caller records the same problem it did when nothing was retried. A 4xx is never sent again, nor a 5xx HTTP defines as lasting (501, 505 to 508, 510, 511: `LASTING_5XX`), nor an error the service marks as the asker's (Linear's `extensions.userError`). Every request the downloads send through this loop reads; a POST there is a query (Linear's GraphQL, Notion's search, Todoist's `/sync`, Granola's `tools/call`), so sending it again changes nothing upstream.

## Transient vs non-transient
The retry mechanism is for *transient* failures. Some signals deserve a different mark:

- **Confirmed-deletion (404 on a known-existed thing).** The upstream is telling us "this is gone," and a retry will only ever return 404 again. No row carries a mark for it: a provider either deletes the row, keeping the fact only in history, or keeps retrying. Whether a record a complete listing no longer names is kept is the person's choice where a source offers it ([`deleted_upstream.md`](deleted_upstream.md)).
- **Workspace-wide auth failures.** Per [Error handling](#error-handling) above, these are fatal and bail the run; per-row retry doesn't apply.
- **An optional call this credential may never make.** A refusal that says what the token is (Slack's `unknown_method` or `missing_scope`, a latchkey permission's `Upstream::NotPermitted`) comes back the same every run until someone changes the token. A warning every sync about it reads as something broken, so remember the refusal (a sweep marker), skip the call for a while, and report it as `RunProblem::not_asked`: one `info` row, which the Manage row does not count. Slack's `client.counts` and `saved.list` are the worked example ([`slack/INGEST.md`](/datalib/backend/etl/providers/slack/INGEST.md#a-call-this-token-may-not-make)).
