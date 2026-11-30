# Audit: the TNG library's tables, read by a newcomer, 2026-11-29

A dated record, not reference. It asks whether someone who has never seen
Datalib could open the TNG library's stores, read the tables, and understand
the system without a diagram. The data is a tree: sources hold containers,
containers hold documents, documents hold items. Wherever a table fails to
say that plainly, it is listed here. The read was made at `d20b86be2`.
**Re-checked at `4c028aa98`, after #2135, and again at `3ffc91f81`, after
#2134, #2137 and #2138: two findings fixed, below, one new one in §2, and
the rest still open.** Read the tables and the code before repeating one
as current. **A third read, at `a3383b444`, is
[`2026-11-30_tng_tables_third_read.md`](2026-11-30_tng_tables_third_read.md).**

**What was read.**

- `bazelisk build //tests/fixtures:ingested_tng` made the library, and
  every store it makes was read:
  - 24 raw stores
  - 26 render stores
  - 30 blob stores
  - 4 time-series stores
  - the grid and search index
  - the inference cache
  - the curated contacts and mutes stores
- That is 90 files, 1,052 tables and 47,680 rows. Every doltlite store was
  exported to plain SQLite
  ([`doltlite.md`](../doltlite.md#getting-the-data-out-export-to-plain-sqlite)).
- Every column of every table was profiled: how many rows fill it, how
  many values it takes, and its commonest values.
- The containment tree was printed whole, from `nodes` and `grid_rows`.
- Every row of the index and the render stores was checked against its
  parent chain: that `read_uuid` and `place_uuid` are the nearest
  containers above it, that its parent exists, that a filing points from
  a document to a place, and whether copies of a node agree.
- In the raw stores only the containment tables were read row by row:
  mailboxes, address books, calendars, Drive's parents and Notion's tree.

**How far to trust it.** The numbers are this corpus's. Where a finding says
"every row", a query checked it, not an eye. Nothing was measured on a real
library, and the Lightroom fixture (`:ingested_lightroom`) was not read.

## What a newcomer sees first

The grid index has three tables that each lay out the tree:

| table | rows | what it holds |
|---|---|---|
| `grid_rows` | 1,071 | every item, every document, and every container again as a row |
| `nodes` | 252 | every container and every document, one row each |
| `data_nodes` | 252 | what each document or container says of each node |

`markdowns` (207 rows) and `rendered_nodes` (50) say who owns each node.
`filings` (15) says what else a node is filed under. A newcomer can work
this out. The trouble is what the tables repeat, and the places where the
copies disagree.

## Fixed since the read

| finding | at `d20b86be2` | fixed by |
|---|---|---|
| sources copied their containers into every document | 280 `data_nodes` rows for 252 nodes: `tng_contacts` 11 copies, `tng_calendar` 7, `codex` 4, `claude-code` 3, and 1 each for `claude-api`, `github` and `gitlab`. On four nodes the copies disagreed on `sort_key` (`''` in one, a stamp in another), so what `nodes` held depended on which copy `nodes.rs` picked | #2135: 252 rows for 252 nodes; each container is emitted once |
| a node and its own grid row spelled its kind two ways | 30 nodes: `Storage report` (×26) against `Source Size`, `Notion page` against `Notion Page`, `Notion discussion` against `Notion Comment Thread`, `Google Doc comment thread` against `Google Doc Comment` | #2138: 0. A kind is a constant in its crate's `kinds.rs`, and a row and its node take the same one. Outside tests, no code builds a kind from a string anywhere else |
| `markdowns.kind` was a third vocabulary | its `chat` covered 39 grid kinds, among them Contact, Event and YouTube History | #2138: it is the document row's own kind, 47 kinds over 207 documents |
| `rendered_nodes.uuid`'s comment said its `data_nodes` row is filed under it "as its `markdown_uuid`" | stale since #2124 renamed the column | #2135: says `owner_uuid` |
| `grid_rows.md` said a sub-agent's transcript carries its session's `conversation_uuid` | the Claude Code and Codex sub-agents carry their own | #2135: the doc says they carry their own |

## Still open, most important first

### 1. A row points up the tree five ways, and three of them are one value

Every `grid_rows` row has five columns pointing up the tree:
`parent_uuid`, `read_uuid`, `place_uuid`, `conversation_uuid` and
`markdown_uuid`. Two more carry the same information: `rows.doc_row_id`,
the document's number, and `entire_chat`, which is `/chat/<markdown_uuid>`
as a string. Measured over every row:

- On 809 of the 811 item rows, `conversation_uuid` = `markdown_uuid` =
  `read_uuid`. The other two are comments in a Google Doc comment thread,
  whose `read_uuid` is the thread.
- On every one of the 207 documents, `conversation_uuid` = `markdown_uuid`
  = the row's own uuid.
- On the 50 rows that are containers and not documents,
  `conversation_uuid` is the row itself and `markdown_uuid` is null.
- `sort_key` = `created_at_utc` on 1,066 of the 1,071 rows.

So `conversation_uuid` says nothing that `markdown_uuid` and the row's own
uuid do not, and `entire_chat` is a string built from `markdown_uuid`.

**Fix:** a row names its `parent_uuid` and its document (`markdown_uuid`).
`conversation_uuid` and `entire_chat` go. `datalib_document_id:` stays as a
search alias over `markdown_uuid`, because people type it. `read_uuid` and
`place_uuid` can stay as columns the indexes need, as long as the README
calls them copies of what `nodes` says. `fixture_tree_snapshot` already
checks that they agree.

### 2. A document is described in three tables, and `markdowns` is now a copy of its row

\#2138 made the three kinds agree by having one constant written into all
three columns: `nodes.kind`, `grid_rows.kind` and `markdowns.kind`. The
three columns are still there. Measured at `3ffc91f81`, joining each
`markdowns` row to the grid row of the same uuid:

| `markdowns` column | equal to its grid row's, of 207 |
|---|---|
| `kind` | 207 (`grid_rows.kind`) |
| `title` | 207 (`grid_rows.conversation_name`) |
| `created_at`, `modified_at` | 207 |
| `provider` | 207 |
| `item_count` | 207 |

199 of the 207 also have a `nodes` row, with the same kind; the other 8
are the diff sources' (§6). A newcomer reading `markdowns` finds a second
copy of the document's row. What only `markdowns` holds is how the
document was rendered: `renderer_version`, `render_unit_key`,
`content_hash`, `upstream_cursor` and `front`.

For 5 nodes `upstream_account` differs between the node and its row: the
node has one and the row has null. These are the Drive doc and its three
comment threads, and LinkedIn Skills. #2138 did not touch it.

**Fix:** `markdowns` keeps the render's own columns and drops the ones it
copies from the row. A node's kind and account are written once, on the
node, and its grid row is where the index copies them for the grid.

### 3. Containers are still copied onto every row, as text

\#2124 and #2135 stopped `data_nodes` from holding a copy of a container
under every document. `grid_rows` still holds one, in five columns:

| column | rows filled | distinct values | what it holds, by source |
|---|---|---|---|
| `conversation_name` | 1,071 | 200 | the document's title, on every item row |
| `account` | 454 | 7 | the email account, the Claude account, the Beeper bridge |
| `org_uuid`, `org_name` | 280 / 262 | 5 / 3 | the Slack workspace, the Discord server, the Claude org |
| `project` | 241 | 21 | the Claude Code project or GitHub repository; for Takeout, "YouTube" or "Google Voice"; for Facebook, "Messenger · filtered"; for SMS, "SMS Backup" |
| `channel` | 41 | 15 | the calendar, the address book, the YoLink device, the Garmin activity type, LinkedIn's "Connections" |

A column means a different thing in each source. Some of these containers
have a node: a Slack workspace, a Discord server, a Claude Code project, a
repository, a calendar, an address book, an email account. For those the
column only copies the node. The rest have no node: Takeout's products,
Facebook's Messenger folders, a YoLink device, a Garmin activity type. For
those the tree is missing a level that a person would expect to see.

**Fix:** carry the change #2124 began one step further. Each of these
containers becomes a node, and its column goes. `project:`, `channel:` and
`org:` then find rows by the name of a node above them.

### 4. A person is copied into every document that names them, and the copies differ

The render stores hold a whole `NormalizedContact` per person per document
in `source_contacts`: 261 rows for 119 distinct records. In Discord it is
72 rows for 17 people. The index keeps "each distinct record once" (#1999)
by comparing the JSON. So when two documents describe one person
differently, that person ends up with two records:

| source | key | record A | record B |
|---|---|---|---|
| `slack` | `U_PICARD` | three names, title Captain, email, `account: true` (carried by 4 documents) | one name, no email (carried by 2) |
| `claude-api` | `me:self` | with the account's email (6 documents) | without it (1) |
| `sms-backup-restore` | `me:self` | without the number (2 documents) | with it (1) |

This is what happened to containers before #2124. A document carries
whatever that one document knew about the person: one thread was rendered
with Slack's profile, another with only chat-common's baseline.

A person also appears in these other places:

- `grid_rows.contact`, `email` and `phone` hold a contact card's own fields,
  copied out of its record (23, 15 and 12 rows).
- `names` (160 rows) and `account_handles` (19 rows) are derived from the
  records.
- `NormalizedContact.groups` and `.members` name an address book's groups
  by display name. The same group is also a "Contact group" node with
  `filings` for its members. So "Senior Staff" is stored three ways: the
  raw `contact_group_members`, these lists of names, and the node with its
  filings.

`contacts.md` lists the record's fields but leaves out `account`, which is
set on 13 of the 119 records.

**Fix:** a source emits each person once, the way it now emits each
container once. That is one row per (`source_id`, `contact_key`), swept with
its render unit. A document refers to people by handle, which it already
does in `grid_rows.author_handle`, `sections.author_handle` and
`supplied_terms`. `document_contacts` then has nothing left to say that
those columns do not say already. `groups` and `members` go, and filings
say who is in a group.

### 5. A quarter of the grid is the storage report

278 of the 1,071 grid rows (26%) are Table and Store rows. They sit under a
"Storage report" document in every source, and are filed under
`source_id = 'datalib'`, while the report's own node is filed under the
source. The same numbers are also in the render stores'
`source_measurements` (278 rows). A newcomer counting what is in the
library finds that a quarter of it describes Datalib's own files, and that
it is held twice.

**Fix:** the storage report lives in `source_measurements` alone, or in one
place of its own outside each source's tree.

### 6. The diff sources' rows point at parents nobody emits

`slack-diff` and `tng_contacts-diff` hold 18 rows between them. The 8
documents among them have a `parent_uuid` that is neither a node nor a
row. The other 10 rows are items under those documents, so their chain up
the tree breaks one level higher. Neither source writes any `data_nodes`.
A newcomer's first `JOIN nodes ON parent_uuid` loses all 18.

**Fix:** a diff emits its containers, or its rows have no parent.

### 7. Email labels are kept three ways, and nest two ways

An email's labels are kept three ways:

1. as `filings` from a thread to a label node (11 rows);
2. as JSON text on each message, in `sections.labels`. This list includes
   "Starred" and "Important", which come from the raw `email_keywords`
   and are not nodes;
3. as `label` pairs in `supplied_terms`.

For JMAP, a label nests by the raw `mailboxes.parent_id`. For an mbox it
nests by splitting the name on `/`, and `parent_id` is null on every row.
A newcomer who reads `parent_id` expects to find the tree there.

**Fix:** the download fills `parent_id` for an mbox, so that render nests
labels one way. Starred and Important are either label nodes or not
labels at all.

### 8. Smaller things a newcomer trips on

- **A calendar exception sits beside its series, not under it.** "Senior
  staff briefing — Borg incursion" is a sibling of "Senior staff
  briefing". Only an edge labelled "Series: …" ties the two together. In
  a tree of containment it belongs under the series.
- **The top of a source is uneven.** Email has an account node above its
  mailboxes. Calendars and address books have none, although their raw
  stores have an `accounts` table. A repository has no owner node.
- **Two Notion discussions are both titled "Bridge Operations Handbook"**,
  after their page, so nothing in the tree tells them apart by name.
- **Beeper's kinds read "Google Chat Chat"**: the network's name, then
  "Chat".
- **Three cursor tables agree.** In the index, `source_cursors`,
  `contact_cursors` and `search_sources` hold the same commit for each of
  the 26 sources. The split is deliberate (#2052), but nothing in the
  tables says why.
- **`source_cursors.documents_applied` is 0 on every row.** It counts only
  the last pass, and a newcomer reads it as "nothing indexed".
- **Some columns hold numbers that stand for words, with no table to look
  them up:**
  - `edges.kind` and `terms.kind` are integers that stand for an enum.
  - `rows` copies three of `grid_rows`' columns (the row's uuid, its
    document and `is_document`) for `terms`, keyed by integer.
- **The contacts app's `labels.subject`** is a contact (`contact:<id>`) on
  some rows and a bare handle on others. Spam is spelled `label = 'real'`,
  `applies = 0`.

## The PRs since the read, measured against these tables

The re-check at `3ffc91f81` rebuilt `:ingested_tng` and ran the same
checks. Apart from the kinds, the tree it printed is the same as at
`4c028aa98`, row for row.

- **#2138, one constant per kind.** It removed the disagreement where it
  starts, in the code: a kind can no longer be typed as a string where a
  row or a node is built. It kept the three columns, though, and made
  `markdowns.kind` agree with the others instead of dropping it (§2). Two
  more things:
  - It renamed two kinds people search by. Perseus's `Chapter
    (perseus-grc2)` and `Section (perseus-grc2)` are now `Chapter` and
    `Section`, and an unknown Baby Connect entry's `Entry (<code>)` is now
    `Entry`. The PR says a saved `kind:"Chapter (perseus-grc2)"` search
    now finds nothing. AGENTS.md §"Keep a forward path for existing data"
    asks for an alias in that case, because a person typed the search. No
    alias was added.
  - Nothing checks its rule that only a crate's `kinds.rs` calls
    `Kind::interned`. Today no code outside tests breaks it.
- **#2137, one route for the Library tree.** Each level of places is now
  read from `nodes` on the server, which is what this audit says the tree
  is. The top level, though, puts the contacts app's labels beside the
  sources, and in TNG that shows one group in two places:
  - "Senior staff", a label on 7 contacts in the contacts app's store,
    added by `tests/fixtures/curated/curate_tng.py`;
  - "Senior Staff", a "Contact group" node under `tng_contacts`, with 2
    `filings`.

  Who is in a group is kept in `filings` for a source's group and in
  `labels` for a person's. The tree draws the two differently. That is
  §4's third copy of a group, now on screen.
  - The route names a place by its name, else the first line of its text,
    else its kind. It needs the fallback because 3 nodes have no name: the
    two Notion discussions and one Drive comment thread (§8).
- **#2134, the chip menu.** It changes the UI only and touches no table.

## What reads clearly

- **The raw stores** mirror upstream: one table per kind of record, with a
  `_bookkeeping` sidecar beside each. The columns that are always null
  there, mostly Beeper's and WhatsApp's, are upstream's own columns, kept
  as the mirror promises.
- **`nodes` with `filings`** is the tree, and nothing else is needed to
  read it. Every source now emits each container once (#2124, #2128,
  #2135). Every row in the index has a parent inside the tree, except the
  diff sources' rows (§6).
- **The contacts app's store** (`contacts`, `handles`, `fields`, `labels`,
  `not_linked`, `me`, `photos`) reads as what a person decided, one table
  per kind of decision.

## The simplest shape, for comparison

```
nodes(uuid, source_id, kind, name, parent_uuid, sort_key, is_place,
      read_together, upstream_*)          -- every container and document, once
filings(node_uuid, under_uuid)            -- what else a node is in
grid_rows(uuid, markdown_uuid, parent_uuid, kind, author_handle, times, …)
                                          -- items, and a row per node
people(source_id, contact_key, record)    -- each person once per source
person_handles(source_id, contact_key, handle)
```

Findings 1 to 4 are each a step from today's tables toward this one. Each
changes only derived stores: it costs a re-render and a re-index, and no
raw store needs a migration.
