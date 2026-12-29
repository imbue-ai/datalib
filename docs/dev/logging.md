# Logging — one store, every process, and how to add a line

The run store: where every log line, invocation and metric lands, who
writes it, how to add a line and how to read it. How a step writes
lines on stderr (pipes, envelopes, flushing, the error tail) is
[`step_protocol.md`](step_protocol.md#stderr-logging).

## One store

Everything any Datalib process says lands in one file,
`<data_root>/system/runs/runs.sqlite` — plain SQLite in WAL mode, so
`sqlite3` opens it. The runner writes it for as long as it runs the
loop; `datalib-http` writes it for the life of the server. The tables:

| table | one row per |
|---|---|
| `processes` | a process that took part (below) |
| `invocations` | an invocation: one process the loop started for one step: one attempt, a retry being the next invocation. What it was started with (`fingerprint`, `reads`, `now`, `verb` for one a job started), its state (`running`, then how it ended), attempt, error, message, exit, start and end. One whose loop died is closed as `stopped` by the next loop |
| `invocation_requests` | an invocation and a request it served: each open request whose scope wanted the step, or the job (a reset, a compaction, the prepare pass) that started it. Request and job rows themselves are in `system/supervisor.sqlite` |
| `log` | a line |
| `invocation_metrics`, `invocation_metric_samples` | an invocation's numbers — the newest value of each series, and a sparse time series of each but the five a step reports once as it ends (`datalib_metrics::REPORTED_AT_END`, what its statements did), whose newest value is all there is. A value the runner keeps for a step it is not running (a consumer's `queued{from=…}`) goes under the step's latest invocation, or under an empty id before it has one |
| `runs`, `step_runs`, `metrics`, `metric_samples` | what builds before invocations recorded, a row per busy period of the loop (a run) and its steps' rows and numbers. Nothing writes them now; readers read them beside the invocations until retention ages them out |
| `store_changes` | a part of the store a reader can depend on (`invocations`, `metrics`, `processes`, an invocation's lines, the runner's and the server's own lines), with a counter each write bumps |

Every stamp is UTC in a `*_utc` column with the offset the clock was
in beside it (`tz_offset`); text order is instant order. A line keeps
its own clock when it had one (a tracing envelope's `timestamp`, a
page's `at`), else the moment the writer saw it.

**Two writers share the file through SQLite's own locking.** A writer
that cannot take the lock waits ten seconds and is handed an error; a
batch that failed that way wrote nothing, so the writer tries it once
more, and if it gives up it logs how many lines went with it. Deciding
what to do with the file at open is exclusive between processes
(`runs.sqlite.open-lock`), and a store that has to be remade is emptied
in place under the file's lock, never deleted, so a reader with the old
file open cannot strand the new writer. `runs_two_process_test` runs
four writers at once and checks that every line reaches the store.

**A reader never waits on a writer**; that is what WAL buys. Recent rows
can sit in `runs.sqlite-wal` until SQLite folds them into the main file,
so copy the store with `sqlite3 … ".backup …"` or `VACUUM INTO`, never
with `cp` alone.

**A reader reads the store in this build's shape, or fails.** Every
reader opens it through `open_reader`, which answers nothing for a root
whose store no process has made yet and refuses one whose
`_datalib_meta` records another shape; the next writer's open runs
its migrations up to this build's shape, or empties it. A reader's SQL error is the route's error, never an
empty answer.

SQLite's file locking is not dependable on a network or file-syncing
filesystem. **A data root belongs on local disk**, not on an NFS or SMB
mount or inside a Dropbox folder.

Retention is `[run_history]` in `config.toml`
([`dag_example.toml`](../../configs/dag_example.toml)): `max_age_days`
for invocations and everything that belongs to one, and `max_runs` for
how many requests (and jobs) their invocations are kept for: an
invocation goes once none of the newest `max_runs` requests it served
is kept. An older build's runs go by the same two. `process_log_days` /
`process_log_lines` are for the lines about no invocation — the
runner's own, the server's and the pages'. Every writer prunes as it
opens the store and every hour after. `disk_usage_days` is for the disk
samples in `system/disk_stats.sqlite`, not this store.

Nothing the loop decides reads this store: which steps are due and
what each last succeeded with are in `system/supervisor.sqlite`. So
losing it loses the logs, metrics and history the app shows, and
nothing else. So a store from another schema version, older or newer,
or one that will not open, is emptied and remade, and nothing is copied
aside: carrying a large store's lines forward took over a minute, and
every process that opens the store waited for it. A writer that cannot
open the store at all is refused at its start with an ERROR saying why,
and nothing is recorded.

## Every line has an author

A log line names the **process** that wrote it (`log.process_id` →
`processes`), and the process row carries what a line should not
repeat: which program it was, when it started and ended, how it ended,
and the commit it was built from — what a line's `filename` and
`line_number` are relative to.

| `process` | what | who records it | ends when |
|---|---|---|---|
| `dag` | a process running the loop (`datalib-pipeline serve`, or a `datalib-pipeline` verb), for the lines it writes about itself and the ones it writes about a step at rest | itself | when it stops |
| `step` | one attempt of one invocation, `invocation_id` naming it — a streaming consumer is invoked once per producer checkpoint, each invocation's first attempt `attempt 1` | the runner, at spawn and at `wait(2)` | `exit_code` or `signal` |
| `http` | a launch of the server, and what its applets said | itself | it cannot see its own end |
| `applet` | one start of one applet, its config id in `applet`; it writes no lines, which stay the server's | the server, at spawn and when it stops or reaps it | `exit_code` or `signal` |
| `ui` | one load of the app in one browser tab | the server, on the page's behalf | the page says so on `pagehide` |

A process that was measured also carries **`peak_rss_bytes`**: the most
resident memory it and everything below it held. The runner fills it
for a step's attempt from the step's `rss_peak_bytes` series, and the
server for an applet from its own sampling every five seconds. Each
writes the row again as the peak rises, so a process whose watcher died
still leaves its peak so far. To ask which process held the most:

```sh
sqlite3 <root>/system/runs/runs.sqlite \
  "SELECT process, COALESCE(step, applet), attempt, peak_rss_bytes / 1048576 AS mib
     FROM processes WHERE peak_rss_bytes IS NOT NULL
    ORDER BY peak_rss_bytes DESC LIMIT 20"
```

An applet's row has no lines, so the retention that prunes the server's
lines prunes it too, `process_log_days` after it started.

A line also keeps its **subject** — `invocation_id`, `step`, `attempt`
— which is not the same thing: the runner's line "step X failed" is
authored by the runner and about step X's invocation. A line about a
step also carries the step's `group_id`, so a source's lines can be
read together whatever step wrote them. A line an older build wrote
names its run in `run_id` instead of an invocation.

The commit belongs to the process, not the store, because lines from
different builds sit in one file. It comes from the
`DATALIB_GIT_HASH` environment variable, else a `git-hash` file beside
the binaries, which a release carries; the process logs which at boot
(`build commit read from …`). One with neither warns and records
nothing, and the log's source links point at `main`. A step attempt's
commit is the `version` its program reports in a `capabilities` event
(`step_protocol.md` §"stdout: the event protocol"): `datalib-step`
reports the commit it was built from, and a program that reports none
has none. A page has the server's.

## Where a line comes from

| you are writing | do this | it becomes |
|---|---|---|
| Rust in the runner or the server | `tracing::info!(target: "…", key = value, "the sentence")` | a row with `target`, `msg`, and the keys as a JSON object in `fields`; `filename` / `line_number` added |
| the runner, about a step — which requests an invocation was started for, a checkpoint sealed, why an invocation ended badly, a hint | nothing — the runner writes these itself | `target:datalib_dag::runner` under the step and, while it runs, its invocation, with the runner as author |
| Rust in `datalib-step`'s steps | the same `tracing` call | a JSON envelope on the step's stderr, which the runner unwraps into the same columns; the line's own timestamp wins |
| Rust in an applet (`datalib-applet`) | the same `tracing` call | a JSON envelope on the applet's stderr, which the gateway logs again as the server's line at the envelope's level: `target:datalib_http::applets`, with `applet` naming it and the applet's own target and fields in `applet_target` and `applet_fields`. The row's `filename` / `line_number` are the gateway's; the applet's are inside `applet_fields` ([`applets.md`](applets.md)) |
| a custom step, any language | print a line on stderr (or a non-event line on stdout) | an `info` row with `stream` set; the last lines before a non-zero exit also become the step's error |
| the server, per request | nothing — the server logs every request | `target:http.request`: method, path, query, status, `ms`, `rows_read` and `bytes` (below), the `page` that asked, and the `card` and `card_type` when a card asked (`ui.card_open` says what source that card ran). These are pages asking this server, not traffic off the machine. `debug` when it succeeded and only read (below), `info` for what changes something or was refused, a 503 among them (an applet's "not now" while an upgrade rebuilds the store it reads), `warn` for any other 5xx |
| Rust that reaches a web service | nothing: every request goes through `datalib_etl_web::http`, which says so | `target:http.outbound`, whose lines start `outbound:`. One `debug` line per request, with its `url` (no query), `status` and `duration_ms`; and at `info`, per host, a line at the first request, one a minute while it goes on, and the whole at the step's end. A remote image a download fetches through `datalib_remote_fetch`, and a map tile the server fetches through it (`http/src/map_tiles/`), is an `info` line naming its host alone. A request played back from a test's tape is not outbound |
| the UI | `track("name", { …fields }, { level, msg })` from `ui/src/telemetry.ts` | `target:ui.name` under the page's own process, with the page's clock; batched, `keepalive`, never throws |

**A request line says what it read and what it answered with.**
`rows_read` is how many rows the request's SQL statements returned to
the code that ran them, and `bytes` the size of the answer, so a request
that reads 31,000 rows to send 5 KB shows it on one line; what SQLite
walked to find those rows is the heavy-statement line's business. The
checks an open of a store makes count too, some hundred rows. An
applet's reads are in its own process: it counts them and says so in an
`X-Datalib-Rows-Read` response header, which the gateway takes off and
writes on its own line. `rows_read` is left out when the applet does not
say, and `bytes` when the answer is a stream of unknown length. The count
follows the request's `tracing` span (`datalib_sql_work::counted`), which
sqlx carries to its own threads; a handler that reads on another thread
wraps that work in `datalib_sql_work::with_count`, or its rows are not
counted. Work a request leaves to a background task belongs to nobody's
line. What reads the most:

```sh
sqlite3 -readonly <root>/system/runs/runs.sqlite \
  "SELECT json_extract(fields, '$.path') AS path, count(*) AS requests,
          max(json_extract(fields, '$.rows_read')) AS most_rows,
          max(json_extract(fields, '$.bytes')) AS most_bytes
     FROM log WHERE target = 'http.request'
    GROUP BY path ORDER BY most_rows DESC LIMIT 20"
```

Adding a UI event is one word in the `PageEventName` union and the
call; the server files any word. Uncaught exceptions, route changes
and every toast shown (`target:ui.toast`, its text as the line, at its
level) are already tracked. A toast or an uncaught exception that a 503
answer raised is an `info` line, though it shows as an error: the
server said "not now" (`isNotNow` in `ui/src/apiError.ts`).

So are the two waits a person sits through most. `ui.search_answered`
is a search card's rows reaching the screen; `ui.doc_shown` is a
document's body drawn in its frame. Each line has `ms`, `outcome`
(rows, refused or failed for a search; shown or failed for a document)
and `trigger`: `open` counts from the card opening, `search` from the
card asking a search it has not shown. A wait of two seconds or more is
a `warn`, so `target:ui.search_answered min_level:warn` in the log card
lists the slow ones. On a page in the background, which draws nothing,
the wait ends when the answer arrives and the line says `hidden`.

**Levels** are `trace` … `error`. The level a root logs at is
`log_level` at the top of its `config.toml` — `trace` when it does not
say — and it applies to Datalib's own crates (the server's `http.*`
targets included) in every process of that root: the server reads it at
launch (a change takes a restart), the runner for each tick that starts
an invocation, and each step gets the resulting filter as `RUST_LOG`. Third-party crates follow it
down to `info` and no further, and the noisy ones (`sqlx`, `hyper`,
`html5ever`, …) stay at `warn` or above. A `RUST_LOG` set where a
process was started wins over all of that.

The store keeps every level it is handed — `debug` is where a doltlite
commit or a batch of rows goes — and the log card opens at
`min_level:info`, so the lower levels are there when asked for. Little
emits `trace`: a step's progress ticks, so a log with none is normal.
The server's `debug` lines in ordinary service are a page reading what
it draws — any `GET`, the few `POST`s that only ask (chiefly
`/api/entities`), a layout saved under `/api/ui/state/`, a refetch on a
`root` frame — and the disk walk (`usage: walked the data root`), every
five seconds while a sync runs. So the card's default view of a request
is one that changed something, went wrong or left the machine. A
`GET /api/manage/rows` that takes a second or more also writes an
`info` line, "the Manage rows were slow to assemble", splitting its
time between its parts.

**A slow statement is `debug`, and the attempt's end sums them.** sqlx
warns of every statement over a second, and a render over a big store
is one such read per batch. The runner keeps each at `debug`, out of the
step's count of warnings, and writes one `info` line as the attempt
ends: how many, how long in all, and the statement most of the time
went to, in `top_statement`. Under five seconds in all, that line is
`debug` too. The server and its applets, which never end, keep sqlx's
own `warn`.

**A heavy statement is summed the same way.** Every binary counts what
each SQLite statement did (`datalib_sql_work`): the steps SQLite's engine
ran, about three for each row it walks, and the rows the statement
answered with. One that ran 100,000 steps or more, and 100 or more for
each row it answered or each value it was handed (`inputs`: every bound
parameter, and every key of a set bound as one, which a `json_each(?)`
gives it and an index looks up one by one whether it finds it or not;
a 500-row upsert that changes nothing answers no row but was handed
every value of every row), writes a `warn` line under the target
`datalib::sql_work`: the `statement`, the `file` it ran on, its
`params` by shape (`text(12)`, `json[9577]`, `int`), the first 64 and how many more, SQLite's
counters, `fullscan_steps` among them, and in `loops` each loop with
the rows it visited, which says which one did the walking. Work, unlike time, does not
change with a cold disk, a lock or a busy machine, so such a line is a
plan to look at: a missing index, or one that does not narrow the
search. A statement whose job is to walk what it keeps (the retention of
this store's own lines) carries `/* walks by design */` and writes none.
The runner keeps each at `debug` and writes one line as the
attempt ends, naming the statement that did most of the work and its
file; under ten million steps in all, that line is `debug` too. A bound
value can be anything, a secret included, so the line names its shape;
`DATALIB_SQL_VALUES=1` writes the values in place, for a session on
one's own library; add `DATALIB_CHILD_ENV=DATALIB_SQL_VALUES` for it to
reach the steps and applets too.

**A statement that is still running says so.** The lines above are
written when a statement ends, so one that takes half an hour would
leave the log silent for all of it. Once a statement has run for thirty
seconds, its process writes an `info` line, `a statement is still
running`, under `datalib::sql_work`, and again each time it has run
twice as long as when it was last said: at 30 s, one minute, two, four
and so on. The line has `sql` (the statement's name, below), the `file`
and `elapsed_secs`, and neither its text nor its values. The time counts
what the statement waits for, so a lock another process holds, or code
that is slow to take its rows, shows here too. Every process that counts
its statements does this, from a thread of its own
(`datalib/backend/sql_work/src/running.rs`, whose header says which runs
it misses). What is stuck now:

```sh
sqlite3 -readonly <root>/system/runs/runs.sqlite \
  "SELECT ts_utc, step, json_extract(fields, '$.sql') AS statement,
          json_extract(fields, '$.elapsed_secs') AS seconds
     FROM log WHERE target = 'datalib::sql_work' AND msg = 'a statement is still running'
    ORDER BY seq DESC LIMIT 20"
```

**What every statement did is counted under its name.** Every statement
Datalib runs carries a name (`sql!("runs.count_tables", …)`,
`datalib/backend/sql`; AGENTS.md §"Every statement is a named `Sql`"),
and `datalib_sql_work` adds up each run of it, by that name: how often
it ran (`runs`), the rows it returned or changed (`rows`), the rows its
loops visited to find them (`rows_scanned`), its time (`micros`, and the
slowest run's), and per loop, as SQLite explains it, the rows that loop
visited: `SEARCH datalib_nodes USING INDEX nodes_by_document
(document_uuid=?)`, which names the index it read, or `SCAN t`, which
read the whole table. A statement SQLite or doltlite runs on its own
inside one of ours (FTS5 keeping its tables, doltlite reading its
catalog) carries no name, and is counted as `untagged:` and its first
word; so are sqlx's own `BEGIN`s and `PRAGMA`s. A statement run while
the log writes a line is the log's own, and counted nowhere. Where it
goes:

| who | where |
|---|---|
| a step | its metrics, as it ends: `sql_runs_total`, `sql_rows_total`, `sql_rows_scanned_total` and `sql_microseconds_total`, each labelled `sql=<name>`, and `sql_loop_rows_scanned_total{sql, loop}` (`datalib_metrics`) |
| the server, per request | the request line's `sql_ms`, its statements' time in all; and on a line at `info` or above, or a request that took a second or more, its `sql` field: the request's own statements, or what its applet sent in `X-Datalib-Sql-Work`, as JSON by name, the loops left off a large one. A page's polls are `debug` lines about once a second, and their statements would be most of the log |
| the server and its applets | `GET /metrics`, as `datalib_sql_*{process, sql}`: the server's own since it started, and each applet's summed from the answers it sent through the gateway (below) |
| the runner | one `debug` line under `datalib::sql_work` each time the loop has nothing left open or running, its own statements since it last had none in `statements` |

The rows a loop visited are SQLite's scan statistics
(`SQLITE_ENABLE_STMT_SCANSTATUS`, in `third-party/doltlite/BUILD.bazel`),
which time each opcode too: a scan bound by SQLite's own loop ran some 5%
slower for them on an M-series mac, and a store's pages cost far more
than the loop on any real statement. A metric's `labels` column is its
labels as one string, `k=v` pairs joined by `,` in key order, so a
statement's series is labelled `sql=<name>` and a loop's
`loop=<loop>,sql=<name>`. What a statement's work was most of, once a
sync is over:

```sh
sqlite3 -readonly <root>/system/runs/runs.sqlite \
  "SELECT step, substr(labels, length('sql=') + 1) AS statement, value AS microseconds
     FROM invocation_metrics WHERE name = 'sql_microseconds_total'
    ORDER BY value DESC LIMIT 20"
```

**A migration says so from its start.** A step run to migrate its store first
says `migrate: updating the raw store for this build; nothing is
downloaded`, as a line and as its status. Each rung then says, before
it runs, which version the migrations start and end at and how big the store is —
`migrating the store (13.0 GB) from version 7 to 9, now version 8:
<its name>` — and `migrated`, with its `ms`, after. A rung written as
several statements says `migrating: statement 3 of 4: <what it does>`
before each. Every one of these is the step's status too, so the
Manage row says which rung and statement is running.

**A render says where its time went.** Every render ends with one line,
`organized in 4.2s`: what it built, why everything if it was everything,
and its `owing_ms`, `building_ms` and `writing_ms`. The next batch is read
while one is written, so these add up to more than the whole.

**The index step says which pass it is in.** After each source's
keywords, `unified_grid_and_search_index` makes two passes over the
whole search index: it removes the sources no longer searched, then
deletes the vectors no chunk names, once enough chunks have been
discarded to be worth looking. Each is the step's status while it runs,
and each ends with a line of its own with its `took_ms`, whether or not
it changed anything.

## What is not a log line

- **Anything about a record** — a fetch that failed, a render that could
  not project a field — is a **problem** row, kept in the store of the
  step that found it
  ([`step_protocol.md`](step_protocol.md#problems-what-you-could-not-do)).
  A person sees it there; a `warn!` reaches nobody who is not reading
  the log, so do not write one beside a problem. The step logs what is
  new, once, at its end: one `problems_recorded` line per kind of
  problem (reason, rule, field) with its `count`, at its loudest
  row's severity (`error` or `warn`), and never
  a row's `sample` or key, which hold the record's own contents. A row
  that says what it said last run is not news and says nothing in the
  log. A writer that stores a row it made, new or changed
  (`ProblemRow::is_news`), calls `datalib_problems::note_recorded`.
- **A number** — rows written, requests made, queue depth — is a
  `metric` event, not a sentence with a number in it.

## What a line may carry

The log is the person's own and stays on their machine, under their
data root, beside the mirror it describes. So a line may carry whatever
helps someone work out what happened: a search they typed, a file path,
a record's subject, an account's name.

- **Never a secret**: a token, a password, a cookie, an API key. Do it
  by construction, not by scrubbing a pattern out afterwards: print a
  URL as a `ShownUrl` (scheme, host, path), since a signed URL carries
  its credential in the query, and that includes a remote image's URL,
  whose query can be its sender's tracking token. The request log drops
  `?token=`.
- **The home directory is written `~`** in every line's message and
  fields and in a step's error, where lines enter the store, so you
  need not do it yourself. It only matches a whole path prefix:
  `/Users/alice` stays when the home is `/Users/al`.

Because a log can hold a person's data, it is theirs to share: before a
log goes into a public issue, the person reads it first.

## Reading it

**In the app.** The log is a card, `logView({ run, step, launch })`,
where a run is a request or a job (or a run an older build recorded).
**Logs** in the status bar opens it on everything (the picker holds the
runs, the runner, this server's launch and earlier ones, and the pages
of the app); with a run picked, a second picker holds its invocations
(an older build's run: its processes), and a source's card lists
each step's invocations in the run it shows.
On the Manage screen, **Show step log** on a step's menu opens its
newest invocation in the run it served, as does a double-click on a
Failed row. A double-click,
Enter or "Open this line" opens `logLineView(seq)` beside the card: the
whole message, the fields as a tree, the source link at the process's
commit, both clocks. The grid shows Time, Step, Level, Stream, Source,
Message and Fields; the grid menu at the top right shows the hidden
ones (invocation, run, process, commit, thread, target, group).

The search bar takes the grammar every grid shares
([`searching.md`](../user/searching.md)): the keys are the columns —
`invocation`, `process`, `step`, `group`, `level`, `stream`, `target`,
`thread`, `msg` — plus `process_id` and `attempt`, `run:` (the lines of
a request's or a job's invocations, or of an older build's run, by its
id), `min_level:warn` (this level and above) and `commit:0fc29cb`
(prefix). The pickers above the grid write `run:`, `invocation:`,
`process_id:`, `step:` and `attempt:` into the query, and clearing it
shows the whole store. The card tails while what
it shows may still be writing.

**Over the API** (`Authorization: Bearer <token>`, the token being
`<root>/system/api-token`):

```
GET /api/processes?run=&process=&limit=       the authors, newest first
GET /api/runs?step=&limit=                    requests, jobs and old runs, newest first
GET /api/runs/{run}/invocations               a request's or job's invocations
GET /api/runs/{run}/steps                     each step's newest invocation in it, with its numbers
GET /api/runs/{run}/log?step=&after_seq=&limit=  its invocations' lines, oldest first
GET /api/log?q=&limit=&after_seq=|before_seq=  lines, oldest first
GET /api/log/{seq}                            one line, with its process row
```

A step's numbers in `/api/runs/{run}/steps` and `/api/dag` leave out what
its SQL cost, which is most of the rows the store holds; read that with
the `sqlite3` command above, or from `GET /metrics`.

On `/api/runs`, a run an older build recorded has `"old": true`. On
`/api/log`, `q` is the whole of what is asked, in the search bar's
grammar (`process:http` is what the server itself said: its sync loop,
the applets, requests that failed); any parameter but `q`, `limit`,
`after_seq` and `before_seq` is refused. With no cursor the answer is
the newest `limit` lines; `before_seq` pages back from the oldest one
held, and `after_seq` is the tail cursor: remember the last `seq`, ask
again on the live stream's `table_changed: log` frame.

**From a shell**, since it is plain SQLite:

```sh
sqlite3 <root>/system/runs/runs.sqlite \
  "SELECT l.ts_utc, p.process, l.level, l.target, l.msg
     FROM log l LEFT JOIN processes p USING (process_id)
    ORDER BY l.seq DESC LIMIT 50"
```

### After a large sync

When to read a real root's run store, and what to write down:
[`testing.md`](testing.md) §"Auditing a real sync's logs". The run
store and the grid index (with the search index's `search_*` tables)
are plain SQLite: open them with `sqlite3 -readonly`. Invocations are
in `invocations`, and which request each served in
`invocation_requests`; the requests are in `system/supervisor.sqlite`.
Where each question shows, one row per line to look for:

| question | where it shows |
|---|---|
| how long each step really took | `invocations`, one row per process, `started_at_utc` to `finished_at_utc` |
| why an invocation started | its first line, `started for <request ids>`, and those requests' rows in `supervisor.sqlite` (`opened_by`, `roots`) |
| did a render redo everything, and why | `everything_because` of its `msg LIKE 'organized in %'` line, which names the settings that changed; absent when it built only what changed |
| did the index re-key more than the sync changed | `"the source's keywords are done"`, one line per source the index step re-keyed: a `put` far above what the sync changed means its documents' content churned |
| did an incremental render stay small | the same line: `units` (how many of each function's were built) far above `raw_changes` is a fan-out |
| did a download stay small | its `the download is done` summary, compared run to run |
| where a render's time went | the same line: `owing_ms` (finding what to build), `building_ms` (reading and building) and `writing_ms` |
| who a step reached | `target = 'http.outbound'` at `info`: per host, at the first request, each minute and in all |
| where a download's time went | `event = 'http_request'` (`debug`), one line per request with its `url` (without the query), `status` and `duration_ms`. Summed per ten minutes, a sum close to the wall time means one request at a time. A Slack download also logs each batch of threads and of files with its `elapsed_ms` |
| where a SQLite file's mirror spent its time (Lightroom, Apple Photos, Apple Messages, Beeper, WhatsApp) | `msg = "sqlite_mirror: where the mirror's time went"`, one per file mirrored: `snapshot_by` (`vacuum_into`, `file_copy`, `none`), `gc_ms`, `snapshot_ms`, `tables_ms` and the three `slowest_tables`; `msg = 'sqlite_mirror: copied a table'` (`debug`) for each table's `rows` and `elapsed_ms`. Lightroom adds `lightroom: unpacked the backup's catalog` and `lightroom: committed the mirror`, each with `elapsed_ms`; the backups folder's hashing is `file_changes_scan`'s lines |
| how fast an embed ran | its last line, `the search index's embeddings are done`: its chunks and KB per second |
| what rate limits cost | `msg LIKE 'HTTP 429%'`, with its `retry_after_ms` |
| would the ETA have been right | `event = 'eta_shown'` (`debug`): what a running step's Manage row showed, once a minute. `invocation_metric_samples` for `queued` and `done_total` say why: a flat `queued` while `done_total` climbs never converges, and a jump in `done_total` is free work inflating the pace |
| is a migration repeating | `msg = 'migrated'` per store, across runs (above, "A migration says so from its start") |
| what is slow to read | `msg LIKE '%slow statement%took %'`, one line per attempt (`top_statement`, `total_ms`), and `msg LIKE 'slow statement%'` at `debug` for each (`db.statement`, `elapsed`); above, "A slow statement is `debug`". Also `GET /api/manage/rows` request times, and the size of each `-wal` beside its file |
| which statements walk many rows for few | `msg LIKE '%heavy statement%did%'`, one line per attempt (`top_statement`, `top_file`, `top_params`), and `target = 'datalib::sql_work'` for each; above, "A heavy statement is summed the same way" |
| which requests read far more than they answer with | `target = 'http.request'` (`debug`): `rows_read` beside `bytes`, and the query under "A request line says what it read". A high count is right for a cache loaded whole; the ones to look at answer with little |

### From outside the app

`GET /metrics` serves the numbers in Prometheus's text exposition
format, which Prometheus, Grafana's agent and an OpenTelemetry
collector's Prometheus receiver all read. It is behind the API token
like every route, so a scrape sends it as a bearer token:

```yaml
scrape_configs:
  - job_name: datalib
    static_configs: [{ targets: ["127.0.0.1:8731"] }]
    authorization: { credentials_file: <root>/system/api-token }
```

What it serves, each name in Prometheus's `<namespace>_<subsystem>_<name>`
form: `datalib`, then what the series is about (`step`, `tree`, `disk`,
`applet`), then the measure. `step` names the subject, a step of the
config; it says nothing about which program the step runs.

- **`datalib_step_<name>`**: every series a step the config declares
  has reported, its newest value from the last invocation it reported
  in, labelled `step`, `group` and the series' own labels. One whose
  name ends in `_total` is a counter, anything else a gauge
  ([`step_protocol.md`](step_protocol.md#stdout-the-event-protocol-optional)
  has the naming rules). A step's counters start again from zero each
  invocation, which a scraper reads as a counter reset.
- **`datalib_step_state{state=…}`**: 1 for the state the sync loop last
  put the step in, 0 for the others — `running`, `failed`, `off`, …
- **`datalib_step_last_success_timestamp_seconds`**: for an alert on a
  source that has not synced in a day.
- **`datalib_tree_bytes{tree=…}`** and **`datalib_root_bytes`**: what
  the usage sampler last measured.
- **`datalib_disk_free_bytes`**, **`datalib_disk_size_bytes`**,
  **`datalib_disk_pause_below_bytes`**, **`datalib_disk_resume_at_bytes`**
  and **`datalib_disk_low`**: the data root's disk and the config's
  `[disk_space]` floor
  ([`dag/README.md`](../../datalib/backend/dag/README.md#when-the-disk-runs-low));
  `datalib_disk_low` is 1 while the disk is under the floor and the
  loop starts no step.
- **`datalib_sql_runs_total`**, **`datalib_sql_rows_total`**,
  **`datalib_sql_rows_scanned_total`**, **`datalib_sql_microseconds_total`**
  and **`datalib_sql_loop_rows_scanned_total`**, labelled `process`
  (`datalib-http`, or `applet:<id>`) and `sql`, the statement's name
  (and `loop`): what the server's own statements and each applet's have
  done since the server started, summed from each answer's
  `X-Datalib-Sql-Work` header. A step's are its `sql_*` series above.
- **`datalib_applet_rss_bytes{applet=…}`** and
  **`datalib_applet_rss_peak_bytes{applet=…}`**: the resident memory of
  each running applet and every process below it, read every five
  seconds, and the most since it started. A step's own memory is its
  `rss_bytes` series.

Its history starts when something begins scraping; the app's own views
read the run store, which has every invocation it keeps. Labels are step and
group ids and what a step labels its series with (a table name, a
producer, a statement's name and plan), never a record's contents. Log lines do not go out this way.

## Rules

For anyone adding a line, an event or an endpoint:

- **Fields, not interpolation.** `job = %id, "claim failed"` is a
  `fields.job` anyone can filter and group on; `"claim failed for
  {id}"` is a sentence. And a sentence, always: a line whose only
  message is an `event = "name"` is found by neither a `msg:` search
  for words nor one for the name. Keep `event` as a field beside the
  sentence where a name helps.
- **A field is a value, not a `Debug` rendering.** `?opt` puts
  `Some(Origin)` in the store, which nothing can filter on; write
  `opt.map(Reach::as_str)`, `.as_deref()`, or `%list.join(",")`. A
  fixture test fails on a `Some(`, a `None`, a `Struct { .. }` or a
  `["…"]`, on a line with no target, on a step process with no end, and
  on one message repeating past a ceiling in one attempt at `info` or
  above.
- **One request or one record is `debug`.** A line per page, thread or
  batch is hundreds at `info` on a real sync. Say what it came to, once,
  at the end.
- **Say a standing fact once.** What is still true on the next run is a
  `problems` row, which a person sees as long as it holds; the log says
  when it became true.
- **Say what happened, not who is saying it.** The `target` column
  already names the module: `"opening the store"`, not
  `"doltlite_raw::open: opening {store}"`. A fan-in that runs once per
  producer checkpoint says one line per process about what it found, and
  its per-source lines are `debug` unless that source moved.
- **A stamp you mint is UTC + offset**, never a bare local time
  (`IsoOffsetTimestamp::now_local().to_utc_and_offset()` in Rust,
  `nowIso()` in the UI).
- **A step flushes per line**
  ([`step_protocol.md`](step_protocol.md#stderr-logging)).
- **A response that is the log must not write the log.** The card
  refetches on every `log` frame; a request line for `/api/log` would
  move the store, which is the frame, which is the next request. The
  request log skips `/api/log` and `/api/runs/{run}/log`; a new
  endpoint that serves log rows joins that list
  (`http/src/request_log.rs`).
- **A loop that gets past that rule is counted.** A fetch the page
  makes while handling a live frame sends `X-Datalib-Cause`, the
  frame's chain length, and the server stores a nonzero one as
  `fields.chain`. At 5, and again at 50, 500 and so on, it writes a
  `warn` with target `http.loop` naming the endpoint and the page:
  search `target:http.loop` to find one.
- **A card off screen gets no frames.** A card that subscribes with
  `subscribeLive(handlers, { onScreen: el })` has its frames held while
  `el` is off screen and delivered, once each, when it is back. Every
  card that refetches on a frame passes its root element.
- **A tab the server refuses goes quiet.** A tab left open across a
  restart holds the old token, so each request it makes is a 401 and a
  request line. The live stream backs off (1 s, doubling to 30 s), and
  the first 401 from `/api/` ends the tab's session with one toast.
