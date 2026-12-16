# Linear: how the download works

The `linear` source copies one Linear workspace through Linear's
GraphQL API (`https://api.linear.app/graphql`). It is download-only
(`ingest_only!` in `datalib_step/src/dispatch.rs`). Each kind of
Linear object gets its own table of `(id, payload)` rows, keyed by
Linear's id. The payload is the object as the API returned it. How to
sign in, the options, what is left out, and each table's columns are
on the source's page,
[`docs/user/sources/linear.md`](../../../../../docs/user/sources/linear.md)
(`datalib-step help linear`); this file is how the download works.

Linear is built into latchkey, and browser sign-in works; Linear
reports what it stores as an API key.

## What is copied

`ingest/fields.rs` lists the fields each table asks for, and those left
out on purpose. A reference to another object is asked for as `{ id }`
only, so a record changes only when its own fields change.

## Choosing teams and projects

Teams and projects are matched in `ingest/selection.rs`. The wizard's
pickers load both lists from the live workspace (`probe.rs`).

## Incremental updates

**The first run copies everything. Every run after it reads only what
changed.** The cost of a later run depends on how much changed, not on
how big the workspace is.

Two kinds of table, two ways of keeping up:

- **The small lists are read whole every run.** Projects and cycles
  carry progress series that Linear recalculates from their issues,
  weekly or whenever one of those issues changes, and the project's own
  `updatedAt` does not move. Re-reading
  them costs about 20 requests. The sidecar is stamped only the first
  time a row is seen (`Stamp::FirstSeen`), so re-reading an unchanged
  row commits nothing.
- **The big connections are walked newest first** (`ingest/walk.rs`).
  Each one is asked for `orderBy: updatedAt`, which Linear returns most
  recent first. Every page is stored together with a `coverage` span:
  the stretch of `updatedAt` stamps the walk has read. What is left to
  walk is every stretch no span covers, newest first:
  - A first run walks from now back to the oldest record.
  - Every later run walks from now down to the top of what earlier runs
    covered. On a quiet day that is one page per connection.
  - A run that stopped part-way (a stop, a failed page, a spent budget)
    left a span ending where it stopped. The next run first reads what
    is new since, then finishes the stretch below.

  A record already held at the `updatedAt` it is listed at is not
  written again (`held_version` in its sidecar). An issue's history
  beyond the 50 entries that come with it is fetched only for an issue
  that changed.

Linear's budget is 2,500 requests and 3,000,000 complexity points an
hour per user. No single query may cost more than 10,000 points. The
largest page here (50 projects with their members) costs about 2,400.

### Linear's rate limit

Each budget is a leaky bucket: it holds up to the hourly limit and
drains at the hourly rate, about 0.7 requests and 830 points a second.
A request past either is refused with HTTP 429, a GraphQL error whose
`extensions.code` is `RATELIMITED`, a `Retry-After` in seconds, and
`X-RateLimit-*` headers. (A `RATELIMITED` error under another status
is read the same way.) Since the bucket drains continuously, the wait
is how long until there is room for this one request: about a second
for the request budget, up to about 12 seconds for the most complex
query allowed.

What the download does with a refusal (`linear_retryability` in
`ingest/client.rs`):

- **A `Retry-After` in seconds is waited out exactly, however long**,
  and the request is sent again. The shared retry loop caps every other
  source's wait at ten minutes; Linear asks for its wait uncapped
  (`Retryability::RetryAfterUncapped`), since sending before the named
  time only meets another refusal. A stop still ends the wait at once.
- **A refusal with no `Retry-After` in seconds** ends the run, since
  nothing says when a retry would be admitted. What the run fetched is
  kept, the step ends `incomplete` with a `rate_limit` problem, and the
  next sync carries on from where this one got to (see §"Incremental
  updates").

A query past 10,000 points is not a rate limit: Linear answers HTTP 400
with `INPUT_ERROR` ("Query too complex"), and waiting never admits it.
It fails as any other error does: the list or walk that page belongs to
stops there for this run, with a `listing:` problem.

### Linear's own failures

Linear documents no failure as worth retrying, and its SDK retries
nothing. Its SDK reads an HTTP 500 as an internal error, 502 to 504 as
a network error, and an error whose `extensions.type` is
`"internal error"` as Linear's own failure. The download handles them
this way (`linear_retryability`):

- **502 to 504** are retried by the shared loop until the source's
  `download_params` give-up bounds are spent, as for every source.
- **A 500, an unassigned 5xx (509, or 512 and above), an error
  typed `"internal error"` or coded
  `INTERNAL_SERVER_ERROR` under any status, and a 200 that is not
  JSON** (an HTML error page) are sent again up to two more times, a
  few seconds apart (`Retryability::Unexpected`,
  [`data_architecture_ingestion.md`](/docs/dev/data_architecture_ingestion.md#error-handling)).
  When the third send fails the same way, the page fails as it did
  before these retries: a `listing:` problem, and the run goes on.
- **An error marked `extensions.userError: true`, and every 4xx**, is
  not sent again: it would fail the same way.

### One transaction between two seals

The whole run writes through one `datalib_etl::raw_store::Batch`,
committed only when a checkpoint is due and at the end; why, and what a
transaction costs, is in
[`etl/README.md`](../../README.md#what-a-write-costs-the-transaction-is-the-unit-and-the-key-decides-the-size).
It matters here because Linear's ids are random, so each page lands all
over each table: a transaction per page made a first run's store about
five times larger (1.22 GB against 239 MB).

### Why the walk pages by stamp, not by cursor

Each page asks for records updated at or before the oldest stamp on
the page before it. It does not use Linear's `after` cursor. A record
edited mid-walk moves to the top, since its `updatedAt` only grows. A
bound on the stamp cannot skip a record when that happens, and the
moved record is read by the next run. Both ends of a bound are
inclusive, so the record at a page boundary is listed twice and written
once. The cursor is used only when a whole page shares one stamp, which
would otherwise leave the bound nowhere to go.

### When the selection changes

Coverage is kept per selection: the scope is `<table>:<key>`, where the
key is `all` or a hash of the chosen team and project ids. Choosing
different teams therefore walks the new selection from the top. Records
already held at their version are listed but not rewritten, so the cost
is requests, not writes.

## Volatile fields

Fields that move without anyone editing the record are volatile
([`etl/README.md`](../../README.md#volatile-fields-split-them-out-dont-diff-them)):
`updatedAt`, which a comment, a board drag or a sub-issue moves; sort
orders, which move when someone drags a neighbour on a board; progress
series and counts; and a project update's `isStale`, which turns true
with time alone. Each table's list is beside it in
`ingest/schema_raw.rs`, and the page names them. Unordered id lists
are sorted in `db::canonicalize`.
