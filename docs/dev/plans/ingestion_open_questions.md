# Ingestion: open questions and deferred work

*Open questions (2026-12-15), moved out of
[`../data_architecture_ingestion_practices.md`](../data_architecture_ingestion_practices.md)
as they stood there; none is decided or built. Each is a desired
principle where we know what we want, and an open question where we
don't. Once one is settled, put the rule in that file or
[`../data_architecture_ingestion.md`](../data_architecture_ingestion.md)
and delete it here.*

## Backup, restore, and portability

**Desired principle**: the data root is a self-contained, portable
artifact. `cp -r <data_root>` (or `rsync`) on one machine and dropping
it on another should reconstitute the system byte-for-byte, with
nothing to fetch or build again.

## Observability and the privacy boundary

**Desired principle**: observability (logs, NDJSON events, OTLP
spans) carries timing, counters, stable IDs, and error metadata only.
**No item *contents***. A user shipping spans to a Tempo/Jaeger
collector outside their laptop must not thereby leak Slack DM text,
Signal message bodies, or email contents.

**Open**: this isn't verified. The `--otlp-endpoint` flag is documented but
the data-stays-local guarantee is not extended to it. We should audit what
`tracing` spans actually carry, redact at the source, and state the rule
explicitly.

## Detecting upstream shape drift

**Desired principle**: when an upstream changes the shape of its
responses (new field, removed field, renamed field, type change), we
detect it as part of a sync run and surface it to the user with
enough context to decide whether to ignore, file a bug, or block
further syncs.

**Open**: not implemented, and we don't know yet what we want.

## Quantitative bound on "fast incremental"

**Desired principle**: a second sync run immediately after a
successful one, with no upstream changes, completes in time bounded
by *upstream API walk time*, not by local work. Concretely: tens of
seconds for a small source, low single-digit minutes for a large one
— never tens of minutes, never re-doing the first-sync cost.

**Open**: nothing checks it: no run reports its time against the size of
what it found.

## Fixture hygiene

**Desired principle**: a shape learned from a real root is rebuilt in
TNG data; the capture itself stays out of git.

**Open**: how is this enforced? The live golden keeps Slack's
workspace-wide listings out of its snapshots (`SKIP_PATH_SEGMENTS`), but there is no
project-wide pre-commit check for "looks like real data." A regex over
names / emails / domains / known channel patterns is the obvious
low-cost mitigation.

## The fixtures → playback → doltlite chain

**Desired principle**: the artifact a human edits and reviews in PRs
is always JSON/JSONL — diffable, language-agnostic, no doltlite
version skew. The doltlite db is always a *produced* artifact, never
a checked-in input. The flow is: synth reads JSONL → emits HTTP
playback responses (`datalib_etl_web::playback`) → download reads playback
→ writes the runtime `.doltlite_db`.

## Deferred work

  - **VIRTUAL column projection from JSONB payload.** Each
    `WirePayloadRow`-derived row stores a small set of denormalized
    columns alongside the payload for cheap predicate queries (`name`,
    `update_time`, `is_member`, etc.). These are candidates for
    `VIRTUAL` generated columns over `payload->>'$.x'` expressions,
    paired with expression indexes. The denormalization stays
    queryable; the write cost drops to zero and drift-vs-payload
    becomes impossible by construction. The `WirePayloadRow` macro
    would need a per-field attribute like
    `#[wire_payload_row(virtual = "$.profile.real_name")]`. The FIXMEs
    in `slack/src/ingest/schema_raw.rs` flag the columns that would
    convert cleanly.

  - **Hand-rolled `BulkUpsertable` impls.** The `RawTable` derive
    covers payload-less tables ([`etl/macros/README.md`](../../../datalib/backend/etl/macros/README.md)),
    but some provider tables still hand-roll the impl (`git grep "impl
    BulkUpsertable for" datalib/backend/etl/providers`). Moving each to the
    derive collapses it to the struct definition.
