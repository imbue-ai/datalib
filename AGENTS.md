# Datalib — agent runbook

For AI and human contributors working **on the Datalib codebase**: where
things are, and the rules that aren't obvious from the code. An agent
*using* Datalib (running syncs, querying a mirror, writing a custom step)
starts with [`agent_user.md`](docs/agent_user.md) instead.

Every agent loads this whole file, so it holds rules and pointers only.
An explanation goes in the doc or the file header of the thing it
explains.

## Four layers

| layer | what it is | where it is described |
|---|---|---|
| **Raw** | what a source's ingest keeps of upstream, as upstream sent it | [`data_architecture_ingestion.md`](docs/dev/data_architecture_ingestion.md), each source's page in [`docs/user/sources/`](docs/user/sources/) (its tables) and `INGEST.md` (how the download works) |
| **Indexed** | every thing as a node in one tree, with its edges and search terms | [`datalib_nodes.md`](docs/dev/datalib_nodes.md), [`search.md`](docs/dev/search.md) |
| **Rendered** | how one document reads to a person | [`data_architecture_parse_and_render.md`](docs/dev/data_architecture_parse_and_render.md), each provider's `TRANSLATE.md` |
| **Applets** | programs that read the others and serve an app | [`applets.md`](docs/dev/applets.md), [`contacts.md`](docs/dev/contacts.md) |

**A doc, a comment or a crate in one layer says nothing about the ones
that read it.** An `INGEST.md` says what the data is, not how it is
drawn; a render doc doesn't say which applet serves the page.

**Don't write that data has to be rendered before it can be indexed,
searched or shown.** Today the index and the document view read a copy
the render step wrote. We want to read the raw data directly where we
can, so nothing new should depend on that copy.

## Names and places: the web's links, the file system's tree

Everything has an address, a `datalib:` link
([`uri/README.md`](datalib/backend/uri/README.md)), and everything sits
in one tree, the Library, where a person makes folders and keeps links
([`annotations/README.md`](datalib/backend/annotations/README.md)). Give a new thing a
`datalib:` name and a place in that tree. Don't build a second way (a
bookmark list, a tag store, another hierarchy).

## Doc map

Where to start on an area. "Read X before touching Y" goes in Y's
header, not here.

| area | start with |
|---|---|
| the runner: graph, staleness, versions, upgrades | [`dag/README.md`](datalib/backend/dag/README.md) |
| a custom step; a package; the config | [`step_protocol.md`](docs/dev/step_protocol.md), [`packages.md`](docs/dev/packages.md), [`config_model.md`](docs/dev/config_model.md) |
| opening, writing or migrating a store | [`etl/README.md`](datalib/backend/etl/README.md), [`store_meta/README.md`](datalib/backend/store_meta/README.md), [`doltlite.md`](docs/dev/doltlite.md) |
| which store lives where, and its one writer | [`app_stores.md`](docs/dev/app_stores.md) |
| a new source | [`data_architecture_ingestion_practices.md`](docs/dev/data_architecture_ingestion_practices.md), [`wizard_design.md`](docs/dev/wizard_design.md) |
| signing in to a web source | [`latchkey.md`](docs/dev/latchkey.md) |
| minting a uuid (before any `*_uuid` recipe) | [`entity_ids.md`](docs/dev/entity_ids.md) |
| search; embedding off the machine | [`search.md`](docs/dev/search.md), [`embed_on_modal.md`](docs/dev/embed_on_modal.md) |
| a person; what a person says about a thing | [`contacts.md`](docs/dev/contacts.md), [`annotations/README.md`](datalib/backend/annotations/README.md) |
| numbers over time | [`time_series.md`](docs/dev/time_series.md) |
| the UI: cards, chips | [`cards.md`](docs/dev/cards.md), [`chips.md`](docs/dev/chips.md) |
| how a message looks | [`chat-common/README.md`](datalib/backend/etl/chat-common/README.md) |
| logs and log endpoints | [`logging.md`](docs/dev/logging.md) |
| building from source; tests; CI; releases | [`first_time_dev.md`](docs/dev/first_time_dev.md), [`testing.md`](docs/dev/testing.md), [`ci.md`](docs/dev/ci.md), [`release_steps.md`](docs/dev/release_steps.md) |
| the Windows build, and what differs there | [`windows.md`](docs/dev/windows.md) |
| test data | [`tests/fixtures/README.md`](tests/fixtures/README.md) |
| a secret, a release job, a safety check | [`security_posture.md`](docs/dev/security_posture.md) |
| how code is shaped; how to audit docs and code | [`style.md`](docs/dev/style.md) |
| a doc `datalib-step help` prints | [`agent_docs/README.md`](datalib/backend/agent_docs/README.md) |

The rest: `ls docs/dev docs/user`, and the README beside the code.

Two directories hold records, not reference, and each file opens with
a banner saying how current it is:

- [`docs/dev/plans/`](docs/dev/plans/): intended work, some partly
  built. A plan whose banner links a Claude Doc is a mirror: change the
  doc, then export it over the file. Once a plan has landed, put what
  people still need in a reference doc and **delete the plan**; git
  keeps the record.
- [`docs/dev/audits/`](docs/dev/audits/): dated reads of the tree.

## Repo layout

| | |
|---|---|
| `datalib/backend/` | the Rust workspace |
| `datalib/backend/etl/providers/` | the sources, up to three crates each: `<p>_config`, `<p>` (ingest), `<p>_render` |
| `datalib/ui/` | the Vue frontend; every grid is SlickGrid behind a few files ([`cards.md`](docs/dev/cards.md)) |
| `datalib/tauri/` | the desktop shell, outside Bazel |
| `datalib/reader/` | `imbue-datalib-reader` on PyPI |
| `tests/fixtures/` | the TNG library every source is tested on |
| `examples/` | libraries built from a story with the same tools |
| `site/` | the landing page on GitHub Pages ([`site/README.md`](site/README.md)) |
| `third-party/` | vendored upstream code |

**There is no list of crates: each one's `//!` header says what it is
for.** Every crate in a line each, and one crate in full:

```sh
git grep -m1 '^//!' -- 'datalib/backend/*src/lib.rs' 'datalib/backend/*src/main.rs'
git grep -h '^//!' -- datalib/backend/pin/src/lib.rs
```

A new crate needs that header. `BUILD.bazel` says what a crate may link
and, where that is a rule, why.

A provider's config schema is its own crate (serde structs and nothing
else) so anything that needs to *understand* a config can link it
without the machinery.

## Three programs, one repo

**`datalib-http`, `datalib-pipeline` and `datalib-step` are separate
programs.** The runner, `datalib-pipeline`, names no program: what it
does with a step comes from the step's config entry and the
[step protocol](docs/dev/step_protocol.md). New behaviour is a protocol
extension that any program may adopt.

The server and the UI give `datalib-step` nothing a package's program
could not get the same way, except four things:

1. **The sources it offers**: the "Add source" forms
   (`ui/src/config/catalog.ts`), the steps each gets
   (`ui/src/config/sourceSteps.ts`), and how each is probed.
2. **Finding it by name**, for "Check connection" and the commands the
   wizard writes.
3. **The starter config** (`http/src/starter.rs`).
4. **What its configs give meaning to**: Manage sorts steps by its
   function names and treats a `diff` group and the time-series index
   specially (`http/src/manage/`), and the UI calls Datalib's own
   applets by id.

`//:lint_repo` checks 23 and 24 hold the runner and the server to this.

## The sync pipeline

`datalib-pipeline sync <config.toml>` runs a graph of subprocess steps:
a `[[groups]]` entry is one thing on the Manage screen, a `[[steps]]`
entry is an `id`, a `command` and the `inputs` it reads, and an
`[[applets]]` entry is a server the gateway spawns
([`config_model.md`](docs/dev/config_model.md)). The server keeps
`datalib-pipeline serve` running as a child, and the two talk through
rows in `system/supervisor.sqlite`
([`dag/README.md`](datalib/backend/dag/README.md)).

`datalib-http` never reads a source's rows. It reads stores' commit logs,
a step's blob store ([`blob_store/README.md`](datalib/backend/blob_store/README.md))
and each step's `problems`; everything else about the data is an
applet's to serve.

## Ingest and render are separate crates

A source's fetching is `datalib_etl_<p>` over `datalib_etl`; its
documents and nodes are `datalib_etl_<p>_render` over
`datalib_etl_render`. **No ingest crate may reach `datalib_schema`.**
Nothing in the build refuses it. This lists the provider crates that do,
and every line must end in `_render`:

```sh
bazelisk query 'kind("rust_library", filter("etl/providers/", rdeps(//datalib/..., //datalib/backend/schema:datalib_schema)))'
```

What an ingest needs lives on the ingest side: the uuid recipes are
minted in `ingest/schema_raw.rs` and the render crate calls them there.

## The datalib_nodes union table

Every thing in the mirror is a **node**: one row of `datalib_nodes`,
with a place in the Library's tree (`parent_uuid`). A **document** is a
node that opens as one thing, such as a chat, a page or an email thread;
a message in it is a node under it. Reads have no per-provider branches.
Columns, and how to add one:
[`datalib_nodes.md`](docs/dev/datalib_nodes.md).

### A row is a node, not a "grid row"

- **Say "node"**, or "a `datalib_nodes` row" where the table is the point.
- **Describe a feature by the tree first**: where the node sits, what is
  under it. Then how search finds it.
- **"Grid" is the table a search draws**, or the widget.

### Build each node on its own

**A message, an email or an event is built alone. Never load the rest of
its chat, thread or calendar to build it.** A new message in a chat of
10,000 should cost what it costs in a chat of ten. Work is still batched:
a batch is nodes from many documents, not one document's nodes.

- **What a document adds up to** (its first and last date, how many
  messages, who took part, how it starts) is one query the store answers,
  `Reader::adds_up`.
- **What one message needs of another** (the one a reply quotes) is a
  lookup of that one row.

[`etl/organize`](datalib/backend/etl/organize/README.md) takes only nodes,
and every source but one is on it, so a source can't do otherwise. The one
is Perseus, a demo of a source built outside it: it reads files, keeps no raw
store, and makes the whole work every run. Don't copy it for data that grows.

## Rendered markdown is never parsed back

A document's markdown is for reading. The backend serves it verbatim;
structured fields come from `datalib_nodes`, and where each message
begins comes from the store's sections. If you find yourself writing a
markdown parser in the backend, add the field to the node instead.

## Keep a forward path for existing data

**A data root that works today must work after an upgrade**, without
downloading a source again: a raw store may hold what upstream has since
deleted. Fix a shape that fights you, then bring the data along:

- **A raw store** gets a rung on its migration ladder
  ([`etl/README.md`](datalib/backend/etl/README.md) §"The migration ladder").
- **A config shape** gets a rewrite: in `datalib-http`'s config upgrade
  when it needs no question, else in `datalib-migrate-config`
  ([`config_model.md`](docs/dev/config_model.md) §"The retired shapes").
- **Anything derived** may be built again from the raw stores.

`//datalib/backend/dag:sample_upgrade_test` syncs each release's sample
library with this build. Where no migration can be written, a reset of
an ingest step is the last resort; say so, and why, in the commit message.

**A name a person types or saves** (a search key, a column's id, a sort)
**is renamed outright.** The old one is refused, and the refusal names
the ones there are. No aliases.

## While an upgrade runs, the app may show less

While stores are being rebuilt, a document may be refused and a search
may answer from part of the index. A line under the toolbar says so, and
that is enough. Don't make app code read a store in an older build's
shape, and don't put a screen in front of the library
([`dag/README.md`](datalib/backend/dag/README.md) §"Upgrading a root").

## No fallbacks, no workarounds: one way to do it

A second path is one the tests rarely take, and the dangerous ones
*succeed*: a read that should have failed returns less. When the input
is not what the one way expects, fail loudly, naming what was found and
what was wanted.

- **A store is in this build's shape or it is refused**
  ([`store_meta/README.md`](datalib/backend/store_meta/README.md)). A "no
  such column" from a checked store is a bug, not "an older store".
- **A statement names the index it relies on** (`INDEXED BY`).
- **One reader, one writer, one spelling.** Where two functions do one
  job, delete one.

The exceptions are a config a person wrote, which is rewritten, and
upstream data, whose shape is not ours to choose.

**An error or a warning about a record goes through `problems`, never
only to the log**, where nobody sees it. How, at each stage:
[`data_architecture_ingestion.md`](docs/dev/data_architecture_ingestion.md)
§"Error handling".

## A safety check names what it allows, not what it refuses

A list of dangerous things is always missing one: the server once
sandboxed only the content types it knew could run script, and a
sender's attachment ran script in the app (#1539). Serve every file
sandboxed but a safe list, accept a path only in its canonical form
under its root, pass a child only the environment it needs. A deny-list
is fine only as a second layer.

## Card source is data

**Nothing that came from outside becomes code.** A card's source is one
call of a known view with JSON5 values, parsed and never evaluated
([`cards.md`](docs/dev/cards.md) §"Card source"). Any site can send the
browser to a card URL, so **opening a card never writes**.

## Real data stays out of the repo

**Nothing from a person's mirror goes into the tree or onto GitHub**: no
fixture, snapshot, comment, commit message, PR or issue. The repo is
public, and a force-pushed commit stays reachable. Learn a shape from a
real root, then write the test in made-up TNG data. Counts, sizes and
timings are fine to quote.

## Doltlite: one writer per file, readers pinned

**Stock `sqlite3` cannot open a `.doltlite_db`.** Whenever you say so,
give the way out:

```sh
datalib-doltlite -readonly <store>.doltlite_db .dump | sqlite3 out.sqlite
```

In a checkout, `bazelisk build //third-party/doltlite:doltlite` is the
same shell. What the engine does: [`doltlite.md`](docs/dev/doltlite.md).
How our code holds to these rules, none of them optional:
[`etl/README.md`](datalib/backend/etl/README.md) §"Connection pools".

- **One writer per file.** A download takes its store as an input and
  never opens one.
- **A writer works on `datalib_writer`, never on `main`**, and publishes
  with `commit_run`. A bare `dolt_commit` reaches no reader.
- **Every pool is `max_connections(1)`**, one open per file per pass.
  `close().await` before the next open, on the error path too.
- **A reader opens read-only and reads one commit**
  ([three ways](docs/dev/doltlite.md#three-ways-to-read-one-commit)).
- **A new reader statement is guilty until `doltlite_two_process_test`
  has run with it.**
- **Never run a store call on a runtime you are about to drop.**

Overlapping pools collide by timing. If a change is green locally and
red or slow on CI, count the opens first.

## Every statement is a named `Sql`

`sql!("runs.count_tables", "SELECT …")`, named `<package>.<what_it_does>`,
verb first; the name is what its cost is filed under. sqlx's own entry
points don't build. Text built while running is
`Sql::dynamic(sql_id!("…"), text)`, schema text `Sql::ddl`, and a test
writes `test_sql!`. The rest is in the header of `datalib/backend/sql`.

## Dynamic SQL needs a reason

`Sql::dynamic` is an assertion *you* make, with a comment saying why the
text is safe. Anything from upstream is bound, or quoted with
`doltlite_raw::quote_ident`. **A set of values to match is one bound JSON
array**, `IN (SELECT value FROM json_each(?))`: SQLite binds at most
32,766 values, and only a real user's data gets there.

## A network source owes what upstream listed and the store does not hold

**Never store a position in a walk, and never mark a record done.** A
stored cursor leaves work nothing will ever name once a run stops
halfway or a config widens. Store what upstream *listed* and the version
each record holds; what is owed is a query over those
([`data_architecture_ingestion.md`](docs/dev/data_architecture_ingestion.md)
§"What is left to fetch"). The one position kept is upstream's own delta
token, written with the page it covers.

## A local file or folder: ask `file_changes_scan` what changed

Don't walk a folder or re-read an input yourself
([`etl/files/README.md`](datalib/backend/etl/files/README.md)).

## Unordered collections: give a bag an order before storing it

When an API returns a *set* as a JSON array (permissions, labels), sort
it before storing it, so an unchanged record serializes identically.
**Don't declare it volatile instead**: that drops the field, and losing a
permission is a real change.

## Auth (web API)

A web source signs in through latchkey and its requests go out as
`latchkey curl` ([`latchkey.md`](docs/dev/latchkey.md)). A URL that
carries its own authority goes out as `HttpRequest::plain`
([`etl/web/README.md`](datalib/backend/etl/web/README.md)), and a
Cloudflare-fronted host through the bundled
[`curl-impersonate`](docs/dev/curl_impersonate.md).

## Name a closed set of strings

**If a string can only be one of a handful of values, it is an enum**
with `strum`'s `EnumString`, `IntoStaticStr` and `VariantArray`, an
`as_str`, and a `parse` that returns `Option`: a store written by a newer
build can name a value this one lacks. Copy `RunState`
(`supervisor_store/src/run_state.rs`), and test that strum and serde
agree. **Bind** the value in SQL. A `CHECK`, which cannot bind, is
written once beside the enum (`datalib_decision::decision_columns!`).
There may already be one:

```sh
git grep -n -A6 VariantArray -- '*.rs'
```

Values that come from upstream (block types, MIME types) stay strings. A
node's kind is a `datalib_schema::kinds::Kind` constant in the `kinds.rs`
of the crate that writes it. The unions the UI switches on are generated:
add the enum to `bazel run //datalib/backend/http:ui_enums.update` rather
than hand-writing it in `api.ts`.

## A source's id is not its name

The **id** is its group id, the directory under the data root: path-safe,
unique, a migration to change. The **name** is what a person typed: free
text that may repeat. Everything that identifies, filters or joins uses
the id, and the field is `source_id` everywhere.

## "Claude", not "Anthropic"

A source type is named for the product a person recognizes, never for
the vendor or how it is reached: `claude`, `chatgpt` not `openai`,
`contacts`. Write **Anthropic** only for the company or something it
issues.

## "Datalib" in prose, `datalib` in code

The product is Datalib, capitalized, headings included. Lowercase
`datalib` is an identifier and goes in backticks.

## Timestamp convention

- **A stamp we mint** goes in `<x>_at_utc`, in UTC, with one `tz_offset`
  column per table. In memory and on the wire it is one string with its
  offset. A step takes now from `DATALIB_DAG_NOW`.
- **A stamp that belongs to the record stays as the source wrote it.**
  The offset is information. Where it has to sort, add a derived UTC twin.
- **`Z` means the clock is unknown; `+00:00` means it was UTC.**

`datalib/backend/time` has the functions and the reasons; nothing else
formats or parses a stamp.

## Hashes: BLAKE3, unless someone else chose

A hash Datalib picks for itself is BLAKE3, in lowercase hex. SHA-256
stays only where a format or an upstream fixes it (a backup's crypto, a
published checksum). Clippy refuses it elsewhere; a new use needs an
`#[allow]` and a line saying who chose it.

## A `deps` entry you don't use is a build error

A dep used only under `#[cfg(test)]` goes on the `rust_test`. One needed
but never named is kept with `use <crate> as _;`. A first-party crate has
no `Cargo.toml`, except `datalib_step_protocol` and
`datalib_parent_watch`, which outside crates take from git. A new
third-party crate goes in `datalib/backend/Cargo.toml` and the `deps`
that take it, then `tools/repin_cargo.sh`.

## Python deps: pyproject.toml → requirements.txt → Bazel

Python is for fixtures, tests and scripts; nothing that ships is Python
but `datalib/reader/`. After any `pyproject.toml` change:

```sh
uv export --no-emit-project --no-emit-workspace --format requirements-txt -o requirements.txt
```

then add `requirement("newpkg")` to the `BUILD.bazel`. If CI says the
lock "has changed its facts", delete
`$(bazel info output_base)/MODULE.bazel.lock` and run
`bazelisk build --nobuild //...`.

## License: MIT, and what may come in

`datalib/backend/deny.toml` allows permissive licenses only, and
`scripts/third_party_notices.sh` assembles the notices a release ships.

- **Nothing copyleft gets vendored or ported**, however small. A GPL
  project may be a test oracle or a source of facts about a wire format,
  never a source of code. The one exception is an image in a test
  fixture, which may be CC BY-SA, credited where it is used.
- **Say where it came from.** Ported code names the project and its
  copyright line in the file header; vendored code keeps its `LICENSE`
  and a README naming the upstream commit.

## Functional core, imperative shell

**Compute a decision as a pure function over values; act on it in a thin
layer that does nothing else** ([`style.md`](docs/dev/style.md)).

## Comments: few, short, and about *why*

**Write the code as if comments did not exist.** Reach for a better
name, a smaller function or a named variable first. Keep a **file
header** (one to three sentences), a **type header** where the type is
not self-evident, and a **why the code cannot carry**: a constraint,
someone else's bug, a trap.

Delete on sight: function-level doc blocks, restatement, changelog
("used to", "before #209"), and essays, which go in a `README.md` beside
the code. A test may have a sentence naming the regression it guards.

## Write plainspoken

For docs, PRs, reviews and comments, write for a reader who does not
share your context.

- **Name the operation itself**: "sends SIGINT to the step's process
  group", not "pokes the step". Use a higher-level word only when a
  reader understands it cold and it stands for a series of operations
  ("a sync").
- **No invented metaphors and no coined terms.**
- **Don't refer back to something the reader can't see.** Number a list
  and refer to its items.
- **Three or more parallel items are a list.**

## Explain a change by what it does, before and after

A PR description, a review or any explanation of a change says what was
true before, what is true now, and what a person using Datalib will
notice; "nothing visible" is a valid answer. Start with the problem as
something that could happen. When a route or a flag changes, say what
happens to a script still using the old one.

## A change keeps the docs true

**A change that makes a reference doc wrong fixes it in the same
change.** A doc carries no "current as of" date and no "the code wins"
hedge. Plans, audits and commit messages are records of their day: check
a claim against the tree before repeating it.

**Treat "now covered by a test" as unverified** until you have read the
assertion *and* watched it fail against the broken behaviour; where that
can't be staged, say so. A test whose fixture, precondition or skip
condition came from the code it checks cannot fail while the bug is
there. Set a test's subject up by calling what production calls, not by
repeating it.

## Running tests

**"Build green" means `bazelisk test //...` passes.** A narrower run is
fine for the inner loop; say what you actually ran. Bazel is the only
supported driver: `cargo test` and `pnpm test` can disagree with CI.

```sh
bazelisk test //:lint                     # lint and typecheck, seconds
bazelisk test //datalib/backend/etl/...   # the package you're editing
bazelisk test //... --build_tests_only --test_tag_filters=-no-sandbox,-requires-network,-external,-manual   # every hermetic test
bazelisk run //:precommit                 # the one command to run before pushing
```

Those tag filters belong on that line only: on the full run, `-external`
silently drops the Playwright suite.

**A green suite cannot show a sync that is right but slow.** After
changing a download, a render, an index or a stored layout, sync a real
root and read its run store ([`testing.md`](docs/dev/testing.md)
§"Auditing a real sync's logs").

## Tests wait on the observable, never on the clock

**A test never `sleep`s to order two writers or to give something time
to happen**; it polls for the thing it is about to assert, with a
deadline that names what never arrived. The Playwright rules are in
[`testing.md`](docs/dev/testing.md) §"Writing a spec that does not flake".

- **A fixed timestamp is a bomb** wherever anything is measured from
  `now`. Derive it from `now`, or widen the window and say so.
- **A test binary runs its tests as threads of one process**, so a path
  built from the pid, or an environment variable, is shared between
  them. Take a `tempfile::tempdir()` and pass values in.
- **A test that takes over a third of its timeout on CI will flake.**
  Tag it `cpu:N` or `exclusive`, or raise the timeout and say why.

## Git: prefer merges over rebases

`git pull`, not `--rebase`, and no force-push on a shared branch. **Never
squash a branch yourself**: `git reset --soft` onto a `main` that has
moved silently reverts what landed in between (#745 undid #743 that way).

**`MODULE.bazel.lock` is never resolved by hand**: merge, build, commit.

Read `main` along its first parents, one merge commit per PR:
`git log --first-parent origin/main`, and the same flag on `git bisect
start` and `git blame`.

## Push early, open the PR early, watch CI, and turn on autofix

Open the PR as soon as there is something to test and nothing private in
it, turn on autofix, and follow the run to its end. If the failed target
looks like a flake (`scripts/flaky_tests.py`), re-run the failed jobs
once before digging in. Before pushing a follow-up, check that the PR is
still open.

**A PR lands as a merge commit**: `gh pr merge <n> --merge`, not squash,
not rebase. Its title becomes the line in `main`'s log, so write it as
one.

## Common commands

```sh
bazelisk build //datalib/backend:bin        # stage every shipped binary
bazel-bin/datalib/backend/bin/datalib-pipeline sync <data_root>
./run-app.sh [<data_root>]                  # build and launch the desktop app (macOS)
bazelisk build //tests/fixtures:ingested_tng   # rebuild the fixture library
```
