# Reading the raw stores

Every source's `ingest` step keeps what the service sent, as close to
the wire as it can: Slack's and Google Calendar's JSON per record,
Gmail's whole original message. That copy is the **raw store**, one
per source, in `<data_root>/<group>/ingest/`, where `<group>` is the
source's id. This guide is for a person or a program building on those
stores: how to open one, how to read it at one moment and follow what
changes, and the tables every store has.

Most questions are better answered by search and the documents first
([`agent_user.md`](../agent_user.md) § "Reading the mirrored data").
Come here when you need a field only the service's record has, an
upstream id to call the service with, or the original bytes.

A source's own tables are the last section of its page, "The raw
store" ([every source's page](getting_your_data.md#sources)): what its
tables and columns hold, which upstream id is which, how to tell the
account's own records from everyone else's, and how to check that the
copy is complete. `datalib-step help <type>` prints it after the
source's setup and limitations, and `datalib-step help <type>
reading`, `check` and `tables` print its parts. A test holds every
table and column named there and here to what the code creates, and
every query to the tables it names.

**Before upgrading a reader, read the release notes.** Each release
lists, under "Changes to the raw stores", every table and column added,
removed or retyped, and every migration that rewrites existing rows,
including one that changes what a value means while its column keeps
its type.

## Opening a store

A source's raw directory holds two files:

| file | what it is |
|---|---|
| `entities.doltlite_db` | every table below, with its history: a doltlite store |
| `blobs.sqlite` | the bytes of attachments and whole emails, by hash: a plain SQLite file |

**Stock `sqlite3` cannot open `entities.doltlite_db`** (`file is not a
database`). Doltlite is SQLite with git-shaped history kept inside the
file. Read it with **`datalib-doltlite`**, which ships beside
`datalib-pipeline` (and in the Docker image) and takes
`sqlite3`'s arguments. The examples assume sources whose ids are
`gmail`, `slack` and `calendar`; put your own in. **Always pass
`-readonly`**: a writable session's commits are overwritten by the
next sync without an error, and a transaction it leaves open stalls
the sync.

```sh
cd <data_root>
datalib-doltlite -readonly gmail/ingest/entities.doltlite_db ".tables"
datalib-doltlite -readonly gmail/ingest/entities.doltlite_db ".schema emails"
datalib-doltlite -readonly -json gmail/ingest/entities.doltlite_db \
  "SELECT id, subject, received_at FROM emails LIMIT 5"
```

**From Python** (3.9 on, uv's builds included), install the reader at
the version `datalib-pipeline --version` prints. It has wheels for
Apple-silicon Macs and for Linux on x86_64 and aarch64, glibc and musl.

```sh
uv add imbue-datalib-reader==<version>   # or pip install
```

```python
import json
from datalib_reader import Store

with Store("gmail/ingest/entities.doltlite_db") as store:
    rows = store.query("SELECT id, subject FROM emails WHERE subject LIKE ?", "%invoice%")
    payload = json.loads(store.query("SELECT json(payload) FROM emails LIMIT 1")[0][0])
```

A `Store` is read-only, and `Store(path, commit="<hash>")` reads one
commit ([below](#reading-one-commit-and-following-changes)). `query`
returns a list of rows, each a tuple that also answers by column name
(`row["subject"]`). **Select a payload as `json(payload)`**: a bare
`payload` comes back as JSONB `bytes`, which `json.loads` refuses
([below](#payload-is-json-stored-as-jsonb)).
[Reading a store from Python](../dev/doltlite.md#reading-a-store-from-python)
has the rest, including when to `import doltlite` instead (only for code
that needs the standard `sqlite3` module or SQLAlchemy, and never under
the Python builds `uv python install` fetches).

**From anything else**, run `datalib-doltlite -readonly -json` as a subprocess
and parse its output. That costs a process start and a store open per query.

For a tool that speaks only SQLite, one pipe writes a plain SQLite copy
with the same tables (the data, not the history):

```sh
datalib-doltlite -readonly gmail/ingest/entities.doltlite_db .dump | sqlite3 gmail.sqlite
```

The copy keeps `payload` as JSONB (below), which SQLite reads from
version 3.45 on.

`blobs.sqlite` is plain SQLite, so any SQLite library reads it. It has
two tables:

- `cas_objects (blake3, size_bytes, content_type, bytes)`: each row is
  filed under the blake3 hash of its bytes, in lowercase hex, and never
  changes once written.
- `refs (edge, ref, blake3)`: each file's key, and the bytes it holds.
  A key is the table the download keeps the file under (`edge`, such as
  `email_blobs`) and the id it gives the file there (`ref`, such as an
  email's `blob_id`). A page links a file by its key,
  `/data/<group>/ingest/ref/<edge>/<ref>`, whether or not it is held; a
  file not yet held has no row here. The download fills this table from
  its own tables after each seal.

A doltlite session can attach it read-only to join across the two
files:

```sh
datalib-doltlite -readonly gmail/ingest/entities.doltlite_db \
  "ATTACH 'file:gmail/ingest/blobs.sqlite?mode=ro' AS cas;
   SELECT e.id, c.content_type, c.size_bytes
     FROM emails e JOIN email_blobs b ON b.owner_id = e.id
     JOIN cas.cas_objects c ON c.blake3 = b.blake3 LIMIT 5"
```

### What you are reading: sealed state

A download writes on a branch of its own and moves the store's `main`
branch only when it **seals**: at the end of a run, and at checkpoints
along the way. A read-only open lands on `main`, so you never see half
of a batch. During a long first sync the store is readable from the
first checkpoint on, and lags the download by up to one checkpoint
interval (see [building on Datalib](building_on_datalib.md) § "How
fresh is the mirror?").

## `payload` is JSON, stored as JSONB

Most tables keep the record as the service sent it in a `payload`
column. It is stored as SQLite's binary JSON (JSONB), so selecting it
bare prints bytes, and from Python returns `bytes` that `json.loads`
cannot decode. Ask for `json(payload)` to get the text, and use
SQLite's JSON functions on it directly:

```sql
SELECT json(payload) FROM messages LIMIT 1;
SELECT json_extract(payload, '$.text'), payload ->> '$.user' FROM messages LIMIT 5;
SELECT e.id, m.key AS mailbox
  FROM emails e, json_each(e.payload, '$.mailboxIds') m;
```

The other columns of a payload table are **promoted** copies of a few
payload fields, for indexes and cheap filters. The payload is the
record; the columns are conveniences.

A few fields change on every read without the record changing (Slack
bumps a channel's `updated`, Google an event's `etag`). Those are moved
out of `payload` into `volatile_payload` on the table's `_bookkeeping`
row, so the history shows only real changes. Each source's section says
which fields move.

## Reading one commit, and following changes

Every seal is a commit. Its hash names the store exactly as it was, and
`main` is the latest:

```sh
datalib-doltlite -readonly slack/ingest/entities.doltlite_db "SELECT dolt_hashof('main')"
```

The store's *version*, the commit the loop hands a step that reads it,
is the branch `datalib_content`: the last commit at which the source's
content or its problems moved. Every sync commits its own record
(its `sync_runs` row, its stamps) whether or not it found anything, so
`main` moves on every run and `datalib_content` only when there is
something new to read.

**To read several queries at one moment**, open that commit by path
(with `/` in the shell, not `@`). The open is read-only and stays on
that commit however far the sync moves on:

```sh
datalib-doltlite -readonly "slack/ingest/entities.doltlite_db/<hash>" \
  "SELECT count(*) FROM messages"
```

**To follow changes**, keep the last hash you processed as your
cursor. Each time, read the new hash, ask what changed between the two
with the table's `dolt_diff_<table>`, do your work, and only then store
the new hash:

```sh
datalib-doltlite -readonly -json gmail/ingest/entities.doltlite_db \
  "SELECT diff_type, from_id, to_id FROM dolt_diff_emails('<cursor>', '<new hash>')"
```

`diff_type` is `added`, `modified` or `removed`; every column comes
twice, as `from_<column>` and `to_<column>`. A `removed` row is one the
service no longer has and the mirror has dropped; the old commit still
holds it (`SELECT * FROM dolt_at_emails('<cursor>') WHERE id = …`).
Name both commits as arguments, as above: a filter on `from_commit` or
`to_commit` does something else. More recipes, and what each costs,
are in [`doltlite.md`](../dev/doltlite.md#what-changed-between-two-commits).

A raw store's history is never folded away: `datalib-pipeline
compact`, even with `--drop-old-versions-on-derived-data`,
keeps every commit of a download, so a cursor stays readable. A reset of
the source empties the tables in a new commit, which reads as every row
`removed`. If your cursor no longer resolves (the store was deleted and
synced again), start over from a full read.

## What every raw store has

Besides each source's own tables, a store holds these. They are the
download's record of its own work. `problems` and `sync_runs` are worth
reading; the others are listed so nothing in `.tables` is a mystery.

**Every stamp a download run takes of its own work holds one
instant**: when the sync that run served was asked for, which the
runner hands every step it starts. It is not the moment the row was
written. So the stamps one run writes in these tables and in each
source's own (`fetched_at_utc`, `started_at_utc`, `checked_at_utc`, …)
are equal, and say which sync wrote a row, not how long anything took.
The one exception is Signal's `ingested_backups.ingested_at_utc`, which
is the clock's time. A time Datalib read from upstream, such as the
earliest day a Gmail listing reached, is upstream's.

### `<table>_bookkeeping`

One sidecar per record table, keyed like it (`emails_bookkeeping` for
`emails`): what fetching that record cost and what is set aside from
its payload. Three kinds of table have none: those made from an
export's files, as Facebook's and LinkedIn's are; those copied table
for table from an app's SQLite file, as Apple Messages' and
Lightroom's are; and File inventory's `files` and `dirs`.

| column | what it holds |
|---|---|
| `id` | the record's `id` |
| `fetched_at_utc` | when the sync whose fetch of it last landed was asked for, in UTC; NULL if none ever has |
| `attempt_count` | how many syncs have tried to fetch it, whether the fetch landed or failed |
| `last_attempt_at_utc` | when the sync that last tried it was asked for, in UTC |
| `last_error` | what the last failed try said |
| `volatile_payload` | the payload fields that change on every read (JSONB), named per source below |
| `tz_offset` | the offset the writer's clock was in, for the two stamps |
| `held_version` | the version of the record its stored content satisfies, where the download tracks one (a Gmail history id, a Slack thread's newest reply, a CalDAV etag). It is upstream's own text for that version, kept as upstream wrote it: Datalib only compares it for equality with what a listing says now and never parses it, so its form is each source's own (a time with `Z` or `+00:00`, epoch seconds, an etag, Slack's `<latest_reply>/<reply_count>`), and each source's section below says which |

### `problems`

What the download could not do, one row per thing: a record that would
not fetch, a label that does not exist, a listing that failed part way.
A row stays until a later run tries the same thing and it works. The
app shows these as the count on the source's row and the banner on a
document.

| column | what it holds |
|---|---|
| `problem_uuid` | a stable id for this problem, the same each time it recurs |
| `source_id` | the source's id, its group |
| `stage` | which stage found it: `fetch` in a raw store |
| `severity` | `error`, `warning` or `info` |
| `outcome` | what became of the record: `dropped` (not in the mirror), `nulled` (in it, missing something), `ok` (in it as an earlier fetch left it, or nothing was lost). A record a download did not get is `dropped` unless an earlier fetch of it is held, whatever the reason |
| `reason` | why: `fetch_failed`, `over_size_limit`, `not_found`, `forbidden`, … |
| `scope_kind` | `entity` in a raw store |
| `scope_key` | what it is about: `<table>:<id>` for a record (`emails:018f…`); `ingested_files:<scope>:<path>` for a file read with a problem; `<scan>:<path>` for a file a scan found and could not read (`files:Bridge.md`); `listing:…` for a listing, `phase:…` for a part of the run, `config:<setting>:<value>` for a configured entry. Each source's section says which of its rows mean something is missing |
| `item_uuid` | empty in a raw store: a download does not know which node a record becomes |
| `field` | the field it is about, when it is one field |
| `path` | where in the payload, as a JSON pointer, when known |
| `rule` | the rule that fired, when the loss was deliberate |
| `sample` | what was said: the error, or the start of the offending value |
| `first_seen_at_utc` | when it was first recorded, in UTC |
| `changed_at_utc` | when it last changed, in UTC |
| `tz_offset` | the offset for the two stamps |
| `render_version` | empty in a raw store |
| `upstream_entity_kind` | the kind of upstream record the problem is about, as a node names it, where the download said; empty otherwise |
| `upstream_id` | that record's upstream id, likewise |
| `upstream_account` | the upstream account it is in, likewise |

### `sync_runs`

One row per download run, for every source. A ChatGPT source with both
`export` and `api` has two per sync, the export's first. Fetching the
files a download listed (remote media a person let load, a forge's or
Slack's own uploads) comes after the download's row is closed and adds
none, so the rows it writes are not in that row's `deltas`. The start of
the newest `ok` row is how recent the source is as a whole:
[building on Datalib](building_on_datalib.md) § "How fresh is the
mirror?".

| column | what it holds |
|---|---|
| `run_id` | a number counting up |
| `started_at_utc` | when the sync it served was asked for, in UTC |
| `finished_at_utc` | the same instant as `started_at_utc`, written when the run ends; NULL while it runs, or if it was killed. How long the run took is `elapsed_ms` in its `summary` |
| `tz_offset` | the offset for the two stamps |
| `config` | the step's params as that run saw them, JSON. A row an older build wrote holds only a few of them, picked by the source, or none |
| `status` | `running`, then how it ended: `ok` if it tried every listing and phase it set out to, though one that failed along the way leaves a `problems` row (and ends the step incomplete on the Manage screen) without changing this; `partial` if it ended early, told to stop, giving up on a service that stopped answering, or over a budget such as `message_budget`; `error` if it failed; `interrupted` if it was killed before it could say, set when the next run starts. An old row may say `ok` for a run that ended early, written by a build that had no `partial` |
| `summary` | what it did, JSON (counts, `elapsed_ms`, `deltas` with the rows it added, modified and removed per table, and why it stopped early if it did). `cursors` lists each sync position the run moved, before and after; where more than five of one kind moved (a first Slack run checks every closed DM), they are one entry in `cursors_by_kind` instead: the kind, how many moved, how many are new, and three examples |

### `sync_scope_state`

The download's own markers, one per scope it names. A marker is one of
two kinds, never both: upstream's own token, or a time Datalib took.
Every row is a cursor, and all of them are deleted when a build adds
or recreates a table in the store, so the next run walks from the
start.

| column | what it holds |
|---|---|
| `scope` | what the marker is for, in the download's own spelling |
| `token` | upstream's value, exactly as given: a JMAP state, a Gmail history id, a Google sync token; or the labels a Google address book's sync token was taken under, which goes with that token |
| `last_seen_at_utc` | a time Datalib took, in UTC: when a listing was last read whole, or the earliest day a Gmail listing reached |
| `tz_offset` | that time's offset |

### `ingested_files`

Which local files a file-reading download has read, by path and hash.
The `.ics` method of `calendar` keeps a row per file. The `email`
store's mbox mode, and a Gmail source that starts from a Takeout, keep
a stamp of their last complete read here instead: one row per input
file, under the scope `email/mbox_read` or `email/takeout_seed`, and
the settings it was read with in `read_settings` under the same scope.
While the files and settings match the stamp, the run skips the read.

| column | what it holds |
|---|---|
| `scope` | which input the file belongs to |
| `rel_path` | its path under that input |
| `blake3` | the hash of its bytes when last read |
| `size_bytes` | its size then |
| `last_finished_at_utc` | when the sync whose read took it in was asked for, in UTC |
| `tz_offset` | the offset for that stamp |

### `read_settings`

The settings an email store's last complete mbox or Takeout read used,
one row per scope of `ingested_files` that reads its input whole.

| column | what it holds |
|---|---|
| `scope` | the scope, as in `ingested_files` |
| `settings` | the settings as JSON: the input's path, the account and the labels the read keeps |
| `last_finished_at_utc` | when the sync whose read used them was asked for, in UTC |
| `tz_offset` | the offset for that stamp |

### `account`

The account a source signs in as, in a store that has one: ChatGPT,
Discord, GitHub, GitLab, Google Chat, Granola, Notion and Signal. One row; a run
signed in as another account replaces it. Each source's section says
what its `id` and `payload` are. The `accounts` tables of `email`,
`calendar` and `contacts` are something else: every mail or server
account the source reads, which can be several.

| column | what it holds |
|---|---|
| `id` | upstream's id for the account; Google Chat's, the name latchkey gives it |
| `payload` | what upstream answered when asked who the account is (JSONB); Google Chat's, that name |

## A calendar's occurrences

The raw store keeps a repeating event as one series. A `calendar`
source's `render_occurrences` step turns that into what Google's
`events.list?singleEvents=true` answers: one row per occurrence, with
moved, changed and cancelled dates applied. It lists every occurrence
from the first there is to 400 days after its last run (the step's
`days_ahead`), and replaces what it held each time it runs. A step with
a `days_back` lists only that many days of the past. It runs when
`ingest` stores something new, so the last day of a calendar nobody has
touched for a week is a week old: read `occurrences_window` before
trusting a missing row, and ask the service for dates outside it.

It is a store of its own, `<group>/render_occurrences/occurrences.doltlite_db`,
opened like a raw store but not one: nothing is kept in it that the
raw store does not hold.

**Two clocks.** `payload`, for Google, is written the way Google's API
writes it: every `dateTime` in `start`, `end` and `originalStartTime` is
in the **calendar's** zone (`calendars.time_zone`), with the zone the
event was made in named beside it in `timeZone`. A London meeting on a
Vienna calendar is `{"dateTime": "2026-10-28T15:00:00+01:00",
"timeZone": "Europe/London"}`. The `start_time`, `end_time` and
`original_start_time` columns are in the **event's** own zone, the same
meeting's `2026-10-28T14:00:00+00:00`. Both name the same instant; sort
and compare on `start_utc` and `end_utc`.

### `occurrences`

One row per occurrence.

| column | what it holds |
|---|---|
| `id` | `<calendar_id>#<instance_id>`, the key |
| `calendar_id` | the calendar, as the raw store's `calendars.id` |
| `instance_id` | Calendly: the meeting's Calendly uuid. Google: Google's own id — `<series id>_20261022T160000Z`, or `<series id>_20261224` for an all-day one, the original start in UTC; a one-off event's own id. CalDAV and `.ics`: the `UID`, and for an occurrence of a series `<UID>_<its original start>` spelled the same way |
| `series_id` | the series it belongs to (Google's `recurringEventId`, the iCalendar `UID`); null for a one-off event |
| `original_start_time` | where the rule put it, before any move, in the event's zone; null for a one-off |
| `start_time`, `end_time` | in the event's own zone: RFC 3339 with the offset that zone has that day (`2026-11-02T10:00:00-08:00`), or `YYYY-MM-DD` for an all-day event, whose end is the day after its last, as Google writes it |
| `start_utc`, `end_utc` | the same instants in UTC, to sort and to compare a window against. An all-day event begins at midnight in the calendar's zone |
| `all_day` | 1 for an all-day event |
| `time_zone` | the IANA zone the event is written in, else the calendar's |
| `status` | `confirmed` or `tentative`; `confirmed` when the event does not say. Cancelled occurrences are not listed |
| `title` | its summary; a changed occurrence with none takes its series' |
| `event_row` | the raw store's row it was read from (`google_events.id`, `ics_objects.id`) |
| `payload` | Google: the occurrence as `singleEvents=true` returns it, times in the calendar's zone — the series' resource under the occurrence's id and times, without `recurrence`, `updated` and `etag` included; a changed occurrence's own resource. CalDAV and `.ics`: `{"ics": "<the VEVENT>"}`, the series' own for a date its rule gives. Calendly: the scheduled event, with its `invitees` |

### `occurrences_window`

The days the rows cover. One row.

| column | what it holds |
|---|---|
| `id` | always 1 |
| `from_utc` | null when the rows reach back over the entire past, as they do unless the step has a `days_back`; else midnight UTC that many days before the run's day |
| `until_utc` | the end of the day `days_ahead` days after it |

### `unlisted`

An event whose occurrences could not be worked out, and why: a `TZID`
the zone database does not know, a rule part this build does not follow
(`BYWEEKNO`, a sub-daily `FREQ`), no start. Nothing is guessed. Each
event here is also a warning in the store's `problems`, with the
columns a raw store's has (§ "What every raw store has"), `stage`
`occurrences` and the raw row as `scope_key`; that is the row the
problems list shows and the Manage row counts.

| column | what it holds |
|---|---|
| `event_row` | the raw store's row |
| `calendar_id` | its calendar |
| `reason` | why, in a sentence |
