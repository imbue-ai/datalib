# Todoist: how the download works

The `todoist` source copies one Todoist account through Todoist's API
v1 (`https://api.todoist.com/api/v1/`). Each kind of Todoist object
gets its own table of `(id, payload)` rows, keyed by Todoist's id; the
payload is the object as the API sent it. How to sign in, what is
left out, and each table's columns are on the source's page,
[`docs/user/sources/todoist.md`](../../../../../docs/user/sources/todoist.md)
(`datalib-step help todoist`); this file is how the download works.
What becomes of the rows is in
[`../todoist_render/TRANSLATE.md`](../todoist_render/TRANSLATE.md).

**Most of this comes from Todoist's published reference** (read
2026-10-26), cited below, not from a live account. The tests replay
made-up TNG data in those shapes. `tests/todoist_tests/live.rs` has
passed against one real account holding one project and a few open
tasks, which confirmed the `/sync` request and the `user`, `projects`
and `items` shapes, and that no token reaches the store; what that
account could not show is listed under "Not verified against the live
API".

## Signing in

Todoist is built into latchkey (`latchkey services info todoist`: type
`built-in`, base URL `https://api.todoist.com/`, browser and pasted
sign-in, and it detects the login account). The browser login reads the
personal API token from Settings → Integrations → Developer.

## What one run does

Two parts, in this order (`src/ingest/mod.rs`):

1. **`POST /sync`**, form-encoded, with `sync_token` and
   `resource_types=["user","projects","sections","items","notes","project_notes","labels","collaborators"]`.
   The token is the one the last answer carried, or `*` on the first
   run, which asks for everything active. Every record the answer
   carries is written, and the answer's new `sync_token` with them, in
   the same SQL transaction (`sync_state`), so the token never claims
   records the store does not hold. After a full sync the download asks
   once more with the new token: Todoist says a large account's full
   sync may be generated a while before it is sent
   (`full_sync_date_utc`), and that an incremental sync right after
   catches what it missed.
2. **`GET /tasks/completed/by_completion_date`**, for the tasks you
   have completed. A full sync sends only active tasks, and Todoist
   answers for at most three months of completion time per request,
   so the range is cut into windows of twelve weeks
   (`src/ingest/windows.rs`), read newest first, each window paged with
   `limit=200` and the `next_cursor` of the page before. A window's
   span is written to `coverage` (scope `completed_items`) in the
   transaction that stores its last page. What is left to read is the
   range wanted, from `since` (else the account's
   `joined_at`) up to now, less the spans held.

The one position kept is Todoist's own sync token, which AGENTS.md
§"A network source owes what upstream listed…" allows. The cursor
within a window is never stored: a run cut off part-way through a
window reads that window again, and a task already held at its
`updated_at` (its sidecar's `held_version`) is not written again.

## The store's shape

Each record table has its `<table>_bookkeeping` sidecar. Every key is
Todoist's own id, which API v1 makes an opaque string.

A record `/sync` sends is stamped as fetched (`Stamp::Fetched`), since
the sync sends only what changed. The account comes on every answer,
changed or not, so its sidecar is stamped only the first time
(`Stamp::FirstSeen`) and an unchanged account commits nothing.

### Volatile fields

Fields that move without anyone editing the record are volatile
([`etl/README.md`](../../README.md#volatile-fields-split-them-out-dont-diff-them));
the lists are in `src/ingest/schema_raw.rs`, and the page names them.

## What a second run costs

A run with nothing new is one request, the sync, which writes nothing. A
run a week later is two: the sync, and the one window of completed
tasks since the last run. A first run grows with how many quarters the
account has existed and how many tasks it completed in each, at most 200
a page.

Todoist's limits (reference, "Request limits"): 1000 incremental and
100 full syncs per user per 15 minutes, and a 15-second processing
timeout on an ordinary request. A 429 is retried after the
`Retry-After` header, or the `error_extra.retry_after` Todoist puts in
its error body.

## Not verified against the live API

Every one of these comes from the reference, not from an answer:

- the shapes of sections, comments, labels, collaborators and a
  completed task;
- that an incremental sync reports a task completed since the last one
  as an `items` record with `checked: true`, and a deleted one with
  `is_deleted: true`;
- that `until` is exclusive, and that twelve weeks is within the
  endpoint's three months;
- that `next_cursor` is `null` (or absent) on a window's last page;
- that a refused token answers HTTP 401 with Todoist's JSON error body;
- what an expired or unknown `sync_token` answers. The download treats
  any non-2xx `/sync` answer other than 401 or 403 as a failed run,
  and keeps the token it had.

## Sources

- Todoist API v1 reference, <https://developer.todoist.com/api/v1/>:
  §"Sync" (read resources, response fields, incremental sync, full sync
  data delay), §"Tasks", §"Sections", §"Projects", §"Comments",
  §"Labels", §"User", §"Collaborators", §"File Attachments",
  §"Tasks Completed By Completion Date", §"Pagination",
  §"Request limits", §"Migrating from v9" (task URLs, the `/sync`
  exceptions to the renames).
- `latchkey services info todoist`, on the pinned latchkey.

## Checking it against a real account

```sh
bazel run //datalib/backend/etl/providers/todoist:todoist_live
```

runs `tests/todoist_tests/live.rs` against the account latchkey holds
for `todoist` (`TODOIST_TEST_ACCOUNT` picks one of several;
`TODOIST_TEST_SINCE`, a day or an offset such as `-30d`, keeps the
first run short).
It runs a full sync, checks no API token reached the store, and runs
again to check the second run is incremental. It prints only counts and
the store's path.
