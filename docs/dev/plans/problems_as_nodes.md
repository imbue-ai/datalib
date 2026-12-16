# A problem is a node

*Proposal (2026-12-10); steps 1 to 8 of §"Order of work" and the
first half of step 9 built. Decided 2026-12-14: everything is a `datalib_node`, the
config's groups and steps included, indexed and kept current in the
grid index (§"The config's entries are rows"); Manage keeps reading the
config itself for now. Decided 2026-12-14: what only a problem has
(its severity, its code, the step that found it) is a column of a table
of its own keyed by the problem's uuid, not a search term
(§"A problem's own table"). Decided with Thad on 2026-12-10:
a problem is a row of `datalib_nodes` under the node it is about; a
download's problems reach the tree through render (§"Who writes a
problem"), not by the download minting node uuids; steps and groups
become nodes with uuids, so a problem about a run sits under its step;
existing mutes are dropped. It replaces
`problems_as_step_events.md` (deleted; in git history)'s rule that a
problem is read where its step keeps it,
`problems_in_a_file_of_their_own.md` (deleted; in git history),
and the options of issues #2247 and #2440. File references are at
`6853af47c`.*

## The problem

A problem is something a step could not fully do: a message it could
not fetch, a page it could not render, a photo it could not embed.
Today problems are a system of their own, about 18–22k lines of Rust
and 1k of UI:

1. **A row shape of 20 columns** (`datalib_problems::ProblemRow`). Three
   sets of them say what the row is about, and which one is filled
   depends on the step that wrote it: `scope_kind` + `scope_key`,
   `item_uuid`, and `upstream_*`. `scope_key` is a document's uuid in
   some rows and a step's own key (`<table>:<id>`, `listing:<name>`,
   `phase:<name>`, `file:<path>`, …) in others.
2. **A protocol for clearing them**: a run's `covered` lines say what it
   checked again (`step_protocol/src/problems.rs`, `Covered`), and
   `step_problems::clears` matches them against `scope_key`.
3. **First-seen and changed stamps**, kept so that a standing problem
   makes no new commit.
4. **Two readers that can disagree**: the Manage counts open every
   step's stores (`step_problems/src/counted.rs`, `CountedBy`), and the
   problems grid reads the grid index's copy
   (`etl/render/src/grid_index/step_problems.rs`).
5. **A linking layer** that maps a download's raw key to a grid row:
   `datalib_step_problems::link`, the render store's `entity_items`,
   and `item_of_entity` in 11 render crates.
6. **A mutes store** of its own (`datalib/backend/problem_mutes/`).
7. **A grid, a banner and search keys of their own**: the applet's
   `/problems` routes, eleven search keys that only the problems grid
   reads.

What a person runs into: a problem whose `item_uuid` is empty has
nothing to open, cannot be shown on what it is about, and adds to no
count above its source.

## The idea

**A problem is a node, filed under the node it is about.** Everything
the tree already does for a node, it then does for a problem: a
`datalib:node/` link and a chip, a place in the Library, a count of
what is under a node, the grid and its search.

A problem is a `datalib_nodes` row whose columns say:

| what | column |
|---|---|
| that it is a problem | `kind` = `Problem`, one `Kind` constant |
| what it is about | `parent_uuid`, never empty (§"Which node") |
| what happened, for a person | `name`, so the grid's preview shows it |
| the upstream record, where the parent is a container | `upstream_entity_kind`, `upstream_id`, `upstream_account` |
| when first seen, when last changed | `created_at`, `modified_at` |
| the source | `source_id`, as on every row |

What only a problem has, error or warning, the code and the step that
found it, is not on the row; it is in the problem's own table
(§"A problem's own table").

Its **uuid** is minted (`docs/dev/entity_ids.md`) from the problem's id
in the `problems` table, so one recipe, `datalib_id::problem_id`, says
what makes two problems two: the record, the field, the code and, where a
record holds several things that each go wrong, upstream's id for the
one. When the table goes (step 9) the recipe stays, taking those facts
straight from the writer. The message is not in it: a fetch that failed
with HTTP 503 and fails again with 504 is still one problem, with a
new `modified_at`.

What goes from today's row: `stage`, `outcome`, `reason` (its words
become the code and the message), `scope_kind`, `scope_key`,
`item_uuid`, `field`, `path`, `rule`, `sample`, `render_version`. The
`info` severity goes too: a finding that says nothing was lost is not a
problem. Each writer of an `info` row today (`chat-common/src/findings.rs`,
`calendar-common`, the Slack, Google Drive, WhatsApp, Beeper and Discord
renders, Perseus, Google Takeout's coverage, `not_read.rs`,
`network_attempts.rs`) decides whether it is a warning or nothing.

## A problem's own table

`datalib_nodes` holds what every row has. What only one kind of row
has goes in a table of that kind, keyed by the row's uuid, beside it:
for a problem, `problem_nodes`.

| column | what |
|---|---|
| `uuid` | the problem's row in `datalib_nodes` |
| `source_id` | its source, for the index to replace a source's copy by |
| `scope_key` | what it was found in, a document or a raw record: reading that again writes its problems anew |
| `severity` | `error` or `warning` (`datalib_etl_render::problem::Severity`) |
| `code` | what went wrong, as the writer names it: `fetch_failed` |
| `step_id` | the step that found it: `slack/ingest` |

The render store keeps the same table, written with the problem's row,
and the grid index copies it with the rows, as it copies `source_photos`
today. (The name is `problem_nodes` because every store already has a
`problems` table, until step 9 deletes it.)

**Why not search terms.** A photo's camera is a search term
(`camera:`), and a problem's severity was going to be one too. A term
fits a fact a row has several of or matches in part: a message's
recipients, a photo's keywords. A problem has exactly one severity,
compared whole. As a term it matched differently from the problems
grid's own `severity:` column key, so one key name meant two things in
two grids, and "Keep only" had to know which grid it was in to decide
whether to quote. As a column it is one key, matched whole, that a
statement can compare, count and sort by.

**A column key over a kind's table**
(`unified_grid_and_search_index::kind_columns`). Such a key compares a
column of a kind's table and finds the rows by `uuid`; a row with no
row in that table has no value, so `severity:error` leaves it out and
`-severity:error` keeps it. The grid sorts, groups and counts by these
columns as by its own, and draws each as a cell. `severity:`, `code:`
and `step:` are the three there are. Other kinds' facts that are one per row (a photo's camera and
lens) could move to the same shape later; that is not this plan.

**The problems grid** is then the main grid searching `kind:Problem`,
with the table's columns shown, rather than a grid of its own.

## Which node

In order, the first that applies:

1. **The node the record is**, where it exists: the message, the page,
   the photo.
2. **The nearest container that exists**: the channel, folder, mailbox
   or calendar the record would have been in, with the `upstream_*`
   columns naming the record.
3. **The source's data node** (`datalib_uri::library::source_data_uuid`),
   with the `upstream_*` columns, for a record the step cannot place.
4. **The step's node**, for a problem about the run rather than any
   record: a sign-in that failed, a process that was restarted, a
   network connection the sandbox refused, a setting that was ignored.

### Steps and groups become nodes

A group was `datalib:group/<id>` and a step
`datalib:step/<group>/<function>`; neither had a uuid, so nothing could
name one as its parent. Each now has one, minted from its config id as
`source_data_uuid` is (`library::group_uuid`, `library::step_uuid`;
`docs/dev/entity_ids.md`), and `datalib:node/<uuid>` opens it as the
Library shows it under *Manage*. A step's node is under its group's, and a group's under
its area (*Manage › Sources*, *Comparisons* or *Indexes*).

`datalib:group/` and `datalib:step/` are gone: one spelling per thing.
A name stays readable through the words a `node` name may carry before
its uuid, `datalib:node/slack-ingest-<uuid>`, which a reader skips. The
server writes every such name and the UI mints none: an answer that
names a group or a step by its id names its node beside it, and
`/api/entities` answers a group or a step asked for by its id. The
*Home* and Annotations stores move the old names they kept to the
nodes on their ladders.

A step id names the tree it writes, and changing one is already a
migration, so the uuid is as stable as anything keyed on it.

### The config's entries are rows

The Library draws a group, a step and a source's data from the config
each time it is asked; until they are rows of the grid index, no search
starts from them. The index holds a row for each:

| node | uuid | parent | kind |
|---|---|---|---|
| a source's data | `source_data_uuid(id)` | *Data* | `Data` |
| a group | `group_uuid(id)` | its area: *Manage › Sources*, *Comparisons* or *Indexes* | `Source`, `Comparison` or `Index` |
| a step | `step_uuid(id)` | its group | `Step` |

Each carries its group's id as `source_id`. A source's data and its
group are named by the group's name, a step by its id.

A render store's top rows have no parent, since a renderer knows
nothing above its source. The index puts them under their source's
data node as it copies them, so `under:<source's data>` reaches every
record, and a source's top level in the Library is the level under that
node, read like any other (`places::Parent::SourceTop` goes).

**How the index step learns the config.** The config need not live in
the data root (`datalib-pipeline sync <config.toml>`), so the step
cannot read it. A step whose entry says `config_entries = true` gets the
config's groups and steps as JSON in `DATALIB_DAG_CONFIG_ENTRIES`, and
the runner adds that JSON to the step's fingerprint: adding, removing
or renaming a group or a step makes it stale, and the next sync runs
it. Until then search answers from the config as of the last index
pass, while the Library and Manage, which read the config, are current
at once. `datalib-http`'s config upgrade adds the key to the index
step's entry, and the starter config writes it.

**Not yet:** the Library and Manage reading groups and steps from the
index rather than the config. Manage has to work before a new library's
first index pass and while an upgrade rebuilds the index, which the
index cannot promise; that is its own decision.

## The count under a node

A node's count is its problems and every problem below it: one search,
`kind:Problem under:<uuid>`, for a node of a source's tree, a source's
data or a step. A source's Manage row counts both halves of it, its
records and its steps' runs, as `kind:Problem source:<id>`. The
count is that search's rows, counted by `severity:` (a column of
`problem_nodes`) with the value counts the search bar already makes, so a count and the list a double-click
opens cannot disagree. `datalib-http` reads no grid-index rows
(`AGENTS.md` §"Three programs, one repo"), so the Manage rows and
"Needs you" ask the `unified_grid_and_search_index` applet for these
counts, as #2247 option B describes. `counted.rs`, its cache and the
running step's `problems{severity=…}` metric go.

## Who writes a problem

**The step that writes a source's nodes writes its problems: render.**

- **Render's own problems** (a field it could not coerce, a piece of
  JSON it does not draw, a record it could not project) are nodes of
  the document they are about, handed over with the document's other
  nodes. Re-rendering the document replaces them, so one that no
  longer happens is gone with no clearing rule. The document assembly
  draws no problem node in the body; the document card shows them in
  its banner.
- **A document render kept although it could not render it again**
  gets a problem node under it. Which documents were kept is
  `render_versions`' business (`indexed_markdown.rs`), read today from
  the `problems` table; it moves to a small table of its own in the
  render store.
- **A download's problems** stay facts in the raw store, as the
  download needs them anyway to decide what to retry: a record's
  `last_error` on its `_bookkeeping` sidecar, and one table for what a
  run could not do that is no record (today's `listing:`, `phase:`,
  `config:`, `silent:`, `skipped:` rows and `gave_up`). Render reads
  them like any other raw rows and writes each as a problem node,
  placed by §"Which node": it mints the record's or container's uuid
  with the recipe it uses for the node itself, which is why
  `link` and `entity_items` go. A fetch that later
  succeeds clears its `last_error` in the same transaction that stores
  the record, and the next render drops the node.

  The cost, accepted: a failed fetch shows once render has run, not
  at the download's next commit, and not at all while the source's
  render is off or failing. A render that fails is itself a problem
  under its step's node, so that source still shows one.

**Steps that write no source's nodes**: `embed`, `embed_images`,
`render_time_series`, `render_occurrences`, the grid index itself, a
package's step, and the runner's own (restarts, sandbox refusals). Each
keeps its `problems` rows where it does today, its own store or the
`problems.sqlite` in its folder, and the grid index, which already reads
those each run, files each as a node. (This said the steps would send a
new kind of `problem` line, and the runner keep them all in one
`system/problems.sqlite`. Neither was needed: the rows name what they are
about, and `covered` already says which of them a run replaces.)

## Mutes are annotations

A mute is a filing of the problem's node in a label the Annotations app
makes for the purpose, found by a role (`Role::Muted`), as `real` is. A
count leaves out problems filed there; the grid shows them faded, and
`muted:` finds them, whatever the label is called. The mutes store, its
route and its crate go. Existing mutes are dropped, not carried over.

## What goes

(As first written; §"Order of work" 9 says what stays.)

- `datalib/backend/problems/` (`ProblemRow`, the stamps) and
  `datalib/backend/step_problems/`.
- The `problems` table in every raw store, render store, time-series
  and occurrences store, and the grid index's `step_problems` copy.
- `Covered`, `ScopeKind`, `Stage`, `Outcome` and most of `Reason` in
  `step_protocol`.
- `link` and `entity_items`.
- The applet's `problems.rs`, `http/src/manage/problems.rs` but the
  counts it asks the applet for, and the UI's problem grid and
  vocabularies.
- The search keys only the problems grid reads: `problem:`, `stage:`,
  `outcome:`, `reason:`, `scope:`, `doc:`, `item:`, `field:`, `rule:`,
  and the extra spellings #2440 lists. They are refused, not aliased
  (`AGENTS.md` §"Keep a forward path for existing data").

## Forward path for existing data

- **Raw stores**: each gets a rung that moves its `problems` rows into
  what the download keeps instead (a record's row into `last_error`
  where the sidecar lacks one; a run-level row into the new table) and
  drops the table. Where a row maps to nothing, it is dropped and the
  next run finds it again.
- **Render stores** climb to `problem_nodes` and `kept_documents` on
  their ladder, and the owner's next open files the problems they hold,
  so steps 4 and 5 re-render nothing. A later step that changes what a
  render writes costs one re-render.
- **The grid index, the time-series and occurrences stores** are rebuilt
  from what they read.
- **Mutes**: dropped (above).
- `//datalib/backend/dag:sample_upgrade_test` covers the raw rungs.

## Order of work

1. **Steps and groups get node uuids**, and `datalib:node/` opens them.
   Useful alone: a chip or a *Home* link can name a step by uuid.
2. **The `Problem` kind and its id recipe**; nothing writes one yet.
   Built as `datalib_etl_render::problem` (the row and its
   `Severity`) and `datalib_id::problem_node_id`. The count under a
   node waits for steps 3 and 4. A node emitted on its own
   (`DataNodeRow`) carries no stamps, so steps 6 and 7, which file
   problems under a container or a step, give it those.
3. **The config's entries are rows of the index**
   (§"The config's entries are rows"): the `config_entries` key and its
   variable in the runner, the rows, the top rows filed under their
   source's data, and the config upgrade. Built as
   `grid_index::config_nodes` and `nodes::under_its_source`, with the
   `Datalib` provider; the Library reads a source's top as the level
   under its data node, and a top row's place is its source's data.
4. **A problem's own table, and a key over it** (§"A problem's own
   table"): `problem_nodes` in the render store and the grid index, and
   the keys over it. Built.
5. **Render writes its own problems as nodes**, and its kept documents
   move to their own table. Built: whatever writes a document or a
   problem to a render store files the problems of what it wrote
   (`IndexedMarkdownStore::file_problems`), so no renderer changed. The
   `problems` rows stay beside the nodes until step 8 stops reading them.
6. **Render writes a download's problems as nodes.** Built
   (`IndexedMarkdownStore::file_download_problems`): a record's problem
   goes under the nearest node its source names for it
   (`RenderProcessor::nodes_of_record`, one method in place of
   `item_of_entity` and `upstream_of_entity`), and a run's under its
   step. The raw stores keep their `problems` table until step 9. A
   library upgraded to this has its sources' download problems as nodes
   once the upgrade has rebuilt the index, with no sync: the index files
   them itself until it has read a render that did.
7. **The index files the problems no render does.** Built
   (`grid_index::problem_filing`): those of the other steps, the runner's,
   and a download's while the index has read no render of its source, so
   `linear`, `media` and `file_inventory` too. `step_problems` says which
   step and which kind of store each came from, which is what decides.
   A time-series or occurrences problem names its record's node
   (`item_uuid`).
8. **The app reads problems from the nodes**, in two changes:
   1. The Manage counts, "Needs you", the banner and the list. Built
      (`ui/src/cards/problems.ts`): each count is a search over
      `kind:Problem`, and opens that search. The `/problems` routes, the
      problems grid, `CountedBy` and `step_problems/src/counted.rs` are
      gone. A mute names the problem's node, and `muted:` is a key of the
      main search. A finding at `info` severity, which has no node, is no
      longer shown.
   2. Mutes become annotations (§"Mutes are annotations"). Built
      (`annotations/README.md` §"Muting a problem"). An agent's mute is
      now a suggestion that waits for a person. A library's old mutes
      file is left where it is, unread.
9. **Delete** what §"What goes" lists, in two changes:
   1. **A problem is kept once outside the raw stores.** Built. The
      render store's `problems` and `entity_items`, the index's own
      `problems`, `link`, and the search keys of the problems grid with
      `FreeText` are gone. No renderer writes `info`: each such finding is
      a warning, a line on the page it is about, or nothing.
      `step_problems` stays as what the index's filing reads, since the
      steps that write no nodes keep their rows where they were.
   2. **The raw stores.** Not built, and it departs from what this plan
      said. The plan moved a record's problem into `last_error` on its
      sidecar and the rest into a new table. But `last_error` is one text:
      a problem kept there loses its code, its field, its severity,
      upstream's ids and when it was first seen, a record could have only
      one, and a record with no sidecar (§"Bookkeeping lives in a sidecar table" of
      `etl/README.md`) none. So the `problems` table stays, as the one
      place a step that writes no nodes keeps its problems, and a rung
      on the shared ladder drops the columns nothing reads (`stage`,
      `outcome`, `render_version`) and the `info` rows, once each
      download that writes one has decided as the renderers did. With
      them go `Stage`, `Outcome`, `Severity::Info` and `Reason::Noted`
      from `step_protocol`. `stage` is part of `datalib_id::problem_id`,
      which must keep giving the ids it gives today: a mute names one.

## Open questions

1. **How many problem nodes one run may make.** A broken credential can
   fail every record. Today's rule (N failures in a row give up, as one
   run-level row) stays; whether that is enough once each problem is a
   node in the grid has not been measured.
