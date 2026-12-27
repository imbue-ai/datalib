# What a render store's tables hold

<!-- GENERATED from the doc comments of the structs that declare the
     tables (`datalib/backend/schema/src/`). Edit those, then run
     `bazel run //datalib/backend/etl/render:render_store_tables.update` -->

A source's render store is
`<group>/render_markdown/indexed_markdown.doltlite_db`: its documents and
nodes, as its render step wrote them.
[Parse and render](data_architecture_parse_and_render.md#the-render-store)
says how it is written, and [doltlite](doltlite.md) how to open it.

A source may have a few more tables, holding what its nodes look up in one
another: `organize_people` and `organize_chats` in a chat source,
`organize_events` in Calendar. Each one's columns are described where the
source declares it, in its `organize.rs` or `chat-common`'s.

## Nodes and documents

### `datalib_nodes`

Every thing in this source that can be opened or found: a document, a message in it, a reaction, a person, a folder, a problem. Each is one node, with its place in one tree (`parent_uuid`).

| column | what it holds |
|---|---|
| `uuid` | The node's id, the same each time the source is read. For a node in a document it is worked out from `provider`, `source_id`, `upstream_account`, `upstream_entity_kind`, `upstream_id` and, for some kinds, `created_at_utc`. For one in no document (a calendar, an album) those columns may not be what it was worked out from. |
| `provider` | The kind of source it came from: `discord`, `calendar`. |
| `kind` | What sort of thing it is, as the app shows it: `Discord Message`. The source's own word for it is `upstream_entity_kind`. |
| `source_label` | The service, as a person knows it: `Google Calendar`. |
| `created_at` | When the thing this row describes came into being, as the source wrote it: ISO-8601 with explicit offset. |
| `created_at_utc` | `created_at` in UTC, worked out from it when the row is stored. |
| `modified_at` | When the thing this row describes last changed, as the source wrote it. |
| `modified_at_utc` | `modified_at` in UTC, worked out from it when the row is stored. |
| `touched_at` | When the record was last active, as the source wrote it: what a search sorts by, newest first, and what `before:` and `after:` in one filter on. |
| `touched_at_utc` | `touched_at` in UTC, worked out from it when the row is stored. |
| `is_document` | True on the one row per rendered document that *is* that document — the thread, the conversation, the PR, the page, the PDF — and false on every other row: exactly the rows whose `document_uuid` is their own `uuid`. |
| `author` | The author's name, where the record itself gives one: an email's `From`, the model's slug on an assistant's reply, the account on a prompt. Null beside an `author_handle` where it gives only an id, as in Slack, Discord and most chats: the name is on the card that holds that handle (`contact_record_handles`, then `contact_records.name`). |
| `author_handle` | The author as an identifier (`email:…`, `tel:…`, `slack:T/U`) where the source has one; `author` is the name it showed. |
| `email` | A contact's first email address, as the source wrote it. Null on every row that is not a contact. |
| `phone` | A contact's first phone number, as the source wrote it, with or without its country code. Null on every row that is not a contact. |
| `name` | The node's own name, where it is a named thing: a document's title, a channel's or a folder's name. Null on a node inside a document, whose names are its containers', read up `parent_uuid`. |
| `parent_uuid` | The container this row lives in, the uuid of a node's row: the chat, thread, page or session that holds it. Null where no container holds it. |
| `sort_key` | How the row sorts among its parent's children: its `created_at_utc` where it has a time, upstream's own order where the source orders children without one. |
| `place_uuid` | The nearest node above it that is a place (a channel, a mailbox, a workspace): what a person browses or filters by. |
| `preview` | The start of what the node says, as plain text on one line, but that someone it names only by an identifier is `<datalib:handle/…>`, which the app shows as their name. All of it is in `sections.text`. |
| `source_id` | The source the node is filed under, by its id: the source's folder in the library, not the name a person gave it. |
| `source_url` | Canonical link back to the provider's own web UI. Null for providers with no stable public link. |
| `upstream_id` | The key `uuid` was minted from: the upstream's own id for the record, verbatim, where it has one (a Slack `ts`, a Message-ID, a CTS URN); the key Datalib chose where it composes the row. `uuid` is a one-way hash, so this is what lets a row be taken back to the provider. |
| `upstream_entity_kind` | What sort of upstream thing this row is, in the provider's own vocabulary (`conversation`, `message`, `thinking_block`, `pr`, `page`). The `entity_kind` component of the `uuid` recipe. |
| `upstream_account` | The account the record itself names, exactly as the upstream wrote it: a Slack `team_id`, a JMAP `account_id`. |
| `document_uuid` | The document this node is read in: itself on a document's own row, the document on every row inside one, NULL on a node in no document (a channel, a label, a folder). |
| `size_bytes` | The UTF-8 bytes of what the node itself says (its `sections.text`); NULL where it has no text of its own. A document's size is its nodes' summed. |
| `item_count` | How many things this row counts: rows in a table, files under a directory, messages in a conversation. 1 when the row is one of the things a collection counts (a message), or how many reacted on a reaction row that counts reactors without naming them; NULL when it is a single thing that is not counted by anything (one person's reaction). |
| `deleted_upstream_at_utc` | When a sync first found the thing deleted at its source, in UTC, and Datalib kept its copy: a file no longer in its folder. NULL for what is still there, and for every source that keeps nothing it deletes. |
| `diff_status` | How this node differs between the two versions a comparison is of: `added`, `removed`, `modified` or `unchanged`. NULL on every node of a real source; only a store that compares two versions of one fills it. |
| `diff_changed_columns` | For a `modified` node: the names of the columns whose value differs between the two versions, sorted, joined with `\|`. NULL otherwise. |
| `supplied_terms` | What the node answers to in search beyond what its columns say: who a message was addressed to, who it mentions, where it is filed. A JSON list of `[kind, value]` pairs, NULL for none. |
| `people` | Who the node names besides its author, with the name shown beside each: who it was addressed to, who it mentions, and on a document's own row who the conversation is with. A JSON list of `role`, `handle` and `name`, NULL for nobody. |
| `image` | The picture this row shows, as a name (`datalib:photo/<uuid>`): what its thumbnail in a list is made from. |
| `h3` | The finest H3 cell holding where the thing was (a photo's GPS fix), as an integer: a cell at any resolution is a range of this column. |
| `search_key` | The word that finds the node by its name in search, from its kind: `channel` in `channel:bridge`. Null for most. |
| `is_place` | 1 on a node a person browses or filters by: a channel, a folder, a label. |

### `sections`

What a document says, piece by piece: one row for each node with text of its own, and for each piece that is no node's.

| column | what it holds |
|---|---|
| `document_uuid` | The document, a `datalib_nodes.uuid`. |
| `order_key` | Where the piece sits in its document: sort by this, as text. Numbers and words written so that they sort as themselves; it says nothing else. |
| `uuid` | The node whose words these are, a `datalib_nodes.uuid`; null for a piece that is no node's. |
| `text` | What the piece says, in the form `text_form` names. |
| `text_form` | How `text` holds it: `plain`, `markdown`, `blocks` (a JSON list of paragraphs, quotes, lists and the like) or `event` (a calendar event's facts as JSON). |
| `form` | How the piece is drawn: `message` under a header with who and when, `chat` the same in a run of messages, `event` as one small line. Null for a piece drawn just as `text` has it. |
| `heading` | What the header shows in place of an author, for a piece no one wrote: "Description", a file's name. Null where the header names the node's `author`. |
| `link` | The piece's own page at its source. |
| `reactions` | The reactions to it, in the order they are drawn: a JSON list, each with its emoji and the `uuid` of its own node, which says who reacted or how many. Null for none. |
| `replies` | How many replies the thread this item opens has upstream; null where the source does not say. Those held are the document's other pieces. |
| `aside` | A message that is machinery rather than conversation, an assistant's tool call or its result: a chat folds each run of them. |
| `branch` | The versions of the conversation the message sits in where the account edited or regenerated it, outermost first, as a JSON list of each version's first message id: a chat folds each run of messages on a version it left. Null on the version the account last saw. |
| `unread` | The source itself says of this message that the account has not read it. |
| `read_with` | Where the source instead keeps how far the account has read: whose `node_renders.read_through` says so for this message, its `document`'s or that of the `place` the document is in. It is unread where its `order_key` is past that. Null for the account's own message, and where the source keeps no such mark. |
| `author_named` | The item's node's `author` names who wrote it: a person, or the account. False where it stands in for an author the source does not name ("Unknown", one of several deleted accounts), whom no two messages are known to share. |
| `addressed` | Who it was addressed to where it says so itself, as an email's To and Cc do: a JSON list of `role`, `name` and `handle`. Null for none. |
| `labels` | Where the item is filed upstream, as it names them: an email's labels and mailboxes. A JSON list of strings; null for none. |
| `class` | How the box around the piece is styled, where it has one. |

### `folds`

Which parts of a document are drawn folded away until a reader opens them. A row with a `class` starts a fold; one without is in the same fold as the part before it.

| column | what it holds |
|---|---|
| `document_uuid` | The document. |
| `order_key` | The part, by its `sections.order_key`. |
| `class` | How the fold is styled; NULL on a row that starts none. |
| `summary` | The line shown while it is folded, as plain text. |

### `edges`

A link from one place to another: a reply to the message it answers, a sentence to its translation. Each end is a document, or a node or passage in one.

| column | what it holds |
|---|---|
| `edge_uuid` | The edge's id, worked out from the two ends and the label, so reading the source again gives the same one. |
| `src_document_uuid` | The document the edge starts in, a `datalib_nodes.uuid`. |
| `src_anchor_uuid` | The node in that document it starts at, or a passage its text marks with this uuid. NULL means the whole document. |
| `dst_document_uuid` | The document it leads to: the same one, or another. |
| `dst_anchor_uuid` | The node in that document it leads to, or a passage its text marks with this uuid. NULL means the whole document. |
| `label` | The words shown for the link, where it has its own (`cross-language`, `url-target`). |
| `kind` | What the edge means, as a number; `edge_kinds` says the word for each. |

### `edge_kinds`

The word for each number in `edges.kind`.

| column | what it holds |
|---|---|
| `kind` | The number. |
| `name` | The word: `link` is one drawn between two places, `reply_to` says the first answers the second. |

### `node_filings`

A document filed under a node besides the one that holds it (`datalib_nodes.parent_uuid`): an email thread under each of its labels, an event on a second calendar, a photo under a keyword.

| column | what it holds |
|---|---|
| `document_uuid` | The document that carries this row, and goes with it. |
| `node_uuid` | The node that is filed: the document, or one in it. |
| `under_uuid` | The node it is filed under. |

### `contact_records`

The person or group a document is the card of, as this source describes them.

| column | what it holds |
|---|---|
| `document_uuid` | The card's document, a `datalib_nodes.uuid`. |
| `contact_key` | The source's own id for the person. |
| `source_id` | The source, as in `datalib_nodes.source_id`. |
| `name` | The name the source prefers. |
| `contact_json` | All the source says of them, as JSON: names, handles, addresses, dates. |

### `source_photos`

A photo or video, as this source describes it.

| column | what it holds |
|---|---|
| `document_uuid` | The document that holds it, a `datalib_nodes.uuid`. |
| `photo_uuid` | The photo's own node. |
| `source_id` | The source, as in `datalib_nodes.source_id`. |
| `photo_json` | All the source says of it, as JSON: its files, size, camera, place and time. |

### `track_cells`

Where a track was during one stretch of time: its points in one H3 cell, as one row.

| column | what it holds |
|---|---|
| `document_uuid` | The track's document, a `datalib_nodes.uuid`. |
| `cell` | The H3 cell, at the resolution the source's config names. `printf('%x', cell)` is the cell as H3 tools write it. |
| `bucket_ms` | When the stretch of time starts, in milliseconds since 1970 in UTC. -1 for points that say no time. |
| `first_ms` | The time of the first point there in that stretch, in milliseconds since 1970 in UTC: `datetime(first_ms / 1000, 'unixepoch')`. NULL for points that say no time. |
| `last_ms` | The time of the last one. |
| `point_count` | How many points there are. |

### `row_images`

An image a node carries: a message's attached picture, one in a note or an email.

| column | what it holds |
|---|---|
| `document_uuid` | The document the node is in. |
| `row_uuid` | The node that carries it: a message, or the document itself. |
| `blake3` | The BLAKE3 hash of the image's bytes, in hex, which the blob store keeps them under. |
| `source_id` | The source, as in `datalib_nodes.source_id`. |
| `blob_step` | The step whose blob store has the bytes, as its folder in the library: `discord/ingest`. |
| `message_edge` | Where the image is a part of a stored email rather than a file of its own: that email's row in the blob store's `refs` table, by its `edge`. NULL otherwise. |
| `message_ref` | With `message_edge`, that row's `ref`. |

### `problem_nodes`

Something that went wrong with a record or a document. Each problem is a node too: its words are its `datalib_nodes` row, and this row has the rest. Its `parent_uuid` there is what it is about: a node of this store, or the source or the step, whose nodes only the grid index has.

| column | what it holds |
|---|---|
| `uuid` | The problem's node, a `datalib_nodes.uuid`. |
| `source_id` | The source, as in `datalib_nodes.source_id`. |
| `scope_key` | What it was found in: a document's uuid, or a raw row as `<table>:<id>`. |
| `severity` | `error` or `warning`. |
| `code` | What went wrong, as the writer names it: `render_failed`. |
| `step_id` | The step that found it: `slack/render_markdown`. |

## How they were made

### `node_renders`

How each document was made, and each node in no document: by which version of Datalib's code, and what is kept of a document as a whole. A node inside a document has no row here.

| column | what it holds |
|---|---|
| `uuid` | The node, a `datalib_nodes.uuid`. |
| `renderer_version` | The version of the code that made it, `<Datalib's>.<the source's>`. NULL on a problem, and on a node an earlier version made that is not made again yet. |
| `text_hash_blake3` | A hash of all that a document says and of who and when: it changes when anything shown in the document does. `<how it was worked out>:<BLAKE3 in hex>`. NULL on a node in no document. |
| `front` | A document's front matter, the facts listed above its text, as JSON: its keys in order, each with its value. NULL on a node in no document. |
| `heading` | The title drawn above a document that keeps its nodes' text apart, as a chat does. NULL on a document whose own text starts with its title, and on a node in no document. |
| `read_through` | How far the account has read here, where the source keeps that: a `sections.order_key`, or the start of one. What comes after it is unread. NULL where the source does not say. |

### `render_cursor`

How far this store has followed the source's raw store, the one its download writes. One row.

| column | what it holds |
|---|---|
| `source_id` | The source, as in `datalib_nodes.source_id`. |
| `raw_commit` | The commit of the raw store that this store was made from. |
| `params` | The settings and code versions it was made with, as JSON. When they change, everything is made again. |
| `rendered_at_utc` | When this row was last written, in UTC. |
| `tz_offset` | The clock's offset from UTC when it was. |

### `_datalib_meta`

Which version of Datalib last wrote this store, and the shape its tables are in.

| column | what it holds |
|---|---|
| `key` | The fact's name. `datalib_version`, `git_hash` and `doltlite_version`: the build that wrote it. `schema_hash` and `index_hash`: hashes of how its tables and indexes are declared. `schema_version` and `shared_schema_version`: how many changes of shape it has been through, in its own tables and in those every store has. `store_kind`: `render`. |
| `value` | The fact. |
| `written_at_utc` | When it last changed, in UTC. |
| `tz_offset` | The clock's offset from UTC when it did. |

## What each node was made from

### `organize_functions`

The functions that turn raw rows into nodes. Each is run once for each of its units: a unit is a distinct value of the column `column_name` of the table `table_name`. So the rows a node is of are those of `table_name` whose `column_name` is the node's `organize_nodes.unit`. One row for each column a function's units come from. When they change, everything is made again.

| column | what it holds |
|---|---|
| `function` | The function's name. |
| `table_name` | The table its units are named in: one of this store where the name starts with `organize_`, else one of the raw store. Empty for a function that is always run just once. |
| `column_name` | The column of `table_name` that holds them, or an index of it whose expression gives them, which is in the `sqlite_master` of the store it is in; where `table_name` is empty, the one unit itself. |
| `position` | The order they are run in, from 0. |
| `writes` | The table of this store it writes rows to, for the functions after it. NULL for one that makes only nodes. |

### `organize_nodes`

What each node was made from. To go back to its raw row, look its `function` up in `organize_functions`. What else went into it is in `organize_reads`, under the same `function` and `unit`. A node that is a problem is not here: `problem_nodes` says what it is about, and `organize_problems` which unit found it, if one did.

| column | what it holds |
|---|---|
| `uuid` | The node, a `datalib_nodes.uuid`. |
| `function` | The function that made it. |
| `unit` | The unit it was made for. |

### `organize_reads`

What each unit looked up besides the rows that name it, which `organize_functions` says how to find: the rows of `table_name` whose `column_name` is `value`, whether or not there were any. When such a row changes, the unit is run again.

| column | what it holds |
|---|---|
| `function` | The function. |
| `unit` | The unit. |
| `table_name` | The table: one of this store where the name starts with `organize_` or is `datalib_nodes`, else one of the raw store. For `datalib_nodes` and `document_uuid`, the unit read only what the document's other nodes add up to: how many, from when to when, who, how it starts. |
| `column_name` | The column, or the index of a raw table, or `*` where the unit read the whole table. |
| `value` | The value looked for; empty where `column_name` is `*`. |

### `organize_raw_cursor`

The raw store this one is made from, and how far it has followed it. One row. Every raw table that `organize_functions` and `organize_reads` name is there.

| column | what it holds |
|---|---|
| `id` | Always 1. |
| `raw_store` | The raw store's file, from the library's folder. Made from any other, everything is made again. |
| `raw_commit` | The commit of the raw store that `organize_owed` was worked out for. |
| `raw_tree` | A hash of all the raw store held at that commit. |
| `stamp` | All else that decides what this store holds, as JSON: the version of the code, its settings, and how each raw table was declared. When it changes, everything is made again. |

### `organize_owed`

The units still to be run. Empty when the store is up to date.

| column | what it holds |
|---|---|
| `nth` | Its place in the queue. The units a raw table names are put in it in the order that table is stored, so those run together are read and written together. |
| `function` | The function. |
| `unit` | The unit. |

### `organize_problems`

What each unit found wrong. Each is a node too, in `problem_nodes`.

| column | what it holds |
|---|---|
| `function` | The function. |
| `unit` | The unit. |
| `problem_uuid` | The problem's id. |
| `scope_key` | What it was found in, as `problem_nodes.scope_key`: a node's uuid, or a raw row as `<table>:<id>`. |
| `problem` | The problem, as JSON. |

### `organize_shape`

How the tables named `organize_…` were declared. One row.

| column | what it holds |
|---|---|
| `ddl` | The declarations. When a version of Datalib has others, it makes the tables again. |
