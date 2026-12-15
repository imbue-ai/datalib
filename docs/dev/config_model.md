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
network = "any"
inputs = ["work-slack/ingest"]
reads = "pinned"

[[groups]]
id = "unified_grid_and_search_index"       # no type: it mirrors nothing

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
config_entries = true
network = "any"
# every source's render
inputs = ["*/render_markdown"]
reads = "pinned"
locks = ["index"]

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "any"
```

**A group** is one thing on the Manage screen: an `id`, an optional
`name`, an optional `type`, an optional `description`. A source is a
group with a `type`; the unified grid and search index is a group without one.
None of the four is handed to a step or fingerprinted, so editing
`name` or `description` re-runs nothing. The runner never reads `type`;
`datalib-step` is told it on its command line.

**A step** is an `id` and a `command`. The id is the tree the step
writes, the key its state is kept under, and what another step's
`inputs` name; its first `/`-separated part is its group. The command
is required, and is everything the program needs to know about what to
do. Datalib's own steps run `datalib-step`, the step program it ships,
as `datalib-step run <function> [<type>]`: `<function>` is what the
step does (`ingest`, `render_markdown`, …), and `<type>` is its group's
`type`, written for every step under a typed group. Such a step's id
must be `<group>/<function>`. Another program may write any id and any
command; a step whose id's first part names no `[[groups]]` entry is a
step outside any group.

A step of `datalib-step` also writes the `network`, `reads` and `locks`
it needs, since the runner infers nothing from the program's name:

- **`network`.** Every step writes `network = "any"`, which is also
  what a step that leaves the line out gets; a person who wants a step
  held to no internet socket changes it to `"none"` (§"What a step may
  reach: `network`"). An ingest needs `"any"` to reach its service, an
  embed or `embed_images` to fetch its model the first time (and an
  embed to run on Modal), and perseus's render to fetch its model; the
  other steps only read the stores and work under `"none"`.

- **`reads`.** `ingest` writes none, since it reads nothing. `embed`,
  `embed_images`, `embedding_map` and perseus's
  `render_markdown` read their inputs off disk and write
  `reads = "files"`. Every other step writes `reads = "pinned"`, even
  while its `inputs` are empty. A fan-in's are, until a source is
  added: a **fan-in** is a step that reads one function of every
  group, by a pattern such as `*/render_markdown`. The three are
  `unified_grid_and_search_index` (`*/render_markdown`),
  `embedding_map` (`*/embed`) and `time_series_index`
  (`*/render_time_series`).
- **`locks`.** `embed` and `embed_images` write `locks = ["embedder"]`,
  and every other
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
  finds a node by what its pictures show. It takes no parameters and
  runs on this machine only, at about 10 s a picture on four CPU cores
  (`datalib_step/lib/src/embed_images.rs`). A `lightroom` or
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
the API starts from ([Gmail](../user/getting_your_data.md#gmail)); and
`chatgpt`'s `export` beside `api`, which fills in the conversations the
store has never held before the API runs
([ChatGPT](../user/getting_your_data.md#chatgpt)).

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
[Different labels to different depths](../user/getting_your_data.md#different-labels-to-different-depths)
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
appended (`step_protocol.md` § Check): `datalib-pipeline check` does it
for every step whose program takes the verb, `datalib-step`'s included
(`datalib/backend/dag/src/check.rs`), and `PUT /api/config` and `POST
/api/config/check` run `datalib-pipeline check <root> --stdin --json` on
the text before they save it (`datalib/backend/http/src/params_check.rs`). A step that would refuse its
params is an ordinary `rejected` diagnostic at the misspelled key's
line: the save is refused and the check exits 2. A warning in its
outcome line, such as one of the keys below that no longer do anything, is a
`warning` there.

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

A refusal of a retired shape names the rewrite: the app makes it when
it next reads the file, and `datalib-migrate-config` from a terminal
(§"The retired shapes").

Warnings:

- a group with nothing filed under it;
- an applet filed under an undeclared group;
- a verb a `[[programs]]` entry lists that the runner does not know,
  which is ignored.

`datalib-step` drops a few keys from its params before parsing them,
since they no longer do anything, and the step still runs: an ingest's
`common.always_clear_before_ingest`, linkedin's `export.fetch_photos`
(linkedin.com no longer shows a profile to anyone signed out) and
email's `gmail.request_concurrency`.

## What `datalib-step` refuses

The runner hands every step `DATALIB_DAG_STEP` (its id) and, when it
has params, `DATALIB_DAG_PARAMS`; nothing about its group. `datalib-step`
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

A `[[locks]]` entry names a lock and its `slots`; a step's `locks` names
the ones it holds (`["q"]` takes one slot, `{ q = "exclusive" }` all of
them), and one that names none holds `network` (no inputs declared) or
`cpu` (inputs declared), the two budgets every config has. A Datalib
config declares two more for `datalib-step`'s steps (§"The kinds of
entry"): the one-slot `embedder`, so one embedding model is loaded at a
time, and `index`. `reads = "files"`, the default, says a step reads its
inputs off disk, so no writer of them runs beside it; `reads = "pinned"`
says it reads only the commit `DATALIB_READS` names, so a writer may go
on beside it. `start = "after_inputs_settle"` says a step waits until
nothing upstream of it is running or due, rather than starting on each
seal of a download that streams (`"on_each_seal"`, the default); no step
of `datalib-step`'s says it. None of these is in the fingerprint. The
rules are the dag README's "What keeps steps apart";
`configs/dag_example.toml` shows the syntax.

## What a step may reach: `network`

A step's `network` is `"none"` or `"any"`, and left out it is
`"any"`. Everything Datalib writes (the starter config, the "Add
source" wizard, a package's entries, `datalib-step examples`) writes
`"any"`, so the hold is something a person asks for by editing the
line. With `"none"`, the runner starts the step's process so that
it, and every process it starts, cannot open an internet socket: not
to another machine, not to `localhost`. A unix socket still works, and
so does everything else. A program that tries fails with "Operation
not permitted" (`EPERM`) and carries on however it handles that, most
often by failing the step; nothing it would have sent leaves the
machine.

How the runner holds the process (`datalib/backend/step_sandbox/`):

- **macOS**: the command runs under `/usr/bin/sandbox-exec` with a
  profile that refuses every socket but a unix one, and refuses the
  system's name resolver, so a host name does not resolve either.
- **Linux**: a seccomp filter, installed in the child just before it
  runs the program, refuses creating any socket but a unix one, and
  refuses `io_uring_setup`, since an io_uring can create a socket
  without calling `socket`.

A step with `"any"` gets neither: its command starts as written, with
no `sandbox-exec` and no seccomp filter, so it runs wherever the
kernel refuses the hold.

Neither needs a privilege, and a program cannot undo either. The
`--prepare`, `--check` and other verb runs of a step go through the
same start, so they are held to the same `network`.

**A step that reads a model may say `"none"`.** `embed`,
`embed_images`, and a Perseus `render_markdown` with `alignment_pairs`
read pinned model files and never download them. Each one's
`--prepare` prints a `needs_file` line per file, and the runner
downloads what is missing before each run
([`step_protocol.md`](step_protocol.md) §"Files your runs read"). Two
cases still reach the network and keep `"any"`: an `embed` that sends
chunks to Modal (`embed_on_modal_from_n_chunks`), and an `embed` on a
Linux machine with an NVIDIA GPU, which downloads the CUDA module the
first time.

**Where the kernel refuses the hold, turn the holds off.** gVisor, which
Modal's sandboxes run on, accepts no seccomp flag but `TSYNC`, so the
Linux hold's listener fails with `EINVAL`, and a step or an applet with
`"none"` fails at its start with `start the step's sandbox: Invalid
argument (os error 22)` while one with `"any"` runs. On such a machine
set `DATALIB_STEP_SANDBOX=off` in the environment of `datalib-http` (the
runner it starts gets it too): every step and applet then starts as it
is, whatever its `network`, nothing is held and nothing is reported, and
the runner and the server each log a warning once. A step with `"none"`
then reaches whatever the machine reaches. Unset or `on` holds; any
other value is refused, and the step or applet does not start.

**A refused attempt is reported.** For each one the runner writes an
error line in the step's log, naming the program, its pid and what it
tried, and an error row in `sandbox.sqlite` in the step's folder: stage
`run`, reason `network_refused`, scope `process:<program>`, the call as
its `field`. That file is read with the step's own problems. The runner
never clears it: a person mutes a row once they have seen it. What each
platform can say:

- **Linux** reports every refused call, as `socket(AF_INET,
  SOCK_STREAM)`. The filter stops the call and hands it to a thread of
  the runner, which records it and answers `EPERM`
  (`SECCOMP_RET_USER_NOTIF`, Linux 5.8). No address is known yet when a
  socket is created.
- **macOS** reports what the kernel's log says, which `log stream`
  reads back by a tag each start's profile carries:
  `network-outbound remote:*:443`, with the address left out. The log
  has every refusal of an Apple program (`curl`, `nc`, `python3` under
  `/usr/bin`), but of any other program only the refusals that repeat
  one of the same kind; a program of ours that tries once goes
  unreported. Inside a sandbox the runner was told of
  (`DATALIB_OUTER_SANDBOX`), nothing is held, so nothing is reported.

An `[[applets]]` entry's `network` means the same, and the server's
applet gateway starts the applet the same way. An applet listens on a
unix socket the gateway names (`--socket`), so `"none"` costs it
nothing it needs ([`applets.md`](applets.md) §"What a command has to
do"). A refused attempt of an applet's is an error line in the server's
log, naming the applet; an applet has no step folder to keep a row in.

`network` is not in the fingerprint: changing it runs nothing again.

## The fan-ins read exactly their `inputs`

An input is a step id, or a pattern that names every step of one
function: `*/render_markdown` is `<group>/render_markdown` for every
group that has one, those added later included. The loader expands a
pattern to the ids it names, in the file's order, and never to the step
itself ([the runner's
README](../../datalib/backend/dag/README.md#the-graph-is-declared-not-derived)
says what a dropped step does to one). `datalib-pipeline check` prints
what each pattern stood for.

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
tool.

The rewrites below are made without asking. Each is a text edit that
keeps comments, and refuses a result that would drop an entry the
original ran, other than one it exists to take out. They are in
`datalib_migrate_config::UNATTENDED`, in this order, and `datalib-http`
runs them (`http/src/config_upgrade.rs`) at boot, on any change to the
file, and on a save through `PUT /api/config` before it answers. Where
both the old and the new name of a folder exist at boot, the server
leaves both and logs an error naming them. `datalib-step` refuses every
old key and function. Each module's header has the detail:

1. **Ids in lower case** (`lowercase_ids.rs`): every group, step and
   applet id and every function, and every place that names one. At boot
   the server moves each folder to that spelling, one path segment at a
   time (`move_case_folders`), and carries whether each step under it was
   turned off; the steps run again as new ones.
2. **The qmd steps** (`qmd_steps.rs`): a `qmd_index` step becomes the
   keyword, embed and aggregator steps rewrites 9 and 10 read, and the
   file is left in data-flow order.
3. **The index's name** (`index_name.rs`): the untyped group
   `unified_index` or `unified_document_index`, its steps, every input
   naming one, and its applet become `unified_grid_and_search_index`. At
   boot the server moves `<root>/<old name>/` with one rename and carries
   the steps' rows in `system/supervisor.sqlite` (turned off, last
   success, version) to the new ids. `datalib-applet` still runs under
   either old name, and the gateway still answers
   `/applet/unified_index/…` and `/applet/unified_document_index/…`, for
   a config, a card script or an agent that names them.
4. **The time-series steps** (`time_series_steps.rs`): a config with a
   source whose type has time series and no `unified_time_series_index`
   group gets each source's `render_time_series` step, the group with
   its `time_series_index`, and its applet. Once the group is there, a
   step a person took out is not put back.
5. **The time-series embeds** (`time_series_embeds.rs`): such a source
   loses its `embed` step, and every input naming it. Its text is
   summaries of numbers, which keyword search already finds.
6. **The step commands** (`step_commands.rs`): a step with no `command`
   gets `command = "datalib-step"`, for rewrite 15 to complete.
7. **Todoist's window** (`todoist_since.rs`): `api.completed_since`
   becomes `api.since`.
8. **The conversation settings** (`conversation_settings.rs`): ChatGPT's
   `api.max_pages`, `api.limit` and `api.sleep_between` become
   `api.max_listing_pages`, `api.max_conversations_per_run` and
   `api.seconds_between_requests`, and Claude's
   `api.refresh_most_recent_n_chat_count` becomes
   `api.refetch_newest_conversations`.
9. **The keyword fold** (`keyword_fold.rs`): each `keyword_index` step
   goes, and every input that named one reads the index step instead.
   Each source that had none is listed in the index step's
   `params.not_searched`, so nothing out of search comes into it. A
   config with no index step gets one.
10. **The aggregator** (`aggregator_drop.rs`): each `qmd_aggregator`
    step goes, and an input that named one reads `*/embed`.
11. **The index step's name** (`index_step_name.rs`): a step whose
    function is `grid_index` becomes `unified_grid_and_search_index`, in
    its id and in every input. At boot the server moves its tree with one
    rename and carries its rows in `system/supervisor.sqlite`
    (`move_index_step_dir`). The step and every `embed` run once at the
    next sync, since ids and inputs are in a fingerprint; the moved file
    keeps its cursors, so little is done again.
12. **The input patterns** (`input_patterns.rs`): an index step whose
    `inputs` name every step of the function it reads gets the pattern
    in their place. A list that leaves a step out is left as written,
    since whoever wrote it may have meant it.
13. **The unread inputs** (`unread_inputs.rs`): the index step stops
    naming `render_time_series` and `render_occurrences` steps, which it
    does not read.
14. **The search locks** (`lock_names.rs`): `qmd_embed` becomes
    `embedder` in every `locks` and `[[locks]]`, and `qmd_keyword` goes
    from both.
15. **What the runner used to infer for `datalib-step`**
    (`explicit_steps.rs`, whose header says what marks a file as in that
    shape). Each step's `group` and `function` become
    `id = "<group>/<function>"`; a `datalib-step` step gets its whole
    command, and the `reads` and `locks` of §"The kinds of entry" where
    it writes none; a custom step with inputs gets `reads = "pinned"`,
    and `locks = ["index"]` when its group has no type. The file gets its
    `[[programs]]` and `[[locks]]` entries, and an `[env]` table in place
    of `checkpoint_cadence`, `render_pages` and `[modal]`.
    `embed_contexts`, `embed_search_index` and a group's `source` go.
    Every step runs once at the next sync.
16. **A backup secret's variable** (`backup_secrets.rs`): a `whatsapp`
    or `signal` ingest whose `backup` params name no variable gets
    `key_env_var = "WHATSAPP_BACKUP_DECRYPTION_KEY"` or
    `aep_env_var = "SIGNAL_BACKUP_PASSPHRASE"`, since the runner hands a
    step only the variables its params name. An inline `backup` table is
    refused, for a person to add the line.
17. **The `check` verb** (`check_verb.rs`): a `[[programs]]` entry for
    `datalib-step` whose `verbs` leave out `check` gets it. `verbs` that
    span lines are refused.
18. **The Annotations app** (`annotations_applet.rs`): a config with the
    `datalib_contacts` applet and no `datalib_annotations` gets one, in
    the same group. Labels on contacts and senders are kept there.
19. **Each step's network** (`step_network.rs`): a step that does not
    write `network` gets `network = "any"`, which is what it reaches
    without the line. A `command` that spans lines is refused.
20. **Each applet's network** (`applet_network.rs`): the same for an
    applet.
21. **The config's entries** (`config_entries.rs`): the index step gets
    `config_entries = true`.

`datalib-migrate-config` is Datalib's own migration tool, and it may
know `datalib-step`: most of its rewrites are about `datalib-step`'s
steps and params. It is not a step program's protocol. Many rewrites
need the whole file rather than one program's entries (the time-series
steps add a group and its steps; the search locks edit `[[locks]]`),
which a protocol where each program rewrites only its own entries could
not express. A package that needs its entries rewritten has no way to
ask for it yet.

The wizard never gives a source `unified_index`,
`unified_document_index`, `unified_grid_and_search_index` or
`unified_time_series_index` as its id (`RESERVED_IDS` in
`ui/src/config/sourceSteps.ts`): those are the index groups' ids, which
have no `type`. The runner does not refuse one.
