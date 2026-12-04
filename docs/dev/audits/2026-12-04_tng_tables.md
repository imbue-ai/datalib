# Audit: every row of the TNG library, read by a newcomer, 2026-12-04

A dated record, not reference. It reads every row of every table in the
TNG library, the curated stores included, to answer the question the
[2026-11-29 audit](2026-11-29_tng_tables.md) asked: could someone who has
never seen Datalib open these tables and understand the system with no
diagram? It also checks the keys and the indexes, and whether the TNG
content helps a reader or gets in the way. The read was made at
`bb491f20a`, after the containers-as-nodes work (#2241, #2254, #2260,
#2270). Read the tables and the code before repeating a finding as
current.

**What was read.**

- `bazelisk build //tests/fixtures:ingested_tng` made the library. Every
  store it makes was exported to plain SQLite and read:
  - 25 raw stores and 19 blob stores
  - 27 render stores
  - 4 time-series stores
  - the grid and search index, and the inference cache
  - the curated stores: contacts, annotations, home and problem mutes
- That is 81 files, about 1,030 tables and 25,800 rows (47,680 on
  Nov 29; the storage report's rows are gone).
- Every column was profiled: how many rows fill it, how many values it
  takes, its commonest values.
- The containment tree was printed whole from `data_nodes` and
  `grid_rows`, and every row was checked against its parent chain.
- Every raw store was read row by row, with JSON payloads decoded, in
  three groups (chats; AI and developer tools; files and devices).
- Every implied foreign key was checked by a query.

**How far to trust it.** The numbers are this corpus's. "Every row" means
a query checked it, not an eye. Nothing was measured on a real library.
Three findings (§1, §13's path leak, the Slack clock in §14) were
confirmed in the code as well as the rows.

## Fixed since Nov 29

Each of these was checked by a query at `bb491f20a`.

- **One node table.** `data_nodes` replaced `nodes` and the per-source
  container tables. The tree is consistent: no row points at a parent
  that does not exist, every node has a grid row, all 232 documents are
  nodes, and a node and its row agree on kind, sort key, `read_uuid`,
  `place_uuid` and upstream id.
- **Containers are no longer copied onto rows as text** (#2254): the
  container columns and `entire_chat` are gone from `grid_rows`.
- **The diff sources emit their containers** (old §6).
- **`documents` replaced `markdowns`**, and the hashes are named for
  their algorithm (`body_hash_blake3`, `text_hash_blake3`).
- **The offset columns are dropped** from the index's tables.
- **`edge_kinds` and `term_kinds` name the integers** in `edges.kind`
  and `terms.kind`.
- **The storage report is gone** from the grid (old §5).
- **One contact record per card.** `contact_records` holds 62 rows for 62
  cards, and `document_contacts` pairs each document with one card.

## Still open, most important first

### 1. A bug: every successful fetch writes its clock offset into `last_attempt_at_utc`

`record_object_bookkeeping` (`datalib/backend/etl/src/doltlite_raw.rs`)
prepares, for a fetch with no error, `VALUES (?, ?, 1, ?, NULL, ?)`: four
placeholders, for the id, `fetched_at_utc`, `last_attempt_at_utc` and
`tz_offset`. It binds three: the id, the time, and the offset. So
`last_attempt_at_utc` holds `+01:00` and `tz_offset` is NULL. The failure
branch binds four values and is right.

- **379 sidecar rows in 11 raw stores** have it: Garmin's 304, ChatGPT,
  Claude, Discord, GitHub, GitLab, Drive, Granola, Notion, Slack.
- Live libraries have it too. Nothing is lost: on a success the attempt
  and the fetch are one moment, so a rung on each store's ladder can copy
  `fetched_at_utc` into `last_attempt_at_utc` and put the offset back.
- No test caught it because `store_diff` redacts `last_attempt_at_utc`.
  The fix wants a test that reads the column back after a clean fetch.

Two more bookkeeping faults ride along:

- **`attempt_count` counts one clean fetch two or three times**: Granola
  meetings, Notion pages and Drive files say 2, Notion's `tree` says 3,
  after one run with no error. The writer stamps the sidecar and
  `owed::hold` counts the attempt again. A reader takes 2 to mean "failed
  once, then worked".
- **The sidecar rule has exceptions the README does not name.**
  `etl/README.md` says "every object row gets a sidecar row". Beeper (0 of
  6 tables), WhatsApp (0 of 13), most of Facebook (1 of 18), Claude's
  `cowork_events` and Notion's `self_identity` have none. Either they get
  one or the README names the opt-out (it names only the bulk path).

### 2. Every node is stored twice in the index, and the copies already disagree

A container or a document has a row in `data_nodes` and a row in
`grid_rows`, and the two repeat ten columns: kind, name, parent, sort key,
`read_uuid`, `place_uuid`, the three `upstream_*` columns and `source_id`.
`data_nodes` adds only four: `owner_uuid`, `search_key`, `read_together`
and `is_place`. (A third copy, the `rows` table, repeats `grid_rows`'
uuid and document as integers; its 911 rows all agree.)

The copies have started to drift:

- **The 3 Drive comment threads** are named for their quote in
  `data_nodes` and have no name in `grid_rows` (#2270 reached only the
  node).
- **`upstream_account` differs on 5 nodes** (the Drive doc, its 3
  threads, LinkedIn's Skills). This was open on Nov 29 too.

**Proposal.** One table per thing. The four node-only columns become
`grid_rows` columns (empty on an item), and `data_nodes` goes; or
`data_nodes` keeps the tree and `grid_rows` stops repeating it. The first
keeps the grid's single SELECT. Either way a node's name is written once.

### 3. A document's front matter still copies its containers

#2254 took the containers off `grid_rows`, but `documents.front`, the
facts drawn at the top of a document, still carries them as text:

| key | documents | what it holds |
|---|---|---|
| `display` | 128 | the document's name, always |
| `chat_uuid` | 128 | the document's uuid, always |
| `account` | 91 | the account the source signs in as |
| `source_id` | 87 | the source |
| `group` | 67 | the contact's address-book group |
| `project` | 47 | Facebook Messenger, "SMS Backup", a Takeout product, a Beeper account id |
| `calendar` | 9 | the calendar |

On 6 documents the front matter's name is not the row's name: a Notion
comment thread carries its page's name, a Claude project is "Claude
Project · X", a Codex sub-agent's is "Data", a Claude Code subagent's is
cut short. The same front matter spells a time five ways: `created`,
`created_at`, `updated_at`, `modified_at`, `last_edited_at`.

**Proposal.** Front matter holds only what neither the row nor the tree
holds. Drop the seven keys above from the chat, contact and calendar
renderers (`chat-common/src/render.rs`, `contact-common`,
`calendar-common`), drop `account` and `project` from `NormalizedChat`,
and pick one key per time. A render-store change, so a re-render.

### 4. A render store's `sections` copies its item rows, and disagrees with them

Each render store's `sections` table lays a document out block by block,
and repeats the author, author handle and time of the grid row each block
is. They differ: author on 113 blocks, handle on 85, time on 70. The
reason is that `sections.author` is not an author. It is the heading
drawn over the block: "Description", "Custom instructions", a file name.

- **Reactions are stored twice**: as 44 item rows with no block of their
  own, and as JSON in `sections.reactions`.
- **`sections.tags` is never filled** (0 rows in 27 stores).
- **4 render units in `render_inputs`** have no document and no node.
- **`source_id` is one value in every table of a per-source store.**

**Proposal.** Rename `sections.author` to what it is (`heading`), drop
the columns the item row already holds, choose one home for reactions,
and drop `tags`.

### 5. People are written down four ways in the index

- **`grid_rows.contact` equals `grid_rows.name`** on all 67 contact rows.
- **`grid_rows.people` (JSON) copies `row_people`**, and
  **`supplied_terms` (JSON) copies `terms`**.
- **`row_people` role `author` (493 rows) copies `grid_rows.author` and
  `author_handle`.**
- **`row_people` role `account` (80 rows)** puts the source's account on
  every document. `account_handles` already holds it once per source.
- **Two words for who is in a conversation**: `supplied_terms` says
  `participant` (218, rolled up from the items' authors) and `row_people`
  says `member` (41). Poker Night has participants and no members.
- **`document_contacts` is now strictly one to one** (62 documents, 62
  cards, each document the card itself). It could be a column.
- **The render store and the index name one table two ways**:
  `source_contacts` and `source_contact_handles` there,
  `contact_records` and `contact_record_handles` here. The cursor is
  `render_cursor` there and `source_cursors` here.

**Proposal.** Keep the normalized tables (`row_people`, `terms`) and
drop the JSON copies and `contact`. Pick one word for the people in a
conversation. Give a table one name wherever it is copied.

### 6. Three tables hold one commit per source; one file copies another

- `source_cursors`, `contact_cursors` and `search_sources` each hold the
  render-store commit the index last read, per source.
  `search_sources.documents_applied` is 0 on every row.
- `problems` (empty) and `step_problems` (18 rows) have one shape. One
  `step_problems` sample is the bare word "int".
- **The inference cache's `search_chunked` is `search_documents`** from
  the index file, 232 rows of 232; its `search_sections` (774) copies the
  render stores' block layout. The vectors and chunks agree (632 vectors,
  634 chunks).

**Proposal.** One cursor table. Say in `search_index/README.md` why the
inference cache needs its own copy of the document list, or read it from
the index.

### 7. Names a newcomer trips on

- **A third name for a source.** `source_label` sits beside `provider`
  and `source_id` and holds a product for Takeout ("Gemini"), a network
  for Beeper ("Beeper:Signal") and a title-cased id for contacts ("Tng
  Contacts Diff Contacts").
- **Names that are whole messages.** A ChatGPT chat's name is 1,061
  characters (its first message); Claude Code's run to 103, Codex's 94,
  LinkedIn's 89.
- **Kinds are cased two ways**: "GitHub repository", "Shared drive",
  "Address book", "Granola meeting", beside "Discord Server", "Slack
  Workspace", "Email Account".
- **Kinds that say the wrong thing**: "Google Chat Chat"; Claude's tool
  results are "Tool Call" where Claude Code's and Codex's are "Tool
  Result"; ChatGPT's custom instructions are a "Tool Call" by "System".
- **`search_key` "project"** is Facebook's inbox and group and Takeout's
  product; a calendar and an address book have none.
- **Beeper's Slack chat is "#bridge"**, though #2241 dropped the `#`. A
  Discord channel holds a chat of the same name ("bridge" in "bridge").
- **Term kind 5 is missing** from `term_kinds`, with nothing to say why.

### 8. No single rule orders the items in a document

- `message_index` is empty on the 44 reactions, repeats inside the Drive
  doc, and disagrees with `sort_key` order in 5 documents.
- 54 pairs of items tie on `sort_key` inside one document, and `sort_key`
  is `''` on 174 rows.

**Proposal.** `sort_key` is the order, unique within a document; drop
`message_index` or define it as the rank of `sort_key`.

### 9. Time is spelled two ways, and the build's clock leaks into a pinned library

- **UTC is written `Z` in the index's `_utc` columns** and `+00:00` in
  `source_cursors`, `_datalib_meta` and the curated stores. AGENTS.md
  says `Z` means the clock is unknown, so a stamp we mint must not end in
  `Z`.
- **The fixtures README says "the pipeline pins its clock"** to
  2369-04-15. Most stamps are the build's wall clock instead (2026-12-04,
  `+01:00`): sidecars, `problems`, `ingested_files`, `sync_runs`,
  `_datalib_meta`, the index and the curated stores. A few are pinned:
  `sync_scope_state`, Slack's `coverage_checked`, ChatGPT's `me` sidecar,
  YoLink's and the PDFs' sidecars. So one store can say it was fetched
  in 2026 and swept in 2369. `record_object_attempt` calls `now_local()`
  rather than the run's now (`DATALIB_DAG_NOW`).

**Proposal.** Write UTC as `+00:00` in every `_utc` column; pass the run's
now to every stamp a step writes, or correct the README.

### 10. Keys and indexes

- **No table declares a foreign key.** Every one implied was checked, and
  all hold but the ones in §13. That is a choice worth one line in
  `store_meta/README.md`, so a reader stops looking for them.
- **Declared lengths are not enforced and do not agree**: `kind` is
  `VARCHAR(32)` in `grid_rows` and `VARCHAR(64)` in `data_nodes`; a uuid
  is `VARCHAR(96)`. Several raw `payload TEXT` columns hold JSONB blobs
  (Discord, Signal, Slack, SMS, Facebook).
- **Redundant indexes**: `grid_rows_by_document` is a prefix of
  `grid_rows_in_document` (the outgoing-links query names it with
  `INDEXED BY`, so it moves with the query); in raw stores
  `ics_objects_by_calendar`, `contacts_by_addressbook`, Discord's
  `messages_by_channel` and Signal's `chats_by_recipient` (which indexes
  a copy of the key).
- **Promoted columns with no index**: SMS `conversation_key`, Voice's
  `conversation_key`, `kind` and `folder`, YouTube's `video_id`. And 16
  raw indexes are named by no `INDEXED BY` (`pages_parent`,
  `discussions_by_mr`, …): unused, or relied on silently.
- **`reply_to` edges are written and never read.** All of them point
  within one document, and the app reads only `link` edges
  (`list_outgoing_edges`).
- `grid_rows.md` says no index finds a container's children;
  `grid_rows_by_parent` does. The doc is stale.

### 11. The tree's shape

- **A source has no node of its own.** 104 nodes sit at the top; a
  source's top is whatever it emits (Garmin: 9 loose documents).
  Facebook's "Comments" and "Reactions" are top-level documents.
- **Garmin**: a Device item sits under the "Garmin Weight" document;
  the "Garmin Day" items have no `created_at`.
- **A PDF at three paths shows at two.** `captains_log.pdf`,
  `archive/captains_log_copy.pdf` and
  `archive/2364/stardate_41153/captains_log.pdf` are one file. Its node
  is in `stardate_41153`, filed under `archive`, and nothing records the
  top-level copy: a filing needs a node to be under. The `holodeck`
  folder is empty because its two PDFs have no text, which a `problems`
  row says.
- **Two "Senior staff" groups**: the vCard group holds 2 members; the
  Annotations label "Senior staff (Datalib)" holds 7.
- **Email labels hold no threads in the tree**, only filings; "Missions"
  is a label with children and no messages.

### 12. Columns that are provider-specific or never filled in TNG

- `notion_page_uuid`, `notion_block_uuid` and `git_sha` are one
  provider's columns in the union table. The `container` term kind is
  used only by Notion's page uuids (5).
- `image`, `latitude`, `longitude`, `h3` and `source_photos` are empty:
  TNG has no photo source and no geocoded place, though Takeout's Maps
  pins and My Maps placemarks have coordinates.
- Raw tables TNG never fills: every remote-media table, GitHub's,
  GitLab's and Notion's attachments, Drive's `revision_exports`, ChatGPT
  projects, Slack's `involving` and blob store, Signal's `account`.

### 13. Raw stores: rows that point nowhere, and a path that should not ship

- **The build machine's home directory is in the library.** The bazel
  sandbox path (`/Users/<builder>/Library/Caches/bazel/…/sandbox/…`) is in Calendar's and Contacts' `accounts.server_url`,
  Calendar's `sync_runs.config`, PDF's `pdf_scan_meta.abs_root`, Signal's
  `ingested_backups.snapshot_dir`, and 9 PDF `grid_rows.source_url`. The
  stores change with the sandbox number, and the sample library a release
  publishes carries the CI runner's path.
- **Rows that point at nothing**:
  - PDF's `problems` names `pdf_paths:holodeck/corrupt.pdf`, which has
    no row.
  - Claude conversation `c0000004` belongs to account `00000003`, not in
    `users`; 2 of 26 Claude Code records reply to a line the download
    drops.
  - Slack's `U_TROI` reacts and is not in `users`; Discord's webhook
    author and Beeper's Google Chat bot are not users or participants.
  - Discord's `internal-affairs` has a last message and no messages,
    coverage or problem row.
  - Granola says a transcript exists and stores none, with no problem
    row.
- **Drive's blob `refs` keeps one row for three captures.** It is keyed
  `(edge, ref)` and the ref is the literal `native.json.gz` for every
  document, so `/ref/capture_parts/native.json.gz` serves whichever was
  written last. Rung 1 of Drive's ladder fixed this for images only.
- **`refs` finds edge tables by their shape.** Garmin's
  `garmin_activity_files` lacks the `blake3` check, so its 2 blobs have
  0 refs; Contacts has 6 photos and 0 refs.

### 14. Raw stores: payloads that are not upstream's, and facts kept many times

- **Some payloads are Datalib's, not upstream's**: SMS drops 14 XML
  attributes and adds 7 of its own; YoLink's rows are
  `{"Time", "_fixture", <metric>}`, not the CSV line `INGEST.md`
  describes; Claude Code's and Codex's `transcripts.payload` is a
  summary; Claude adds `account` and `_source` to what claude.ai sent.
- **One fact, many copies**: an email's hash 8 times per email; Claude's
  org name 16 times; a Notion page's edit time 7 times and `tree`
  repeats `pages`; a PR's `updated_at` 4 times; Discord keeps a whole
  user object in the volatile sidecar of 111 of 112 messages, including
  Picard's phone number, which is nowhere else and so never shows in a
  diff. My Maps puts the whole map on every placemark.
- **One key, two values in one row**: Signal's `chat_items.author_id`
  is Datalib's key and `payload.author_id` the backup's integer (13 of
  13 differ). Codex's `transcripts.rel_path` starts `sessions/` and
  never joins `ingested_files.rel_path`.
- **One idea, many spellings across stores**: a chat is `threads`,
  `chats`, `chat`, `channels`, `conversation_key`, `messenger_threads`
  (and Beeper's `threads` is Slack's `channels`, while Slack's `threads`
  are reply threads); a time is `when_ts`, `start_time_gmt`, `ts_ms`,
  `received_at`; a size is `size`, `size_bytes`, `byte_len`; the blob
  edge table has seven names (`media_blobs` holds no bytes); the
  account is `me`, `users`, `self_identity`, `account`.
- **Slack's messages are dated 43 days after now.** Every `ts` is
  2369-05-28 while the messages' own fallback text says April 15; the
  fixture's arithmetic is off (2369-04-15 is `12600230400`).
- **Garmin's daily table is almost empty**: 293 of 300 rows are JSON
  `null`, and the run's FIT file is dated 2021.

### 15. Curated stores

- **Contacts**: the `labels` table is empty and unused (labels moved to
  Annotations); `not_linked.contact_name` copies `contacts.name`;
  `stopped_working_by` is the text `'2364'`; `contacts.agent` is never
  filled; Riker's photo is a 74-byte placeholder.
- **Three words for one idea**: `linked_how` (contacts),
  `decided_how` (annotations), `muted_how` (mutes).
- **Annotations**: label names end in " (Datalib)"; the label "Real" with
  value 0 means spam, a double negative; `value` is 1/0 for a filing,
  1–5 for stars and ±1 for a pick; `shown_as` is used once; a table named
  `once` is a migration journal; targets mix `datalib:` links with
  `mailto:` and `tel:`, while handles elsewhere are `email:`.
- **Home**: "Senior staff folder" is empty.

## The TNG content: what would make it explain itself

The README says Picard owns the library and is "me". The data says
otherwise often enough to confuse:

- **"Me" is four people.** ChatGPT and LinkedIn are Data's (the README
  names ChatGPT only). The Takeout is Picard's chat and Riker's Voice
  ("Riker out." is `is_me`). SMS's owner is `+1 202-555-0100`, who texts
  "Picard" at the number WhatsApp gives the owner. The curated `me` is
  Picard.
- **One officer, many addresses.** Picard has about six emails across
  `.starfleet`, `.starfleet.test`, `.starfleet.invalid`, `.test` and
  `starfleet.gov`, and three phone numbers; Riker five emails, Geordi
  four; Worf's number differs between Voice and contacts; Riker's Signal
  ACI is dashed in Beeper and not in Signal. Two Slack team ids
  (`T1701D`, `T_NCC1701D`).
- **Six eras.** 2024 (Discord, explained by a "temporal rift"; Beeper,
  unexplained), 2025–26 (Takeout, email, calendar), 2364 (Codex,
  Signal, WhatsApp, Voice, PDFs), 2369 (most), 2370–71 (ChatGPT; Worf's
  contact), after the pinned now. An email is "Stardate 80124.1".
- **Real domains for made-up places**: `riker@enterprise.org`,
  `risa.tourism`, `.earth`, `starfleet.gov`, Slack's link to
  memory-alpha. The Maps photo has latitude and longitude swapped; My
  Maps puts Risa in San Francisco.
- **Test intent in the story**: "Poisoned: a message with an unreadable
  stamp".

Suggestions, in order of how much they would help:

1. **One crew table in the fixtures README**: each officer's one email,
   one phone, one chat id per service, used by every fixture. Picard
   owns every source; a source that is someone else's says so in its
   name. One deliberate mismatch, named in the table, for the matching
   tests.
2. **One week of story before 2369-04-15**, the same events seen from
   several sources: Geordi's warp-core notes in Drive, the meeting in
   Granola, the thread in Slack, the PR in GitHub that Claude Code
   opened. Keep 2364 as a named flashback era if tests need old dates;
   drop 2024–26 except where a rift is the story.
3. **Fill what has a table**: a photo source with a geotagged image (on
   Risa, at the right coordinates), so `image`, `h3`, `latitude` and
   `longitude` are exercised; one Slack file with media on; a ChatGPT
   project ("Away Team Prep"); a GitLab upload; one unread SMS and one
   unread Signal message.
4. **In-universe names for the failure cases**: "Q's stardate prank" for
   the unreadable stamp; "Restricted: Internal Affairs only" on the
   channel nobody can read; Q removing Picard from "Continuum Book Club"
   for WhatsApp's orphan notice.
5. **Drop " (Datalib)" and " folder"** from curated names, give Riker a
   real photo, and use `.test` or `.example` for every made-up domain.

## Proposed order of fixes

1. The bookkeeping bug (§1), with a ladder rung for every raw store and
   a test that reads the column back. It is wrong data on live libraries.
2. The build path out of the stores (§13), so the sample library and
   the stores stop depending on the machine.
3. One home for a node (§2) and front matter without containers (§3):
   the "too many copies of containers" work, finished.
4. `sections` (§4) and the people copies (§5): the "too many copies of
   contacts" work, finished.
5. One cursor table, one UTC spelling, the run's now everywhere (§6,
   §9).
6. Names, kinds and order (§7, §8), and the small key and index items
   (§10).
7. The TNG content (the section above), which makes every later audit
   shorter.
