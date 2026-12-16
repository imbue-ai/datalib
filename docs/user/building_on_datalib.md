# Building an app on Datalib

This guide is for an app that reads a person's mail, chat or calendar
through Datalib instead of calling Gmail, Slack or Google Calendar
itself. Datalib keeps a local mirror of each source, and your app reads
the mirror. The app's job shrinks to three things: ask for a sync when
it wants fresher data, read what is there, and, if it derives data of
its own, do that as a step in Datalib's pipeline so it runs whenever
the mirror moves.

The payoff is real. The Today app (a list of what you owe people,
built from Gmail, Slack and Google Calendar) moved its data gathering
onto Datalib. On the same 11 work items it went from 46 live API calls
in 17.1 s to 1 call in 1.7 s, and the records it saved were
byte-identical to the ones the API path produced.

Read [`agent_user.md`](../agent_user.md) first for the data root's
layout and the commands. [Reading the raw stores](raw_stores.md) says
what each source's tables hold. This page answers the questions an app
meets after that.

## The mirror or the service's API

Datalib is, for now, about getting your data out of its silos en masse.
It can also take a targeted part of a source: only recent history
(`since`), particular Slack channels (`channels`), particular mail
labels (`only_extract_labels`). Some things make less sense to build on
it:

- An app designed around always asking for the latest content may do
  better querying the service's API directly. The mirror is only as
  fresh as its last sync.
- An app that publishes (sends a message, files a label, makes an
  event) must use the API to do so. Datalib only reads.

Many apps successfully combine the two, say reading history in bulk
from the mirror and using the API for the newest items and for every
write. Datalib is designed for this: a raw store re-uses the service's
identifiers, so an id from an API response finds its row in the mirror,
and a row in the mirror names what to send the API. A few ids are
normalized on the way in, such as Gmail's, which are padded to 16 hex
digits; the "Which id is which" table on each source's page, under "The
raw store" ([the pages](getting_your_data.md#sources)), gives the
mapping. [When to ask the service
instead](#when-to-ask-the-service-instead) lists, source by source, what
the mirror does not hold, and [Your app's own
writes](#your-apps-own-writes) says how a write reaches it.

## Keeping what your app adds: a sidecar store

**Extend the raw stores from beside them; never modify them.** To
annotate or extend what a source downloaded (a tag, a score, a field
you extracted), don't write to `<group>/ingest/entities.doltlite_db`.
Each raw store has one writer, its `ingest` step: a writable session's
commits are overwritten by the next sync without an error, and a
transaction left open stalls the sync.

Instead, create a parallel store of your own, a *sidecar*, whose rows
refer to records by their primary keys in the raw store (Slack's
`messages.id`, Gmail's `emails.id`). Those keys are meant to be stable,
so a row of yours stays attached to its record as the mirror syncs. Two
things to allow for:

- A record can leave the mirror for a while or for good: a reset empties
  the store until the next sync brings the records back, and a windowed
  calendar drops events the window has moved past. Treat a key with no
  row as "not here now", and keep your row.
- A rare migration changes what an id looks like, as when v0.46.0 changed
  Gmail's thread ids from decimal to hex. The release notes list every
  one under "Changes to the raw stores".

A sidecar can be doltlite, plain SQLite or any other backing store. **We
recommend doltlite** for its version control: every commit is kept, so
you can see what changed and when. You can always delete history you
have, but you can't recover history you never kept. `datalib-doltlite
<file>` creates one; commit each change with `SELECT dolt_commit('-Am',
'<what changed>')`, and keep to one writing process per file.

Where it lives depends on whether it can be rebuilt. Data computed from
the mirror belongs in a step's own tree ([Your app's derived data as a
step](#your-apps-derived-data-as-a-step)), which then runs whenever the
mirror moves. Data nothing could rebuild, such as a person's notes,
stays out of `<data_root>/<group>/`, because deleting a group deletes
that directory. An app writing such data keeps it in
`<data_root>/datalib_curated/<your_app>/`, one directory per app, which
no reset or deletion of a source touches, or in a clearly marked folder
of its own under the data root, with a name no group uses. Neither is
for a step, which writes only its own tree.

The contacts app is this pattern in Datalib itself: a doltlite store of
its own under `datalib_curated/`, every write a commit, whose rows refer
to a person's handles rather than a raw store's keys, since one person
spans many sources.

## Nothing syncs on its own: your app asks

Datalib has no schedule. Nothing in the config, the command line or
the app (`datalib-http`) syncs on a timer; a sync happens when someone
asks for one. So an app that wants fresh data asks, from cron, from
launchd, or from its own loop:

```sh
datalib-pipeline sync <data_root> gmail/ingest slack/ingest --by today
```

A sync is a **request**: a row in `<data_root>/system/supervisor.sqlite`
naming the steps to sync (its *roots*) and who asked (`--by`). Everything
that reads those steps runs after them, a step of your own included.
With the app up, the same request over HTTP, sent with the [API
token](../agent_user.md#the-api-token), is

```sh
curl -X POST -H "Authorization: Bearer $(cat <data_root>/system/api-token)" \
  -d '{"roots": ["gmail/ingest", "slack/ingest"], "by": "today"}' \
  <origin>/api/requests
```

With no `roots` it syncs every source. It opens one request per source
the roots belong to, so each can be stopped alone, and answers once the
loop has taken them on, with the list of them, each with its `id`.

How often is up to you. A request made while the same download is
already running does not start a second copy beside it: the step runs
once more after the current run ends, which picks up whatever arrived
meanwhile. Over HTTP, a request for the same steps as one already open
comes back as that one instead of a new one; the command line always
opens a new one. `datalib-pipeline status
<data_root>/config.toml` lists the open requests, if you would rather
not add one.

When picking how often: a routine Slack sync asks for history only in
the conversations with something new (Slack's own sidebar says which),
so it costs about what happened. Once an hour it also re-reads each
conversation's last `refresh_window_days` for edits and deletions,
which costs about one request per channel, one after another: a minute
or so for a hundred channels. `refresh_every_minutes` sets that hour.

An app that only needs what involves the account (its DMs, mentions and
its own messages) can set `scope = "involves_me"`: a few searches choose
the channels, and the first sync walks only those, each from a day
before the oldest such message, rather than every channel the account
is in.

## Waiting, not waiting, and stopping

One process runs the **loop** that serves every request on a data root:
the app while it is open, or a `datalib-pipeline serve <config>`, which
holds the loop until it is stopped; otherwise the first
`datalib-pipeline` that needed one. Every other `datalib-pipeline`
hands its request to that loop, says `following request <id>`, and
waits for it. So you can sync while the app or another
`datalib-pipeline` is syncing the same root, and your source runs
beside theirs, not after. `datalib-pipeline sync` waits until its own
request is done and exits with its outcome: 0 done, 2 failed, 130
stopped.

**If your app cannot wait** as long as a first sync takes (hours, for a
large mailbox), start `datalib-pipeline` detached, in its own process
group with its output going to files, wait as long as you are willing
to, and then read what the mirror holds. That is the right pattern
today. Each download seals what it has fetched as it goes, so the
stores are readable and consistent while the sync carries on (see "How
fresh is the mirror?"). With the app up, `POST /api/requests` is the
open-and-return form: it answers as soon as the loop has taken the
request on. With a loop running, `datalib-pipeline sync --no-follow` is
the command line's: it prints the request's id on stdout and exits 0 at
once, and the loop runs the request whatever becomes of the process
that filed it. It is refused, exit 1 and nothing filed, when no loop is
running, since nothing would run the request.

**Watching.** `GET /api/requests` lists the open requests, then the
newest closed ones, each with its `roots`, `by`, and `state`: `open`,
or how it ended (`done`, `failed`, `stopped`). From a shell,
`datalib-pipeline status <data_root>/config.toml` prints the open
requests, the steps turned off and the steps running now, one line
each, starting `request `, `off ` or `running `. A line
`owed <step>  <n>  as of run <id>` follows for each step at rest whose
last run ended short of done (stopped, failed, given up) with work it
saw waiting and did not get to: a Slack sync that was stopped, say,
with the conversations, threads and files it had not reached. The next
sync starts on them. With none of these there is one line starting
`idle:`. To wait for a request someone else opened, with no app up,
poll it:

```sh
while datalib-pipeline status <data_root>/config.toml | grep -Eq '^(request|running) '; do sleep 10; done
```

What each step is doing is in the loop's record, which the Manage
screen's Status column reads directly:

```sh
sqlite3 <data_root>/system/supervisor.sqlite \
  'select step, state, waiting_for, state_detail, turned_off_by, requests from steps'
```

`state` is `running`, `waiting`, `off`, `blocked`, `failed`, or at rest
(`idle`, `stale`, `fresh`); `requests` is the open requests it is being
run for, a JSON list of their ids. A step that is `waiting` names what
kind of thing holds it in `waiting_for` (`upstream`, `reader`, `lock`,
`disk_space`, `config`, `prepare`, `backoff`, `upgrade`) and which one
in `state_detail`:

- `disk_space` means the data root's disk is under the config's
  `[disk_space]` floor: nothing starts until space is freed, so say so
  rather than wait.
- `upgrade` means a new build is re-running what it must and then the
  index: the sync starts once that is done, which can take a while on a
  large library.
- `backoff` means a transient or rate-limited failure is waiting to be
  tried again.

**To wait for the downloads only**, not what runs after them, ask about
your request's steps rather than the request. A request stays open until
everything downstream of its roots has run, which for an app that reads
only the raw stores is time spent waiting for nothing. With the app up,
`GET /api/requests/<id>` answers with the request and each step it covers,
its roots first:

```sh
curl -H "Authorization: Bearer $(cat <data_root>/system/api-token)" \
  <origin>/api/requests/<request id>
```

```json
{"id": "…", "roots": ["slack/ingest"], "by": "today", "state": "open", …,
 "steps": [
   {"id": "slack/ingest", "root": true, "phase": "done",
    "last_run": {"status": "succeeded", …}, "progress": {…}, …},
   {"id": "slack/render_markdown", "root": false, "phase": "running", …},
   …]}
```

Each step's `phase` is where it stands for your request: `pending` (it
has work left: waiting its turn, or the loop has not taken the request
on yet), `running`, or `done` (nothing left for it). Once a root is
`done`, `last_run.status` says how its last invocation ended:
`succeeded`, `failed` or `stopped`. A step turned off is done without
running, and its `state` says `off`; its `state`, `waiting_for` and
`state_detail` are the loop's record's, above. `progress` is what the
step has reported in the loop's current run: the same numbers as `GET
/api/runs/{run}/steps` (see "How fresh is the mirror?").

**Don't poll on a timer; subscribe.** `GET /api/sync/stream` is the
server-sent-event stream the app's own pages use to know when to fetch
again, and any client with the token can hold it. Each frame names
what moved and carries nothing else:

```sh
curl -N -H "Authorization: Bearer $(cat <data_root>/system/api-token)" \
  <origin>/api/sync/stream
```

```text
event: root
data: {"kind":"table_changed","table":"requests"}
```

Open the stream first, then read `GET /api/requests/<id>`, then read
it again on every frame whose `table` is `requests`: one is sent when
a step's phase may have moved, and at most once a second while a
step's progress moves. Each `table` names the route to read again
(`dag` is `GET /api/dag`, `runs` is `GET /api/runs`); skip the ones
you don't read. A frame with `"kind":"heartbeat"` says only that the
stream is alive. If the stream drops, reconnect and read again, since
frames sent while you were away are not replayed.

With no app up, read the loop's record yourself. A download is done
for your request once its `steps` row says it started after the
request opened and has finished since:

```sh
sqlite3 <data_root>/system/supervisor.sqlite "
  SELECT s.step, s.last_status
    FROM steps s, requests r
   WHERE r.id = '<request id>' AND s.step = 'slack/ingest'
     AND s.last_started_at_utc > r.opened_at_utc
     AND s.last_finished_at_utc >= s.last_started_at_utc"
```

A row back means done, and `last_status` says how: `succeeded`,
`failed` (with `last_failure_kind`) or `stopped`. The start is
compared, not the finish, because a download already running when you
asked runs once more after it ends.

**To stop your sync**, send your `datalib-pipeline` one SIGINT or SIGTERM
(Ctrl-C), or run `datalib-pipeline stop <data_root>/config.toml
<request-id>`, or with the app up `POST /api/requests/<id>/stop`. That
stops your request and nothing else: its steps stop at their next
consistent point and keep what they had sealed, and the next sync
carries on from there. If that process was running the loop, it goes
on serving the other open requests and exits once they are closed.

**Do not kill it hard** (SIGKILL, or a second signal, which kills the
steps at once). What happens then:

- The built-in steps notice the loop is gone and stop. Whatever they
  wrote after their last seal is discarded by the next writer; nothing
  is torn.
- Every open request, yours included, stays open in
  `supervisor.sqlite`. The next process to take the loop, the next
  `datalib-pipeline` or the app starting, closes the dead run and serves
  them.
- **A `datalib-pipeline` that was already following a request when the loop
  was killed does not take the loop over.** It tries for the loop only
  when another process announces something on the data root, and a
  killed process announces nothing; measured, it was still waiting a
  minute later. Starting another `datalib-pipeline sync` wakes it: one
  of the two takes the loop and serves every open request. This is a
  gap, not a design.
- A follower killed hard leaves its request open. The loop runs it to
  the end anyway; nobody waits for the outcome.
- **To file a request without holding its fate**, pass `--no-follow`: a
  follower's SIGINT or SIGTERM stops its request, and a request filed
  this way is stopped only by `datalib-pipeline stop <config> <id>`.

## How fresh is the mirror?

A download writes in batches and **seals** a batch by moving the
store's `main` branch to it. A reader sees `main`, so what you read is
always a consistent state, and it lags the download by up to one seal.
The built-in downloads seal about 15 s into a run and then each time
the run has doubled in age since the last seal: at 30 s, 1, 2, 4 and 8
minutes, and so on. The doubling is there because every seal keeps the
pages it touched on disk for good. On a three-hour first sync, the
last seals are more than an hour apart, so the mirror can be that far
behind the download.

The first interval, in seconds, is set for the whole data root by a
variable in `config.toml`'s `[env]` table, which every step is handed:

```toml
[env]
DATALIB_STEP_CHECKPOINT_CADENCE = "60"
```

It moves where the doubling starts, not whether it doubles. Only `0`
seals at every consistent point and never grows, at a cost in disk.
There is no setting for "seal at least every N minutes"; that is a gap.

**How far along is a sync?** Every step reports how much it has done
and how much it knows is left. These are the numbers behind the Manage
screen's Queue and ETA, and they live in `system/runs/runs.sqlite`,
plain SQLite that any `sqlite3` reads:

- `done_total` counts what the step has done this run.
- `queued` is what it has announced and not done yet. `0` means it is
  finished; no `queued` row at all means it never said how much there
  was. The total only grows, as a download learns what it owes (a
  first Gmail sync adds messages as its listing finds them), so
  `queued` can climb before it falls.

```sh
sqlite3 <data_root>/system/runs/runs.sqlite \
  "SELECT invocation_id, name, value, updated_at_utc FROM invocation_metrics
    WHERE step = 'gmail/ingest' AND name IN ('done_total', 'queued') AND labels = ''
    ORDER BY updated_at_utc DESC LIMIT 2"
```

`invocation_metrics` holds each series' newest value per invocation, and
`invocation_metric_samples` holds the same series over time, for a rate
or an ETA of your own; the `sql_*` series a step reports once, as it
ends, have only their newest value. A `queued` with a `from=<step>` label is
something else: the rows that producer has sealed and this step has not
read yet, which fall as the step reports reading them (its `read`
series with the same label), and `dequeued_total` with that label
counts the ones that came off. Other ways to watch the same
numbers:

- The `datalib-pipeline` that runs the loop prints `progress_length` and
  `progress_inc` events on stderr. One that follows another's loop
  prints only its request's outcome.
- With the app up, `GET /api/runs/{run}/steps` gives each step's newest
  invocation in that run (a request or a job), its state and current
  metrics, and `GET /api/sync/stream` pushes a frame
  whenever any of it moves.
- `GET /metrics` serves them for Prometheus as `datalib_step_queued`
  and `datalib_step_done_total`, beside
  `datalib_step_last_success_timestamp_seconds` for an alert on a
  source that has stopped syncing ([`logging.md`](../dev/logging.md)
  § "From outside the app").

**Is it current, or still catching up?** No one flag says so. These
are the signals, from cheapest to most exact:

- **The loop's record.** In `<data_root>/system/supervisor.sqlite`
  (plain SQLite), the `steps` row of `<source>/ingest`: `state` is
  `running` while a download is in flight; `last_success_at_utc` is
  when a run last finished cleanly, which a first sync that has not
  finished does not have; `last_status` and `last_failure_kind` say how
  the last run ended (`incomplete` means it stopped with work left).

  ```sh
  sqlite3 <data_root>/system/supervisor.sqlite \
    "SELECT step, state, last_status, last_failure_kind, last_success_at_utc
       FROM steps WHERE step LIKE '%/ingest'"
  ```

- **The store's own runs.** In the raw store, the newest `sync_runs`
  row: `status` is `running` until the run ends, and `summary` says
  what it did and why it stopped early, if it did. A run killed part
  way stays `running` until the next run starts and marks it
  `interrupted`.

- **What the source still owes**, asked of its raw store:

  - **Slack**: a conversation whose `history:<channel id>` scope in
    `coverage` is one row, reaching back to the source's `since`, has
    no gap. Two rows or more, or a `lo` later than `since`, means the
    walk is not done there. A conversation walked and found empty has
    one row with `lo = hi`: the point the walk began.

    ```sql
    SELECT scope, count(*) AS spans, min(lo), max(hi)
      FROM coverage WHERE scope LIKE 'history:%' GROUP BY scope;
    ```

  - **Gmail** (and JMAP): the listing is complete for a label when
    `messages_listings` has a row for it (or `*` for the whole account), and
    every listed message is fetched when this counts zero:

    ```sql
    SELECT count(*) FROM listed_messages l
      LEFT JOIN listed_messages_bookkeeping b ON b.id = l.id
     WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT l.version;
    ```

  - **CalDAV**: the same over `listed_dav_resources` and its sidecar. Google
    Calendar lists a calendar's events whole and stores them page by
    page, so a calendar with a `sync_token` has finished its listing
    (a calendar with `since` or `until` set keeps none).

The `_bookkeeping` and listing tables are the download's own records.
Their shape can change with a migration, and the test that keeps
each source's page honest about its tables will say so when it does.

**As of when does it know?** "There is nothing newer" needs a time, and
the data does not hold one. The newest row says what the newest thing
was, and so does a cursor: Slack's `coverage.hi` and Linear's and
Notion's are the newest stamp a walk saw, and stay put through every walk
that finds nothing, so a quiet channel looks like one nobody has read in
a day. Ask the record of when the download looked instead:

- **A whole source:** the start of its newest `ok` run. As of then, the
  mirror holds what the service listed, apart from what `problems` names:
  a record that would not fetch, or a part of the listing that failed
  (`scope_key` `listing:…` or `phase:…`).

  ```sql
  SELECT started_at_utc FROM sync_runs
   WHERE status = 'ok' ORDER BY run_id DESC LIMIT 1;
  ```

  Read this on `main`. The commit `DATALIB_READS` hands a step is the last
  one whose content moved, so its `sync_runs` stops there, however many
  syncs have since found nothing. Older builds wrote no rows for Garmin,
  YoLink, contacts and most sources that read local files; until such a
  store's next sync, `last_success_at_utc` in the loop's record above
  stands in, which is when the run ended rather than when it began.

- **One Slack conversation:** `checked_at_utc` in `coverage_checked`,
  since a conversation can fall behind the rest of its source. The rule
  for one message is on [Slack's page](sources/slack.md#the-raw-store).

## Usable in minutes, complete later: a staged `since`

A first sync of a large source can take hours: a whole Gmail mailbox
goes at about 80 messages a minute, under Google's quota. To have
something useful in minutes, sync a short window first, then widen it in
two or three stages: a few days, then a month, then everything. Each
record is still fetched once, because a source owes what its listing
names and its store does not hold.

The middle stage is worth its extra step. A backfill fetches newest
first either way, but a stage that ends gives your app a seal and a
"done" it can check, so it knows when the last month is whole instead
of guessing how far a long backfill has reached.

This works for any source whose `since` backfills: Slack, Claude and
ChatGPT, Gmail, Todoist (its completed tasks only: open tasks, projects
and comments always come whole) and Garmin
([config_model.md](../dev/config_model.md) § "Time windows"). A calendar
is the exception: a windowed one is listed whole every run, and an event
outside the window goes. The steps below use Gmail; for another source
change the table and the step's name, and read its own line under "What
the source still owes" for step 5, where it has one.

1. **Start with a short window**, in the source's params:

   ```toml fragment
   [steps.params.gmail]
   since = "-3d"
   ```

2. **Sync it and wait.** The run ends with a seal, so everything it
   fetched is readable:

   ```sh
   datalib-pipeline sync <data_root> gmail/ingest --by myapp
   ```

   Your app can start now. From this run on, the source follows the
   mailbox's change history, so later syncs pick up new mail, archives
   and relabels for a few quota units.

3. **Widen the window to the next stage.** Set `since` to `"-30d"`, and
   on the last stage to what you want in the end (`"-365d"`, a date, or
   remove it for the whole mailbox). See "Changing the config while a
   sync runs": with no app up, let the open requests finish first, or
   the loop runs the old params.

4. **Backfill without waiting for it.** File the sync and go on; older
   mail arrives newest first while your app works from what is there:

   ```sh
   curl -X POST -H "Authorization: Bearer $(cat <data_root>/system/api-token)" \
     -d '{"roots": ["gmail/ingest"], "by": "myapp"}' <origin>/api/requests
   ```

   With no app up, `datalib-pipeline sync` waits for its request, so run it
   as a background job. Keep your regular syncs going meanwhile: asking
   again while the backfill runs starts no second copy ("Nothing syncs on
   its own").

5. **Know when it is done:** the newest `sync_runs` row is `ok` and
   started after your edit, and the count in "What the source still owes"
   above is zero. A `messages_listings` row says nothing here, since the short
   window's walk already wrote it. Then go back to step 3 for the next
   stage.

A few things to keep in mind:

- **Start narrow, and only widen.** Widening backfills, but narrowing
  does not cancel what a wider listing already owes.
- **What you compute from history is over the current stage's window**
  until the last stage finishes (who the account has written to, where a thread
  starts). Work it out again when the mirror moves, as you would anyway.
- **A kept message brings its whole thread** with `only_extract_labels`
  and `whole_threads`, so a short window can still bring in older mail.
- **Not everything needs the same depth.** On Gmail, `fetch` sections give
  each label its own `since`: all of the Inbox and 90 days of Sent, say.
  They are written in the config, as [Gmail's
  page](sources/email.md#different-labels-to-different-depths) shows; the
  Add source form does not support them.
- **Fastmail and other JMAP mail has no `since`,** though the Gmail table
  of the same source does. It needs no stages for this: a run writes every
  message's envelope and preview before it downloads any `.eml`.
- **A Takeout does the most**, if you have one: it supplies the old mail
  and leaves only the labels to ask for, as [Gmail's
  page](sources/email.md#gmail) says.

## Reading from your program

Stock SQLite cannot open a raw store. Your program reads one in one of
three ways:

1. **SQL over HTTP.** With the app up, `POST
   /applet/unified_grid_and_search_index/sql` runs one `SELECT` you write
   against any store and answers a page of rows as JSON
   ([the applets](applets.md#reading-any-store-with-sql)). It needs
   nothing installed, so it suits an app in a container or on another
   machine. It costs a store open per page and works only while the app
   runs, so [a step of your own](#your-apps-derived-data-as-a-step),
   which may run with no app up, reads the store itself.
2. **A connection in your own process**, the fastest: a query on an open
   connection takes about 0.01 ms. From Python, under any interpreter,
   `uv add imbue-datalib-reader==<version>`, the version `datalib-pipeline --version`
   prints ([Reading a store from Python](../dev/doltlite.md#reading-a-store-from-python)).
   It calls `libdoltlite`, which a release installs under `lib/`, built
   from the same source as the binaries. The library has SQLite's C API,
   so any language that can call C can do the same.
3. **The shell, as a subprocess.** `datalib-doltlite -readonly -json`
   costs a process start and a store open per query, about 15 ms. Use it
   where there is no library and no app: outside Python on a musl
   tarball, or on an Intel Mac.

## Showing a rendered document

`GET /applet/unified_grid_and_search_index/doc/{document_uuid}` serves
a document (an email thread, a Slack thread) as markdown. [Showing a
rendered document in your app](rendered_documents.md) says how it writes
a person, a time and an attachment, and what a viewer must sanitize.

## Showing Datalib inside your app

To show Datalib itself, its search and its cards, load the app in an
iframe. It refuses to be framed until you say who may frame it, because
a hostile page could otherwise lay an invisible copy of it under its own
buttons and have a person click in their library without knowing.

1. **Name your page.** Start `datalib-http` with `DATALIB_FRAME_ANCESTORS`
   set to the origin your page is served from, or several separated by
   spaces:

   ```sh
   DATALIB_FRAME_ANCESTORS="https://myapp.example" datalib-http <data_root>
   ```

   It takes the sources a CSP `frame-ancestors` takes, such as
   `http://localhost:*` or `https://*.myapp.example`.
2. **Sign the frame in.** Open it at `/?token=<token>`, with the [API
   token](../agent_user.md#the-api-token) read when you make the frame.
   The server answers with its session cookie and sends the frame on to
   the same address without the token. Give the token only to a page
   you would trust with the whole library.
3. **Serve both over `https:`**, or the browser drops the cookie and the
   frame says a token is needed. While developing on `http:`, use the
   same host name for both, `localhost` or `127.0.0.1`: Safari drops the
   cookie when one page uses each.

**Behind a proxy**, two things change:

- **The name needs no setting.** A request that carries the token or the
  cookie is answered whatever host name it was sent to.
- **The proxy can decide who frames the app.** A browser enforces every
  `frame-ancestors` it is sent, so if your proxy adds one of its own to
  every response, `DATALIB_FRAME_ANCESTORS="https:"` is enough and the
  proxy's list decides. Do this only when nobody can reach
  `datalib-http` except through that proxy: `https:` alone lets any
  `https:` page frame the app. The proxy has to add its header beside
  Datalib's, not replace it, since Datalib's also limits what scripts
  the page may run.

If the frame stays blank, the browser's console names the
`frame-ancestors` policy that refused it.

## Your app's derived data as a step

If your app computes something from the mirror (a work list, a
summary, an index of its own), make it a step. The loop then runs it
after every sync of what it reads, and even at a download's seals
during a long one, so your data follows the mirror without your app
polling.

```toml
[[groups]]
id = "today"
name = "Today"

[[steps]]
id = "today/owed"
command = "/Users/me/today/bin/derive-owed"
network = "any"
inputs = ["gmail/ingest", "slack/ingest"]
reads = "pinned"
[steps.params]
lookback_days = 14
```

That step's id, `today/owed`, is the tree it writes, and its first part
files it under the `today` group. `reads = "pinned"` promises that it
reads each input only at the commit it is handed (below), which lets it
run while a download is still writing; without it, the step runs only
while nothing it reads is being written, and reads the files as they
are. Its rules, in full, are in
[`step_protocol.md`](../dev/step_protocol.md); the ones an app trips on
first:

- **It runs in the data root.** The working directory is the data root,
  so `command` needs an absolute path, or a tool that is told where the
  project is (`uv run --project /Users/me/today …`). It is split like a
  shell line but not run by one: no `$VAR`, globs or pipes unless you
  wrap it in `sh -c '…'`.
- **It is handed its params in the environment.** `DATALIB_DAG_PARAMS`
  holds your `params` as JSON, and `DATALIB_DAG_INPUTS` the ids it
  reads, one per line. Its command line is your `command` and nothing
  else.
- **It writes only its own tree**, `<data_root>/today/owed/`. Your app
  reads the result from there.
- **It reads one moment of each input.** `DATALIB_READS` in its
  environment is a JSON object from each input to the version the loop
  started it against, written `<fingerprint>:<version>`: a hash of the
  producing step's definition, a colon, then the version that step
  reported. For a raw store that version is a commit: the last one at
  which the store's content moved, which can be older than `main`, since
  every sync commits its own record whether or not it found anything.
  The commit is everything after the first `:`
  (`v=$(printf '%s' "$DATALIB_READS" | jq -r '."gmail/ingest"')`, then
  `${v#*:}`). Open that commit
  (`<data_root>/gmail/ingest/entities.doltlite_db/<commit>`, see
  [raw_stores.md](raw_stores.md) § "Reading one commit, and following
  changes") rather than `main`, which may have moved on.
  `DATALIB_DAG_CHANGED_INPUTS` names the inputs that moved since its
  last success, and every input on its first run; empty, nothing moved.
  `DATALIB_DAG_FAILED_INPUTS` names the inputs whose last run did not
  succeed: the step still runs, on what they committed before they
  ended, and decides for itself whether a partial input is worth
  reading.
- **It is run again, often, and may start before a download ends.** A
  long download lets the steps that read it run at each of its seals
  and once more when it ends, so make it safe to repeat. Keep the last
  commit you processed per input, under your tree, and process only
  what `dolt_diff_<table>` says changed since then. A step that would
  rather run once, after the downloads it reads have ended, says
  `start = "after_inputs_settle"` beside its `inputs`. The rules, from
  the step's side, are
  [When you are started](../dev/step_protocol.md#when-you-are-started).
- **Stop when told.** On SIGINT, finish or abandon the current unit of
  work, write nothing half-done, and exit; you have fifteen seconds.

Run it alone with `datalib-pipeline sync <data_root> today/owed`;
a step run by hand outside the loop records nothing, and what reads it
never learns it moved.

## Following changes

To process only what changed since last time, keep the commit you
last processed as your cursor, and ask the store for the difference
between it and the commit the loop started your step against, taken
from `DATALIB_READS` (above):

```sh
v=$(printf '%s' "$DATALIB_READS" | jq -r '."slack/ingest"')   # <fingerprint>:<commit>
NEW=${v#*:}
datalib-doltlite -readonly -json slack/ingest/entities.doltlite_db \
  "SELECT diff_type, from_id, to_id FROM dolt_diff_messages('$CURSOR', '$NEW')"
```

Store `NEW` as the cursor only once your own work is saved. With no
cursor yet, read the whole commit instead. Read `NEW`, not `main`:
`main` may already be past it, and the loop runs your step again for
what it moved to. Outside a step, `dolt_hashof('datalib_content')` is
the commit the loop would hand you, and `dolt_hashof('main')` the
store's latest, which may be later only by the sync's own record: read
`sync_runs` or `coverage` at `main`. A raw
store's history is never folded away, so a cursor stays good; the
recipe and its edge cases are in [raw_stores.md](raw_stores.md)
§ "Reading one commit, and following changes".

## When to ask the service instead

The mirror answers for what it has fetched. Ask the service when a
question reaches outside that:

- **Slack**: what [Slack's page](sources/slack.md#the-raw-store) lists as
  not mirrored (anything before `since`, DMs unless `dms = true`,
  channels the account is not in, …), a `ts` its `coverage` rule there
  does not vouch for, and a thread whose
  `threads_bookkeeping.held_version` is behind its root's
  `latest_reply`. A message deleted in Slack more than
  `refresh_window_days` ago (30 by default) is still in the mirror.
- **Email**: with `only_extract_labels` set, only messages in those
  labels and the rest of their threads are mirrored; with
  `whole_threads = false` as well, a thread can be partial, and
  `threads.email_count` (what the mirror holds) is then less than
  `threads.upstream_email_count` (what the service has). On Gmail, with
  `since` set, mail older than it is not listed unless it shares a
  thread with a kept message (what a relative `since` slides past stays
  in the mirror). A message over the source's size limit has no `.eml`.
  A run with `message_budget` stops early on purpose.
- **Calendar**: with `since` or `until` set, only events with an
  occurrence in that window, and an event a relative window moves past is
  dropped from the mirror. Repeating events are stored as series; the
  `render_occurrences` step lists their dates, but only up to the last
  day of its `occurrences_window` ([raw_stores.md](raw_stores.md) § "A calendar's
  occurrences").
- **Anything sent a moment ago**: see "Your app's own writes" below.

## What the mirror knows it is missing: problems

A download that cannot get something does not fail the sync over it.
It records a **problem** and goes on with the rest; only a failure that
leaves it nothing to do, such as a refused credential, fails the step.
A problem is one
row saying what it is about and why, and it stays until a later run
tries the same thing and it works. Problems are how an app tells "not
in the mirror because it does not exist" from "not in the mirror
because the download could not get it".

Each problem stays in the store of the step that found it. A
download's are in its raw store's `problems` table, under the source's
id, current at every seal:

```sh
datalib-doltlite -readonly gmail/ingest/entities.doltlite_db \
  "SELECT severity, outcome, reason, scope_key, sample
     FROM problems ORDER BY changed_at_utc DESC LIMIT 20"
```

With the app up, `GET /applet/unified_grid_and_search_index/problems?q=…`
serves every step's problems together, a page at a time, in the search
bar's grammar: `source:gmail severity:error`, with `outcome:`, `reason:`,
`stage:` and `field:` too. The route reads the copy of every step's
problems that `unified_grid_and_search_index` makes at the end of each of
its runs, so it answers as of the index's last run; the raw store's table
above has a download's problems as of its last seal.

Reading a download's problem (`stage = 'fetch'`):

- **`scope_key`** says what it is about: `<table>:<id>` for one record
  (`emails:018f…`, `slack_attachments:…`), `listing:…` for a listing
  that failed or stopped part way (a label walk, a channel list), and
  `phase:…` for a part of the run that gave up early.
- **`severity`** is `error` for a record the mirror never got, and
  `warning` where an earlier fetch left a copy that may be stale, or
  where a limit in the config kept the record out on purpose.
- **`outcome`** is what the mirror has of the record: `dropped`,
  nothing; `nulled`, the record less a part (an image, an export, a body
  cut short), with one row for each cause; `ok`, a copy an earlier fetch
  left.
- **`reason`** is why: `fetch_failed`; `over_size_limit` (a size limit,
  the source's or the service's own, kept an attachment, an `.eml`, a
  local file or an export out); `not_found` or `forbidden` for something
  the config names that the service does not have or will not show (a
  misspelled label or channel, reported every run until the config is
  fixed), or a part of a record the service will not give this account;
  `deliberate_loss` for a rule of Datalib's that left something out on
  purpose, named in `rule`.
- **`sample`** is what the service or the download said.

So before your app concludes that something does not exist, look for a
problem about that record, or a `listing:` or `phase:` problem for the
part of the source that would have found it. If there is one, the
mirror's silence means nothing there, and the service is the one to
ask. The full column list is in [raw_stores.md](raw_stores.md)
§ "`problems`".

A row with `stage = 'run'` and `reason = 'network_refused'` is not
about a record: a step that may not reach the network tried to, and
was refused. Its `scope_key` is `process:<program>`, its `field` the
call it made, and it sits in `sandbox.sqlite` in the step's folder.

## Shared rate limits

The mirror and your app spend the same allowance when they use the
same account, and Datalib does nothing to share it out. During a
first sync a download makes calls as fast as the service lets it, so
your app's own calls can be refused.

- **Slack** answers `ratelimited` (or HTTP 429) to whichever caller
  goes over. The download waits as Slack's `Retry-After` says and
  carries on; your app should do the same, and read from the mirror
  what the mirror already has.
- **Gmail**: the download keeps itself under `quota_units_per_minute`
  (5000 by default, of the 6000 a minute Google allows one user), so
  about 1000 a minute are left for your app. Lower it in the source's
  `[steps.params.gmail]` to leave more.
- **Google Calendar, Google Contacts and CalDAV** have no such setting; a refusal is
  retried with backoff.

## Changing the config while a sync runs

**With the app (`datalib-http`) running**, an edit to `config.toml` is
picked up at once: a step that is running finishes under the
definition it started with, and its next start uses the new one. So to
shrink a first sync that is taking too long (a narrower `since`, fewer
channels), edit the config, then stop the request
(`datalib-pipeline stop`, or `POST /api/requests/<id>/stop`) and sync again:
what the stopped run sealed is kept.

**With no app up**, the loop is a `datalib-pipeline`, and it reads the
config only when it goes from idle to busy. A `datalib-pipeline sync`
started after your edit hands its request to that loop, which runs it
with the **old** params and does not say so (a known bug, Datalib issue
1363). Until that is fixed, after editing, let the open requests finish
(or stop them) before syncing again: wait for the `datalib-pipeline
sync` you started to exit, and for a request someone else opened, poll
`datalib-pipeline status` as [Waiting, not waiting, and
stopping](#waiting-not-waiting-and-stopping) shows.

`datalib-pipeline check <data_root>/config.toml` checks an edit without
running anything.

**Starting a source over is a reset, not a setting.** When a mail
service stops honouring the download's change token (Gmail's
`historyId` has aged out, or a JMAP server answers
`cannotCalculateChanges`), the next run lists the account again by
itself. To start over on purpose, reset the source's ingest step: the
app's Reset, `POST /api/reset`, or `datalib-pipeline reset <data_root> <source>/ingest`,
then a sync of it. That empties the store and the sync
downloads everything again.

## Your app's own writes

Datalib only reads. It never sends a message, files a label or makes
an event, so what your app does to a service reaches the mirror only
through the next sync of that source. If your app needs to read its own
write back from the mirror, ask for a sync of the source after the
write and wait for it, or read that one item from the service.

Even then, a few writes take longer to show:

- **A Slack reply, an edit or a deletion.** A sync re-reads the last
  `refresh_window_days` of each conversation when it has not done so
  for `refresh_every_minutes` (60 by default), so an edit or a deletion
  in that window shows on the first sync after that, and so does a
  reply under a root in it. A reply under an older root is
  found only through Slack's search, which the download asks up to half
  an hour before now: it shows on the first sync more than half an hour
  later, if the search finds it at all.
- **A Gmail message filed outside the mirrored labels.** With
  `only_extract_labels` set, a message the app sends is mirrored only
  if one of those labels (`SENT`, say) is on it.
