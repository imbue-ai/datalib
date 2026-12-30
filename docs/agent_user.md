# Datalib — agent user guide

You are (probably) an AI agent helping a user run **Datalib**: mirror
their personal data (chats, email, messages, contacts, …) into a local
store and do useful things with it. This doc maps the surfaces you'll
touch — config, sync, querying, extending — and points to the deeper
docs for each. It is about *using* Datalib; for working on the Datalib
codebase itself, see [`AGENTS.md`](../AGENTS.md).

From a shell, **`datalib-step help`** is the map: the steps from an
empty directory to a first sync, each with its command, then
`datalib-step help <type>` (what a source mirrors, how it signs in, its
ingest methods, what it cannot see, its raw tables) and `datalib-step
help <function>` (what a step does). Each part of a source's page
prints alone, so read the part a stage of the work needs:
`datalib-step help <type> setup`, `limitations`, `reading`, `check` or
`tables`; for a type reached several ways, `datalib-step help email
gmail limitations` keeps to one.
`datalib-step help docs` lists every doc compiled in, this one among
them; a link from one to another prints as the command that prints it.
Every binary's `--help` ends with examples.

Worth pointing the user at: the [first-time user
guide](user/first_time_user.md), from install to first sync, with the
warnings about what a pile of private data in one place means and what
these credentials can do; [getting your data](user/getting_your_data.md),
each source's sign-in or export; and [running in Docker](user/docker.md),
the sandboxed way to try it, with a demo library already loaded.

## The mental model

Two ideas you already know organize all of it: everything has a
`datalib:` link, as a web page has an address, and everything has a
place in one tree, the Library, whose folders hold links the way a
file system's directories hold symlinks. A thing in that tree is a
**node**: a channel, a thread in it, a message in that. A node that
opens as one thing to read (the thread, a page, an email conversation)
is a document.

Everything lives under one **data root** directory. A sync is a DAG of
steps run by `datalib-pipeline`: per source (a `[[groups]]` entry) a
`<group>/ingest` step (bring the raw data in) and a
`<group>/render_markdown` step (raw → nodes and each document's markdown,
in a per-source store), `unified_grid_and_search_index` under the
`unified_grid_and_search_index` group (the SQL index, which also puts
every source it reads in the keyword search but those its
`params.not_searched` lists; `params.resolve_names` says
[whether a person's name finds a message that holds only their id](#finding-what-someone-said-by-their-name)), and, for a source searched by meaning,
`<group>/embed`, which embeds that source's part of the search index;
`unified_grid_and_search_index` keeps only the embeddings the index still
names. A step's function is the directory it writes (each `embed` is the
exception: it writes its vectors to the one cache in
`unified_grid_and_search_index/search_index/`):

```
<data_root>/
├── config.toml                     # the pipeline config (steps format)
├── <group>/ingest/                 # per-source raw stores (<group> is the source's id)
│   ├── entities.doltlite_db        #   (doltlite = SQLite + git-shaped history)
│   └── blobs.sqlite                #   attachment bytes by blake3 (plain SQLite)
├── <group>/render_markdown/        # per-source render store
│   └── indexed_markdown.doltlite_db  #   its documents, nodes, edges + render problems
├── unified_grid_and_search_index/                  # derived; a sync rebuilds it
│   ├── unified_grid_and_search_index/db.sqlite  # the datalib_nodes SQL index, each node's search terms and the search index (plain SQLite) — query this
│   └── search_index/               # search by meaning:
│       ├── inference_cache.sqlite  #   each chunk, by its prompt's hash
│       └── vectors.<model>.<generation>.f16  #   the chunks' vectors, a file per model
├── datalib_curated/                # what a person curates, one directory per app; nothing rebuilds it
└── system/                         # the server's own state
    ├── supervisor.sqlite           # sync requests, steps turned off, and the loop's record (plain SQLite)
    ├── runs/runs.sqlite            # every run's step states, log lines and metrics (plain SQLite)
    ├── api-token                   # this process's bearer token
    ├── library-id                  # this library's id, which a copied datalib: link names
    ├── bin/                        # the library's own programs, on every step's PATH
    ├── remote_media.doltlite_db    # the remote images a person let a source download
    └── disk_stats.sqlite           # bytes on disk and free space, over time (plain SQLite)
```

The binaries a release ships:

- `datalib-pipeline` — the sync runner.
- `datalib-step` — the built-in step commands.
- `datalib-http` — the API server and web UI.
- `datalib-applet` — the applets: one server for each `[[applets]]`
  entry, which the http server starts with itself (see "Applets"
  below); `datalib-applet search` is the search box from the command
  line.
- `datalib-doltlite` — the shell for reading and exporting the stores
  (see "Reading the mirrored data" below).
- `datalib-migrate-config` — rewrites a `config.toml` from a retired
  shape (see below).
- `datalib-file-inventory` — the directory-tree scanner, also reachable as a
  step.
- `latchkey-curl-router` and `curl-impersonate` — Cloudflare-safe HTTP
  for the downloaders.

A release's directory holds every one, with `latchkey` beside them.
End-to-end setup walkthrough:
[`docs/user/first_time_user.md`](user/first_time_user.md).

## Configuring sources

`<data_root>/config.toml` is TOML: a `[[groups]]` entry per source (an
`id`, a `name`, a `type`), one `[[steps]]` table per step with its `id`
(`<group>/<function>`, the tree it writes), its `command`
(`datalib-step run <function> <type>` for datalib's own steps),
`inputs` naming the steps it reads by that id, and `network`: `"any"`,
the default, for a step that may reach whatever the machine does, or
`"none"` for one the runner starts unable to open any internet socket. Datalib's steps also
write the `reads` and `locks` they need, and the file lists the verbs
`datalib-step` takes in a `[[programs]]` entry; `datalib-step examples`
writes all of it for you.
Top-level keys (`data_root`, `binary_dir`) go above the first `[[…]]`
header, and a step's `params` sub-tables come after its plain keys — a
`[…]` header ends the table it appears in.

- **From the CLI alone:** `datalib-pipeline init <data_root>` writes a
  `config.toml` with no steps and nothing else; `datalib-step examples
  <type> --append <data_root>/config.toml` adds a source (below), and
  the document index and its applets when the config has none yet.
- **Complete commented example:**
  [`configs/dag_example.toml`](../configs/dag_example.toml).
- **Every source, every option**:
  [`docs/user/config_examples/all_sources.toml`](user/config_examples/all_sources.toml)
  — one commented group per way into each source, with its steps and
  every option set, generated from the stanzas `datalib-step examples
  <type>` prints, so it always loads.
- **An old config:** one in a retired shape is refused. The app
  rewrites steps written as `group` + `function` or with a bare `command
  = "datalib-step"` when it next reads the file, keeping the old text as
  `config.toml.bak`. Steps that run a `datalib-step download …` command
  it leaves as they are and logs an error; `datalib-migrate-config
  <data_root> --force` rewrites those, and every other retired shape,
  from a shell.
- **Credentials**: web-API sources authenticate through `latchkey`,
  which ships beside the binaries. Per-source
  walkthroughs for getting cookies/tokens/exports are each source's
  page ([`docs/user/getting_your_data.md`](user/getting_your_data.md)
  lists them).
  On auth failure, sync events include a `hint` with the exact
  `latchkey` command for that provider (`latchkey auth browser …` or
  `latchkey auth set …`). With `LATCHKEY_GATEWAY`
  set, a latchkey gateway holds the credentials: the hint says so, and
  signing in or asking for access happens wherever that gateway is managed.
- **How far back (and ahead)**: every source that can mirror part of
  its history takes `since` in its method table (`[steps.params.api]`,
  `[steps.params.gmail]`, `[steps.params.google]`, …), and a calendar,
  Garmin and Baby Connect also take `until`. Each is a day (`"2026-09-01"`), an
  RFC 3339 instant, or an offset from the run's start (`"-30d"`,
  `"+21d"`; units `h`, `d`, `w`), so `since = "-30d"` keeps the last
  month without a daily edit. A record an offset slides past stays in
  the mirror, except in a windowed calendar, which drops events the
  window no longer reaches. An earlier `since` backfills on the next
  run. Each source's default and what the window bounds:
  [`config_model.md` §"Time windows"](dev/config_model.md#time-windows-since-and-until).
- The web UI's **Manage** tab scaffolds and validates the config
  (`GET /api/config/scaffold`, `PUT /api/config` validates before
  writing).

## Running a sync

CLI:

```sh
datalib-pipeline sync <data_root>                 # everything
datalib-pipeline sync <data_root> slack/ingest    # one source
datalib-pipeline check <data_root>                 # validate, run nothing
```

Every verb takes the data root or its `config.toml`. `check` prints *every* problem with the config rather than the first,
as `file:line:col: severity: message` with the offending line and a
`help:` line under each — so fixing a config takes one round-trip, not
one per typo. It also asks each step whose program takes `--check`
about its params, `datalib-step`'s included, as the app's config editor
does on a save (`PUT /api/config`, `POST /api/config/check`), so a
misspelled or misplaced option is reported at its line before a sync
rather than when the step runs, and an option that no longer does
anything is a warning there. Exit 0 when every entry loads, 1 if the
file is not a config at all, 2 if some entries were dropped or a step
would refuse its params. A root a newer Datalib wrote is not refused here: each
step refuses it when the runner starts, and is turned off until a build
that can read it runs.

`datalib-step examples <type>` prints each source's config stanzas:
for every way into the source, a minimal one (the least that syncs) and
a complete one (every option set, each with a comment). With
`--append <config>` it adds the minimal one to the config instead,
above the index groups, where the index steps read it by pattern
(`*/render_markdown`); in a config that names their inputs one by one
it adds the source's steps there, and it adds the time-series index
when a time-series source is the first. A config with no grid and
search index gets one, with its applets, and a config without the
`[[programs]]` and `[[locks]]` entries `datalib-step`'s steps need gets
those. A
source reached more than one way names the method (`--method gmail`),
and `--id` gives the group an id of its own, for a second account.
`--ingest-only` adds the group and its `ingest` step alone: no render
step, and no grid and search index when the config has none, so nothing
renders or indexes the source and it is read from its raw store
(`datalib-step help <type>` ends with its tables). The app opens on a
config with no index and shows its sources, their syncs and the logs,
without the Library tree, search or documents. It
refuses an id the config already has, and a result `datalib-pipeline
check` would refuse, writing nothing; the previous file is kept as
`config.toml.<UTC time>.bak`, one per append. Its page says how to do the same by hand.
`datalib-step help <type> <method>` lists every option with its type,
default and meaning. Both are read from the source's own config crate,
and a test loads and plans every stanza.

```sh
datalib-pipeline init ~/datalib
datalib-step examples slack --append ~/datalib/config.toml
datalib-step examples email --append ~/datalib/config.toml --method gmail --id work-mail
```

`sync` takes step ids after the root (several, or separated by commas):
it runs the named steps and everything downstream of them, and nothing
else — pending work in other sources waits for a full run. Its flags:
`--parallelism N`, and `--binary-dir DIR` (put at the front of every
step's `PATH`, so a bare `command` like `datalib-step` resolves there;
defaults to the config's `binary_dir`, else the directory
`datalib-pipeline` itself is in). The library's own
`<data_root>/system/bin/` comes next on that `PATH`, before the
shell's, so a program kept there runs by its bare name and travels
with the library. The other verbs that run steps are
`reset <data_root> <step-id>…` (see **Resetting** below) and
`compact` (see **Compacting the library** below); like a sync, each
is done by the app's loop when the app is up, and otherwise by one it
runs itself. A sync that fails with "has a shape this build's
DDL cannot be reached from by adding columns" is a raw store an older
build wrote in a shape this one cannot keep; nothing was changed, and if
upstream still has the data, `datalib-pipeline reset <data_root>
<source>/ingest`, then a sync of it, is the way through.

**To run one step, sync it** — never run `datalib-step` for it by
hand. The runner is what sets the step's environment, takes the root's
lock and records the version the step published, which is how the steps
that read it learn it moved; a step run by hand records nothing. An
ingest step always runs when synced; any other runs only if what it
reads moved, so to rebuild a source's documents from what is already
downloaded, reset its render step first:
`datalib-pipeline reset <data_root> slack/render_markdown`, then
`datalib-pipeline sync <data_root> slack/render_markdown`.
`datalib-step help <function>` gives the commands for each kind of step.

**The stderr stream is NDJSON and made for you**: `run_plan` (every step's
id and group, in topo order), then `invocation_start` / `step_start` /
`progress_*` / `log` / `hint` / `invocation_end` per invocation (one
process of one step), and one `request_end` as your request closes,
with a row for each step it reached — parse it instead of scraping
human output. A step that reads one that streams its output runs once
per seal it reads (unless it says `start = "after_inputs_settle"`), so
it may have several `invocation_end`s, each with the `status` of that
process; one that failed and was run again is an `error` line in the
step's log even when the step ends `succeeded`, and its `request_end`
row counts them in `failed_before`. Failures carry a kind
(`transient` / `rate_limited` / `auth` / `permission` / `data` /
`cancelled` / `incomplete`); the
runner already retries transient/rate-limited ones with backoff (each
attempt its own invocation, the wait shown as `waiting_for: backoff`), and
what a failed step committed is still read downstream; only a step
whose inputs were never written at all is `blocked`. Ctrl-C is graceful:
steps checkpoint-commit partial progress and the next run resumes.
Syncs are incremental and idempotent — re-running is always safe.

**You can sync while the app, or another `datalib-pipeline`, is syncing the
same root.** A sync is a *request*: one process runs the loop that serves
every request on the root, and your `datalib-pipeline` hands its request
to that loop, waits for it, and exits with your request's outcome. Pass
`--by <name>` so the request says who asked. How to wait for a request,
file one without waiting (`--no-follow`), watch it and its steps, read
`datalib-pipeline status` (its `owed` lines included) and stop it:
[building on Datalib](user/building_on_datalib.md#waiting-not-waiting-and-stopping).

There are four verbs, and each is the same row written two ways: from
a shell with no server needed, or over HTTP while the app is up.

| verb | CLI | HTTP |
|---|---|---|
| sync | `datalib-pipeline sync <config> <step> --by claude` | `POST /api/requests {"roots": ["<step>"], "by": "claude"}` (no roots: every source; one request per source) |
| stop a sync | `datalib-pipeline stop <config> <request-id> --by claude` | `POST /api/requests/<id>/stop {"by": "claude"}` |
| turn a step off | `datalib-pipeline turn-off <config> <step> --by claude` | `POST /api/steps/<step>/turn_off {"by": "claude"}` (`/` in the id as `%2F`) |
| turn it on | `datalib-pipeline turn-on <config> <step>` | `POST /api/steps/<step>/turn_on` |

`<config>` is `<data_root>/config.toml`. A stop, a turn-off and a
turn-on take effect within a second. Turning a step off (the switch on
its Manage row) stops it if it is running, skips it in every sync until
it is turned on, and makes whatever reads it wait. It does not hold a
sync open: a sync whose only work is a step turned off closes without
running it. Turning it on starts nothing by itself. Each request and
each step turned off records who did it, so the Manage screen shows
"turned off by claude" or "Stop the sync of Work Slack, started by
claude". **Don't turn on or stop what a person started without saying
so.**

**Resetting** empties what a source downloaded: every row of its store
goes, and the doltlite history keeps them; its attachments stay in
`blobs.sqlite`, which nothing resets. Then what reads it runs, so its documents leave the grid,
and its next sync downloads everything again from nothing. Resetting a
render step (`slack/render_markdown`) instead rebuilds its documents
from what is downloaded, at once. With the app up, use `POST /api/reset
{"targets": ["slack/ingest"], "by": "claude"}`: whatever else is syncing,
the step is stopped if it runs and emptied at once, and the request that
carries the emptiness downstream is opened. It answers 204 once the
store is empty, or 202 if the step had not stopped within ten seconds and
is emptied once it has. The
Manage screen's row menu offers the same, and so does
`datalib-pipeline reset <data_root> slack/ingest`, with or without the
app up: it waits until the store is emptied and what reads it has run.
`datalib-pipeline sync <data_root> slack/ingest` then downloads it
again.

**Compacting the library.** A doltlite store never edits in place, so every
sync leaves chunks behind that no commit reaches; a store that refills
whole tables each run (Lightroom, Apple Photos, Apple Messages) can carry
several times what it holds. Compacting the library gives it back:

| | what goes | what stays |
|---|---|---|
| compact | chunks no commit reaches, in every store | every commit of every store |
| … and drop old versions on derived data | the same, and the older commits of each render store | every commit of every download store; the latest of each render store |

```sh
datalib-pipeline compact ~/datalib
datalib-pipeline compact ~/datalib --drop-old-versions-on-derived-data
```

Derived data is each source's rendered documents, which Datalib
rebuilds from the downloads; only the History card reads their old
versions. The grid index keeps no history; either way it is rewritten
with its pages in order, which keeps searches sorted by a column fast.
Each store needs about its own size free on disk while it is rewritten,
and takes minutes per ten gigabytes; the steps it touches, and what
reads them, wait meanwhile. With the app up, the
status bar's "Compact the library…" does the same, and so does `POST
/api/compact {"by": "claude"}` (adding
`"drop_old_versions_on_derived_data": true` for the second, and
`"targets": ["lightroom/ingest"]` for one step only), which answers 204
when done or 202 while it runs on; `GET /api/config`'s `compaction`
says how far it has got.

**Logs.** Every line any Datalib process wrote, and every invocation
(one process of one step), is in `<data_root>/system/runs/runs.sqlite`,
plain SQLite that stock `sqlite3` reads with no server up:

```sh
sqlite3 <data_root>/system/runs/runs.sqlite \
  "SELECT l.ts_utc, p.process, l.step, l.level, l.target, l.msg
     FROM log l LEFT JOIN processes p USING (process_id)
    WHERE l.level IN ('warn', 'error')
    ORDER BY l.seq DESC LIMIT 50"
```

Its tables, and the same over HTTP (`GET /api/runs`, `GET /api/log?q=`
in the search bar's grammar), are in
[logging](dev/logging.md#reading-it).

## Before you answer from the copy

The copy is only as good as what was synced into it, and an agent that
answers from it without checking can be confidently wrong. Each time:

1. **Search what is already there before syncing anything.** The person
   may have mirrored the source already. An empty answer means nothing
   matching is in the copy; it does not mean the service has no such
   data. Check whether the source is configured at all (a `[[groups]]`
   entry with its `type` in `<data_root>/config.toml`), and offer to
   sync it.
2. **A sync is over when its request ends, and not before.**
   `datalib-pipeline sync` returns when its request closes, with its
   outcome as the exit code; over HTTP, a request's `state` leaves
   `open` ([waiting for a
   sync](user/building_on_datalib.md#waiting-not-waiting-and-stopping)).
   When the loop starts, it first runs
   each step's command with `--prepare` appended, to bring what the step
   stored to this build's shape; that pass downloads nothing, is listed
   in `GET /api/runs` as a job of kind `prepare`, and usually ends within
   seconds, which is not your sync finishing. After an upgrade the pass
   can find stores it has to rebuild: the loop then runs their render
   and index steps again, in a request by `upgrade`, and your request
   waits, its steps `waiting` with `waiting_for` `upgrade`, until that is done,
   which can take half an hour on a large library. While `GET
   /api/config`'s `upgrade.upgrading` is true, search and the grid answer
   from what the index holds so far.
3. **Check that the copy is complete.** A request that ended `failed`
   left part of the copy unfinished, and one that ended `done` can still
   hold records whose parts could not be read. Three checks, each of
   which should come back empty before you build an answer on the copy:
   - `datalib-pipeline status <config>`: a line `owed <step>  <n>` is work
     a run saw waiting and did not get to.
   - the source's `problems` table, which names each record a download
     could not fetch or read whole ([reading the raw
     stores](user/raw_stores.md) § "`problems`"):

     ```sh
     datalib-doltlite -readonly <data_root>/<source id>/ingest/entities.doltlite_db \
       "SELECT severity, reason, scope_key, sample FROM problems WHERE severity IN ('error', 'warning')"
     ```

   - the source's own check for records it still owes, where it keeps
     one, printed by `datalib-step help <type> check`.

   When any is not empty, sync again first, and if the person has
   already seen an answer, tell them what has changed.
4. **Say what the copy covers.** Each source mirrors less than the whole
   service by default (Slack: the channels the account is in, no DMs),
   and some things it can never see. `datalib-step help <type>
   limitations` lists both. Say what the copy covers in your first
   answer from it, or ask before the first sync when it would change the
   answer. To ask a narrower question, query the copy; don't narrow the
   copy with `since`, because anything older than `since` is never read.

## Reading the mirrored data

Pick the surface that fits the question:

- **The search box, from the command line** — `datalib-applet search
  <data_root> '<query>'` answers a search exactly as the app's search
  box does, with no server and no token, and prints the JSON
  `/search` would (below): the query language, `--limit`,
  `--offset`, `--sort` and `--within` are the same. Page with
  `--offset` set to the answer's `next_offset`. It reads only, so it is
  safe beside a running sync or app.

  ```sh
  datalib-applet search ~/datalib 'from:picard after:2026-10-01 is:document' --limit 20
  datalib-applet search ~/datalib 'warp core semantic:off'
  ```

  It exits 1 when the answer is not the whole search you asked for (a
  refusal, an error, a part that could not answer), with each reason on
  stderr; an empty answer with exit 0 means nothing matched.
  [Searching your mirror](user/searching.md) § "When the search says
  no" has each case. Free text loads the embedding
  model and the vectors first, each command afresh, which on a large root
  takes tens of seconds; `semantic:off` in the query loads neither. A running
  app holds them loaded, so `GET …/search` has no such wait.
- **SQL over everything** — the `datalib_nodes` union table in
  `unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`:
  every node of every source, one row each, a message and a reaction as
  much as a thread, a channel and a folder. Each has `provider`, `kind`,
  `created_at`, `modified_at`, `touched_at`, `author`, `name` (a
  document's title; NULL on a message inside one), `preview` (the first
  240 characters of its text; the whole text is in the document's
  markdown), `document_uuid` (the document it is in), `parent_uuid` (the
  node it sits under: a reaction's is its message, a message's its thread,
  a thread's its channel; its project or folder is further up that chain),
  etc. `is_document = 1` picks the documents — the thread, the
  conversation, the PR, the page — and leaves out the messages inside
  them, which is usually the count you meant. Every column:
  [`datalib_nodes`](dev/datalib_nodes.md); the links between documents:
  [edges](dev/edges.md).

  Two ways to run SQL, against the grid index or any other store:

  - **Over HTTP, with nothing installed:** with the app up,
    `POST /applet/unified_grid_and_search_index/sql` runs one `SELECT` you
    write against any store under the data root (the grid index, every raw
    and render store, the log, the loop's record) and answers a page of
    rows as JSON. This is the way in from a container, another machine, or
    anywhere you can make an HTTP request but not run `datalib-doltlite`:
    [the applets](user/applets.md#reading-any-store-with-sql).

  - **From a shell:** **`datalib-doltlite`** ships beside `datalib-pipeline`
    (plain `doltlite` in the docker image). Its argv is `sqlite3`'s.
    **Always pass `-readonly`**: a transaction a writable session holds
    open stalls the sync.

    ```sh
    datalib-doltlite -readonly unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite \
      "SELECT provider, count(*) FROM datalib_nodes GROUP BY 1;"
    ```

    The grid index is plain SQLite in WAL mode, rebuilt from the sources
    and keeping no history. Stock `sqlite3 -readonly` refuses a WAL file
    nothing else has open (`unable to open database file`), and cannot
    read a doltlite store at all; `datalib-doltlite` reads both. One pipe
    turns either into a standalone plain SQLite copy (a doltlite store's
    copy carries its data, not its history):

    ```sh
    datalib-doltlite -readonly unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite .dump \
      | sqlite3 grid.sqlite
    ```

    A Python program that runs many queries can keep a store open with
    `imbue-datalib-reader` instead. [doltlite](dev/doltlite.md) has
    that, history, diffs and a crashed writer.
- **Markdown** — each conversation or document as human-readable
  markdown: `datalib-step markdown <data root> --source <group> --document
  <document_uuid>` prints one, `--out <folder>` writes every one as
  `<folder>/<group>/<document_uuid>.md`, and `GET
  /applet/unified_grid_and_search_index/doc/{document_uuid}` serves it.
  The render store keeps every document; there are no `.md` files under
  `<group>/render_markdown/` to read.
- **Render stores** — a source's documents and nodes as its render step
  wrote them, before the grid index copied them, in
  `<group>/render_markdown/indexed_markdown.doltlite_db`. [What its tables
  hold](dev/render_store_tables.md) has every table and column.
- **Raw stores** — the per-source doltlite stores under
  `<group>/ingest/` keep what the service sent, when the rendered form
  isn't enough: Slack's and Google Calendar's JSON, Gmail's original
  message. [Reading the raw stores](user/raw_stores.md) is the map: how
  to open one (`payload` is JSONB, so
  `json(payload)`), how to read one commit and follow changes; each
  table and column, with the ids that trip people up, is under "The
  raw store" on the source's page (`datalib-step help <type> tables`). An
  attachment or a person's photo a page links as
  `/data/<group>/<function>/blob/<hash>`, as a source not yet on keys
  links one, is a row of that step's
  `blobs.sqlite`: fetch the path from `datalib-http` with the token, or
  read the row (`SELECT bytes FROM cas_objects WHERE blake3 = '<hash>'`).
  One linked by its key, `…/ref/<edge table>/<ref>`, is a row of that
  store's `refs` once it is held (`SELECT blake3 FROM refs WHERE edge = ?
  AND ref = ?`), and answers 404 from the server until then
  ([rendered documents](user/rendered_documents.md#attachments-and-images)).
- **A calendar's occurrences** — what Google's
  `events.list?singleEvents=true` returns: a `calendar` source's
  `render_occurrences` step writes every occurrence of every event, from the
  first to 400 days after its last run unless its params say otherwise, to
  `<group>/render_occurrences/occurrences.doltlite_db`, one row each,
  with Google's instance ids and moved and cancelled dates applied:

  ```sh
  datalib-doltlite -readonly calendar/render_occurrences/occurrences.doltlite_db \
    "SELECT start_time, title FROM occurrences
      WHERE start_utc < '2026-11-02T00:00:00Z' AND end_utc > '2026-10-26T00:00:00Z'
      ORDER BY start_utc;"
  ```

  `occurrences_window` says which days the rows cover, and `unlisted`
  names any event whose occurrences could not be worked out. A Google
  `payload` has its times in the calendar's zone, as Google's API does;
  `start_time` is in the event's own. The columns:
  [Reading the raw stores](user/raw_stores.md) § "A calendar's
  occurrences".
- **HTTP API** — `datalib-http <data_root>` serves the app and, under
  `/applet/unified_grid_and_search_index/`, the search, each document, the
  Library tree, who a handle is and `/sql` above: [the
  applets](user/applets.md) lists every route and what each answers.
  Beside them, `GET /data/<group>/<function>/blob/<hash>` and
  `…/ref/<edge table>/<ref>` are an attachment or photo a page links,
  `POST /api/data/held` which of those keys hold bytes, `GET /api/log?q=…`
  the log in the search's grammar ([logging](dev/logging.md) §"Reading
  it"), `GET /api/dag` the step graph, and the sync routes above. Every
  route needs the API token (below).

### The API token

Every route `datalib-http` serves needs the server's per-process API
token, and whoever holds it can do anything the app can: loopback does
not keep a *web page* out, and `PUT /api/config` runs arbitrary
`command` strings. Read it from the running server and send it as a
bearer token:

```sh
TOKEN=$(cat <data_root>/system/api-token)
curl -H "Authorization: Bearer $TOKEN" "<origin>/api/health"
```

It is minted fresh on every start, so re-read the file rather than
caching the value; `DATALIB_TOKEN=<value>` pins it. The onboarding
guides at `<origin>/agent/cards.md` and `<origin>/agent/config.md`
are readable without it.

## Building a tool or app on Datalib

[Building on Datalib](user/building_on_datalib.md) is the guide: whether
to read the mirror or the service's API, where to keep what your app
adds, when to ask for a sync and how to wait for it, how fresh the
mirror is, and your derived data as a step. **Never write to a source's
raw store**: its `ingest` step is its one writer, so keep what your app
adds in a store of its own beside it.

## Extending Datalib

- **Custom step commands** — the headline extension point. Any
  executable can be a pipeline step: declare it in `config.toml` with
  `command`/`inputs`/`params`, and the runner feeds it
  flags + env vars and (optionally) parses NDJSON progress/outcome
  events from its stdout. A plain shell script works; adopting more of
  the protocol buys incrementality, live progress, and retry
  classification. **Read
  [`docs/dev/step_protocol.md`](dev/step_protocol.md)** — it is
  the complete contract, with minimal shell and Python examples. The
  rules behind the scheduler (what makes a step stale, what a dropped
  entry costs) are [the runner's README](../datalib/backend/dag/README.md).
- **Custom UI cards** — the web UI can host agent-authored components
  (ES modules whose default export is a card factory, saved with
  `PUT /api/lib/{name}`). The
  server serves its own guide for this at **`GET /agent/cards.md`**
  (and one for config-editing agents at **`GET /agent/config.md`**).

## Applets

An applet is a long-lived server the app runs, one per `[[applets]]`
entry in the config, at `/applet/<id>/` behind the API token. Search, the
contacts app, the Annotations app, the time-series index, photos and the
Slack browser are all applets. A sync needs none of them; what they serve
needs the app up. [The applets](user/applets.md) lists what each one
serves, and [writing an applet](dev/applets.md) is how to add one.

## Who a handle is: the contacts app

Sources know a person only by *handles* (`email:riker@enterprise.org`,
`tel:+12025550101`, `slack:T01/U02`), so one person arrives as several.
The contacts app links handles to one contact, which every chip draws
and `with:contact:<id>` searches follow at once.

An agent **proposes**: send one batch to `POST
/applet/datalib_contacts/proposals`, and nothing is final until the
user says Yes to it on the contacts card. **Don't reach for
`POST /link`:** it is recorded as the user's own decision and never
reviewed. [The contacts app](user/contacts_app.md) has the steps.

### Finding what someone said by their name

A Beeper, Discord, Google Chat, Notion, Signal, Slack, Todoist or
WhatsApp message is stored with its people's ids and not their names.
`from:riker` always finds what Riker wrote. Whether the bare words
`riker warp` do is `params.resolve_names` on the
`unified_grid_and_search_index` step, one setting for the whole library:

| value | a message is indexed and embedded under |
|---|---|
| `"contact_or_source"` | the name of the contact the person is linked to, else what the source calls them |
| `"source"` | what the source calls them |
| `"off"`, or no key | no name |

A new library says `"contact_or_source"`. An older one may have no key, so if a
name typed as a word misses someone's messages, look there first. Setting
it, or changing it, makes the next sync index those sources' documents
again and embed again the chunks that hold a name, which can take hours
in a library with years of chat: tell the user first. Nothing is
downloaded or rendered again.

## What a person says about things: the Annotations app

The Annotations app keeps what the user says about anything with a
name: labels they make and nest (`real`, for who is not spam, among
them), stars, a thumbs up or down, comments. `label:`, `rating:`, `pick:`
and `comment:` find them beside what the sources said. Propose the same
way as to the contacts app: one batch to `POST
/applet/datalib_annotations/proposals`, which waits for the user's Yes.
[The Annotations app](user/annotations_app.md) has the steps.

## Feedback

Something broken, missing, or confusing? **File an issue at
<https://github.com/imbue-ai/datalib/issues>** — that is the preferred
channel, and every report is welcome. Two kinds are equally wanted:
what exists and misbehaves (a one-line "this doc is wrong", a full
bug), and what would make Datalib easier to wield for whatever you and
the user are trying to do with it — a surface that fought you, a query
you had to work around, a use case it doesn't serve yet. Paste the
`datalib-pipeline check` output or the failing step's `invocation_end` event
where you have one; it saves a round-trip. If you cannot reach GitHub,
write the report out for the user to file. **The tracker is public:
keep the user's private data out of it.** Log lines and events can
quote message text, email addresses, channel names and file paths —
redact before pasting, and never attach a store or a rendered
document.

## Troubleshooting quick hits

- **Auth failures**: look for the `hint` event in the sync stream — it
  contains the provider-specific `latchkey` walkthrough. Cloudflare
  403s despite a fresh cookie usually mean a flagged IP/UA; wait or
  change networks.
- **"Why did/didn't this step run?"**: `system/supervisor.sqlite` is
  plain SQLite. `select step, state, waiting_for, state_detail from steps` says what
  each step is doing and what it waits on; `select step, reads,
  last_status, last_failure_kind, last_error from steps` gives each
  step's input versions at its last success and how it last ended (a
  `permission` failure is the OS refusing a read: choose the folder
  again in the app, or grant Full Disk Access); `select * from sinks` the version each tree was published at.
  A step re-runs when an input version moved (download steps always run
  — their input is a remote service). `select step, started_at_utc from
  invocations where outcome is null` is what is running now.
- **A step fails with "Operation not permitted" on a connection**: its
  entry says `network = "none"`, so the runner started
  it unable to open an internet socket. Each refused attempt is an
  error line in the step's log and a `network_refused` row in the
  `problems` table of `<data_root>/<step id>/sandbox.sqlite`, which the
  app shows as a problem of the step. Set `network = "any"` on a step
  that has to reach the internet. On a mac and on Windows the holds are
  on by default, and Linux holds only with `DATALIB_STEP_SANDBOX=on`. On
  Windows nothing is reported, and the step's own error says error 10013,
  or "Access is denied" for a file: such a step reads nothing outside its
  library, Datalib's folders, Windows and Program Files.
- **On a mac, a step fails with "Operation not permitted" on a file**:
  every step and applet may write only its library, the temp folder,
  Datalib's cache folders and Metal's shader cache, and not
  `config.toml`, `system/bin` or `system/packages`. A refused write is a
  `write_refused` row, as above, naming the path, unless macOS dropped
  its report: it drops some after the machine has refused nothing for a
  few minutes
  ([`config_model.md`](dev/config_model.md#what-a-step-may-write-on-a-mac)).
- **A sync stuck on `database is locked`**: something holds a write
  transaction on that store — usually a writable `doltlite` session;
  close it. Uncommitted leftovers need no repair, since the next
  writer's open discards them
  ([`docs/dev/doltlite.md`](dev/doltlite.md#locks-and-writers)).
- **A config the runner rejects**: `datalib-pipeline check
  <data_root>/config.toml` lists every problem with a line number;
  `PUT /api/config` (or the Manage tab) returns the same list in
  `diagnostics`, `datalib-step` steps whose params a sync would refuse
  included, and writes nothing. A data root holding a pre-TOML
  `config.yaml` reads as unconfigured — set it up again from the app.
- **Every step reads `waiting for disk space`**: the data root's disk
  went under the config's `[disk_space]` pause line (10 GB unless the
  config moves it), so the loop stopped what ran and starts nothing
  until the disk is back to the resume line (15 GB). A one-shot
  `datalib-pipeline` that seems to hang after its `run_plan` line is this:
  each held step logs `waiting for disk space: …` once. Free space, or
  lower the lines; the open syncs carry on by themselves.
- **A step that silently stopped running**: check `diagnostics` on
  `GET /api/config`, or `datalib-pipeline check`. A config with one unusable entry
  still loads — that entry is dropped and everything else runs — so a
  source can leave the pipeline without anything failing. The Manage
  screen shows such a row as *Not loaded* or *Can't run*, with the
  reason; `check` prints it.
