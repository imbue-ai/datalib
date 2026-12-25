# Datalib (Project Data Liberation ✊) — first-time user guide

Datalib is about ***personal data sovereignty***. It liberates your data from silos and helps you run powerful AI tools on it, locally, on your own terms.

This guide installs the command-line tools and walks you through your
first mirror. Two other ways in, if this one doesn't fit: the macOS
desktop app on the [latest release](https://github.com/imbue-ai/datalib/releases/latest)
does the same thing behind a folder picker, and the
[Docker image](docker.md) keeps everything inside a container that
sees only the folders you mount, with a demo library already loaded.
The sections on credentials (step 2) and on getting your data back out
(step 8) apply to all three. To look around before bringing your own
data, open the [sample library](sample_library.md) each release
publishes.

> 🛑 **WITH GREAT POWER COMES GREAT RESPONSIBILITY** 🛑
>
> These tools accumulate a lot of high-value data in one place. Make
> sure the computer you run them on is a safe place to keep it.
>
> Think at least three times before running an agent on this data,
> then think again. Understand the
> [lethal trifecta](https://simonwillison.net/2025/Jun/16/the-lethal-trifecta/):
> nearly everything these tools collect is both **private data** and
> **untrusted content**.
>
> Most agentic harnesses are effectively **exfiltration scripts**.
> Running one on your private data uploads that data to a third party,
> where you have very little control over what happens next. Ask
> yourself: "would the people who sent me these messages be OK with me
> sending them to Anthropic, OpenAI, or Google?" Because that is what
> you are doing when you run an agent on this data.
>
> **Deletes might not actually delete from your local copy.** The
> stores are doltlite databases (SQLite with git-shaped history), which
> keep every version of your data as it changes. That helps you recover
> from unintended data loss, and it cuts both ways: a message deleted at
> the source is gone from the current view but still recoverable from
> the history. If you truly need something gone, delete the whole
> `.doltlite_db` file. We lean toward keeping: history you have is easy
> to delete, and history you lost is gone for good.
>
> **Your sign-ins act as you.** Step 2 stores live session cookies and
> tokens on your machine with `latchkey`. **Any process, script, or AI
> agent that can run commands as your user can invoke `latchkey` (or
> read its store) and thereby ACT AS YOU on these services**: read every
> conversation, send messages, change settings, impersonate you to
> coworkers. There is no password prompt, MFA challenge, or confirmation
> between a shell command and your identity on these services, for as
> long as the credentials remain valid. Only sign in on a machine you
> trust.
>
> **Terms of service.** Discord's rules forbid automating a personal
> account, which is what the [Discord](sources/discord.md#discord)
> source does, and say it can get the account terminated. The Claude.ai,
> ChatGPT, Garmin and Baby Connect sources sign in as you and make the
> same undocumented requests those services' own apps make. It is your
> data, but check the terms of the services you use, and know that
> those requests can change without notice.

## 0. Prerequisites

None. The release tarball carries the binaries. The one other thing a
sync runs is `latchkey`, the Node program that holds your credentials:
Datalib fetches a Node runtime with latchkey in it, at the versions it
was tested with, from the same release, checked against the sha256 the
tarball carries. You do not need `node`, `npm` or `npx`. The `latchkey`
command does not fetch it itself, so step 1 fetches it with
`datalib-step pull-runtime`, into `~/.cache/datalib/runtime`.

That cache holds one release's runtime at a time and every install on
the machine shares it, so fetching a new release's removes the one an
older install runs on. To run a release beside another, set
`XDG_CACHE_HOME` for every command of that install. On a machine that
cannot reach GitHub, unpack the release's `runtime-<platform>.tar.gz`
into a folder named `runtime` beside the binaries
(`~/.local/lib/datalib/runtime` for the installer's layout), which is
where they look first.

## 1. Install the tools and make a data root (here it's `~/datalib`)

One command installs the binaries from the GitHub Releases page — no
`gh`, no GitHub account:

```sh
curl -LsSf https://raw.githubusercontent.com/imbue-ai/datalib/main/scripts/install.sh | sh
```

This downloads the release the script names, verifies its hash, unpacks
it into `~/.local/lib/datalib` and links the tools into
`~/.local/bin`. The ones you will meet in this guide:

- `datalib-http` — the app: a local web server with the UI built in.
- `datalib-pipeline` and `datalib-step` — the sync pipeline, which the app
  runs for you and which you can also run from the terminal.
- `datalib-applet` — serves the search grid, your contacts and your
  annotations inside the app, and searches from the terminal with no app running:
  `datalib-applet search ~/datalib 'from:picard warp core'` prints what
  the search box would find, as JSON. [Searching your
  mirror](searching.md) is the query language both take.
- `datalib-doltlite` — the shell for reading and exporting your stores
  (step 8).
- `datalib-migrate-config` — rewrites a config file from an older
  Datalib (step 3).

Also installed: `latchkey` (the credential tool, step 2, running on
the fetched Node runtime), `datalib-file-inventory` (a standalone directory
scanner) and the two binaries the web-API sources fetch through,
`latchkey-curl-router` and `curl-impersonate`. If
`~/.local/bin` isn't already on your `PATH`, the script prints the exact
line to add to your `~/.zshrc` — add it and restart your shell.

Three optional knobs:

- `DATALIB_INSTALL_DIR` — link the tools somewhere else, e.g.
  `DATALIB_INSTALL_DIR=~/bin curl -LsSf …/install.sh | sh`
  (`DATALIB_LIB_DIR` moves the unpacked tarball).
- `DATALIB_VERSION` — install another release tag, e.g.
  `DATALIB_VERSION=v0.30.1 curl -LsSf …/install.sh | sh`. By default the
  script installs the release it names, which moves to each new release
  shortly after it publishes.
- `DATALIB_LIBC` — Linux only: `gnu` or `musl`. Auto-detected: musl
  distros like Alpine, and glibc older than 2.39 (Ubuntu 24.04's), get
  the fully-static musl build. If a binary fails with
  ``version `GLIBC_2.xx' not found``, install again with
  `DATALIB_LIBC=musl`: the static build runs on any Linux of the right
  architecture.

> The install script supports macOS on Apple Silicon and Linux
> (x86_64 / arm64; glibc 2.39 or newer, or any Linux through the static
> musl build); it auto-detects your platform and
> pulls the matching tarball. The source pages read a secret from the
> clipboard with macOS's `pbpaste`; on Linux, substitute your clipboard
> tool.

### Checking who built what you downloaded

The script checks the tarball against a hash written into the script
itself, so it installs exactly what the script names, and the script
comes from Datalib's `main` branch. To see for yourself that a download
was built by Datalib's release workflow from the release's own commit,
and not uploaded by hand, ask for its *build
provenance attestation*: a statement that workflow signed when it built
the file. You need GitHub's CLI, `gh`, signed in to any account. Set
`tag` to the release you installed:

```sh
tag=v0.55.0
gh release download "$tag" -R imbue-ai/datalib -p datalib-aarch64-apple-darwin.tar.gz
gh attestation verify datalib-aarch64-apple-darwin.tar.gz -R imbue-ai/datalib \
  --signer-workflow imbue-ai/datalib/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag"
```

The same check works on every file of a release except the `.sha256`
files: the other tarballs, the Node runtime (`runtime-*.tar.gz`) and the
desktop app's `Datalib-aarch64-apple-darwin.dmg`. It fails on a file
whose bytes differ by one bit, and on one built by any other workflow,
tag or commit. Releases up to v0.54.1 carry no attestation. The check
says where a file came from, not that the code in it is good.

The Docker image is checked the same way, by its digest: set `IMG` to
the image you run, as [Running Datalib in Docker](docker.md) does, and
pass `"oci://$IMG"` in place of the file:

```sh
gh attestation verify "oci://$IMG" -R imbue-ai/datalib \
  --signer-workflow imbue-ai/datalib/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag"
```

Check the digest you run, not a tag: given a tag, `gh` checks whatever
image the tag points at when you ask. The attestation is also stored
next to the image on ghcr.io, so adding `--bundle-from-oci` reads it
from there rather than from GitHub.

Next, make the data root — the folder everything gets written into —
and work from there:

```sh
mkdir -p ~/datalib && cd ~/datalib
```

Verify the install, and fetch the Node runtime `latchkey` needs in the
next step:

```sh
datalib-pipeline --version
datalib-step pull-runtime
```

## 2. Get access to some data

The options below cover the sources in the sample config. For every
other source — Gmail over the API, Fastmail, ChatGPT, Notion, GitHub,
Signal and WhatsApp backups off an Android phone, LinkedIn exports, and
the rest — see [**getting your data**](getting_your_data.md).

You don't need to install `latchkey`: the installer put it on your
`PATH` in step 1, and `datalib-step pull-runtime` fetched the Node
runtime it runs on.

### Who can use your sign-ins, and why

Every program running as you can read your mirror and use your
sign-ins, since it can run `latchkey` as well as Datalib can.
[Keeping your library private](keeping_your_library_private.md) says
why, what the desktop app's protected and encrypted libraries change on
macOS, and what to do about it on any computer.

### The sample config's three sources

- **A Google Takeout export, with no sign-in.** Request **Mail** at
  <https://takeout.google.com> and unpack it under `~/backups/`, so the
  mbox is at
  `~/backups/Takeout/Mail/All mail Including Spam and Trash.mbox`,
  the path the sample config reads
  ([Google Takeout](sources/google_takeout.md#google-takeout),
  [mbox](sources/email.md#email-mbox-or-jmap)).
- **Slack.** Run `latchkey auth browser slack`, which opens a browser
  for you to sign in ([Slack](sources/slack.md#slack)).
- **Claude.ai.** Register the service with latchkey, then store the
  `sessionKey` cookie you copy from your browser's DevTools
  ([Claude](sources/claude.md#claude)).

`datalib-step help <type>` prints a source's page, and if a sync later
fails with an auth error, the error message repeats the steps for
whichever source failed.

## 3. Configuration

The config lives at `config.toml` in your data root. Each source is a
**group** with an `ingest` step (bring the data in) and a
`render_markdown` step (turn it into readable markdown), plus a shared
index step that fans in over everything rendered. Every step names the
program it runs in `command`; Datalib's own steps run
`datalib-step run <function> <type>`, the type being the group's. A
one-source config looks like this:

```toml
data_root = "~/datalib"

[[programs]]
command = "datalib-step"
verbs = ["reset", "prepare", "compact", "collect", "check"]

[[locks]]
name = "index"
slots = 2

[[locks]]
name = "embedder"
slots = 1

[[groups]]
id = "claude"
name = "Claude"
type = "claude"

[[steps]]
id = "claude/ingest"
command = "datalib-step run ingest claude"
network = "any"
[steps.params]
api = {}

[[steps]]
id = "claude/render_markdown"
command = "datalib-step run render_markdown claude"
network = "none"
inputs = ["claude/ingest"]
reads = "pinned"

[[steps]]
id = "claude/embed"
command = "datalib-step run embed claude"
network = "any"
inputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]
reads = "files"
locks = ["embedder"]

[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
config_entries = true
network = "none"
inputs = ["*/render_markdown"]
reads = "pinned"
locks = ["index"]

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "any"

[[applets]]
group = "unified_grid_and_search_index"
id = "datalib_annotations"
command = "datalib-applet datalib_annotations"
network = "none"
```

A step's `id` is the directory it writes — `claude/ingest`,
`claude/render_markdown` — and the next step's `inputs` refer to it;
its first part is the group it belongs to. The `reads` and `locks`
lines keep steps that share files from running at once, and the
`[[programs]]` entry says which requests (such as a reset) `datalib-step`
understands; copy them as they are. Two TOML rules worth knowing
before you hand-edit: `data_root` has to come *above* the first `[[…]]`
header, and within a step the `params` sub-table comes last — anything
you write after a `[…]` header belongs to that header's table until the
next one.

You normally don't write this by hand. The app's first-run screen
writes the index step and the applets (search, your contacts and the
Annotations app) for an empty folder, and **Add source** on the
**Manage** tab fills in a source (next step). From a terminal, two commands do the same:

```bash
datalib-pipeline init ~/datalib
datalib-step examples slack --append ~/datalib/config.toml
```

The first writes a config with no steps and nothing else. The second
adds a source's smallest working config, and the index step and the
applets when the config has none yet, and makes sure the index step's
`inputs` read it; a source with more than one way in names it
(`--method gmail`), and `--id` names a second account's group.
If you'd rather hand-edit, copy
[**configs/dag_example.toml**](../../configs/dag_example.toml),
a complete commented example.

For ready-made configs and each source's knobs, the files in
`docs/user/config_examples/` are the reference — copy a file, or just
one source's entries, straight into `<data_root>/config.toml`:

- [**sample_config.toml**](config_examples/sample_config.toml)
  — the Slack source, the Claude source, and an email source that
  reads a Google Takeout `.mbox` from disk (the trio step 2 above sets
  up).
- [**claude_only.toml**](config_examples/claude_only.toml)
  — just the Claude source, plus the index step and the applets.
- [**all_sources.toml**](config_examples/all_sources.toml)
  — every supported source type with realistic defaults (including
  every input mode for email and contacts).

Each is compiled into `datalib-step` too, so a shell with no checkout
prints it: `datalib-step help docs` names them.

Upgrading from an earlier Datalib? `datalib-pipeline` refuses a
`config.toml` in an older shape with an error naming the fix: start the
app on the root once, which rewrites what it can and keeps comments, or
run this, which rewrites every retired shape, keeps the original as
`config.toml.orig` and drops comments:

```sh
datalib-migrate-config ~/datalib --force     # rewrites ~/datalib/config.toml
```

[The retired shapes](../dev/config_model.md#the-retired-shapes) lists
every rewrite.

Credentials are never in the config — sources that need them ask
`latchkey` at run time.

Whichever route you take, eyeball the `data_root` line at the top to
make sure it points at the folder you created.

## 4. Run the sync

The easiest way is through the app. From your data root:

```sh
datalib-http ./
```

It binds to `http://127.0.0.1:8731` by default and opens that URL in
your browser. On an empty folder the first-run screen offers to write a
config; the **Manage** tab, pinned in the sidebar, then lets you add
sources, and its **Sync everything** runs the pipeline (`datalib-pipeline` under the hood).

The URL it opens carries a one-time `?token=…`, the way a Jupyter
notebook server's does — the local API is authenticated, so that no web
page you happen to have open can reach it. Your browser trades the
token for a session cookie on that first load and drops it from the
address bar. If you want to open the app in a *different* browser (or
you closed the tab and lost the URL), the line the server printed is
still in your terminal, and the token is on disk at
`<data_root>/system/api-token`. The server prints that line only to a
terminal, so the token stays out of any log that keeps its output.

Prefer the terminal? Run the pipeline directly on your data root:

```sh
datalib-pipeline sync <data_root>
```

(`datalib-step` must be findable: on `PATH`, next to `datalib-pipeline` —
which is how the installer lays them out — or via `--binary-dir`. Pass
`<group>/ingest` after the root to sync just one source and what depends
on it.)

The first run is slow: it downloads everything. All of the data goes
into the data root.

The run is stoppable and resumable. Ctrl-C it, then run the same
command again to pick up where it left off. It commits what it has when
you Ctrl-C, so stopping is not instant.

Later runs of the same command are incremental and should be much
faster.

**During the run** you'll see, roughly in order:

- An `ingest` step per source: enumerate what the source has, then a
  progress bar as each new or changed item is fetched. New items come
  first.
- A `render_markdown` step per source: each conversation or document
  rendered into readable markdown, attachments included.
- The `unified_grid_and_search_index` step: one node per message or
  document, written into the SQL store at
  `<data_root>/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`,
  then each source's words into the keyword search beside them.
- An `embed` step per source: the embeddings of that source's part of
  search, which let a search match on meaning. Before the first
  `embed` runs, Datalib downloads its model (about 310 MB) once. **The first embed is slow**
  on a CPU, roughly 5–10 minutes per thousand chunks. It is resumable,
  so Ctrl-C and re-run is safe, and one source's `embed` can be turned
  off with the switch on its row of the Manage tab without touching
  the others. Re-runs
  after the backlog drains take seconds. A Mac embeds on its GPU
  (Metal). On x86_64 Linux with an NVIDIA GPU and its driver, an
  `embed` fetches Datalib's CUDA module and runs on the GPU
  (`datalib-step pull-cuda` fetches it ahead of time). An `embed` can
  also send its chunks to GPUs on your own Modal account once it owes
  `embed_on_modal_from_n_chunks` of them; the text of each chunk then
  leaves your machine (`datalib-step help dag-example` shows the
  settings). An `embed_images` does the same with a source's pictures,
  from `embed_on_modal_from_n_pictures` of them. A Garmin, YoLink or AirVisual source has no `embed`
  step: its markdown is daily summaries of numbers, which keyword
  search already finds.

**On disk afterwards** (with `data_root = "~/datalib"`):

```
~/datalib/
├── config.toml
├── claude/                         # one directory per group …
│   ├── ingest/                     #   the captured raw stores (precious) …
│   │   ├── entities.doltlite_db
│   │   └── blobs.sqlite
│   └── render_markdown/            #   … and the rendered documents
│       └── indexed_markdown.doltlite_db
├── slack/
│   ├── ingest/
│   └── render_markdown/
├── gmail-takeout/
│   └── …
├── datalib_curated/                # what you made by hand: contacts, annotations, Home's folders, muted problems
├── unified_grid_and_search_index/                  # the shared indexes, rebuildable
│   ├── unified_grid_and_search_index/db.sqlite  #   nodes + documents + edges + the search index
│   └── search_index/                #   each passage's vector, for search by meaning
└── system/                         # everything that isn't a source
    ├── supervisor.sqlite           # syncs asked for, and which steps are up to date
    ├── api-token                   # the running server's bearer token
    ├── lock, runner-lock           # held by the running server
    ├── library-id                  # this library's id, which a copied datalib: link names
    ├── remote_media.doltlite_db    # the remote images you let a source download
    ├── runs/runs.sqlite            # every run's step states, logs and metrics
    ├── disk_stats.sqlite           # bytes on disk, and free space, over time
    └── frontend/                   # UI components: the applets', and yours in frontend/user/
```

> **Backups:** quit the app and copy the whole folder, or point a
> backup tool at it. Each `<group>/render_markdown/` and
> `unified_grid_and_search_index/` are rebuilt by a sync, so a smaller
> backup can leave them out, but only together with `system/`, which
> would otherwise say they are still there.
> [Backing up a library](backing_up.md) says what to keep and why.

A per-step report prints when the sync finishes, and a machine-readable
`request_end` event lands on `datalib-pipeline`'s stderr (NDJSON — tee
stderr if you want to keep it). The exit code is non-zero if any step
failed.

## 5. Browse the result

If you synced from the app, you're already looking at the result —
`datalib-http` is the single-binary backend with the web UI embedded.
If you ran `datalib-pipeline` from the terminal instead, start it now from
your data root:

```sh
datalib-http ./
```

It opens your browser when you start it from a terminal; pass
`--no-open` if you'd rather click in yourself, and set
`DATALIB_BIND=127.0.0.1:<port>` to change the listen address from
step 4's default.

The API requires a token (see step 4). With `--no-open` you'll want the
URL the server prints, which already has it; to reach the API from a
script instead:

```sh
curl -H "Authorization: Bearer $(cat ./system/api-token)" \
  http://127.0.0.1:8731/api/health
```

A fresh token is minted every time the server starts, so re-read that
file rather than saving a copy. `DATALIB_TOKEN=<value>` pins one if you
need it stable across restarts.

To reach the app by another name, through a reverse proxy or from
another machine, see `datalib-http --help`; to show it inside a page of
your own, see [Showing Datalib inside your
app](building_on_datalib.md#showing-datalib-inside-your-app).

## 6. Re-syncing

Re-run the sync (**Sync everything** in the app, or `datalib-pipeline sync <data_root>`)
whenever you want to pull in what's new. Downloads are incremental and
the semantic index is content-hashed, so a re-run over an unchanged
corpus is a fast no-op.

## 7. Searching from the command line

`datalib-applet search` answers a search exactly as the app's search box
does, by words and by meaning, with no server running:

```sh
datalib-applet search ~/datalib "hello"
```

[Searching your mirror](searching.md) has the query language.

## 8. Getting your data back out

The point of mirroring your data locally is that it stays yours, so it
is worth knowing the exit before you need it. One command each turns
the documents and the databases into open formats:

- **The documents.** `datalib-step markdown <data root> --out <folder>`
  writes every conversation or document as an ordinary UTF-8 `.md`
  file, one each, at `<folder>/<source>/<id>.md`. Without `--out` it
  prints them (`--source` and `--document` pick one). The render stores
  are the only copy of the rendered text; nothing else under the data
  root is a `.md` file.
- **The databases.** The `.doltlite_db` files are
  [doltlite](https://github.com/dolthub/doltlite) stores — SQLite's SQL
  engine over a versioned, content-addressed file format, which is what
  keeps the record of what a source *changed or deleted* between syncs.
  The trade is that the file itself is not a SQLite file: point stock
  `sqlite3` at one and it says `file is not a database`.

  So export it. `datalib-doltlite` was installed alongside
  `datalib-pipeline` in step 1, and one pipe writes a plain SQLite database
  that every SQLite tool — `sqlite3`, Datasette, pandas, DB Browser,
  your language's stdlib — opens directly:

  ```sh
  datalib-doltlite -readonly ~/datalib/<group>/ingest/entities.doltlite_db .dump \
    | sqlite3 ~/source.sqlite

  sqlite3 ~/source.sqlite ".tables"
  ```

  The same command works on any `.doltlite_db` under your data root,
  the render stores under `<group>/render_markdown/` included.
  Attachments are not in those: their bytes live beside them in
  `<group>/ingest/blobs.sqlite`, which is plain SQLite already and
  opens as it is. So is the table of every node,
  `unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`, which is rebuilt from
  the stores and keeps no history; the same pipe makes a copy of it
  that opens anywhere.

  What the export gives you is the current state of every table, with
  its schema and indexes. What it leaves behind is the version history
  — the commit per sync that the diff-since-last-time answers come
  from. Keep the original if you want that; the export is a snapshot
  for other tools.

`datalib-doltlite` is a `sqlite3`-compatible shell, so you can also
just explore in place — `datalib-doltlite -readonly <file>` drops you
in a REPL. Pass `-readonly` whenever you are only looking: anything a
writable session commits is overwritten by your next sync, and a
transaction it leaves open stalls that sync.

From Python, `uv add imbue-datalib-reader` reads a store in place, with no
export: see [Reading the raw stores](raw_stores.md).

If you prefer a GUI, you have two options:

1. The Dolt team makes [the Dolt Workbench](https://github.com/dolthub/dolt-workbench),
   an open source database workbench with version control features.
2. A build of DB Browser for SQLite patched to open doltlite files is
   at <https://github.com/thadd3us/sqlitebrowser/releases> (macOS).

In the desktop app, **Browse** on a source's download row opens its raw store
read-only for you — in that DB Browser when it is installed, otherwise
in `datalib-doltlite` in Terminal. More recipes, including the commit history
and per-sync diffs, are in [`docs/dev/doltlite.md`](../dev/doltlite.md).

## 9. Feedback

Something broken, missing, or confusing? **File an issue at
<https://github.com/imbue-ai/datalib/issues>** — that is the preferred
way to reach us, and every report is welcome. Two kinds are equally
wanted: what exists and misbehaves (a typo in this guide, a sync that
won't finish), and what would make Datalib easier to wield for whatever
you want to do with your data — a step that was harder than it should
be, a use case it doesn't serve yet. For a bug, a copy of the error
message and which source it happened on is plenty. **The tracker is
public: keep your private data out of it.** Error messages and logs
can quote message text, email addresses and file paths — read what you
paste and redact it, and never attach a store or a rendered document.
