# The config model: groups, steps and functions

What a `config.toml` is made of, the naming rules, how an ingest step
says where its data comes from, and what checks each part. The runner's
own view — what it fingerprints, what it forwards, what a bad entry
costs — is [`datalib/backend/dag/README.md`](../../datalib/backend/dag/README.md);
the contract a step command implements is
[`step_protocol.md`](step_protocol.md).
[`configs/dag_example.toml`](../../configs/dag_example.toml) is a
complete config with every line commented.

## The kinds of entry

```toml
[[programs]]
command = "datalib-step"
verbs = ["reset", "prepare", "compact", "collect", "check"]

[[locks]]
name = "index"
slots = 2

[[groups]]
id = "work-slack"          # the directory; permanent
name = "Work Slack"        # free text; nothing depends on it
type = "slack"             # what is mirrored — makes this a source

[[steps]]
id = "work-slack/ingest"   # its group is the first part
command = "datalib-step run ingest slack"
network = "any"
[steps.params.api]         # the method: Slack's own API
channels = ["chat-qi"]

[[steps]]
id = "work-slack/render_markdown"
command = "datalib-step run render_markdown slack"
network = "none"
inputs = ["work-slack/ingest"]
reads = "pinned"

[[groups]]
id = "unified_grid_and_search_index"       # no type: it mirrors nothing

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
config_entries = true
network = "none"
# every source's render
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

**A group** is one thing on the Manage screen: an `id`, an optional
`name`, an optional `type`, an optional `description`. A source is a
group with a `type`; the unified grid and search index is a group without one.
`datalib-step` is told the `type` on its command line.

**A step** is an `id`, the tree it writes, whose first `/`-separated
part is its group, and a `command`, everything the program needs to
know about what to do. What the runner does with each, and why editing
a group re-runs nothing, is in [the runner's
README](../../datalib/backend/dag/README.md#a-step-is-an-id-and-a-command).
Datalib's own steps run `datalib-step`, the step program it ships,
as `datalib-step run <function> [<type>]`: `<function>` is what the
step does (`ingest`, `render_markdown`, …), and `<type>` is its group's
`type`, written for every step under a typed group. Such a step's id
must be `<group>/<function>`. Another program may write any id and any
command; a step whose id's first part names no `[[groups]]` entry is a
step outside any group.

A step of `datalib-step` also writes the `network`, `reads` and `locks`
it needs, since the runner infers nothing from the program's name:

- **`network`.** An ingest writes `network = "any"` to reach its
  service, an embed or `embed_images` to fetch its model the first time
  (and either to run on Modal), and perseus's render to fetch its model;
  the other steps only read the stores and write `"none"` (§"What a step
  may reach: `network`").

- **`reads`.** `ingest` writes none, since it reads nothing. `embed`,
  `embed_images`, `embedding_map` and perseus's
  `render_markdown` read their inputs off disk and write
  `reads = "files"`. Every other step writes `reads = "pinned"`, even
  while its `inputs` are empty, as a **fan-in**'s are until a source is
  added: a step that reads one function of every group by a pattern
  (§"The fan-ins read exactly their `inputs`").
- **`locks`.** `embed` and `embed_images` write `locks = ["embedder"]`,
  so one embedding model is loaded at a time, and every other
  step under a group with no `type` (`unified_grid_and_search_index`,
  `embedding_map`, `time_series_index`) writes `locks = ["index"]`. A
  source's `ingest` and renders write none, and hold the runner's
  default.

The file then declares those two locks in `[[locks]]` entries
(`embedder` with 1 slot, `index` with 2), since a
step that holds an undeclared lock is dropped, and lists the verbs
`datalib-step` takes in a `[[programs]]` entry. `datalib-step`'s own
code for all of this is `datalib_step/lib/src/step_entry.rs`, which the
examples and `examples --append` share.

`[env]` is a table of variables handed to every step, below each
step's own `env`. `datalib-step` reads three knobs from it:
`DATALIB_STEP_CHECKPOINT_CADENCE`, `DATALIB_STEP_RENDER_PAGES` and
`DATALIB_STEP_MODAL_MAX_SANDBOXES` (`step_protocol.md` § "How
`datalib-step` fits").

**An applet** is a server the http gateway spawns on demand. Its `id`
is the mount prefix and a JavaScript identifier, unique on its own and
not composed; `group` on an applet only says which Manage row it is
filed under. Its `network` works as a step's (§"What a step may reach:
`network`").

**A diff group** is a group of `type = "diff"`: it mirrors nothing
itself and renders what changed in another source's raw store between
two commits. Its render step runs `datalib-step run render_markdown diff
--source-type <type>`, where `<type>` is the type of the source it
compares, and reads that source's `<source>/ingest` as its first input.
The two commits are under `params.diff` (`from` and `to`, both required,
and `max_documents`, the most documents a side may render before the
step fails, default 1000); the rest of `params` is the source type's
render config. It may also carry an `embed`, like a source. How the step
computes it is [parse and render § "Rendering the delta
itself"](data_architecture_parse_and_render.md#rendering-the-delta-itself);
`configs/dag_example.toml` has one.

A diff is asked for, never standing. The pair is fixed in the step's
params, so a later run, after the source syncs again, renders the same
comparison; what it shows changes only when someone changes the pair.
There is no default pair, and no diff whose `from` follows the source as
it syncs. And a diff group's type is `diff`, not its source's: a group
with a source's `type` is a source, and every rule written for sources
would then need an exception for a group that mirrors nothing.

A diff group's tree is worth nothing kept: both commits stay in the
source's store, so comparing them again rebuilds it. Removing a diff
group therefore offers to delete the tree too (a purge:
[`dag/README.md`](../../datalib/backend/dag/README.md#resets-and-purges)).
Without that, a group re-added under the same id and definition would
read as up to date and write nothing.

A `[[packages]]` table lists the packages the library uses,
each pinned by its manifest's hash. A step or applet runs one of a
package's programs by its path under the data root, in its `command`;
`packages.md` is the rest.

`docs/user/config_examples/` has the shapes people start from.

## Naming rules

- A group id, and each `/`-separated part of a step id, is one
  portable filename segment: lowercase letters, digits, `.`, `_`, `-`,
  not starting with `-`, never `.` or `..`. Lower case because each
  names a folder and
  a Mac's disk does not tell `Email/` from `email/`: with one spelling
  per folder, no two ids name one folder on any platform. An applet id
  is a lowercase JavaScript identifier for the same reason (it names
  `system/frontend/<id>/`).
- `system` is reserved for the runner's and server's own state, and
  `datalib_curated` for what a person curates by hand; no step id
  starts with either.
- Step ids are unique and never nested: two steps under one tree would
  be two writers on one doltlite file.
- `datalib-step`'s functions are the last part of their step's id:
  `ingest`,
  `render_markdown`, `render_time_series`, `render_occurrences`,
  `embed`, `embed_images`, `unified_grid_and_search_index`, `embedding_map`,
  `time_series_index` (`datalib_step/lib/src/function.rs`, tested against the layout constants
  the render and index crates use). `unified_grid_and_search_index` and `embedding_map`
  write `unified_grid_and_search_index/<function>`, and
  `time_series_index` writes `unified_time_series_index/time_series_index`,
  and nothing else, because the applet that reads each finds it from the
  data root alone.
- A source whose type has time series (`SourceType::renders_time_series`
  in `datalib_step/lib/src/source_type.rs`: `garmin`, `yolink`,
  `airvisual`) has a `render_time_series` step beside
  its `render_markdown`, reading its ingest, and the
  `time_series_index` reads every such step (`*/render_time_series`).
  `docs/dev/time_series.md` is the design.
- A `calendar` source may have a `render_occurrences` step beside its
  `render_markdown`, reading its ingest: every occurrence of every event
  from the first to some days after the run's now, one row each, the
  way Google's `singleEvents=true` lists them. Its params are
  `days_ahead` (400) and `days_back`, which absent means the entire
  past. No index reads it. The rows and their
  columns: [`raw_stores.md`](../user/raw_stores.md#a-calendars-occurrences).
- An `embed` step takes one parameter, `embed_on_modal_from_n_chunks`,
  a whole number. Absent, the source's chunks are embedded on this
  machine and never leave it. Present, a run that owes at least that
  many chunks sends all of them to the person's own Modal account, and a
  run that owes fewer embeds them here; `0` sends every run.
  [`embed_on_modal.md`](embed_on_modal.md) is the rest.
- A source whose documents have pictures may have an `embed_images`
  step, reading `unified_grid_and_search_index`, so a search by meaning
  finds a node by what its pictures show
  (`datalib_step/lib/src/embed_images.rs`). It takes one parameter,
  `embed_on_modal_from_n_pictures`, which is to pictures what `embed`'s
  is to chunks. Absent, the pictures are embedded on this machine, at
  about 10 s each on four CPU cores, and never leave it. A `lightroom` or
  `apple_photos` source gives it one picture a photo; a `markdown`,
  `email` or chat source, each image a note or a message carries that is
  longer than 128 pixels on its long side, which leaves out icons and
  tracking pixels. Which picture of a photo it reads, and how pictures
  are filed, is in `datalib/backend/search_index/README.md`
  §"Meaning"; which formats the model reads, in
  `datalib/backend/embedder/README.md` §"Images".
- The search is the exception to "a step writes its own tree": each
  source's `embed` writes its chunks and their vectors, and each
  `embed_images` its pictures' vectors, to the one inference cache,
  `unified_grid_and_search_index/search_index/inference_cache.sqlite`,
  and `unified_grid_and_search_index` sweeps from it the vectors no
  chunk or picture names. So every `embed` and `embed_images` holds the
  one-slot `embedder` lock (below), and reads
  `unified_grid_and_search_index` off disk, so the runner never runs
  the two at once.
- A group's `type` names the thing mirrored, never the way it is
  reached — `claude` over the API or from an export, `contacts` over
  CardDAV or from `.vcf` files — and the product a person recognizes,
  not the vendor. Where a `datalib_nodes.provider` tag exists for a type,
  the two spell it the same way.

## Where the data comes from: the method table

An `ingest` step's params hold one table per method, and the table's
name is read *under the type*: a product has one API, so its table is
just `api`, and a type that is not one product qualifies its sources
(email's `jmap`, `gmail`, `mbox`). A table that reads files carries
its own `path`. Each type declares its own:

| type | methods |
|---|---|
| baby_connect, discord, garmin, github, gitlab, google_chat, google_drive, linear, notion, slack, todoist, yolink | `api` |
| chatgpt, claude | `api`, `export` |
| contacts | `google`, `fastmail`, `carddav`, `vcf` |
| email | `jmap`, `gmail`, `mbox`, `apple_mail` |
| calendar | `google`, `fastmail`, `caldav`, `calendly`, `ics` |
| lightroom | `catalog`, `backups` |
| airvisual, facebook, google_takeout, linkedin | `export` |
| signal, sms_backup_restore, whatsapp | `backup` |
| file_inventory, markdown, media, pdf | `fswalk` |
| beeper `texts` · apple_messages `messages` · apple_photos `library` · claude_code `sessions` · codex `sessions` · perseus `github` | |

`datalib-step help <type>` prints one source's methods and fields.

A method is *held* when its path is written and its value is neither
`null` nor `false`: a table counts by presence (`api = {}` is a
complete selection). A provider with more than one table refuses a step
naming two, so a store is filled one way. Three pairs are the
exception, each a past and a present of one thing, so a step may name
both and the present lands on top: `lightroom`'s `backups` folder and
its `catalog`; email's `mbox` beside `gmail`, a Takeout of the account
the API starts from ([Gmail](../user/sources/email.md#gmail)); and
`chatgpt`'s `export` beside `api`, which fills in the conversations the
store has never held before the API runs
([ChatGPT](../user/sources/chatgpt.md#chatgpt)).

Knobs that apply whatever the method (email's `only_extract_labels`,
the `common.*` envelope) stay at the top level of `params`. Render
knobs go on the render step, whose config is strict: download-shaped
params on a `render_markdown` step are refused.

## Time windows: `since` and `until`

A method that can mirror only part of a source's history takes
`since`, the oldest thing to mirror; a calendar, Garmin and Baby
Connect, whose days run forward, also take `until`. Both are keys of
the method table, and every one reads the same grammar:

| written | means |
|---|---|
| `2026-09-01` | that day; where an instant is wanted, its midnight in the run's offset (the machine's local one), so an hour off across a daylight-saving change |
| `2026-09-01T09:00:00-07:00` | that instant (RFC 3339, offset required); where a day is wanted, its date in its own offset |
| `-30d`, `+21d`, `-12h`, `-2w` | that far from the run's `now` (`DATALIB_DAG_NOW`), sign required, in hours, days or weeks |

A bound is resolved once per run, against the run's `now`, and the
download is handed an absolute value; so a relative window slides
forward run by run. A day before 1970 reaches back past anything a
source holds: Slack and Gmail ask from 1970 itself. An `until` before
its `since` is refused by `datalib-pipeline check` where neither the run's
clock nor its offset is needed to tell, and otherwise when a run
resolves them. A method that cannot honor `until` has no such key, and
naming one is refused as an unknown field.

| method | keys, and unset | what the window bounds | a record the window leaves behind |
|---|---|---|---|
| discord `api`, google_chat `api`, slack `api` | `since`: everything | a message's time | stays |
| claude `api`, chatgpt `api` | `since`: everything | a conversation's last update | stays |
| email `gmail` | `since`: everything | `after:` on the listing walk | stays |
| todoist `api` | `since`: the day the account joined | a task's completion time | stays |
| garmin `api` | `since`: a year before the first run, recorded; `until`: today | days | stays |
| baby_connect `api` | `since`: the eldest child's birthday; `until`: today | days | stays |
| calendar `google`, `fastmail`, `caldav` | `since`, `until`: no bound | events with any part inside | **dropped**: a windowed calendar is listed whole every run, and an event the listing no longer names goes |
| calendar `calendly` | `since`, `until`: no bound | a meeting's start | **dropped**, as above |

Garmin's default is a year because it costs one request per metric per
day. An earlier `since` backfills on the next run everywhere: each
source owes what its listing now names and its store does not hold.
YoLink's per-device `start` takes a day only.

**Several things, each with its own window: `fetch`.** A method whose
source has parts worth fetching to different depths takes repeated
`fetch` sections, each saying what it selects, in that source's own
words, and how far back:

```toml fragment
[[steps.params.gmail.fetch]]
labels = ["Inbox"]

[[steps.params.gmail.fetch]]
labels = ["Sent"]
since = "-90d"
```

Whatever the source, the sections mean the same:

- **What is fetched is the union.** Sections only add, so their order
  says nothing and a new one can never lose what another reaches.
- **A thing two sections select gets the wider window**, and a section
  with no `since` is the widest.
- **A section selecting nothing named takes everything** within its
  window. A name upstream does not have selects nothing and is a
  `config:` problem.
- **`fetch` replaces the method's own window and selection keys**, and
  the older keys are read as one section. A config with both is
  refused.

Only Gmail has it (`labels`, `since`, `whole_threads`;
[Different labels to different depths](../user/sources/email.md#different-labels-to-different-depths)
is the person's version). **No wizard form writes `fetch`**: edit the
config. Reopening such a source in its form keeps `fetch`, but the form
reads as if there were no filter, and choosing labels there writes the
older keys beside `fetch`, which the load refuses.

The window is a key of each method rather than one range under
`[steps.params.common]`, so what a source cannot honor is a missing
key, which the schema and the field reference already say.

## A source that no longer downloads

When upstream is gone for good (an export you no longer have, an
account that was closed, a library copied from a machine that could
reach a service this one cannot), keep the source and turn its download
off in the download step's params:

```toml
[[steps]]
id = "linkedin/ingest"
command = "datalib-step run ingest linkedin"
network = "any"
[steps.params.export]
path = "/opt/datalib/demo/inputs/linkedin/linkedin_tng"
[steps.params.common]
download = false
```

The step still runs on every sync. It fetches nothing, reads none of
its inputs and signs in nowhere, and it publishes the raw store it has,
so every step reading it is up to date. (The first sync after the edit
runs them once, as any edited step's readers run, and they find
nothing new.) Its Manage row says "Not downloading". Leave the method table as it was: it is still how the
data came in, and the Source column says so. Each build's prepare pass
still brings the raw store to its shape, which it would not do with the
download step deleted. Turning the step off instead stops everything
that reads it.

Three things are refused:

- **A source with no raw store to keep.** The step fails, naming the
  store it looked for.
- **A reset** (`datalib-pipeline reset`) of such a download. A reset
  empties a raw store for the next download to fill again, and nothing
  would. Turn the download back on first.
- **A PDF source.** Its raw store holds where each file is, not its
  bytes, and its render reads the files themselves, so it cannot keep
  its documents without its folder. `datalib-pipeline check` says so.

## Paths: relative to the library

A relative path in a config is relative to the library, so a library
moved or unpacked elsewhere, the sample library a release publishes
among them, still finds what it names:

- **`data_root`**, when it is relative, is relative to the folder the
  config is in; left out, it is that folder.
- **`binary_dir`**, and a path in a step's params (the folder or file a
  source reads), are relative to the data root. A step's program runs
  with the data root as its working directory (`step_protocol.md`), and
  so do a probe the server runs and an applet the gateway starts, so a
  program reads such a path as it is written. A row from a file read
  under such a folder links the file as `datalib:file/<path>`, not
  `file://`, so the row does not change when the library moves
  (`datalib/backend/uri/README.md`).
- **`~/`** at the start of any of them is the home directory.

The command line's `--binary-dir` is relative to where it was typed.

## Examples and the field reference

Each source type carries its own example stanzas: a minimal and a
complete one per ingest method, each a `[[groups]]` entry and its steps,
with the type's own name as the group id. `datalib-step examples
<type>` prints them (`--append` adds the minimal one to a config), and
`datalib-step help <type> <method>` prints the field reference, the
params' JSON Schema with each field's description. A minimal stanza
holds its method alone; a complete one sets every option of its method
and may also hold the method it pairs with (Gmail's shows its Takeout).
A test loads and plans every stanza.

Neither the runner nor the server can read a step's params: they
belong to its program. So both run the step's command with `--check`
appended, `datalib-step`'s included, and a step that would refuse its
params is an ordinary `rejected` diagnostic at the misspelled key's
line; a key that no longer does anything (below) is a `warning`
([`step_protocol.md`](step_protocol.md#check) § Check).

## `Reach`: origin or local

Every method a provider accepts declares itself `Origin` (fetches from
a live service) or `Local` (reads files already on this machine). A
step's reach is `Origin` if anything it holds reaches one, else
`Local`. The server and the UI read the same declarations: a Sources
row labels an ingest step "Download" for an origin method and "Import"
for a local one (`http/src/manage/ingest_word.rs`), and the wizard
shows a source's sign-in controls only while the params it would
write reach an origin.

`datalib-pipeline reset` is *not* gated on it: it empties the step's store
whatever the method, and the next sync reads its files or its origin in
full. The one download it refuses is one that no longer downloads
(§"A source that no longer downloads").

## What the loader checks

The rules sit in `datalib/backend/config/src/lib.rs` (`accept_packages`,
`accept_groups`, `accept_locks`, `accept_programs`, `accept_steps`,
`accept_applets`) and the step graph's
`datalib/backend/step_graph/src/graph.rs`; `datalib/backend/config/src/diagnostics.rs`
explains the severities. A bad entry is dropped and
the rest of the file runs. The app shows a dropped entry on its Sources
row. A `datalib-pipeline` verb that runs the loop (`sync`, `reset`,
`compact`) prints why before it starts, does the rest, ends by
saying how many entries were dropped, and exits 2, so a script reading
the exit code learns that part of the config never ran.

| the entry | is dropped when |
|---|---|
| the whole file (`Fatal`) | it is not TOML; nothing loads |
| any entry | it does not deserialize: an unknown key, a wrong type, a missing required key |
| a top-level key | it is `checkpoint_cadence`, `render_pages`, `[modal]`, `embed_contexts` or `embed_search_index`, the shape from before `[env]` (the steps still load); an `[env]` name is not a variable name |
| a lock | its name is not one segment, it has no slots, or it is declared twice |
| a program | its `command` is more than one word, or it is declared twice |
| a package | its id is not one segment, its `sha256` is not 64 lowercase hex digits, or its id is a duplicate |
| a group | its id is not one segment, is reserved, or is a duplicate; it carries `source`, the shape from before a diff group's steps named their source's type |
| a step | it writes `group` or `function`, or has no `command`, the shape from before every step wrote its id and its whole command; a part of its id is not one segment; its id is under `system` or `datalib_curated`, duplicated, or nested with another; its `command` is empty or has unbalanced quoting; its program is in a package directory no `[[packages]]` entry pins; its params are over 64 KiB as JSON; it holds a lock no `[[locks]]` entry declares; an input names itself |
| a step (blocked: fix elsewhere) | its group or an input was itself dropped; an input names no step; it sits on a cycle or downstream of one |
| an applet | its id is not a lowercase JS identifier, is `user`, or is a duplicate; its `command` is empty; its program is in a package directory no `[[packages]]` entry pins |

A refusal of a retired shape names the rewrite
(`datalib_config::RETIRED_SHAPE_HELP`): the app makes it when it next
reads the file, and `datalib-migrate-config` from a terminal (§"The
retired shapes"). What the loader warns of without dropping anything is in
the [runner's
README](../../datalib/backend/dag/README.md#diagnostics-severity-is-blast-radius-not-mood).

`datalib-step` drops a few keys from its params before parsing them,
since they no longer do anything, and the step still runs: an ingest's
`common.always_clear_before_ingest` and `common.event_tape`, linkedin's
`export.fetch_photos` (linkedin.com no longer shows a profile to anyone signed out) and
email's `gmail.request_concurrency`.

## What `datalib-step` refuses

The runner hands a step nothing about its group, so `datalib-step`
reads its function and its group's type off its command line
(`src/source.rs`, `main.rs`, `dispatch.rs`, `methods.rs`), and refuses,
naming the fix:

- a command with no `run <function>`, or a function it does not perform;
- a step id that is not `<group>/<function>`;
- `ingest` or a render with no `<type>` on its command line;
- `--source-type` on a step whose type is not `diff`, or a diff
  group's render without it;
- `render_time_series` of a type with no time series;
- `render_occurrences` of a type that is not `calendar`, or with a
  param other than `days_back` and `days_ahead`;
- a `type` it has no provider for — a retired spelling (`*_api`,
  `*_backup`, `claude_export`, `carddav`) names `datalib-migrate-config`;
- params still carrying `sync`, `common.input_path`, `common.raw_path`,
  `gmail_api` or a top-level `fetch_photos`, likewise naming the tool;
- an `ingest` step whose params hold none of its type's methods;
- `unified_grid_and_search_index` or `embedding_map` with any id but
  `unified_grid_and_search_index/<function>`, and `time_series_index`
  with any but `unified_time_series_index/time_series_index`.

A render reads its raw store from its first input; one that declares
none reads its own group's `ingest` tree and logs a warning. A store
kept on another disk is a symlink at `<group>/ingest` — no params key
can point elsewhere.

## What keeps steps apart: `[[locks]]`, `locks`, `reads`, `start`

What `[[locks]]`, `locks`, `reads` and `start` mean is in the [runner's
README](../../datalib/backend/dag/README.md#what-keeps-steps-apart-locks),
and `configs/dag_example.toml` shows the syntax. What Datalib's config
writes for `datalib-step`'s steps is §"The kinds of entry"; none of them
says `start`.

## What a step may reach: `network`

A step's `network` is `"none"` or `"any"`, and left out it is
`"any"`. Datalib writes what each of its own steps needs (the starter
config, the "Add source" wizard, `datalib-step examples`): `"any"` for
an `ingest`, an `embed`, an `embed_images` and perseus's
`render_markdown`, `"none"` for the rest; `"any"` for the grid's applet,
which fetches the search model, and `"none"` for its other applets. A
package's entry says what its manifest says, `"any"` where it says
nothing. A config written before this build said `"any"` everywhere: the
server's first start on it rewrites Datalib's own entries that fetch
nothing to `"none"`, once, keeping the old file as `config.toml.bak` and
a marker, `system/own-steps-held`, so that an entry a person sets back
to `"any"` stays so (`datalib_migrate_config::held_network`).

With `"none"`, the runner starts the step's process so that it, and
every process it starts, cannot open an internet socket: not to another
machine, not to `localhost`. A unix socket still works. A program that
tries fails with "Operation not permitted" (`EPERM`) and carries on
however it handles that, most often by failing the step; nothing it
would have sent leaves the machine.

**The holds are on by default on macOS and Windows and off on Linux**, where Datalib
often runs in a container whose kernel refuses the hold (below).
`DATALIB_STEP_SANDBOX` in the environment of `datalib-http` (the runner
it starts gets it too) says otherwise: `on` holds, `off` does not, and
any other value is refused, and the step or applet does not start. With
the holds off, every step and applet starts as it is, whatever its
`network`; set to `off`, the runner and the server each log a warning
once.

How the runner holds the process (`datalib/backend/step_sandbox/`):

- **macOS**: the command runs under `/usr/bin/sandbox-exec` with a
  profile that refuses every socket but a unix one, and refuses the
  system's name resolver, so a host name does not resolve either. The
  same profile holds what it may write (§"What a step may write, on a
  mac"), so on a mac every step and applet runs under it, whatever its
  `network`.
- **Linux**: a seccomp filter, installed in the child just before it
  runs the program, refuses creating any socket but a unix one, and
  refuses `io_uring_setup`, since an io_uring can create a socket
  without calling `socket`. It also refuses the calls that act on
  another process (`ptrace`, `process_vm_readv`, `process_vm_writev`,
  `pidfd_getfd`), through which a held process could use the network
  of one that is not held, such as the runner. A held step that runs a
  debugger on its own children cannot. A step with `"any"` gets no
  filter, so it runs wherever the kernel refuses the hold.

- **Windows**: an AppContainer with no network capability, which the firewall
  refuses every connection, one to 127.0.0.1 included. It also reads
  nothing outside its library, Datalib's own folders, Windows and Program
  Files. As on a mac, a process with `"any"` is held to what it may write
  ([`windows.md`](windows.md) §"The sandbox").

None needs a privilege, and a program cannot undo any of them. The
`--prepare`, `--check` and other verb runs of a step go through the
same start, so they are held the same way.

**The hold stops a program using the network by mistake, not one set
on getting out.** A held process can still do much of what the person
can, and each of these reaches the network another way:

1. On Linux, write any file the person can. The step runs in the data
   root, so it can add an `[[applets]]` entry to `config.toml`, which
   the server starts within seconds with the network. On a mac it cannot
   write `config.toml`, but it can still change a file in the library
   that a person opens.
2. Connect to any unix socket, which the hold must allow. On Linux the
   session bus is one, and systemd's user manager on it starts a
   process outside the hold.
3. On macOS, ask a system service to act for it: `open` and `launchctl`
   start programs that are not held.

So `"none"` is for a program you trust that should not need the
network, to show where it tries. It does not make a program you do not
trust safe to run.

**A step that reads a model may say `"none"`.** `embed`,
`embed_images`, and a Perseus `render_markdown` with `alignment_pairs`
read pinned model files and never download them. Each one's
`--prepare` prints a `needs_file` line per file, and the runner
downloads what is missing before each run
([`step_protocol.md`](step_protocol.md) §"Files your runs read"). Two
cases still reach the network and keep `"any"`: an `embed` or
`embed_images` that sends its work to Modal
(`embed_on_modal_from_n_chunks`, `embed_on_modal_from_n_pictures`), and one on a
Linux machine with an NVIDIA GPU, which downloads the CUDA module the
first time.

**Where the kernel refuses the hold, leave the holds off.** gVisor, which
Modal's sandboxes run on, accepts no seccomp flag but `TSYNC`, so the
Linux hold's listener fails with `EINVAL`, and a step or an applet with
`"none"` fails at its start with `start the step's sandbox: Invalid
argument (os error 22)`.

### What a step may write, on a mac

Windows holds the same writes with differences that
[`windows.md`](windows.md) §"The sandbox" lists; Linux holds none.

On a mac with the holds on, and lockdown's switches off
([`datalib/tauri/README.md`](../../datalib/tauri/README.md)
§"Lockdown": with either on, the whole library is held instead and no
step is held on its own), every step and applet may write:

1. its library's folder;
2. the temp folder (`TMPDIR`);
3. Datalib's own folders outside the library: the cache of pinned
   files, `~/.cache/datalib` or `$XDG_CACHE_HOME/datalib`, and the
   fingerprint cache's folder, `~/Library/Caches/datalib` or
   `$DATALIB_CACHE_DIR`;
4. latchkey's folder, `~/.latchkey` or `$LATCHKEY_DIRECTORY`, for an
   entry with `"any"`;
5. for an applet, the folder its socket is in;
6. Metal's cache of compiled shaders, `com.apple.metal` in the user's
   cache folder (`getconf DARWIN_USER_CACHE_DIR`). A program that embeds
   on the GPU compiles its shaders again at each start without it: 5.6 s
   to open the text model and embed one line, against 0.33 s. macOS keeps
   one such cache for every program that is not in an app bundle, so a
   step can also write what it holds for the others.

Not each step's own folder alone: reading a store writes beside it
(doltlite's lock file, SQLite's `-shm` and `-wal`), so a render writes in
its ingest's folder and the index step in every render's.

Inside the library it may not write what says what the library runs or
who may reach its server: `config.toml` and its `.bak` and `.orig`,
`system/bin`, `system/packages`, `system/supervisor.sqlite` and its
journal files, `system/library-id`, `system/api-token` and
`system/applet-secret`. It may not read `system/api-token`, and a step
may not read `system/applet-secret` either; an applet reads that one.

### A refused attempt is reported

For each one the runner writes an error line in the step's log, naming
the program, its pid and what it tried, and an error row in
`sandbox.sqlite` in the step's folder: reason `network_refused`,
`write_refused` or `read_refused`, scope `process:<program>`, the call
and its path as its `field`. Two steps refused the same thing have a row
each. That file is read with the step's own problems. The runner never clears it: a person mutes the problem once
they have seen it. What each platform can say:

- **Linux** reports every refused call, as `socket(AF_INET,
  SOCK_STREAM)`, or by the call's name, such as `process_vm_readv`. The
  filter stops the call and hands it to a thread of the runner, which
  records it and answers `EPERM` (`SECCOMP_RET_USER_NOTIF`, Linux 5.8).
  No address is known yet when a socket is created.
- **Windows** reports nothing: it tells no program like the runner what
  it refused.
- **macOS** reports what the kernel's log says, which `log stream`
  reads back by a tag each start's profile carries:
  `network-outbound remote:*:443` with the address left out, or
  `file-write-create /Users/…/notes.txt`. Inside a sandbox the runner
  was told of (`DATALIB_OUTER_SANDBOX`), nothing is held, so nothing is
  reported.

**On macOS some refusals go unreported.** After a few minutes in which
no sandboxed process was refused anything, macOS drops the reports of
the next 8 refusals by programs that are not Apple's, Datalib's own
included, and reports every one after that. An Apple program's (`touch`,
`nc`, `/bin/sh`) are all reported. The refusal itself always happens: the
call fails with "Operation not permitted", which the program's own error
usually names. Measured on macOS 26.7 with single refused writes, each
under its own tag:

| what ran | reports missing |
|---|---|
| 3 programs, 12 each, with no idle gap: one run often, a copy of it at a new path, one built a minute before | none |
| the same, after 5 idle minutes | the first 8 |
| after 5 idle minutes, one refusal by `/usr/bin/touch`, then the same | the first 8 of ours; `touch`'s reported |
| after 5 idle minutes, one of our programs refused until its report came back (the 9th, 0.98 s), then the same | none |

`log show` over the same minutes is missing the same 8, so macOS never
logged them; it is not `log stream` losing lines. Nothing Apple
publishes describes it. A step that starts after an idle spell (the
first steps of a sync) is the one most likely to have a refusal go
unreported. Refusing a throwaway write until its report comes back
would close the gap; Datalib does not, to keep the hold simple.

An `[[applets]]` entry's `network` means the same, and the server's
applet gateway starts the applet the same way. An applet listens on a
unix socket the gateway names (`--socket`), so `"none"` costs it
nothing it needs ([`applets.md`](applets.md) §"What a command has to
do"). A refused attempt of an applet's is an error line in the server's
log, naming the applet; an applet has no step folder to keep a row in.

## The fan-ins read exactly their `inputs`

An input is a step id, or a pattern that names every step of one
function: `*/render_markdown` is `<group>/render_markdown` for every
group that has one, those added later included. How a pattern expands,
and what a dropped step does to one, is in [the runner's
README](../../datalib/backend/dag/README.md#the-graph-is-declared-not-derived).

The index steps read by pattern: `unified_grid_and_search_index` reads
`*/render_markdown`, `embedding_map` reads `*/embed`, and
`time_series_index` reads `*/render_time_series`. No index reads a
`render_occurrences` step. `unified_grid_and_search_index` indexes the
groups its inputs name (each input's first segment) and passes over a
`render_time_series` or `render_occurrences` input, which an older
config may still name. Nothing scans the root: a source removed from
the config stops being indexed on the next run even while its render
store is still on disk.

A source's `embed` and `embed_images` read
`unified_grid_and_search_index`, so removing that step takes them with
it. What they and the index step do with their stores is in
`datalib/backend/search_index/README.md`.

So every source reaches the grid and the keyword search unless the
config says otherwise:

- **Out of search**: its id in `unified_grid_and_search_index`'s
  `params.not_searched`. It stays in the grid, and its documents open
  and filter, but free text finds it only by the fields the grid holds.
- **Found by a person's name**: `params.resolve_names` on
  `unified_grid_and_search_index`. It matters only for a source whose
  messages hold their people's ids and no names, which today is Beeper,
  Discord, Google Chat, Notion, Signal, Slack, Todoist and WhatsApp
  (`NAMES_BY_ID_TYPES` in `sourceSteps.ts`, by hand). A new library's
  config says `"contact_or_source"`, and so does the wizard when it adds
  one of those to a config without the key.
  - `"off"`, and a config without the key: the index holds what the
    message holds. Words find what was said and `from:` finds who said it.
    Someone who changes their name moves nothing in the index.
  - `"source"`: each message is indexed and embedded under the names on
    its people's cards in that source, so `riker warp` finds what Riker
    said of the warp core.
  - `"contact_or_source"`: the same, with the name of the contact you
    linked a person to in the contacts app, and the card's for anyone you
    have not. While the app is open, linking or renaming a contact starts the
    step; an edit it missed is picked up by the next sync that reaches the
    step.

  With either of the last two, a name that changes makes the step file
  every document of that source again, and each `embed` makes new vectors
  for the chunks that hold the name. Changing the setting back does the
  same once; nothing is downloaded or rendered again.
- **Out of search by meaning only**: no `embed` step, or its `embed`
  turned off. Keyword search still works; embedding is the slow part of
  a sync.
- **Out of the grid too**: list the other sources' renders one by one
  in place of the pattern.

The wizard keeps the fan-ins in step: it wires a new source in (adding
nothing where a pattern already names its step), unwires one it
deletes, and writes or removes `not_searched` entries, `embed` and
`embed_images` from its tickboxes. Removing any step takes every step
that reads it (a fan-in loses the input instead). A fan-in that names
its inputs one by one has to be edited by hand.

## What the Manage screen and the wizard make of it

One row per group, its steps and applets under it. A group's status is
its worst child's (`manage/group.rs::group_status` has the order and
what is passed over), and a sync of the group starts at its steps with
no inputs (for a diff group, at what its step reads).

The wizard edits a source as one thing: the group plus its `ingest` and
`render_markdown` steps from one form, one name box for the group.
Render fields and everything no section of the form names go under
Advanced options. Editing renames the group in place and rewrites both
steps where the first of them stood; a source missing one of its two
steps gets it back on save. A source with no text to search (Linear,
media, Lightroom, Apple Photos; `rendersDocuments: false`) always gets
its render step, and its form offers no Rendering section and writes
no search step.

The screen lists groups, and the steps under each, in file order. So
the app keeps the file in the order data flows: a new source goes after
the last one and above the `unified_grid_and_search_index` group, and
each step below the steps it reads, so a source's `embed` goes below
`unified_grid_and_search_index`. Where a file is already out of order
and no place fits, new entries go at the end. The runner itself reads
only `inputs`.

Dragging a group by the grip at the left of its row changes that order.
The group's `[[groups]]` entry and every step and applet filed under it
move together, comments included, to just above the group it was
dropped on. A drop that would put a group above one it reads, or below
one that reads it, is refused, and the card says why.

`datalib-step topo-sort-config <root>/config.toml` puts a whole file in
that order, keeping the old text as `config.toml.<UTC time>.bak`;
`datalib-pipeline check` only says whether it is. Each group, with its steps and
applets, goes after the groups it reads, and inside a group each step
after the steps it reads. Nothing else moves, and the comments above an
entry move with it. Where two groups read each other it orders the
steps one by one instead.

The app and the config upgrades edit the text rather than
re-serializing it: an `inputs` array is edited where it stands, one id
per line staying one id per line with its indentation, trailing comma
and comments, and a one-line array staying on one line. An edit that
does not read back as what was asked for is refused.

## The retired shapes

`datalib-migrate-config` (`datalib/backend/migrate_config/`) is the one
place an earlier config shape is understood: `datalib-step download …`
command lines become groups and steps, retired type words become the
current ones, and `sync` / `common.input_path` / `common.raw_path`
become method tables with their own `path` (`convert.rs`). The rewrite
is value-level, so comments do not survive. The loader and
`datalib-step` recognize the old shapes only well enough to name the
tool, and `datalib-step` refuses every old key and function.

The rewrites below are made without asking: `datalib-http` runs
`datalib_migrate_config::UNATTENDED`, in this order
(`http/src/config_upgrade.rs`), at boot, on any change to the file, and
on a save through `PUT /api/config` before it answers. Each is a text
edit that keeps comments, and refuses a result that would drop an entry
the original ran, other than one it exists to take out. Each module's
header has the detail.

| # | module | the old shape, and what it becomes |
|---|---|---|
| 1 | `lowercase_ids.rs` | every group, step and applet id and every function, and every place that names one, in lower case |
| 2 | `qmd_steps.rs` | a `qmd_index` step becomes the keyword, embed and aggregator steps rows 9 and 10 read, in data-flow order |
| 3 | `index_name.rs` | the untyped group `unified_index` or `unified_document_index`, its steps, every input naming one, and its applet become `unified_grid_and_search_index` |
| 4 | `time_series_steps.rs` | a config with a source whose type has time series and no `unified_time_series_index` group gets each such source's `render_time_series` step, the group with its `time_series_index`, and its applet; once the group is there, a step a person took out is not put back |
| 5 | `time_series_embeds.rs` | such a source loses its `embed` step and every input naming it: its text is summaries of numbers, which keyword search already finds |
| 6 | `step_commands.rs` | a step with no `command` gets `command = "datalib-step"`, for row 15 to complete |
| 7 | `todoist_since.rs` | Todoist's `api.completed_since` becomes `api.since` |
| 8 | `conversation_settings.rs` | ChatGPT's `api.max_pages`, `api.limit` and `api.sleep_between` become `api.max_listing_pages`, `api.max_conversations_per_run` and `api.seconds_between_requests`; Claude's `api.refresh_most_recent_n_chat_count` becomes `api.refetch_newest_conversations` |
| 9 | `keyword_fold.rs` | each `keyword_index` step goes, and an input naming one reads the index step; each source that had none is listed in the index step's `params.not_searched`; a config with no index step gets one |
| 10 | `aggregator_drop.rs` | each `qmd_aggregator` step goes, and an input naming one reads `*/embed` |
| 11 | `index_step_name.rs` | a step whose function is `grid_index` becomes `unified_grid_and_search_index`, in its id and every input; it and every `embed` run once at the next sync, and the moved file keeps its cursors, so little is done again |
| 12 | `input_patterns.rs` | an index step whose `inputs` name every step of the function it reads gets the pattern in their place; a list that leaves a step out is left as written |
| 13 | `unread_inputs.rs` | the index step stops naming `render_time_series` and `render_occurrences` steps, which it does not read |
| 14 | `lock_names.rs` | `qmd_embed` becomes `embedder` in every `locks` and `[[locks]]`, and `qmd_keyword` goes from both |
| 15 | `explicit_steps.rs` | what the runner used to infer for `datalib-step` (the header says what marks a file as in that shape): a step's `group` and `function` become `id = "<group>/<function>"`; a `datalib-step` step gets its whole command, and the `reads` and `locks` of §"The kinds of entry" where it writes none; a custom step with inputs gets `reads = "pinned"`, and `locks = ["index"]` under a group with no type; the file gets `[[programs]]`, `[[locks]]`, and `[env]` in place of `checkpoint_cadence`, `render_pages` and `[modal]`; `embed_contexts`, `embed_search_index` and a group's `source` go. Every step runs once at the next sync |
| 16 | `backup_secrets.rs` | a `whatsapp` or `signal` ingest whose `backup` params name no variable gets `key_env_var = "WHATSAPP_BACKUP_DECRYPTION_KEY"` or `aep_env_var = "SIGNAL_BACKUP_PASSPHRASE"`, since the runner hands a step only the variables its params name; an inline `backup` table is refused, for a person to add the line |
| 17 | `check_verb.rs` | a `[[programs]]` entry for `datalib-step` whose `verbs` leave out `check` gets it; `verbs` that span lines are refused |
| 18 | `annotations_applet.rs` | a config with the `datalib_contacts` or the `unified_grid_and_search_index` applet and no `datalib_annotations` gets one, in the same group: it keeps the labels on contacts and senders, and the bookmarks |
| 19 | `step_network.rs` | a step that does not write `network` gets `network = "any"`, what it reaches without the line; a `command` that spans lines is refused |
| 20 | `applet_network.rs` | the same for an applet |
| 21 | `config_entries.rs` | the index step gets `config_entries = true` |

At boot the server also moves what rows 1, 3 and 11 renamed, before
the loop starts. Where both the old and the new name of a folder exist,
it leaves both and logs an error naming them.

- **Row 1** (`move_case_folders`): each folder to its lower-case
  spelling, one path segment at a time, carrying whether each step under
  it was turned off. The steps run again as new ones.
- **Row 3** (`move_index_dir`): `<root>/<old name>/` with one rename,
  carrying the steps' rows in `system/supervisor.sqlite` (turned off,
  last success, version) to the new ids.
- **Row 11** (`move_index_step_dir`): the step's tree with one rename,
  carrying its rows the same way.

Row 3's old names answer nowhere else: `datalib-applet` refuses them,
and the gateway answers `/applet/unified_index/…` and
`/applet/unified_document_index/…` with 502, `no applet "<id>"` and
the config's applets in `applets`. A config that names them is
rewritten first.

`datalib-migrate-config` is Datalib's own migration tool, not a step
program's protocol: most of its rewrites are about `datalib-step`'s
steps and params, and many need the whole file rather than one
program's entries (row 4 adds a group and its steps; row 14 edits
`[[locks]]`). A package has no way to ask for its entries to be
rewritten.

The wizard never gives a source `unified_index`,
`unified_document_index`, `unified_grid_and_search_index` or
`unified_time_series_index` as its id (`RESERVED_IDS` in
`ui/src/config/sourceSteps.ts`): those are the index groups' ids, which
have no `type`. The runner does not refuse one.
