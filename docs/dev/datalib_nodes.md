# `datalib_nodes` — one table of every node

**A node is one thing in the mirror**: a message, a reaction, a comment,
a content block, a thread, a PR, a page, a channel, a folder, an account.
Nodes make one tree, the Library. Each names the node it sits under
(`parent_uuid`), and any node can have nodes under it: a workspace holds
channels, a channel threads, a thread messages, a message its reactions.

**A document is a node that opens as one thing** (`is_document`): a
thread, a chat, a page, a PDF, a photo. Most nodes are not documents:
they are read inside one, as a message is, or hold others and have no
page, as a channel does. **A place is a node a person browses to**
(`is_place`): a channel, a mailbox, a calendar, a folder. The two are
independent: a Notion page, a note and a Todoist project are both, and a
message is neither. A document's headings are places too, so a person
opens the tree from a folder down to a section; `doc-common`'s `outline`
makes both for every source whose documents have headings
(`doc-common/README.md` §"Headings as nodes").

Every node of every source is one row of one table, **`datalib_nodes`**,
told apart by `provider` and `kind`. Each source's render store holds its
own nodes, and the grid index,
`unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite`,
holds all of them. So adding a provider adds rows and no query.

The grid index also files the nodes of the problems no render store
does:
`etl/README.md` §"Problems stay in the step that found them".

## Source of truth

The `DatalibNode` struct in
`datalib/backend/schema/src/datalib_nodes.rs` defines the row; there is no
codegen step. Each field carries:

- `#[col(sql = "…")]`, the portable DDL type. Nullability comes from
  `Option<T>`.
- `#[derived(name = "…", sql = "…")]` for a column computed as the row is
  written (`created_at_utc`, from `created_at`): in the DDL, not in the
  struct.
- a doc comment saying what the column *means*.

`#[derive(PortableTable)]` (`datalib/backend/etl/macros`) makes the DDL,
the column list and the search keys from it. In a checkout, the
`schema_inventory` golden
(`datalib/backend/schema_inventory/tests/snapshots/inventory__schema_inventory.snap`)
lists every store's tables and columns. On a data root, ask a store for
its `.schema`: the grid index is plain SQLite, and a render store opens
as [`doltlite.md`](doltlite.md) says.

## Where the rows are written and read

A source's render crate (`datalib/backend/etl/providers/<p>_render/`)
builds its rows with `DatalibNode::builder()`, most of them through a
shared layer ([parse and render §3](data_architecture_parse_and_render.md#unified-where-possible-per-provider-where-not)),
and they are written to that source's render store. The
`unified_grid_and_search_index` step copies every render store's rows
into the grid index, reading only what each store changed since the
commit it last read, and search reads them there
([`search.md`](search.md)). The search keys are declared on the struct's
own columns (`#[col(…, search = "source")]`), so a key, its column and
the SQL that reads it cannot drift apart.

## Adding a column

From a checkout:

1. Add the field to `DatalibNode` with a `#[col(sql = "…")]` type and a
   doc comment saying what it means, give it its reason in
   `COLUMN_REASONS` (§"Why each column is on the row"), and add a setter on
   `DatalibNodeBuilder` (`schema/src/datalib_nodes_builder.rs`).
2. Fill it where rows are built: the shared layers, and the render crates
   that build rows themselves (`git grep -lE 'DatalibNode(::builder| \{)'
   datalib/backend/etl`).
3. If it is a string, say whether a person reads it as a name or a label:
   add it to `clean_row` (`etl/render/src/names.rs`), which strips its bidi
   controls, or to that file's `KEPT` list as an id, a path, a stamp or a
   body. `every_datalib_node_string_is_cleaned_or_kept` fails until it is
   one or the other.
4. If the search API should answer with it, add it to `SEARCH_ROW_COLUMNS`
   and `search_row_from` in
   `unified_grid_and_search_index/src/dolt_repo.rs`, to `SearchRow` in
   `search.rs` beside it, and to the `SearchRow` type in
   `datalib/ui/src/api.ts`, which is kept by hand.
5. If a search's table should have it as a column, declare it in `columns()` in
   `datalib/backend/applets/src/unified_grid_and_search_index/columns.rs`
   and map its id to the `datalib_nodes` column in `GridColumn::backing`
   (`unified_grid_and_search_index/src/grid_columns.rs`). Give the column
   `search` on its `#[col]`, so Keep only and Exclude work;
   `every_filter_key_is_served_by_an_index` then fails until the key has an
   index or a place in its `SCANS` list.
6. Rebuild the fixture: `bazelisk build //tests/fixtures:ingested_tng`.

On an existing root the new column needs no `RENDER_VERSION` bump: the
table's DDL is one of every render's params, so each source renders again
into the new shape and the grid index is rebuilt from the stores
([the runner](../../datalib/backend/dag/README.md#upgrading-a-root)).

## Adding a provider

From a checkout:

1. Add the crates under `datalib/backend/etl/providers/` (`<p>`,
   `<p>_render`, `<p>_config`; `AGENTS.md` §"Ingest and render are separate
   crates" in the repo), a `Provider` variant (`schema/src/providers.rs`)
   and an `IdNamespace` variant (`datalib/backend/id/src/lib.rs`). The
   render crate is a `Source`
   ([`etl/organize`](../../datalib/backend/etl/organize/README.md)), and
   emits its nodes through a shared layer where one fits. The whole recipe:
   [`data_architecture_ingestion_practices.md`](data_architecture_ingestion_practices.md)
   §"The recipe".
2. Add it to the deps of `datalib/backend/datalib_step` and to the table in
   `datalib/backend/datalib_step/src/dispatch.rs`. A source's steps then
   reach the grid index by its `*/render_markdown` input, with no edit
   there ([`config_model.md`](config_model.md) §"The fan-ins read exactly
   their `inputs`").
3. Give it an icon and a catalog entry (`datalib/ui/src/assets/README.md`).

## Why each column is on the row

A fact about a node is a column only when a statement needs it there.
Otherwise it is a search term the render supplies (`supplied_terms`), a
typed table keyed by the node's uuid (`source_photos`), or text in its
document. `COLUMN_REASONS` in `schema/src/datalib_nodes.rs` gives every
column one reason from a closed set (`ColumnReason`, whose doc comments say
what each means), and `every_column_gives_its_reason` fails when the list
and the table differ. It cannot show that a statement really sorts or walks
by the column; the reviewer checks that.

A value that is only ever matched, never shown or sorted, is a term: a
Notion comment's page is a `Container` term.

## What only one kind of row has

A value only one kind of node has, and has one of, goes in a table of that
kind keyed by the node's `uuid`, not in a column every other row leaves
null. A problem is a node (its kind is `Problem`, its `name` says what
happened, and its parent is what it is about); its severity, its code and
the step that found it are its row of `problem_nodes`
(`schema/src/problem_nodes.rs`), in the render store and the grid index
alike.

Such a column is searched, sorted and grouped like one of the row's own.
To add one, add the column and its index to the kind's table, and a
`KindColumn` (`kind_columns.rs` in `unified_grid_and_search_index`), then
the table column as in step 5 above.

A search of that kind alone, grouped by the source and such columns (the
Manage screen's counts of problems), reads the kind's table and none of
the nodes' rows, so the kind's table holds a row for every node of the
kind and for no other. Its `KindTable::counted_by` index holds the source
and every such column; add a new column to it too.

## Column conventions

The rules every provider follows. What one provider puts in a column is in
the code that builds its rows, and the TNG fixture's goldens show the
result.

### `uuid` and the backpointer

Minted by `datalib_id` for every provider, so rendering a record again
gives it the same uuid: a hash of `(provider, source_id, upstream_account,
upstream_entity_kind, upstream_id)`, with the record's `created_at` in the
leading bits where it has one of its own. Those columns are on the row, so
a uuid can be taken back to the upstream record. The recipe is
[`entity_ids.md`](entity_ids.md).

`source_url` is the link to the record in the service's own site, null
where it has no stable one.

### `kind` and `source_label`

`kind` is the label a person reads ("LLM Thinking", "GitHub PR", "Notion
Comment Thread"), and what `kind:` matches, in any case. It is not
`upstream_entity_kind`, which the id depends on. It is set from a
`datalib_schema::kinds::Kind` constant, defined once by the crate that
writes it (AGENTS.md §"Name a closed set of strings"). Every kind is in
title case (`Address Book`), the product's own capitals kept (`GitHub PR`).
A kind put in other capitals is still found by a saved `kind:`, which
folds case; one renamed outright is not.

One kind is shared across sources, for a piece of a document that is
no upstream record: `Part`, for a group such as a day, a list of
comments or a heading over the records under it
(`datalib_etl_render::parts`). A document's title and what comes before
its first part are the document's own body. So every piece of a
document's page is the body of one of its nodes.

`search_key` is the search key that finds nodes of this kind by name
(`channel`, `project`, `org`, `account`, `calendar`), which its `Kind` says
(`Kind::found_by`). Null for most.

`provider` is which source type's code wrote the row. `source_label` is the
product a person opens the record in, by the name they know it by: "Slack",
"Claude", "Contacts". Neither is the source (`source_id`, the group a
person configured, which may have any name). A source that copies several
products names each record's: Takeout's rows say "YouTube" or "Google
Chat", and Beeper's say `Beeper:<network>` ("Beeper:Signal"), so
`source_label LIKE 'Beeper:%'` is everything Beeper bridged.

### `is_document`

True on exactly one row per document, the row whose `uuid` is the
document's `document_uuid`, and false on every other. "Has a
`document_uuid`" is not the same: a row inside a document has one too. Each
renderer says so through `DatalibNodeBuilder::is_document`, and a node that
says it wrongly fails the unit that built it. `is:document`
keeps these rows.

A source may have more than one kind of document: Claude's `Chat` and
`Project`, Notion's `Notion Page` and `Notion Comment Thread`.

### `created_at`, `modified_at` and `touched_at`

All three are the record's own stamps, kept exactly as the source wrote
them: with the offset of the clock they were written on
(`2369-04-15T10:05:00+02:00`), or with `Z` where the source names no clock
(AGENTS.md §"Timestamp convention"). Each has a derived twin:

| column | holds | read for |
|---|---|---|
| `created_at` | the stamp as the source wrote it | showing the time |
| `created_at_utc` | the same instant in UTC, at one width (`2369-04-15T08:05:00.000000Z`) | sorting and comparing |

Text order of a `_utc` column is time order across every source. The `Z`
that ends every `_utc` value says only that the column is in UTC. No offset
is kept apart from the stamp: split out, a `Z` stamp's would read `+00:00`,
a clock that really was UTC, and lose that the clock is unknown.

- **On a document's row** `created_at` is the earliest moment in the
  document and `modified_at` the latest: one query over the document's
  nodes (`Reader::adds_up`), a reaction counting towards the latest.
- **On a row inside a document** `created_at` is its own stamp (for a chat
  item with none, bumped a microsecond off its parent), and `modified_at` is
  the edit stamp where the source keeps one, else **null**, never a copy of
  `created_at`: null means "not known to have changed since it was created".
- **`touched_at`** is when the record was last active, and what a search's
  newest-first order, `before:` and `after:` read. The builder sets it to
  `modified_at`, else `created_at`; a provider sets it only when the answer
  is neither. A calendar event leaves `modified_at` null, so its
  `touched_at` is its start, however late it was edited: `after:` last
  Monday finds last week's meetings, and a meeting to come is ahead of now.
  A photo's is when it was taken.
- A record with no stamp of its own (a vCard has no creation event) leaves
  `created_at` null.

### `author` and `author_handle`

The name of whoever wrote the row, as the source showed it (the model's
slug on an assistant's reply), and their identifier (`email:…`, `tel:…`,
`slack:T/U`; [`contacts.md`](contacts.md)) where the source has one. Both
null where nobody wrote it: a heading, a device, a contact's card.

**A name goes in `author` only where the record itself carries one**: an
email's `From`, the name a webhook posted under. A Discord message has only
its writer's id, so its `author` is null and the name is on the person's
card, which a rename changes and no message. The grid reads it there, for
showing, sorting and grouping alike (`read` on the column in
`datalib_nodes.rs`): the row's own source's card first, then any other. So it
is for Beeper, Google Chat, Signal, Slack and WhatsApp.

### `email` and `phone`

**Null on every row but a contact's own**: an address-book card, a
LinkedIn connection, a Facebook friend, a Slack or Discord user, a source's
own account, all written by `contact-common`. They are the card's first
address and number as the source wrote them, a number with or without its
country code. A card is its own document, so `name` is the contact's name
and its address book is the node above it.

No column says a node is a card: `contact_records` holds one record per
card, keyed by its document.

### `name`: what a named thing is called

The node's own name where it is a named thing: a document's title, a
channel's, a folder's. A row inside a document (a message, a page of a PDF)
leaves it null. `subject:` finds a node by this name, `under:` by its uuid,
and each keeps every node under it.

### `parent_uuid`, `sort_key`, `document_uuid`, `place_uuid`: where a row sits

`parent_uuid` is the node above this one. No column names a row's account,
project, organization or channel: each is a node further up that chain, and
`account:`, `project:`, `org:`, `channel:` and `calendar:` keep the rows
under one. A reaction to a message the mirror does not hold (Beeper keeps a
reaction as its own event) sits under a `Part` that stands for that
message, which sits under the document, as a message does.

`document_uuid` names the document a row is read in:

| the row | its `document_uuid` |
|---|---|
| a document's own row | its own `uuid` |
| a row inside a document (a message, a comment, a Todoist section) | that document's `uuid` |
| a node in no document (a channel, a folder, a label, an account) | NULL |

`place_uuid` is the nearest place above the row. A place lives in one place
only. Besides its parent, a document may be filed under other nodes, an
email thread under each of its labels: those are `node_filings` rows, and a
place that is no document has none. The tree lists a document under its
parent alone; a search at any node it is filed under finds it.

`sort_key` is how a row sorts among its parent's children: its
`created_at` in UTC, unless the source orders children without times, as a
page orders its blocks and a folder its files: a note, a Google file and a
Notion page each have their name, lowercased. It is never a position
counted by us, so a row that arrives late moves none of its siblings. A row with neither has `""`, which
sorts first; the column is never null, because a page of children is read
past a `(sort_key, uuid)` pair, and a null in that comparison would put the
row on no page.

A document's items have two orders, which need not agree:

- **`(sort_key, uuid)` is the time order.** Siblings may share a sort key,
  as the blocks of one Claude reply do, and `uuid` breaks the tie. Nothing
  renumbers siblings to make a sort key unique.
- **The page order is the order of the document's pieces**, each keyed by
  `sections.order_key`, not a column of the node. It follows time except
  where the page does not: a Google Doc's comment sits after the text it is
  on, and a GitHub pull request shows its reviews before its comments. No
  node holds a position: one arriving late would move every node after it.

**How a render hands a node over.** By itself
([`NodeParts`](../../datalib/backend/etl/render/src/node_parts.rs)): its row,
and all that is stored of it alone. A document's own node is one like any
other, and a node in no document has its `kind`, its `name`, its place in
the tree and its upstream id, and no author, time or text.

A node is keyed by its uuid alone, so one that turns from a document into a
place is never held twice. Where two units of a source make one uuid the
first keeps it and the other is a problem; across two sources in the index,
two of one uuid are refused (`grid_index/page.rs`), and mean a uuid recipe that left the source out.

A document carries no copy of what is above it: its row points at its
parent, which is emitted on its own or is a document of its own (a Notion
page, a Claude project, a contact group's card, a sub-agent's session). A
Notion page this source does not mirror, above one it does, is still a
document, whose text says its content is not here.

What a source emits is its own to say, and follows what a person sees
upstream. Email lists every account and mailbox, an empty one too, as a mail
client does, and Lightroom every folder, keyword, person and collection, a
smart collection among them holding nothing, since its catalog keeps its
rules and not its members. PDF, GPX, Google Drive and Notion list only the
folders, databases and pages their documents are in, at any depth: a PDF
source mirrors the PDFs under a root, not every directory beside them.

**Above a source, the index adds the config.** A renderer knows nothing
above its source, so in its render store a row at the source's top has no
parent. The grid index makes the source's data node the parent and place of
those rows as it copies them, and the index step, whose entry says
`config_entries = true`, writes a node for each area of the Library that
holds the config, each group, each step and each source's data
(`etl/render/src/grid_index/config_nodes.rs`), with the `Datalib` provider.
A group's rows carry its id as `source_id`, so `source:<id>` finds them
too. A run handed no config (`DATALIB_DAG_CONFIG_ENTRIES` unset) leaves
those rows as they are.

| node | kind | under |
|---|---|---|
| *Data*, *Manage* | `Area` | nothing |
| *Sources*, *Comparisons*, *Indexes* | `Area` | *Manage* |
| a group that is a source | `Source` | *Manage › Sources* |
| a comparison | `Comparison` | *Manage › Comparisons* |
| an index | `Index` | *Manage › Indexes* |
| a step | `Step` | its group |
| a source's data | `Source Data` | *Data*; a comparison's, its group |

**What is under a node is a table of the index's own.** `node_descendants`
(`data_nodes::DESCENDANTS_DDL`) holds each node beside every document, and
every node in no document, under it at any depth, and itself. A node is
under its parent, every node it is filed under, and every node above those,
so a thread filed under three labels is under its account and all three.
`under:`, `channel:` and the like read it, and go down from a row inside a
document by its children (`unified_grid_and_search_index/src/under_node.rs`).
Beside it, `node_counts` holds how many rows are below each node, documents'
inner rows included, and the sum of their `size_bytes`, which the Library's
`/library/children` answers as `bytes`. It holds two more sums over the
documents below: `searched`, the nodes whose text search holds (each
message, and each document with text of its own), and `unembedded`, those
of them not embedded yet. The Library's tree says the two when a count is
pointed at. Titles and pictures are in neither. The writer keeps the two
tables as it writes rows, walking up again from each row a write touched
(`grid_index/descendants.rs`). What search holds is written later, by the
keyword passes and each source's `embed`; each notes the documents it
wrote in `search_uncounted`, and then those are counted again
(`grid_index::count_searched`). The two tables are a part of the file of
their own, so a build that changes them refills them alone, from the rows
the index holds.

`at:<node>` keeps what is in one node and no deeper: the rows whose
`place_uuid` it is, those filed under it, and its own document when it is
one (`at_node.rs`).

### `preview`

A producer hands the builder the node's whole text as plain words
(`.words(…)`), and the builder keeps the first 240 characters of it on
one line (`PREVIEW_CHARS`). Someone the record names by handle alone is
`<datalib:handle/discord/1702>` there (`Handle::in_text`), which the grid
shows as the name on their card. The text itself is in its document's
`sections`, which is what free text searches. A diff names `text` among
a node's changed columns when its piece of the document changed, so an
edit past the preview is still a change.

The words come from the value the document keeps
(`datalib_etl_render::blocks::words`), never from its markdown: a link
says its text, an email or phone link the address too, and code is as
written. A conversation's node leaves out what a message folds away, an
assistant's thinking, unless the message says nothing else
(`blocks::row_words`). A search hit quotes the words the same way. So what
a producer hands over is what the node *says*, in the order that matters:
a calendar event's description comes before its guest list, a chat's
document leaves out its asides, and an email's mailbox labels are not in
it at all. Changing that takes a `RENDER_VERSION` bump to reach a store
already rendered.

### `source_id`

The id of the source a row is filed under: its group's id, never the name a
person gave it. A renderer names it on the node, and one that names none
is refused; the writer then files each row under the group whose store holds it.
`source:` compares it.

### `size_bytes`, `item_count`

Two nullable measurements.

**`size_bytes`** is the UTF-8 length of the node's own piece of its
document, as the render store keeps it, and NULL for a node with no piece.
The render store sets it whatever the renderer handed over, for every
source: a message's is its own text, not its attachments' or its raw
payload's, and a chat's is its own piece's, not its messages' summed.
What a document holds in all is its nodes' sizes summed.

**`item_count`**'s meaning is `kind`'s to decide.

**Every document row has an `item_count`**, and the render store refuses one
without. It is what a source's count of items sums, so a new renderer has to
decide what its documents count:

| the node | `item_count` |
|---|---|
| a document that is one thing: a PDF, a note, a page, an event, a contact, a photo, an activity | 1 |
| a conversation | its messages, as a person or an assistant said them |
| a PR, an MR | itself and its comments |
| a Notion comment thread, a list of skills | its comments, its skills |
| a Notion page known only from the pages under it | 0 |
| a Todoist project | its tasks, open and completed, and its comments |
| a child (Baby Connect) | its entries |
| a sensor or Garmin page | its readings, or the days with a value |
| a row inside a document that its document counts | 1 |
| one it does not: a tool call, its result, a system note, a heading, one person's reaction | NULL |
| a reaction that counts reactors without naming them ("3 people") | how many reacted |

### `deleted_upstream_at_utc`

When a sync first found that the thing was gone from where it came from,
for a source told to keep what the person deletes
(`when_deleted_upstream = "keep_local_copy"`). NULL on every other row,
which is nearly all of them, so its index holds only the rows that have one.
The grid strikes the row through, and `deleted_upstream:` reads it.
[`deleted_upstream.md`](deleted_upstream.md) says which sources set it.

### `diff_status`, `diff_changed_columns`

**NULL on every row a real source renders.** Set only by a diff group, whose
rows are two renders of one source subtracted: `diff_status` is `added`,
`removed`, `modified` or `unchanged` (`DiffStatus`), and for a modified row
`diff_changed_columns` names the columns that differ, sorted and joined with
`|`. Nothing else about the row changes: `provider` is still the source's.
The nodes above a change carry it too, saying how what is under them
differs. `change:` reads it, and its negation keeps NULL, so
`-change:unchanged` over every source keeps every real source's rows. How
the rows are made:
[parse and render § "Rendering the delta itself"](data_architecture_parse_and_render.md#rendering-the-delta-itself).

### `image`

The picture a photo's row shows, as a `datalib:` name
(`datalib:photo/<uuid>`), never an address, so moving the bytes moves no
row. NULL on every other row. The photo itself, as its source describes it,
is its document's `NormalizedPhoto` in `source_photos`
(`datalib_photo_schema`).

A picture a message, an email or a note carries is no node of its own: its
document lists it in `row_images`, by the row that carries it, the BLAKE3 of
its bytes and the step whose blob store keeps them
(`schema/src/row_images.rs`).

### `h3`

The finest [H3](https://h3geo.org) cell holding where the thing was, as an
integer, which the builder sets from the latitude and longitude a render
hands `.geo(…)`; the row keeps no other copy of them. Any coarser cell is a
range of this one indexed column, which is what `h3:`, `near:` and
`bbox:` read, so nothing is stored per resolution
(`datalib/backend/h3/README.md`).

### Where a track went

A recorded track is one node, wherever in a document it sits, and it went to
thousands of places, so it has no `h3`. Where it was and when is in **`track_cells`**, beside
`datalib_nodes` in each render store and in the index
(`schema/src/track_cells.rs`): one row for each cell the track was in during
each stretch of time, with the first and last time it was there. The cell is
at the resolution the source's config names, 9 unless set, and the stretch
an hour.

They are not nodes, because they answer searches and are nothing a person
would open: as nodes, a year of recording would be tens of thousands of
results. The places map counts them apart from the nodes, in a layer of their
own (`datalib/backend/h3_tiles/README.md`).

A search for a place, a time or both reads them first
(`unified_grid_and_search_index/src/tracks.rs`), and adds the tracks it
finds to what the columns find:

- **A place and a time are asked of one row**, so a track is found where it
  was there then, not where it was there once and recording then.
- **A cell is asked for at the resolution it is held at.** The search covers
  the place with cells, and takes each one's parent, or its children, at
  every resolution the index holds. A place smaller than a cell finds what
  was anywhere in the cell.
- **A time alone** finds the tracks that were recording during it, those
  that ended after it too, which their own stamps do not say.

### `supplied_terms`

What a row answers to in search that its other columns and its
[`people`](#people) do not say: which labels it is filed under, who took
part in a conversation (on the document's own row), who a contact's card is
about. A JSON array of `[kind, value]` pairs, sorted and each once, so an
unchanged row writes the same bytes; NULL when there are none. A renderer
sets it with `DatalibNode::set_supplied_terms`.

**Nothing searches this column**, since SQLite cannot index the elements of
a JSON array. The transaction that writes a row to the grid index expands it
into the index's search terms, one indexed row per term, together with the
terms the row's other columns give (`search_terms_of`). A row inside a
document has no term its document's own row holds for it: the rows inside
answer to the document's id and title through it (`FROM_THE_DOCUMENT`). An id
that is a uuid is a term in one spelling, lowercase with dashes, however its
source wrote it.

### `people`

Who the row names besides its author, with the name it showed beside each: a
JSON array of `{role, handle, name}` (`datalib_schema::row_people`), sorted
and each once; NULL for nobody. `handle` or `name` may be missing, not both.

| role | who |
|---|---|
| `to`, `cc`, `bcc` | who an email went to |
| `mentioned` | who a message mentions |
| `guest` | who is invited to an event, whatever they answered; the organizer is its author |
| `pictured` | who is shown in a photo, tagged on their face or by a person keyword |
| `reacted` | who reacted to it |
| `subject`, on a document's own row | who a conversation with no title of its own is named after: a DM's other party, an untitled group's members |
| `account`, on a document's own row | the handles of the account that holds it |

chat-common, calendar-common and photo-common write it with
`DatalibNode::set_people`. Who took part in a
conversation is not here but in its `participant` terms. A render that is
not a chat names no account on its rows; where it knows the account, it
writes a card for it marked as the account (`account_directory` in
contact-common), and `me` reads that card's handles too.

The row's person search terms come from it: `to`, `cc`, `bcc` and `mention`
by handle, `subject` and `pictured` by handle, else by name, and a guest as a
`participant`, the same way. A reactor and the account give
none: `from:` finds a reaction by its own row, and `me` reads the account
through `account_handles`. The grid index also keeps it as
`row_people(row_id, role, handle, name)`, one line per person, so a message
added to a long chat writes only its own, and the source of each row with a
line as `row_sources(row_id, source_id)`. Who a handle is, and in which
sources, reads those two and never the rows themselves: a person can be
named by hundreds of thousands of rows, and a row of `datalib_nodes` is wide
enough that each one read is a page from the disk.

What may be a term:

- **A mention only where the source marks it up**: Slack's `<@U02>`, a
  GitHub `@login`, each an exact id. Never an address found in running text:
  quoted replies repeat every earlier message, and signatures add noise.
- **Every recipient, with no cap.** Dropping some would leave the row naming
  fewer recipients than the message had.
- **Never a message's text, nor its preview.** Words in the body are the
  keyword index's.
