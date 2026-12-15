# `datalib_nodes` — one table of every node

Every displayable thing in the mirror is a **node**: a conversation, a
message, a reaction, a content block, a PR, a page, a channel, a folder.
A message and a reaction are nodes as much as a channel is: "node" is
not a word for the things above the messages. The nodes make one tree,
the Library (§"`parent_uuid`, `sort_key`, `document_uuid`, `place_uuid`:
where a row sits"), and each is one row of one table,
**`datalib_nodes`**. Every source's render writes a denormalized
projection of its records into it, and the
`unified_grid_and_search_index` applet reads it with one query and no
per-provider branches. The Library's tree, a search's list and its
table, the places map and a person's card are all ways to look at these
rows; say "node", or "`datalib_nodes` row" where the table is the point,
and "grid" only for the table a search draws.

The same file, the grid index, also holds `problems`, the index step's
own rows about a render store it could not read, and `step_problems`,
a copy of every step's problems that the step makes at the end of each
run (`etl/README.md` §"Problems stay in the step that found them"). The
applet serves `step_problems` at `/problems`, filtered, sorted, grouped
(`/problems/groups`) and paged the way `/search` is, through the keys
declared on `ProblemRow`. The two tables have one shape because
`step_problems` is made from `problems`' own DDL with a `group_id`
column first, naming the group each row was copied from
(`grid_index/step_problems.rs`), so a column added to `problems` reaches
both.

## Why a union table

1. **One definition of each column.** A new column moves one struct;
   the DDL, the column list and the search keys are derived from it.
2. **One query path.** Adding a provider adds rows, not a query.
3. **Few joins at query time.** A row carries what every source has
   (kind, author, time, text); what differs by source, where the row
   sits, is the tree above it, read for a page of rows at a time.

It is not a materialized view: the mapping is not pure SQL (timestamps
are bumped to order blocks, JSON is parsed out of raw payloads), so the
rows are built in Rust with the rest of the render code.

## Source of truth

The hand-written `DatalibNode` struct in
`datalib/backend/schema/src/datalib_nodes.rs` defines the row shape; there
is no codegen step. Each field carries:

- `#[col(sql = "…")]` — the portable DDL type. Nullability is inferred
  from `Option<T>`.
- `#[derived(name = "…", sql = "…")]` — a column computed at index time
  (e.g. `created_at_utc`, from `created_at`). Present
  in the DDL but absent from the struct.
- a doc comment saying what the column *means*.

`#[derive(PortableTable)]` (in `datalib/backend/etl/macros`) produces
the `DDL`, `COLUMNS` and `TABLES` consts from the struct. In a checkout,
the `schema_inventory` golden
(`datalib/backend/schema_inventory/tests/snapshots/inventory__schema_inventory.snap`)
lists every store's tables and columns. On a data root, ask a store for
its `.schema`: the grid index, `db.sqlite`, is plain SQLite, and a
render store opens as [`doltlite.md`](doltlite.md) says. The TypeScript
side (`SearchRow` in `datalib/ui/src/api.ts`) is kept by hand.

## Producer side

A source's render crate (`datalib/backend/etl/providers/<p>_render/`)
builds its rows with `DatalibNode::builder()`, most of them through a
shared layer: `chat-common` for every chat-shaped source,
`contact-common`, `calendar-common`, `forge-render-common` (GitHub,
GitLab) and `timeseries_render`. It writes them into the source's own
render store,
`<root>/<source_id>/render_markdown/indexed_markdown.doltlite_db`.

The `unified_grid_and_search_index` step (`build_grid_index` in
`datalib/backend/etl/render/src/grid_index.rs`) copies the rows of
those stores into the grid index. It asks each store for the `dolt_diff` between the
commit the index last consumed (`source_cursors`) and the store's HEAD,
applies each changed document's rows. It reads and writes them a page of 500 documents at a time
(`LOAD_PAGE`), each table's rows in a few multi-row statements
(`grid_index::apply_page`), so a source read whole costs memory for one
page, not for the source. The cursor keeps that commit's tree too, so when the store's
history has been folded and the commit is gone, the diff starts from
the commit that holds the same tree. Each source is one transaction,
its cursor moving inside it, so a stopped or failed pass keeps every
source it finished.

**Each part of the file keeps its own cursor.** The file is in parts
(`grid_index::Part`), and a part whose tables change shape is emptied
alone, its tables dropped and made again. So each part records how far
it has read each render store in a table of its own, which is emptied
with it:

1. `source_cursors`, in the nodes' part: the commit and the tree the
   nodes are in line with, and when they were read.
2. `contact_cursors`, in the contacts' part: written in the same
   transaction as the nodes', with the same commit. It is missing only
   after the contacts' part alone was emptied, and that tells the next
   pass to fill the source's cards from its render store without
   reading its rows again (`contacts.md`).
3. `search_sources`, in the keyword part: the commit and the text
   version the keyword pass read the source's documents at
   (`datalib/backend/search_index`). The keyword pass writes a source in
   many short transactions, not one, so it deletes the source's row
   before it writes anything of that source and writes it again only
   once every document is in. A pass that stops halfway leaves no row,
   and the next pass compares each of the source's documents with what
   the index holds instead of skipping the source.

One table for all three would outlive the emptying of a part, and would
then say the part holds rows it no longer holds.

## Consumer side

The applet's search lists the matching uuids in order (`ordered_uuids`
in `unified_grid_and_search_index/src/dolt_repo.rs`, over the `WHERE`
that `build_where` in `db.rs` makes from the query's structured terms),
then reads the rows for one page (`rows_by_uuids`, `search_row_from`)
into `SearchRow`s, with `preview` as the Contents cell. The order is
newest first: `touched_at_utc` descending, a document row ahead of the
rows inside it at the same moment.

The keys the search bar takes are declared on `DatalibNode`'s own columns
(`#[col(…, search = "source", alias = "source_id")]`, and `search(order =
…, range = …, ranked)` on the struct; `datalib/backend/etl/macros/README.md`
§"Searched tables" in the repo). The derive turns them into a
`SearchTable` (`datalib_query::table`) that the `WHERE`, the order and
the grouping are all built from. The grid's own column ids
(`source_ref`, `snippet`) map onto `datalib_nodes` columns in
`unified_grid_and_search_index/src/grid_columns.rs`.

Every request reads inside one read transaction on a read-only
connection (`DoltRepo::pinned`), so it sees one state of the index.
Which index answers which key, and how SQLite is made to use it, is in
[`search.md`](search.md) §"The indexes".

Free text never reaches `datalib_nodes`' SQL: the applet works out what the
query's filters keep first, as `datalib_nodes` row ids read from the
indexes alone (`db::matching_sql`), ranks the words among those in the
search index, by their words and by their meaning, maps the hits to rows
by their document's id (`document_uuid`), and shows each hit's own
matched lines as its Contents cell. Before the first sync builds the
search index, a search still answers its filters, a pasted id or
address among them, finds no words, and says `search_index_missing`,
which the grid shows as a note rather than an error.

## Adding a column

From a checkout:

1. Add the field to the `DatalibNode` struct in
   `datalib/backend/schema/src/datalib_nodes.rs`, with a `#[col(sql = "…")]`
   portable type and a doc comment saying what it means, give it its
   reason in `COLUMN_REASONS` beside it (§"Why each column is on the
   row"), and add a setter on `DatalibNodeBuilder`
   (`schema/src/datalib_nodes_builder.rs`).
2. Fill it where rows are built: the shared layers named under
   "Producer side", and the render crates that build rows themselves
   (baby_connect, garmin, google_drive, lightroom, linkedin, markdown,
   notion, pdf, perseus, todoist; pdf writes the struct literally, and
   lightroom fills some of its rows from another).
3. Update `unified_grid_and_search_index/src/dolt_repo.rs` — both the
   `SEARCH_ROW_COLUMNS` list and `search_row_from`, which name columns
   by `DatalibNodeColumn` — and `SearchRow` in `unified_grid_and_search_index/src/search.rs`
   if the column should reach the API.
4. If it should be a grid column, add it to the `SearchRow` type in
   `datalib/ui/src/api.ts` and declare it in `columns()` in
   `datalib/backend/applets/src/unified_grid_and_search_index/columns.rs`, with its type
   from `datalib_columns`. The applet declares the columns and the grid
   draws them by type (`cards/typedColumns.ts`, over the renderers in
   `cards/cellRenderers.ts`); a width or a hover the type cannot know
   goes in `GridCard`'s `columnOverrides`. Map its id to the
   `datalib_nodes` column it sorts and filters by in `GridColumn::backing`
   (`unified_grid_and_search_index/src/grid_columns.rs`), and give that column `search`
   on its `#[col]` so Keep only, Exclude and dropping it on the search
   bar work; `every_filter_key_is_served_by_an_index` then fails until
   the key has an index or a place in its `SCANS` list.
5. If it is a string, say whether a person reads it as a name or a
   label: add it to `clean_row` (`etl/render/src/names.rs`), which
   strips its bidi controls as the document is stored, or add it to
   that file's `KEPT` list as an id, a path, a stamp or a body.
   `every_datalib_node_string_is_cleaned_or_kept` fails until it is one or
   the other.
6. Rebuild the fixture: `bazelisk build //tests/fixtures:ingested_tng`.

On an existing root, a render store and the grid index change shape
only when the step that writes them runs. Each start of the loop runs
each step's command with `--prepare` appended, and the step compares
its store's recorded shape with this build's; once every `--prepare`
has exited, the loop opens one request that re-runs each step whose
store is in another shape, downloading nothing
([the runner](../../datalib/backend/dag/README.md#upgrading-a-root)).
The render step sees its own DDL hash moved (`_store_schema`, one of
its params) and re-renders every document into the new shape, and the
grid index rebuilds itself from the stores.

## Adding a provider

From a checkout:

1. Add the provider's crates under `datalib/backend/etl/providers/`
   (`<p>`, `<p>_render`, `<p>_config`; `AGENTS.md` §"Ingest and render
   are separate crates" in the repo), a `Provider` variant
   (`schema/src/providers.rs`) and an `IdNamespace` variant
   (`datalib/backend/id/src/lib.rs`). The render crate emits `DatalibNode`s
   with the right `provider` / `kind` / `source_label` — through a
   shared layer where one fits — and hands each finished document to
   `ctx.emit_doc`.
2. Wire it into `datalib-step`: add it to the deps of
   `datalib/backend/datalib_step` and to the dispatch table in
   `datalib/backend/datalib_step/src/dispatch.rs`, then declare its
   ingest/render step pair in the config. `unified_grid_and_search_index`
   reads the stores its `inputs` name, which is normally the pattern
   `*/render_markdown`, so a new source's render is read with no edit
   there ([`config_model.md`](config_model.md) §"The fan-ins read exactly
   their `inputs`").
3. Give it an icon and a catalog entry (`datalib/ui/src/assets/README.md`)
   — the query path itself does not change.

## Why each column is on the row

A fact about a row lives on the row only when a statement needs it
there; otherwise it is a search term the render supplies
(`supplied_terms`), a typed table keyed by the row's uuid
(`source_photos`), or text in the row's document. `COLUMN_REASONS` in
`schema/src/datalib_nodes.rs` gives every column one reason from a closed
set, `ColumnReason`:

1. **Identity**: names the row, or is part of the recipe its `uuid` is
   minted from (§"`uuid` and the backpointer").
2. **Order**: a statement sorts by it.
3. **Range**: a search key reads a range of it off an index.
4. **Tree**: where the row sits, which a statement walks.
5. **Node**: what the row is as a node, which a statement finds it by.
6. **Drawn**: the grid draws or filters on it for any kind of row that
   has one.
7. **Diff**: tells whether the row changed.
8. **Terms**: the search terms the row supplies, kept so the index can
   tell whether they changed.

`every_column_gives_its_reason` fails when the list and the table
differ. It cannot show that a statement really sorts or walks by the
column; the reviewer checks that. A value that is only ever matched,
never shown or sorted, is a search term, not a column: a Notion
comment's page is a `Container` term its render supplies, and
`under:` finds the page's rows as the rows under the page's node.

## What only one kind of row has

A value that only one kind of row has, and has one of, goes in a table of
that kind keyed by the row's `uuid`, not in a column every other row
leaves null. A problem, something a step could not fully do, is a row
like any other (its kind is `Problem`, its `name` says what happened, and
its parent is what it is about); its severity, its code and the step
that found it are its row of `problem_nodes`
(`schema/src/problem_nodes.rs`), in the render store and the grid index
alike.

Such a column is a key, a sort, a grouping and a cell like one of the
row's own: `kind_columns.rs` in `unified_grid_and_search_index` lists
them (`severity:`, `code:`, `step:`), and the repo reads their values
beside the page's rows (`SearchRow::severity`). A row with no row in the
table has no value there. To add one, add the column and its index to
the kind's table, a `KindColumn`, a `GridColumn` and a column of the
grid (`applets/…/columns.rs`).

## Column conventions

The rules every provider follows. What a given provider puts in a given
column is in the code that builds its rows (see "Producer side"), and
the TNG fixture's goldens show the result per provider.

### `uuid` and the backpointer

Minted by `datalib_id` for every provider: the record's `created_at` in
the leading bits where it has one of its own, then a hash of
`(provider, source_id, upstream_account, upstream_entity_kind,
upstream_id)`, so re-rendering a record gives it the same uuid. A
document's own row carries no stamp. The recipe, which rows carry a
stamp, and the account each provider names are in
`docs/dev/entity_ids.md` in the repo.

### `kind` and `source_label`

`kind` is the display label for the Kind column ("LLM Thinking",
"GitHub PR", "Notion Comment Thread"), which `kind:` matches; it is not
`upstream_entity_kind`, which the id depends on. It is set from a
`datalib_schema::kinds::Kind` constant, defined once by the crate that
writes it: a source's own in its render crate's `kinds.rs`, a kind
several sources write in the crate they share (AGENTS.md §"Name a closed
set of strings"). The node of the same thing takes the same constant. A label is changed in its
one place. `kind:` compares exactly, so that `nodes_by_kind`
answers it, and a label put in other capitals keeps its old spelling on
`kinds::RESPELLED`, so a `kind:` a person typed or saved under it finds
the new one; a label renamed outright gets no such entry. Every kind is
in title case (`Address Book`, `Slack Workspace`), the product's own
capitals kept (`GitHub PR`).

`source_label` is the product a person opens the row's record in, by the
name they know it by: "Slack", "Claude", "Contacts". It is not the
source (`source_id`, the group a person configured, which may hold any
name) and not the code that wrote the row (`provider`). The document
menu says "Open in {source_label}". A page's text for search, and every
chunk of it embedded for search by meaning, opens with `Source:` and the
`source_label` its front matter gives, else the provider's product name
(`search_index/src/text.rs`); a conversation's names no source. A
source that copies several products names each record's: Takeout's rows say
"YouTube" or "Google Chat", and Beeper's say `Beeper:<network>`
("Beeper:Signal"), so `source_label LIKE 'Beeper:%'` is everything
Beeper bridged.

### `is_document`

True on exactly one row per rendered document — the row
whose `uuid` is the document's `document_uuid` — and false on every
row inside it. Every row a document carries has a `document_uuid`, so
this is not "has a document"; it is "opening this row opens a whole
document rather than a place in one". A node in no document, below, has
none and is not a document. Each renderer says so through
`DatalibNodeBuilder::is_document`, and a document with any number of them
other than one fails the render (`document_row` in
`etl/render/src/grid_index.rs`), so the flag is declared, never
inferred. A Browse of a source opens on these rows (`is:document`).
Several sources have more than one document kind: Claude's `Chat` and
`Project`, Notion's `Notion Page` and `Notion Comment Thread`, LinkedIn's `Contact`, `LinkedIn Chat`, `LinkedIn
Post` and `LinkedIn Skills`.

### `created_at`, `modified_at` and `touched_at`

All three are the record's own stamps, kept exactly as the source wrote
them: with the offset of the clock they were written on
(`2369-04-15T10:05:00+02:00`), or with `Z` where the source names no
clock (AGENTS.md §"Timestamp convention"). Each has one twin, derived at
index time:

| column | holds | read for |
|---|---|---|
| `created_at` | the stamp as the source wrote it | showing the time |
| `created_at_utc` | the same instant in UTC, at one width (`2369-04-15T08:05:00.000000Z`) | sorting and comparing |

`modified_at` and `touched_at` are the same pair. Text order of a `_utc`
column is time order across every source, so sorting, `before:` and
`after:` read it. Showing a time reads the stamp itself: the viewer's "as
written" clock (`ui/src/config/timeView.ts`) shows it on the clock it was
written on, and a `Z` stamp on the reader's own clock. The `Z` that ends
every `_utc` value says only that the column is in UTC.

No offset is kept apart from the stamp. Split out, a `Z` stamp's offset
would read `+00:00`, a clock that really was UTC, and lose that the clock
is unknown.

`touched_at_utc` is what the grid sorts on, newest first, and what
`before:`/`after:` filter on; Touched is the one date column the grid
shows by default (a calendar's Browse shows Created instead).

- **A document row:** `created_at` is the earliest moment in the
  document and `modified_at` the latest. Through `chat-common` that is
  the min and max over the items' stamps, reactions counting towards
  the max.
- **A row inside a document:** `created_at` is its own stamp (for a
  chat item with none, bumped a microsecond off its parent), and
  `modified_at` is the edit stamp where the source keeps one —
  **null** otherwise, never a copy of `created_at`: null means "not
  known to have changed since it was created".
- **`touched_at`** is when the record was last active: when it last
  changed at its source, or for an event, when it happens. The builder
  sets it to `modified_at`, else `created_at`, so a provider sets it
  only when the answer is neither. Calendar is the one that does: an
  event's `touched_at` is its start, though it was last edited before
  then, so `after:` last Monday finds last week's meetings. A meeting to
  come is ahead of now, and the grid opens at now rather than on it.
- A record with no stamp of its own (a vCard has no creation event)
  leaves `created_at` null.

A document's times are its document row's; nothing else keeps a copy.

### Where a row sits is no column

A row carries no account, project, organization or channel of its own.
Each is a node above the row (`parent_uuid`, below): a Slack workspace
and its channel, a Claude organization and its project, an email
account and its labels, a Google Takeout product, a Facebook inbox. A
node's kind says which search key finds it (`Kind::found_by`, written
as the node's `search_key`): `channel:`, `project:`, `org:`, `account:` and `calendar:` each keep the rows under a node of that
name and key (`unified_grid_and_search_index/src/under_node.rs`). The
grid's In column reads the nodes above each row's document up
`parent_uuid` when it reads the row, and stores nothing.

### `email`, `phone`, and the Contact cell

**Null on every row but a contact's own**: an address-book card, a
LinkedIn connection, a Facebook friend, a Slack or Discord user, a
source's own account, all written by `contact-common`. `email` and
`phone` are the card's first address and number as the source wrote
them, a number with or without its country
code. A card is its own document, so `name` is the contact's name, and
the address book or list it is filed in is the node above it. `author`
stays null: nobody wrote a contact.

No column says a row is a card: `contact_records` holds one record per
card, keyed by its document (`contact_records.document_uuid`). The
applet reads it when it answers for rows, and sets the wire's `contact`
to the row's name where the row's document has a record. The grid's
Contact column, and the Name cell on such a row, is the contact's chip,
drawn from that name, `email` and `phone`, else from the contact's
handles in `contact_record_handles`, else by its own page
([`chips.md`](chips.md) §"In a grid"). The column sorts by `name`.

### `name`: what a named thing is called

`name` is the row's own name where the row is a named thing: a
document's title on its document row, a channel's or a folder's name on
its node row. A row inside a document (a message, a page of a PDF)
leaves it null; its document's name is its document row's, which the
grid reads beside the row as the last of its In cell. The Name column
(`name_ref`) is the row's own name: on a contact's row, the card's chip;
on a conversation's row, where it is named after its people, a chip for
each; on any other named row, its chip; nothing on a row inside a
document. No column is a search key: `subject:` finds the document node
of that name, and `under:` a node by its uuid, each with every
row under it. Keep only on a Name cell writes `under:` with
the row's own `uuid`; on an In cell, with the nearest node above, which
for a row inside a document is that document. `id:` is the row's
`upstream_id`.

### `parent_uuid`, `sort_key`, `document_uuid`, `place_uuid`: where a row sits

**Every row is a node of one tree.** A row names the node it sits under
in `parent_uuid`, and any row can have rows under it: a workspace holds
channels, a channel threads, a thread messages, a message its reactions.
A reaction to a message the mirror does not hold (Beeper keeps a
reaction as its own event) sits under the document, as a message does.
Two things may be true of a node, and neither depends on the other:

- **It is a document** (`is_document`): opening it shows what it holds as
  one thing. A thread, a chat, a page, a PDF, a photo.
- **It is a place** (`is_place`): a person browses to it. A channel, a
  mailbox, a calendar, a folder.

A Notion page and a Todoist project are both; a message is neither.
`document_uuid` names the document a row is read in:

| the row | its `document_uuid` |
|---|---|
| a document's own row | its own `uuid` |
| a row inside a document (a message, a comment, a Todoist section) | that document's `uuid` |
| a node in no document (a channel, a folder, a label, an account) | NULL |

A render hands each node over in one of two ways, and a node goes one
way only:

1. **As a row of a document** (`RenderedDocument::rows`).
   `DatalibNodeBuilder::node` builds a row from a node, so where a row
   sits and what finds it are written once. A document is a node too:
   exactly one of its rows says `is_document`, and that row's uuid is
   the document's, or the render store refuses the document.
2. **On its own** (`RenderCtx::emit_containers`, `emit_node`), for a node
   in no document.

Either way the render store keeps one `node_renders` row for the node,
a document or not: which render unit made it and under which version,
and for a document the hash of its text and its front matter. What the
grid shows of it — its source, provider, label, `diff_status` — is on
its own row and nowhere else. Only the render store keeps
`node_renders`; the index keeps a node as its rows alone. A render unit
removes a node by not emitting it again, as a thread deleted upstream
goes.

A document carries no copy of what is above it: its own row points at
its parent, which is emitted on its own or is a document of its own (a
Notion page, a Todoist project, a Claude project, a contact group's
card, a sub-agent's session). A node known only from the documents under
it (a ChatGPT project, a Claude project the store holds no row of) is
listed through an expression index on the raw table, which reads no
payload.

A node is keyed by its uuid alone, so both a render store and the index
refuse a uuid that is a document's row and also a node emitted on its
own, naming it (`grid_index/page.rs`); in the index, which holds every
source, that is two sources whose uuid recipe left the source out, and
it fails the index build. Writing a document replaces the emitted node
of its uuid, and emitting a node replaces the document of its uuid, so
a node that turns from one into the other is never held twice.

A Notion page this source does not mirror, above one it does, is still
a document: its text says its content is not here.

**Above a source, the index adds the config.** A renderer knows nothing
above its source, so a row at a source's top has no parent, and one
with no place above it no `place_uuid`, in its render store; the grid
index fills both with the source's data node
(`datalib_uri::library::source_data_uuid`) as it copies the row. The
index step, whose entry says `config_entries = true`, also writes a row
for each area of the Library that holds the config, each group, each
step and each source's data, with the `Datalib` provider and the
`source_label` "Datalib", since that is where each of them opens
(`etl/render/src/grid_index/config_nodes.rs`). A group's rows carry its
id as `source_id`, so `source:<id>` finds them beside the source's own. A run handed no config
(`DATALIB_DAG_CONFIG_ENTRIES` unset) leaves those rows as they are.

| row | kind | under |
|---|---|---|
| *Data*, *Manage* | `Area` | nothing |
| *Sources*, *Comparisons*, *Indexes* | `Area` | *Manage* |
| a group that is a source | `Source` | *Manage › Sources* |
| a comparison | `Comparison` | *Manage › Comparisons* |
| an index | `Index` | *Manage › Indexes* |
| a step | `Step` | its group |
| a source's data | `Source Data` | *Data*; a comparison's, its group |

So `under:` from any of them keeps everything below it. The Library
still draws these levels from the config, and Manage reads the config
itself; a node's path in the Library walks up its rows only as far as
its source's data (`places::ANCESTORS_SQL`).

What a source emits is its own to say, and the choice follows what a
person sees upstream. Email lists every account and mailbox, an empty
one too, as a mail client does, and Lightroom every folder, keyword,
person and collection its catalog lists, a smart collection among them
holding nothing, since its catalog keeps its rules and not its members. PDF,
Google Drive and Notion list only the folders, databases and pages their
documents are in, at any depth: a PDF source mirrors the PDFs under a
root, not every directory beside them, Drive keeps a folder deleted
upstream, and Notion's `tree` names pages all over a workspace.

`sort_key` is how a row sorts among its parent's children: its `created_at` in UTC
unless the source orders children without times, as a page orders its
blocks, never a position counted by us, so a row that arrives late
moves none of its siblings. A row with neither has `""`, which sorts
first; the column is never null, because a page of places is read
past a `(sort_key, uuid)` pair and a null in that comparison would put
the place on no page. The Library tree's route lists the places in a place in that
order ([the route](../user/applets.md#places)), off `nodes_that_are_places`,
a partial index over the rows with `is_place = 1`, which only the grid
index has (`data_nodes::TREE_INDEXES`). The keys that keep the rows
under a node (`channel:`, `subject:`, `under:`) take any node: a
channel, a thread, a Google Doc's comment, and a source's data, the
node the Library names a source by. They read
`node_descendants` (`data_nodes::DESCENDANTS_DDL`), which the grid index
alone has: each node beside every row not inside a document (a
document's own row, or a node in no document) under it at any depth,
and itself. A row is under its parent and every node above that,
every node it is filed under (`node_filings`, below) and every node
above those. A source's top rows have its data as their parent (above),
so every row of a source is under its data. So a folder of albums is above
the albums' photos, and a thread under its account and filed under
three labels is under all four. A row answers when it is in that range or its document is; from
a row inside a document, named or filed under the node, the key goes
down every child off `nodes_by_parent`
(`unified_grid_and_search_index/src/under_node.rs`,
`data_nodes::UNDER_INDEXES`). The index's writer keeps the table as it
writes rows: each row a write touched is walked up again, and the rows
under one whose ancestors came out different are walked up again too
(`etl/render/src/grid_index/descendants.rs`). The table is a part of the
file of its own, so a build that changes it, or drops it, refills that
table alone, from the rows the index holds.

Beside it in that part, `node_counts` (`data_nodes::COUNTS_DDL`) holds
for each node how many rows are below it, which the Library's tree
draws at the right of each row. A node's `own` is its own row and, for
a document, every row inside it; its `items` is the `own` of every node
`node_descendants` puts below it, itself included. The writer keeps it
in the same pass: a node that moves takes its `own` from the nodes it
was below and gives it to the ones it is below now, and a document
whose rows change gives the difference to every node above it. A row
inside a document that a filing puts somewhere other than its document,
which no source writes, is counted only where its document is.
`dolt_backend_integration`'s plan test names the index each part
reads.

`place_uuid` is the nearest place above the row, so grouping by place is
one column, as grouping by document is. A place lives in a place, and in
one only. Besides its parent, a document may be filed under other
nodes, an email thread under each of its labels: those are
`node_filings` rows, and a place has none.

A document's items have two orders, and they need not agree:

- **`(sort_key, uuid)` is the time order.** Siblings may share a sort
  key, as the blocks of one Claude reply or two reactions in the same
  second do. `uuid` breaks the tie, as every page of children read past
  that pair does. A shared sort key is not a fault, and nothing renumbers
  siblings to make one unique.
- **`message_index` is the page order**: where the item sits on its
  rendered page, from 0, unique within the document. It follows time
  except where the page does not: a Google Doc's comment sits after the
  text it is on, and a GitHub pull request's page shows its reviews
  before its comments, as a GitLab merge request's shows its discussion
  notes before its inline notes. It is null on the document's own row and on
  an item the page shows inside another, as a reaction is shown under
  its message.

The search's `at:<node>` (`unified_grid_and_search_index/src/at_node.rs`)
reads these: the rows whose `place_uuid` the node is, those in what is
filed under it, and its own document when it is one, off
`nodes_by_place` and `nodes_in_document` alone.

A node in no document (a Slack channel or workspace, an email label or
account, a folder, a project, a calendar, an address book) has its
`kind`, its `name`, its place in the tree and its upstream id, and no
author, time or text (`etl/render/src/grid_index/nodes.rs`). It takes
the `provider` and `source_label` its `node_renders` row gives. Both
stores list such rows as one range of `nodes_by_document`, where
`document_uuid` is NULL, and the `unified_grid_and_search_index` step
copies them into the index. Its uuid opens a row like any other.

### `preview`, `body_hash_blake3`

A producer hands the builder the row's whole text (`.body(…)`), and the
builder keeps two things from it: `preview`, the first 240 characters
of it as plain text on one line (`PREVIEW_CHARS`), which is the grid's
Contents cell; and
`body_hash_blake3`, blake3 of the whole body, so a change past the
preview still changes the row. (A document's own text, its sections end
to end, has a hash of its own: its `node_renders.text_hash_blake3`.) The body itself is not stored — the rendered
markdown holds it, and the search index of that markdown is how free
text finds it.

The body is markdown, and `datalib_schema::plain_text` turns it into
what a person reads: tags, images, link targets, heading and quote
marks, emphasis and code fences go, and a `<details>` block reads as
its summary unless it is all the body there is. Text inside a code
fence or a code span is kept as written, backslashes and `*` included,
since that is what the page shows. A search hit's snippet
goes through the same pass. So what a producer puts in the body is
what the row *says*, in the order that matters: a calendar event's
description comes before its guest list, a chat's document row leaves
out its asides, and an email's mailbox labels are not in it at all.
Changing what a producer puts there changes every row it wrote, so it
takes a `RENDER_VERSION` bump to reach a store already rendered.

### `source_id`

`source_id` is the id of the source a row is filed under: its group's
id, the directory under the data root, never the display name the
config may also give it. A renderer does not set it. The one writer
every document passes through (`grid_index::apply_page`, which
`apply_one` calls with a page of one) files each row
under the group whose render store holds its document. A document that names no source
(`RenderedDocument::source_id` empty) is refused, and its render fails
rather than filing rows under nothing. The `source:` filter compares it.

A row names its document by `document_uuid`: a document's own row names
itself, and a node in no document names none. The document's markdown is
kept in its source's render store under that id, and nowhere else; the
store refuses a document holding a row of another document (`misfiled`
in `grid_index.rs`). A search hit names its document by that id and
finds the document's rows through `nodes_by_document`.

`nodes_by_document` is a prefix of `nodes_in_document`, and both
are kept on purpose. `nodes_in_document` is one of the search's read
indexes, which a build into an empty index, or one that rewrites a large
share of it, drops first and makes again at its end
(`grid_index::drop_search_indexes`). `nodes_by_document` stays
throughout (`grid_index::DOCUMENT_LOOKUP_INDEXES`), since replacing a
document deletes its old rows by it, and without it each document
written during such a build would scan the table.

### `size_bytes`, `item_count`

Two nullable measurements. What each one measures is decided per
`kind`, and this table is the list:

| provider.kind | `size_bytes` | `item_count` |
|---|---|---|
| pdf.PDF Document | — | 1 |
| markdown.Note | — | 1 |
| markdown.Heading | — | — |
| any chat-common conversation row | the sum of its items' `size_bytes` | its messages: what a person or an assistant said |
| any chat-common message row | the body's UTF-8 length | 1; — for a tool call, a tool result or a system note |
| any chat-common reaction row | — | how many reacted, on a row that counts reactors without naming them ("3 people"); — on one person's |
| a sensor or Garmin page | — | its readings: rows of the raw store, or for Garmin every day of a metric with data, every weigh-in and every activity |
| garmin.Garmin Metrics, garmin.Garmin Daily Log | — | the days with a value on the page |
| garmin.Garmin Records | — | its entries |
| garmin.Garmin Activity | — | 1 |
| a GitHub PR, a GitLab MR, a Notion comment thread | — | itself and its comments; each comment row 1 |
| todoist.Todoist Project | — | its tasks, open and completed, and its comments; each task or comment row 1 |
| baby_connect.Child (a child's month) | — | its entries; each entry row 1 |
| a calendar event, a contact, a Notion page, a Perseus book or chapter | — | 1 |
| lightroom.Photo, lightroom.Video | — | 1 |

On a chat-common row, `size_bytes` is the message body and nothing else: not the
attachments, whose sizes only some providers know, and not the raw
payload. So a conversation's `size_bytes` is exactly the sum of its item
rows', and its `item_count` is how many of them were said: a tool call,
its result, a system note and a reaction are not messages, so their
rows carry no count of messages.

**Every document row carries an `item_count`**; the render store
refuses one that does not. It is what the Manage screen's Items column
sums, read from each document row, so a new renderer has to decide what its documents count.

Bytes on disk and a byte length of content are different measurements,
and one kind never mixes them: a producer that can only compute a
logical size for something that *has* an on-disk size leaves the column
NULL. `item_count` has no unit; what it counts is `kind`'s to say.
Adding a kind here means adding a row to this table.

### `diff_status`, `diff_changed_columns`

**NULL on every row a real source renders.** Set only by a diff group,
whose rows are two renders of the same source subtracted: `diff_status` is `added`, `removed`, `modified`
or `unchanged` (`datalib_schema::diff_status::DiffStatus`), and for a
modified row `diff_changed_columns` names the columns that differ,
sorted and `|`-joined. A non-NULL `diff_status` is the one thing that
says a row came from a diff tree; nothing else about the row changes —
`provider` is still the source's, so its icon and CSS apply. A
`removed` row is the earlier render's row as it was. The nodes above a
change carry it too: the row of each says
how what lies under it differs, `added` or `removed` when every document
under it was, `modified` otherwise. The search key
`change:` reads `diff_status`, off `nodes_by_diff_status`, which covers
only the rows that fill the column (`filled_index`), so a library with no
diff group pays nothing for it. Its negation keeps NULL, so
`-change:unchanged` over every source keeps every real source's row,
and a diff group's Browse opens on `source:<group> -change:unchanged`
(`ui/src/config/browsePresets.ts`). How the rows are made:
[parse and render § "Rendering the delta itself"](data_architecture_parse_and_render.md#rendering-the-delta-itself).

### `image`

`image` names the picture a row shows, as a `datalib:` name
(`datalib:photo/<uuid>`), never an address: the UI asks which applet
serves the name's kind and draws the thumbnail from it, so moving the
bytes moves no row. The search grid's Picture column (column type
`image`) is hidden until a row in the results has one. It is null on
every row but a Lightroom photo's.

### `h3`

The finest [H3](https://h3geo.org) cell holding where the thing was, as
an integer, which the builder sets from the latitude and longitude a
render hands `.geo(…)`; the row keeps no other copy of them, and a
photo's own coordinates are in its `NormalizedPhoto` (`source_photos`). `place:<cell>`,
`near:<cell>` and `bbox:west,south,east,north` are ranges of this one indexed column, at any resolution
(`datalib-step help search`). The places map counts rows per coarser cell
by changing the stored cell's bits in SQL (`datalib/backend/h3/README.md`),
so nothing is stored per resolution.

**A photo is drawn by the `photos` applet.** The applet draws the photo
from the `NormalizedPhoto` its document carries in `source_photos`
(`datalib_photo_schema`), which the index copies whole. `/doc/<uuid>` answers such a document with its
`image` and no page, and the document card draws the applet's view of
the photo as its body, under the same title bar as any document. What
search reads of it is its one section, a summary listing its title,
caption, file, time taken, keywords, people, albums, place and rating
(`lightroom_render/src/photo.rs::summary`): the keyword index and the
embeddings take it as any document's text, so a caption's words are
found by free text and no term holds them.

**An image a row carries is a `row_images` row.** A message's attached
picture, an email's image part or a note's embedded one is no row of
its own: its document lists it in `row_images`, by the row that carries
it, the BLAKE3 of its bytes and the step whose blob store keeps them
(`datalib_schema::row_images`, filled from `RenderedDocument::images`).
For an email's part, `message_edge` and `message_ref` name the key the
store keeps the `.eml` under; the BLAKE3 is the part's decoded bytes'.
chat-common fills it for each attachment whose bytes the blob store
holds, and for each part the email render says an email carries, and
the Markdown render for each image a note's links name. The index copies it
whole; a source's `embed_images` reads it.

### `supplied_terms`

What a row answers to in search that its other columns and its
[`people`](#people) do not say: which labels it is filed under, who
took part in a conversation (on the document's own row), who a
contact's card is about. A JSON array of `[kind, value]` pairs,
sorted and each once, so an unchanged row writes the same bytes; NULL
when there are none. A renderer sets it with
`DatalibNode::set_supplied_terms` and reads it back with
`DatalibNode::supplied_terms`.

**Nothing searches this column.** SQLite cannot index the elements of
a JSON array. The transaction that writes a row to the grid index
expands it into the index's search terms, one indexed row per term,
together with the terms the row's other columns give
(`search_terms_of`); a row written again unchanged is not touched. A
row inside a document has no term its document's own row holds for it:
the document's id and title are on that row once, and the rows inside
answer to them through it (`FROM_THE_DOCUMENT`). An id that is a uuid
is a term in one spelling, lowercase with dashes, however its source
wrote it.

The terms live on the row so that they go wherever the row goes: a row
that moves to another document takes its terms with it, in one write.

### `people`

Who the row names besides its author, with the name it showed beside
each: who an email went to (`to`, `cc`, `bcc`), who a message mentions
(`mentioned`), who reacted to it (`reacted`), and on a document's own
row who a conversation with no title of its own is named after
(`subject`: a DM's other party, an untitled group's members) and the
handles of the account that holds the document (`account`, no name).
Who took part in a conversation, named after or not, is its
`participant` terms, which its render rolls up from the messages; they
are terms, not people. A JSON array of `{role, handle, name}`
(`datalib_schema::row_people`), sorted and each once; NULL for nobody.
Either `handle` or `name` may be missing, not both: a mention carries
its handle alone, and a subject a source names without a handle carries
only the name shown. chat-common writes it with `DatalibNode::set_people`,
from the same list the page's recipients line (`sections.addressed`) is
drawn from, and the account from `NormalizedChat::account_handles`. A
render that is not a chat names no account on its rows. Where it knows
the account, it writes one card for it under the source's People,
marked as the account (`account_directory` in contact-common), and
search reads that card's handles as `me` too.

The row's person search terms come from it: `to`, `cc`, `bcc` and
`mention` by handle, `subject` by handle else by the name shown. A
reactor and the account give none: `from:` finds a reaction by its own
row, and `me` reads the account through `account_handles`. The
grid index also keeps it as `row_people(row_id, role, handle, name)`,
one line per person; the transaction that rewrites a row's terms
rewrites its lines too, so a message added to a long chat writes only
its own. The row's author is not a line: it is on the row's own
columns, which `nodes_by_author` (and, for a number,
`nodes_by_author_last_digits`) reads. The search's `names` table
(every name a handle was seen under), `account_handles`, who `/people`
says a handle is where no card holds it ([`contacts.md`](contacts.md))
and a conversation's Name chips read those lines and that index.

The index keeps `people` on `datalib_nodes` as well as in `row_people`:
the write that keeps the index current compares each row's columns to
decide whether the row changed, and the terms writer reads a changed
row's people back from it at the end of the pass, a part at a time.

What may be a term:

- **A mention only where the source marks it up**: Slack's `<@U02>`, a
  GitHub `@login`, each an exact id. Never an address found in running
  text: quoted replies repeat every earlier message, and signatures add
  noise.
- **Every recipient, with no cap.** Dropping some would leave the row
  naming fewer recipients than the message had. If the size of long
  reply-all threads ever matters, store each distinct recipient list
  once and point the emails at it.
- **Never a message's text, nor its preview.** Words in the body are the
  keyword index's.

