# Editing the Datalib data-source config (agent guide)

This doc tells you how to change a Datalib app's data-source config:
which sources it syncs and the steps that turn them into the grid and
search. (Building a card instead? Read `<origin>/agent/cards.md`.)

## Authentication (do this first)

Every `/api/*` route needs the server's API token; without it, any web
page the user has open could call this API, change the config and run
the commands in it. This guide needs no token.

```sh
TOKEN=$(cat <data root>/system/api-token)
curl -H "Authorization: Bearer $TOKEN" "<origin>/api/health"
```

`<data root>` is the folder `config.toml` is in. The server writes a
new token to that file each time it starts, so read it fresh rather
than keeping it: a 401 almost always means the server restarted.

## The model

The sync pipeline runs from `<data root>/config.toml`. A config the app
wrote looks like this: the `[[programs]]` and `[[locks]]` entries at
the top, then one source as a group with its steps, then the
`unified_grid_and_search_index` group every source's render feeds.
Copy each step's `reads` and `locks` exactly as written here.
`datalib-step help config-model` explains every kind of entry and
field, and the order the app keeps them in; `datalib-step help
applets` covers `[[applets]]`, which this guide does not.

```toml
[[programs]]
command = "datalib-step"
verbs = ["reset", "prepare", "compact", "collect", "check"]

[[locks]]
name = "index"
slots = 2

[[locks]]
name = "embedder"
slots = 1

# One source = a group with a `type`, plus an ingest step and a
# render step under it. The ingest step has no inputs (that makes it a
# source step). `params` carries per-provider config; credentials never
# live here (latchkey provides them at runtime).
[[groups]]
id = "slack"
name = "Work Slack"
type = "slack"

[[steps]]
id = "slack/ingest"
command = "datalib-step run ingest slack"
network = "any"
# A sub-table ends the table it sits in, so `params` goes after this
# step's plain keys — and the next entry starts with its own [[…]].
# The one table under it names how the data is reached: `api` is the
# product's own API, and an empty one takes the provider's defaults.
[steps.params.api]

[[steps]]
id = "slack/render_markdown"
command = "datalib-step run render_markdown slack"
network = "none"
inputs = ["slack/ingest"]
reads = "pinned"

# The source's search by meaning: the embeddings of what
# `unified_grid_and_search_index` put in the keyword search (the slow
# one). Leave it out and keyword search still finds the source.
[[steps]]
id = "slack/embed"
command = "datalib-step run embed slack"
network = "any"
inputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]
reads = "files"
locks = ["embedder"]

# The shared fan-in step. It reads every source's render by pattern, so
# a source added above needs no edit here: `*/render_markdown` is every
# source's render. `unified_grid_and_search_index` puts every source it reads in the
# keyword search but those it lists in `params.not_searched`, and keeps
# only the embeddings a chunk still names. Name renders one by one
# instead to leave a source out of the grid on purpose.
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

# The name search finds a person by, where a message holds only their id.
# One setting for the whole library: "Finding people by name", below.
[steps.params]
resolve_names = "contact_or_source"
```

Any top-level keys (`data_root`, `binary_dir`) must be written *above*
the first `[[…]]` header. A `[disk_space]` table moves the free-space
floor: under `pause_below_bytes` (default `"10 GB"`) no step runs and
running ones are stopped, until the disk is back to `resume_at_bytes`
(default `"15 GB"`).

## Finding people by name

A Beeper, Discord, Google Chat, Notion, Signal, Slack, Todoist or
WhatsApp message is stored with the ids of its people and not their
names, so that someone changing their name rewrites nothing. A person's
name is looked up when the message is drawn. `params.resolve_names` on
the `unified_grid_and_search_index` step says whether search looks it up
too, when it indexes and embeds the message:

- `"contact_or_source"`: the name of the contact the person is linked to
  in the contacts app, or what the source calls them where they are
  linked to none. `riker warp` finds what Riker said of the warp core. A
  new library starts with this, and the "Add source" form offers it
  first.
- `"source"`: what the source calls them. Contacts are not read.
- `"off"`, which is also what a config that leaves the key out gets:
  neither. Words find only what was said.

`from:riker`, `mention:riker` and `with:contact:<id>` find the person
whichever it says.

**If a search by someone's name misses their messages, read this key
first.** Write `"contact_or_source"` when you add one of those sources
to a config that has no `resolve_names`; leave a value that is there,
since `"off"` is someone's choice.

**It is one setting for every source, and changing it costs work once.**
The next sync indexes every document of those sources again and embeds
again each chunk that holds a name; nothing is downloaded or rendered
again. In a library with years of chat the embedding can take hours, so
tell the user before you change it. After that, only a name that changes
costs anything: every document of the sources that person is in is
indexed again, and the chunks that hold the name are embedded again.

## What you do

Work through the HTTP API, not the file:

```sh
# read the current config
# (JSON: {text, path, exists, parsed_ok, error, …})
curl -H "Authorization: Bearer $TOKEN" "<origin>/api/config"

# save a new version — send the FULL new text, not a diff
curl -X PUT "<origin>/api/config" \
  -H "Authorization: Bearer $TOKEN" \
  -H 'content-type: application/json' \
  -d "$(jq -Rs '{text: .}' < config.toml)"
```

The PUT validates with the real config loader before writing anything:
an invalid config returns `{ok: false, error, diagnostics}` and leaves
the file on disk untouched — fix and re-PUT. A PUT writes only a
config whose every entry loads; a warning comes back in `diagnostics`
but does not stop the write.

**Read `diagnostics`, not just `error`.** It is the full list, one entry
per problem, each with `severity`, `message`, `help`, and a `line` —
so one round-trip tells you everything wrong with the file instead of
one problem per attempt. `error` is only the first of them.

To check text without saving it, `POST /api/config/check` with the same
body; it returns the same shape and writes nothing.

From a terminal, `datalib-pipeline check <data_root>/config.toml` prints
the same diagnostics as `file:line:col: severity: message`, with the
offending line and a `help:` line under each. Exit 0 when every entry
loads, 1 if the file is not a config at all, 2 if some entries were
dropped or a step would refuse its params. Like the PUT and
`POST /api/config/check`, it runs each step whose program lists the
`check` verb (every `datalib-step` step) with `--check`, and reports
what that step says of its params.

### A file already on disk is treated more leniently than your PUT

Worth knowing, because the two doors deliberately disagree. The loader
that *reads* `config.toml` keeps whatever loads: an entry it cannot use
is dropped, named in `diagnostics`, and everything else still runs.
That exists so one stray key cannot cost the user their whole app.

The PUT does not do that — it refuses any config that would drop an
entry. So if `GET /api/config` shows `diagnostics` of severity
`rejected` or `blocked` with `parsed_ok: true`, you are looking at a
file someone hand-edited into a partly broken state; the app is running
on the rest of it, and your PUT will not be accepted until you fix the
entries it names. (A `warning` drops nothing and does not block a PUT.)

`app_ready` on `GET /api/config` is the separate question of whether the
app can open at all: false when the file is not a config, or when the
data root was written by a newer Datalib. The UI blocks on it.

`has_index` there says whether the config runs the
`unified_grid_and_search_index` applet, which serves the Library tree,
search and documents. A config without it (sources added with
`--ingest-only`, say) still opens: the app shows the sources, their
syncs, the logs and the config, and says that the rest is missing.

The config is always TOML in the shape above — the server reads and
writes no other. A config in the oldest retired shape (steps with a
`datalib-step download …` or `datalib-step render …` command) is
refused, and the diagnostic says so; tell the user to rewrite it once
with `datalib-migrate-config <data_root> --force`. There is no API for
it, and you should not try to translate the file yourself. Every other
older shape the server rewrites itself as soon as it reads the file,
keeping the old text as `config.toml.bak`, so re-read the config after
writing one. `datalib-step help config-model` lists every rewrite.

## Adding your own step commands

A step's `command` may be any ordinary command line, for a step that is
not one of `datalib-step`'s functions. If the user's request needs a
new program (a custom fetcher, a converter, …), write it and install
it into the library's **`system/bin/`** — either the binary itself or a
symlink to wherever it lives:

```sh
mkdir -p <data_root>/system/bin
ln -sf /path/to/my-fetcher <data_root>/system/bin/my-fetcher
```

`<data_root>/system/bin` is on `PATH` whenever the pipeline runs, after
Datalib's own binaries, so a bare `command = "my-fetcher --out ."`
resolves. The same applies to an `[[applets]]` command, so one install
location covers both kinds of entry. Keep step commands non-interactive; they run headless
with their output captured into the run's log (the Manage tab shows it).

Steps run with the data root as their working directory and write the
one tree their id names, which is what downstream steps' `inputs` name
— a new source should ultimately keep its rendered documents in
`<group>/render_markdown`, which the index step's `*/render_markdown`
then reads with no edit.

## Checking your work

- On every successful PUT the user's config editor (the Manage tab)
  reloads automatically — there is nothing to refresh manually.
- `GET <origin>/api/dag` (with the `Authorization` header) returns the
  step DAG the saved config produces (`{ok, error, steps: [{id,
  command, inputs, outputs, deps, …}], run}`), in topological order —
  use it to confirm the wiring you intended.
- `GET <origin>/api/sync/sources` lists the source steps, as derived
  from the saved config.
- `POST <origin>/api/requests` with `{"roots": ["<step id>", …]}` syncs
  those steps and everything downstream of them (`{}` syncs every
  source). A source step always runs, any other only if it is out of
  date, and nothing upstream of a root runs.
