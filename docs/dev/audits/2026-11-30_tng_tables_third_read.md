# Audit: the TNG library's tables, third read, 2026-11-30

A dated record, not reference. It asks again what
[`2026-11-29_tng_tables.md`](2026-11-29_tng_tables.md) asked: could
someone who has never seen Datalib open the TNG library's stores, read
the tables, and understand the system without a diagram? This read was
made at `a3383b444`, after the Library tree work (#2140 to #2154) and
#2141, which gave a data node one owner. Read the tables and the code
before repeating a finding as current.

**The short answer is still no.** The tree reads cleanly once you know
where to look. A newcomer is slowed down by these four things, in order:

1. one table kept twice;
2. one wide table holding four kinds of row with nothing to say which;
3. columns whose meaning changes from source to source;
4. the same fact written in three to five places.

## How it was read

- `bazelisk build //tests/fixtures:ingested_tng
  //tests/fixtures:ingested_tng_search_index` made the library. Every
  store in it was turned into plain SQLite
  ([`doltlite.md`](../doltlite.md#getting-the-data-out-export-to-plain-sqlite)).
  That is 93 stores, 1,034 tables and about 48,000 rows:
  - 24 raw stores, with their blob stores;
  - 26 render stores;
  - 4 time-series stores;
  - the grid and search index;
  - the three curated stores (contacts, problem mutes, and Home, new
    since the last read).
- The checks from the first read were run again on the grid index: the
  containment tree, the up-pointers, the copies.
- **Three agents read the tables with no other context.** Each was given
  only the SQLite files, told not to open any code or docs, and asked to
  explain the system from the tables and list every place they had to
  guess. One read the grid and search index, one the 26 render stores,
  and one the raw, curated and time-series stores. Every finding below
  was checked again against the tables, and where it names a cause,
  against the code.
- Two of their findings were wrong, and are left out. Both came from the
  raw-store reader, which could not see the index or the render stores:
  - It said the three problem mutes match no problem. They match rows in
    the claude-api, slack and whatsapp render stores.
  - It said Home's links point at nothing. All four `datalib:node/` links
    name rows in the index's `nodes`.

Some odd values come from the fixture build, not from Datalib, so they
are not findings:

- `_datalib_meta.git_hash` is `unknown`;
- `source_cursors.indexed_at_utc` is in 2369, the run's pinned clock;
- `search_index.sqlite` repeats every table of `backend_index.sqlite`.

## Changed since the second read

| what | before | now |
|---|---|---|
| a node with several owners | `data_nodes` was keyed by owner and node, and `nodes.rs` picked among owners | #2141: keyed by the node's uuid; a second owner is refused by name |
| three things called "Senior staff" in the Library tree | the vCard group, the contacts app's label and a Home folder shared the name | #2154: the label is "Senior staff (Datalib)" and the folder "Senior staff folder"; see §9 |
| images in Claude Code and Codex sessions | base64 inside the raw record | #2142: in the blob store, with a ref in the record |

## Still open from the first read

Each is described in [`2026-11-29_tng_tables.md`](2026-11-29_tng_tables.md);
the numbers here are this read's.

| § there | finding | now |
|---|---|---|
| 1 | five up-pointer columns, three of them one value | on 824 of 826 items `conversation_uuid` = `markdown_uuid` = `read_uuid`; on all 208 documents both are the row's own uuid |
| 2 | `markdowns` copies its document's grid row | kind, title, both times, provider and item count equal on 208 of 208; `upstream_account` differs between node and row on 5 |
| 3 | containers copied onto rows as text | `conversation_name` 1,084 rows, `account` 454, `org_*` 280, `project` 247, `channel` 41 |
| 4 | a person copied into every document | 264 `document_contacts` rows for 120 records; still two records each for slack `U_PICARD`, claude-api `me:self` and sms `me:self` |
| 5 | the storage report is a quarter of the grid | 284 of 1,084 rows; the same 284 are in the render stores' `source_measurements` |
| 6 | the diff sources point at parents nobody emits | 18 rows; 8 documents with no node, 10 pieces under them |
| 7 | email labels kept three ways, nested two ways | unchanged; `mailboxes.parent_id` is still null on all 5 mbox labels, which nest by `/` in their names |

## New this read, most important first

### 1. `nodes` and `data_nodes` are one table, kept twice

After #2141, a node has one owner and `nodes` is written from its one
`data_nodes` row. In the grid index the two tables now agree on every
row and every shared column: 253 of 253, on all 13 columns. The only
column `data_nodes` adds is `owner_uuid`, which is the node's own uuid on
250 rows. The other 3 are the Google Doc's comment threads, owned by
their Doc. `grid_rows.md` says "Every reader reads `nodes`".

A newcomer finds two tables with the same rows and has to work out that
one is the other.

**Fix:** in the index, one table. `nodes` gains `owner_uuid`, and
`data_nodes` stays only in the render stores, where each owner's rows
are replaced as its document is.

### 2. `grid_rows` holds four kinds of row, and no column says which

Its 1,084 rows are:

| kind of row | rows | how a newcomer can tell |
|---|---|---|
| a piece of a document (a message, a reaction, a tool call) | 566 | `is_document = 0` and `markdown_uuid` set |
| a document | 184 | `is_document = 1` |
| a container that is no document (a channel, a folder) | 50 | `markdown_uuid` null |
| the storage report: 24 reports, 41 stores, 219 tables | 284 | `source_id = 'datalib'` |

"Table" is the commonest `kind` in the grid. The storage rows look like
data: `conversation_name` is "slack storage", and `entire_chat` is a
`/chat/` link.

The 24 storage reports also name two different sources:
`grid_rows.source_id` says `datalib`, while `markdowns.source_id` and
`nodes.source_id` name the source measured. So `markdowns` and
`grid_rows` agree on `source_id` for 184 of 208 documents.

**Fix:** with the first read's §5 (the storage report lives in
`source_measurements` alone), the grid is pieces, documents and
containers. A row's role can be one column, or follow from which table
it is in.

### 3. Columns whose meaning changes from source to source

A newcomer reads a column's name, then finds it holding something else:

- **`channel`** is null on every Slack and Discord row. Its 41 values
  are a calendar, an address book ("Borg", "Maquis"), a Garmin activity
  type or device ("Running", "Forerunner 265"), a YoLink sensor
  ("deck_12_water_main"), and Facebook's and LinkedIn's lists ("Friends",
  "Connections").
- **`project`** holds a repository, a Takeout product ("Google Voice"),
  a Messenger folder ("Messenger · filtered") and an account id. In
  google-takeout it equals `source_label` on 65 of 65 rows.
- **`org_uuid`** holds Slack's team id `T_NCC1701D` and Discord's
  snowflakes, neither of them uuids.
- **`entire_chat`** is `/chat/<markdown_uuid>` on 1,011 rows,
  `/contact/<uuid>` on the 23 contact cards, and empty on the 50
  containers.
- **`item_count`** counts messages on a document, is 1 on a piece, and
  counts rows on a storage "Table" and files on a "Source Size".
- **`render_unit_key`** is a document's uuid on 160 of 208 documents,
  and otherwise an upstream id (`enterprise-d/holodeck!18`), a 64-hex
  hash (PDFs), another document's uuid (8 Garmin documents share the
  Weight document's), or a phrase ("accounts and mailboxes") on a node
  that owns itself.
- **`source_contacts.contact_key`** is a handle in every source but
  `tng_contacts`, where it is `<address book>#<uid>` (`Bridge#tng-riker`).
- **`author`** also holds "Description", "Custom instructions", a file
  name and "1 person".

**Fix:** finding 3 of the first read, carried through: each container is
a node, and these columns go. What is left gets a name that says what it
holds: `entire_chat` becomes the page a row opens, and the others are
split where they hold two things.

### 4. A stamp in `Z` gets `created_offset = '+00:00'`

AGENTS.md §"Timestamp convention" says `Z` means the clock is unknown and
`+00:00` means it was UTC. Of the 982 rows with a `created_at`, 630 end
in `Z`, and every one of them has `created_offset = '+00:00'`.
`split_record_stamp` (`datalib/backend/time/src/lib.rs`) writes the
offset with `rfc3339::offset_text`, which always writes a signed
`HH:MM`, so a `Z` stamp's unknown clock comes out as `+00:00`.
`written_offset_secs`, a few lines above it, returns `None` for a `Z`
stamp. So the index's derived column says "UTC" for a time whose clock
was unknown, and a newcomer reading the two columns gets two different
answers.

**Fix:** `created_offset` is null (or `Z`) for a stamp in `Z`, as
`written_offset_secs` already decides. The same goes for `modified_*` and
`touched_*`.

### 5. A document's header is kept in up to five places

A document's title, times and kind are in:

1. `markdowns`' columns;
2. the `markdowns.front` JSON;
3. the YAML header at the top of the page. This is a `drawings` row for
   127 documents and a `sections` row for the other 81 (contacts and
   storage reports);
4. `nodes`;
5. `grid_rows`.

These do not all agree. `markdowns.title` differs from the `front` title
on 20 of the 208 documents, 13 of them Slack's. In Slack the column holds
"#ten-forward" and `front` holds "#ten-forward: Anyone up for poker
tonight?". The keys in
`front` differ by source (`created_at`, `created`, `start`; `source_id`,
`source`).

Three columns are called `content_hash`: in `markdowns`, in `grid_rows`
and in the search index's `search_documents`. No two of them are equal
for the same document (0 of 208), and nothing says what each one hashes.

**Fix:** with the first read's §2, `markdowns` keeps what only the render
knows. Each `content_hash` is renamed for what it covers, or goes.

### 6. Numbers that stand for words, with no table to look them up

- `edges.kind`: 1 is a reply in one document (14 rows), 0 a link between
  documents (the 2 calendar series edges).
- `terms.kind`: 15 values over 3,456 rows. A newcomer decoded them only
  by matching them against `grid_rows.supplied_terms`, which spells the
  same facts as words. Kind 5 holds both `account` (454) and `channel`
  (41).
- `document_contacts.page`: 1 on the 18 rows where the document is the
  person's own card, 0 on the 246 where the document only mentions them.
- A time-series chunk's `encoding`.

`AGENTS.md` lists `EdgeKind` and `SearchTermKind`, so the code knows the
words. The tables don't.

**Fix:** store the word, or add a lookup table for each enum that the
index writes from the enum.

### 7. A contact card's photo is kept twice, and nothing links the copies

The download decodes a vCard's inline `PHOTO` into the source's blob
store (`contacts/src/ingest/photo.rs`). It also keeps the card's text,
base64 and all, as the record's payload. In TNG, 4 of the 12 cards carry
a photo (18.5 KB of payload), and the blob store holds 6 images. No
column names which card's photo is which hash: the render finds it by
decoding the card again and hashing the bytes.

#2142 did the opposite for Claude Code and Codex: the image goes to the
blob store and the record keeps a ref. A newcomer looking for where a
contact's photo is finds two places, and no row linking them.

**Fix:** as #2142: the card's payload keeps a ref where the base64 was,
on a ladder rung.

### 8. A group is kept five ways, and the names now carry who owns them

"Who is in this group" has five answers in TNG:

1. The vCard group is itself a card (`tng-senior-staff`), with its 2
   members in `contact_group_members`.
2. `contact_categories` puts the 4 cards that have one in
   `myContacts`.
3. The address book is a group of its own.
4. The contacts app's `labels` puts "Senior staff (Datalib)" on 7
   contacts and leaves out one handle.
5. Home's "Senior staff folder" is a folder with nothing in it.

#2154 told the three "Senior staff"s apart by writing the owner and the
kind into the name: "(Datalib)", "folder". A newcomer reads that as part
of the name. `docs/dev/plans/labels_as_folders.md` proposes making a
label a Home folder, which would join items 4 and 5. Items 1 to 3 are
upstream's.

### 9. Smaller things a newcomer trips on

- **A reaction's row sits under its document, not its message.** In
  Slack all 7 reaction rows have the thread as `parent_uuid`. The
  message reacted to is named only inside `upstream_id`
  (`C_BRIDGE#…#thumbsup#U_RIKER`).
- **`upstream_id` is not unique within a source.** A thread and its
  first message share one, as do a Discord channel and its chat. A join
  needs `upstream_entity_kind` too.
- **One upstream kind, two row kinds.** A Claude `tool_result` is a
  "Tool Call" row in claude-api (15 rows) and a "Tool Result" row in
  claude-code and codex.
- **A problem mute names no store.** `mutes.problem_uuid` is the whole
  reference. Each step keeps its own `problems`, so the problem it
  mutes is in one of the 55 files in TNG that have that table.
- **`held_version`** on the raw stores' `_bookkeeping` tables takes
  each source's own version token, so it holds:
  - ISO stamps in three spellings;
  - a date;
  - a 64-hex digest;
  - a Drive revision number;
  - a Slack ts;
  - a ChatGPT epoch;
  - in Claude, a stamp followed by a title.

  Nothing in the table says what it is compared with. `attempt_count`
  reaches 4 with `last_error` null, so it counts fetches, not failures.
- **`read_marks` is used differently by each source:** Slack fills only
  `read_through`; email, Signal and SMS only `read`. `muted` is in email
  alone and always 0.
- **Raw containment is stored seven ways**, which matters less because
  most of it is upstream's shape: email's names split on `/`, Drive's
  `payload.parents`, Discord's `parent_id`, Notion's `parent_type` and
  `parent_id`, Facebook's thread id inside the message id, a Takeout
  file name, Home's `parent_uuid`.
- **`contacts.md` is out of date in two places:**
  - its glossary says the index stores source contacts in
    `source_contacts`, but the index's table is `contact_records`
    (`source_contacts` is the render stores');
  - its list of a record's fields leaves out `account`.
- **Always empty in TNG:** `grid_rows.image`, `latitude`, `longitude`
  and `h3`, `sections.tags`, and `source_photos` in every store. The
  Lightroom fixture, not read here, may fill some of them.

## What reads clearly

- **Home's store** (`entries(uuid, parent_uuid, name, target)`) reads
  as a directory at first sight. It is the clearest table in the
  library.
- **The raw stores' own additions** read cleanly once seen:
  - `cas_objects`, with its length check and content type;
  - the `_bookkeeping` sidecars;
  - `problems.sample`, in plain English;
  - the `<x>_at_utc` and `tz_offset` pairs.
- **The curated contacts store's decisions:** `linked_how`,
  `decided_how`, `agent`, `reason` and `confidence`.
- **The search chain joins without loss:** a section to its full-text
  row (676 of 676), and a section to its grid row (561 of 561).
- **`render_inputs`** says which raw rows fed which document.
- **Handles** (`email:`, `tel:`, `slack:T/U`, `me:self`) explain
  themselves.

## What would make the test pass

The first read's sketch of the simplest shape still holds. Ordered by how
much each removes:

1. one `nodes` table in the index (§1);
2. the storage report out of `grid_rows` (§2, and the first read's §5);
3. each container a node, and its text column gone (§3, and the first
   read's §3);
4. a person once per source (the first read's §4);
5. `markdowns` holding only what the render knows (§5, and the first
   read's §2);
6. words where numbers stand for them (§6).

Items 1 to 6 change only derived stores. §7's photo ref is a raw change
and needs a ladder rung. §4's offset is a one-line fix and a re-index.
