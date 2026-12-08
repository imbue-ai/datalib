# Audit: every row of the TNG library, read by a newcomer, 2026-12-08

A dated record, not reference. It reads every row of every table in the
TNG library again, four days after the
[2026-12-04 audit](2026-12-04_tng_tables.md), to answer the same
question: could someone who has never seen Datalib open these tables and
understand the system with no diagram? It checks the keys and indexes,
says which of the last audit's findings the PRs since then fixed, and
lists what is still open or new. The read was made at
`0929ba017`. Read the tables and the code before repeating a finding as
current.

**What was read.**

- `bazelisk build //tests/fixtures:materialize_tng_root
  //tests/fixtures/curated:tng` made the library, laid down with
  `materialize_tng_root.sh` and Picard's curated stores unpacked over
  it, as `dev_tng` lays it. Every store was exported to plain SQLite:
  - 25 raw stores and 21 blob stores
  - 29 render stores
  - 4 time-series stores
  - the grid and search index, and the inference cache
  - the curated stores: contacts, annotations, home and problem mutes
- That is 86 files, 1,101 tables and 24,692 rows.
- Every column of every table was profiled: how many rows fill it, how
  many values it takes, its commonest values.
- Every implied foreign key in the index, the render stores and the
  curated stores was checked by a query, and every render store was
  compared with the index and with itself.
- The raw stores were read row by row, with JSON payloads decoded, in
  three groups (chats; AI, developer and document tools; files, devices,
  calendars and contacts, with the blob and time-series stores).

**How far to trust it.** The numbers are this corpus's. "Every row" means
a query checked it, not an eye. Nothing was measured on a real library.
Each finding below names the query or the code that shows it.

## The short answer

Mostly yes, now, for the derived stores. A newcomer who opens the grid
index sees one table of things, `datalib_nodes`, where every row says
what it is (`kind`), what it sits under (`parent_uuid`), which document
it is read in (`document_uuid`), and whether a person browses to it
(`is_place`). The render stores hold the same table for one source. A
contact is one `contact_records` row, and a container is one row. The
two "too many copies" problems the last audits chased, contacts and
containers, are fixed where people look first.

What still needs a diagram, or a reader's patience:

1. **A few bugs write wrong data or miss a problem**, and one doc
   promises the opposite of what we want (§1).
2. **The document's own facts are still written three times** in a
   render store, and a handful of tables copy their neighbour (§2).
3. **Two columns share a name and hold different things**, and other
   names a newcomer will misread (§3).
4. **The raw stores still spell one idea many ways** and keep one fact
   many times (§6, §7). The raw stores were never the target of the
   last round of fixes.
5. **The TNG story does not explain itself.** "Me" is nine identities,
   Picard has six email addresses, and the sources sit in five different
   eras (§10).

## Fixed since Dec 4

Each was checked by a query at `0929ba017`.

- **One node table, in both kinds of store** (#2312, #2351). Render
  stores and the index both keep `datalib_nodes`; `data_nodes`,
  `read_uuid`, `owner_uuid` and `read_together` are gone. On all 948
  rows, `is_document` is 1 exactly where `document_uuid = uuid`. Every
  `parent_uuid`, `place_uuid`, `node_filings` end, edge end and
  `row_images.row_uuid` names a row that exists. The 29 render stores
  hold 948 rows, 247 documents, 63 contact records and 18 filings, and
  the index holds exactly the same.
- **A reaction sits under its message** (#2359), and Beeper's accounts
  and a Markdown source's folders are levels of the tree (#2355,
  #2353).
- **Front matter names no container, and `sections` copies no author,
  handle or time** (#2284). `sections.tags` is gone; a reaction is its
  own row, and `sections.reactions` keeps only its emoji.
- **Each person is written down once in the grid index** (#2297): no
  `grid_rows.contact`, no `document_contacts`, no `author` lines in
  `row_people`, one table name (`contact_records`) in both stores, and
  `subject` for who an untitled conversation is named after.
- **Kinds** are title case, Claude's and ChatGPT's tool output is "Tool
  Result", and a chat's name is a line long (#2287).
- **`message_index` is unique within each document**, and what orders
  a document's items is written down (#2288).
- **Every stamp a step writes is the run's now** (#2290, with #2280's
  fix to `last_attempt_at_utc`). Every sidecar, `problems`,
  `ingested_files`, `sync_runs` and `render_cursor` stamp in the
  library is `2369-04-15T00:00:00.000000+00:00`, except the ones §1.8
  and §8 name.
- **No build path in any store.** No store holds `/Users`,
  `/private/var`, `sandbox` or `execroot`.
- **Keys and indexes**: three redundant raw indexes dropped, and
  `store_meta/README.md` says why no store declares a foreign key
  (#2285). The one-provider columns (`notion_page_uuid`, `git_sha`) are
  gone from the union table.
- **`source_cursors.documents_applied` is dropped**, and why the index
  keeps three cursors is written down (#2299).

## 1. Bugs: rows that say something false

1. **Discord's docs and code say the account's phone is never stored,
   and it should be.** Decided on review: the account is the person's
   own, and its phone number belongs in their copy. Today
   `split_account` drops `phone`, `authenticator_types` and
   `linked_users` (`ACCOUNT_NEVER_STORED` in
   `discord/src/ingest/schema_raw.rs`), and `INGEST.md` promises it.
   The same `/users/@me` object also goes into `users` through
   `split_user`, which drops nothing, so `users_bookkeeping` holds the
   phone anyway. Fix: keep the fields in `account`, correct
   `INGEST.md`, and replace `the_accounts_phone_is_never_stored` with a
   test that the phone is in `account`.
2. **One clean fetch counts as two or three attempts.** The column is
   documented as "how many times a fetch of it has been tried"
   (`docs/user/raw_stores.md`), so this is a counting bug, not a
   wording one. `attempt_count` is 2 on all of Notion's `pages`,
   Granola's `meetings` and Drive's `files` sidecars, and 3 on six of
   Notion's seven `tree` rows, after one run with no error. For one
   Notion page fetched once, the download writes the page's sidecar
   row twice: `bulk_upsert_in_tx` adds 1 (`etl/src/bulk.rs:89`), then
   `hold` adds 1 again (`record_object_attempt` in `doltlite_raw.rs`).
   Notion writes the `tree` row from three places. Fix: one write per
   fetch counts, and a test that one clean sync leaves every
   `attempt_count` at 1.
3. **Drive's `refs` points one name at another document's file.** A
   blob store holds bytes by hash (`cas_objects`), and `refs` maps a
   name, the pair (`edge`, `ref`), to a hash, so a page can link a file
   by name before its bytes are downloaded
   (`/data/<step>/ref/<edge>/<ref>`). Drive names a capture's native
   JSON `native.json.gz` and an export `export.<ext>`, with no file in
   the name. So the TNG library's four captures all write the one row
   (`capture_parts`, `native.json.gz`), the last write wins, and it
   holds the warp-core document's hash: asked for by name, any
   document's JSON is the warp core's. Every PDF's `export.pdf` would
   collide the same way, and `revision_exports` too. Rung 1 fixed this
   for images (`image:<file id><JSON pointer>`) and left these two.
   Nothing links them by name today (the render reads the hash from
   `capture_parts`), which is why no one has seen it. Fix: put the
   file id in these part names, with a rung like rung 1, and a test
   that two files' `native.json.gz` resolve to two hashes. Every other
   blob edge in the library was checked: no other name leads to two
   hashes, and where one name has several owners (Facebook's media
   paths, a Discord attachment) it is one upstream file.
4. **What is a blob edge table is decided by reading its DDL.**
   `edges_of` (`etl/src/blob_cas.rs:1126`) counts a table as one when
   its `CREATE TABLE` text has four columns in a certain order, a
   certain CHECK and a `<table>_by_<column>` index. Contacts' photo
   table and Garmin's activity files are shaped otherwise, so their
   blob stores hold 6 and 2 blobs with no `refs` rows. That costs
   nothing today, since both link their files by hash
   (`/data/<step>/blob/<hash>`). It is a code smell, not wrong data: a
   table could match or miss by accident. Fix, when that code is next
   touched: the derive that makes an edge table registers it.
5. **A blob is never deleted**, on purpose for now. Ro Laren's photo,
   whose card the v2 sync deletes, is still served at
   `/data/tng_contacts/ingest/blob/<hash>`. `deleted_upstream.md`
   should say so.
6. **Problems that say the wrong thing, or nothing.**
   - Markdown records `outcome = nulled, reason = coercion_failed` for
     a note that is not UTF-8, and keeps the lossy text
     (`markdown/src/ingest/mod.rs:200-211`). `nulled` means the field
     is empty. It should be a deliberate loss with a rule.
   - A vCard with no name and no UID only logs a `warn!`
     (`contacts/.../vcf_dir.rs:283-291`); `tng_contacts.problems` is
     empty.
   - Granola's engineering meeting says a transcript is available; its
     transcript was deleted upstream, and the download drops the reason
     (`granola/src/ingest/mod.rs:408`). No row, sidecar or problem says
     so.
   - Garmin stores a 23-byte file that is not FIT as the activity's
     file, with no ingest problem, though its `INGEST.md` says a
     download with no readable FIT records one.
     `fit_from_zip` checks only that the zip has a `.fit` entry.
7. **A vCard's `href` is its position in the file.** Picard's card and
   the address book are both `Bridge.vcf`; Worf, added in v2, is
   `Bridge.vcf#2`, which was Data's `href` before. Removing a card
   rewrites every card after it. The nameless card's id is
   `Borg:Borg:3`, while cards with a name and no UID get a v5 uuid.
8. **The TNG library's grid index is stamped with the real date.** A
   sync sets one "now" for all its steps, `DATALIB_DAG_NOW`, and every
   step stamps that instead of reading the clock. The TNG build sets it
   to 2369-04-15, so each build makes the same bytes. The index of the
   library that `dev_tng`, the e2e suite, the Docker demo and the
   sample library share is made by a separate script,
   `build_search_index.py`, which sets no `DATALIB_DAG_NOW` and gives
   the step `rendered.tar` alone. So:
   - `source_cursors.indexed_at_utc` is the day the library was built,
     in the builder's time zone (`+01:00` here);
   - `step_problems` holds the 18 render problems and none of the 18
     download problems, because the raw stores are not there when it
     runs. The Problems view is short until the first sync.

   `ingested_tng_test` checks stamps on its own root, not this one.
   Fix: the script sets `DATALIB_DAG_NOW` as the TNG build does and
   hands the step the raw stores, and the stamp check reads this
   library. The curated stores' stamps (§9) have the same cause.
9. **One document may hold two sets of annotations** (read from the
   code, not staged). `annotations.target` keeps `datalib:doc/<uuid>`
   and `datalib:node/<uuid>` as different targets
   (`annotations::target_name`), and the UI annotates a document chip
   by the first and a node chip by the second
   (`ui/src/cards/chipActions.ts:272`). A Notion page or a Claude
   project is both.

   **Fixed in the same change: `datalib:doc` is retired for
   `datalib:node`.** Since #2312 a page's uuid is its node's uuid, and
   a message's section uuid is its item's node uuid, so
   `datalib:doc/<page>` is now `datalib:node/<page>` and
   `datalib:doc/<page>#<message>` is `datalib:node/<message>`. What
   changed:
   - nothing reads `datalib:doc` any more, nor a `#` in a name: Datalib
     has not been out long enough for pasted copies to matter
     (decided on review);
   - rung 1 of the Annotations store and of the *Home* store rewrites
     their stored `datalib:doc` targets, and where a document's node
     already held a rating, a pick or a filing under the same label,
     keeps one (a person's over an agent's, then the newer);
   - Notion (v29) and Markdown (v6) re-render, writing `datalib:node`
     links; each Markdown heading is now a row (§4.2), so a link to a
     heading names a node. A link to a heading the note does not have
     now opens nothing, where it opened the note's top;
   - opening a node that is a page opens its document card, and one
     that is a row of a page opens the page at that row.

## 2. Copies in the derived stores

1. **A document's facts are written three times in its render store.**
   Its row holds name, provider, `source_label`, uuid, upstream id,
   item count and times. `documents.front` holds the same as JSON
   (`name` 246 documents, `provider` 245, `document_uuid` 237,
   `external_id` 209, `source_label` 149, `item_count` 130), and the
   first `drawings` piece of each document holds it again as YAML.
   #2284 kept these so an exported `.md` says what it is. That reason
   needs the YAML only at export; the stored copies could be what the
   row does not hold, with the export writing the rest from the row.
2. **`node_renders` copies its node's row.** Its `provider`,
   `source_label`, `diff_status` and `source_id` equal the row's on 95
   of 95 nodes, in the same store. It and `documents` are two tables of
   one shape, "which render unit made this node, under which version",
   for two kinds of node. One table, keyed by uuid, with the document's
   own columns where it has them, says that once.
3. **`documents.upstream_cursor` is read by nothing**
   (`schema/src/documents.rs:31-34` says so) and holds a calendar
   event's or a contact's edit time, while the row's `modified_at` on
   those 28 documents is NULL, which the column's doc reads as "not
   known to have changed". Move the value to `modified_at` and drop the
   column.
4. **`source_id` is a column of every table in a store that holds one
   source**: `datalib_nodes`, `documents`, `node_renders`,
   `contact_records`, `row_images`, `problems`, `render_cursor`. It is
   one value in each of 29 stores. The index needs it; a render store
   could say it once, in `_datalib_meta`.
5. **Kept on purpose, and documented:** `rows` (the terms' integer
   copy of each row's uuid and document), the three cursor tables,
   `people` and `supplied_terms` beside `row_people` and `terms`,
   `search_chunked` beside `search_documents`, and `nodes_by_document`
   beside `nodes_in_document`. Each has its reason where it is
   defined. They are listed here so the next audit need not ask.

## 3. Names a newcomer will misread

1. **`text_hash_blake3` means two things.** In `documents` it is the
   hash of the document's text. In the index's `search_documents` and
   the inference cache's `search_chunked` it is that hash combined with
   the names of the places the document sits in
   (`search_index/src/lib.rs`, `IndexKey::drawn_now_at`, since #2357).
   They differ on 192 of 247 documents. Rename the second
   (`drawn_from_blake3`, say).
2. **`search_sources.read_at` holds a commit hash.** Every other `_at`
   column is a time; its two sibling cursors call the same value
   `store_commit`.
3. **Two `generation` tables in one file**: `store_generation` (the
   file's) and `search_state` (the keyword part's). Name the second
   for what it counts.
4. **`problems.scope_kind = 'markdown'` means "a document"**, a name
   left from when the table was `markdowns` (`ScopeKind::Markdown`).
5. **One piece of a document has five names**: a `sections` row, a
   "piece" and a "box" in the docs, an "item" in `item_texts` and
   `entity_items`, and the `block` the docs agreed on. The pieces
   between items are `drawings`, which reads as pictures; the docs
   call them frame pieces. Renaming a render table costs a re-render;
   propose the words first.
6. **Kinds**: Claude writes `Chat` and `Project` where the others write
   `ChatGPT Project`, `Codex Project`, `Claude Code Project`. `Google
   Chat Hidden` (Beeper's bridge events) and `Description` (a Maps
   list's description) say little. Email's `source_label` is "Mail" and
   its kind is "Email".
7. **`search_key`** is `project` for a Facebook inbox and group and a
   Google Takeout product, and nothing for an address book, an email
   label, a folder or a Notion database. Unchanged since Dec 4, by
   choice; it is still what a newcomer asks about first.
8. **`upstream_account` breaks its own rule.** `entity_ids.md` says it
   is on every row a provider writes or on none. Beeper writes it on 3
   of 29 rows (the accounts), calendar on 1 of 16, email on 20 of 21,
   Slack on 66 of 68.
9. **One id, three declared lengths**: `source_id` is `VARCHAR(64)` in
   `documents`, 96 in `datalib_nodes` (and nullable there, though no
   row lacks it), 128 in `contact_records` and `row_images`.

## 4. The tree

1. **ChatGPT's project and custom GPT have no name.** Both nodes exist
   (#2298) and their `name` is NULL: the store keeps only the `gizmo_id`
   a conversation names, and has no table for a gizmo. The Library tree
   shows two blank nodes.
2. **A Markdown heading has a uuid and no row.** Six `sections` rows in
   `tng_notes` carry a heading's uuid, so a link can open the note at
   the heading (`markdown_render/src/render/headings.rs`). No other
   source does this: every other boxed piece is a row. So
   `search_sections.uuid` names nothing on those six, and
   `datalib_node_id:` cannot find a heading. Either a heading is a row,
   as a PDF page is, or `datalib_nodes.md` says a section's uuid may
   name no row. **Fixed in the same change as §1.9**: each heading is a
   `markdown.Heading` row of its note.
3. **A source's top level is whatever it emits.** Facebook's top holds
   seven posts, an album, "Comments", "Reactions" and "People" beside its four
   inboxes and two groups; SMS's holds its four conversations, and
   Granola's its four meetings. Each of these is marked a place, so
   the Library tree lists it, though a post is not a place anyone
   browses to elsewhere. The same kind is a place in one source and not
   in another: 5 of 14 `Chat`, 6 of 24 `Discord Chat`, 7 of 9
   `Facebook Post`. What a person sees under Facebook is the question
   to settle, with these as the example.
4. **Garmin**: the Device item sits under the "Garmin Weight" document,
   which is named "Garmin — Jean-Luc Picard"; the two `Garmin Day`
   items have no time.

## 5. Keys and indexes

- **Every implied foreign key in the derived and curated stores holds**,
  checked by query: parents, places, documents, filings, edges, row
  images, contact handles, terms, people, mutes to problems, and Home
  links to nodes. `row_people` has no primary key and no duplicate row.
- **24 raw indexes are named by no `INDEXED BY`.** Rechecked with
  doltlite's `EXPLAIN QUERY PLAN` on every statement the TNG sync ran,
  and on the ones it does not run, found by reading:
  - **17 are unused**, or serve only a full scan another index would
    serve as well, or only a test: Claude's `conversations_updated`,
    `projects_org` and `project_docs_project` (which only orders a
    list the render sorts again); ChatGPT's `conversations_update`;
    Notion's `pages_parent`, `pages_last_edited`, `comments_discussion`;
    Drive's `comments_by_file`, `revisions_by_file`; GitHub's
    `pull_requests_by_repo`; GitLab's `merge_requests_by_proj`; the PDF
    store's three `idx_pdf_*` (whose comment cites a lookup that does
    not exist); `markdown_attachments_by_folder`; Garmin's two
    `*_by_file_kind`. WhatsApp's `wa_media_files_by_folder` is an 18th,
    the same generated index as Markdown's.
  - **7 are used without being named**: Notion's `comments_page`,
    GitHub's three `*_by_pr`, GitLab's `discussions_by_mr` (all by the
    shared `etl.prune.list_ids_in_scope`), Drive's `captures_by_file`
    and Garmin's `garmin_weigh_ins_by_date`. So are about 25 more
    through that prune statement, and Codex's `records_transcript`.
- **A type that does not match what it points at**: GitHub's
  `pr_review_comments.in_reply_to_id` and `pull_request_review_id` are
  INTEGER; the ids they name are TEXT.
- **Raw rows that point at nothing**: Slack's reaction by `U_TROI`, who
  is not in `users`; Beeper's `@googlechatbot`, who sends and is no
  participant, and a bridge `message` with no `mx_room_messages` row;
  Discord's `internal-affairs`, with a last message and no messages,
  coverage or problem; WhatsApp's message in chat 999; Claude's
  conversation `c0000004` in account `00000003`, not in `users`; two
  Claude Code records replying to `attachment` lines the download
  drops; Codex's `transcripts.rel_path`, which joins `ingested_files`
  only with `'codex/'` prepended.
- **Sidecars**: `cowork_events_bookkeeping` (0 rows for 16 events) and
  Notion's `self_identity_bookkeeping` (0 for 1) exist and are never
  written; AirVisual's opt-out is in its `INGEST.md` and not in
  `etl/README.md`'s list.
- **`payload TEXT` holds JSONB** in every raw store; documented in
  `etl/README.md`, still declared TEXT.

## 6. Raw stores: one fact, many copies

- An email's hash 9 times (`emails.blob_id`, `payload.blobId`,
  `email_blobs`' three columns, `email_remote_scans.eml_blake3`, and the
  blob store's `refs` and `cas_objects`).
- Claude's organization name 17 times in TNG, 10 in a real store: seven
  are a `_source` object the TNG fixture carries and its synthesizer
  serves back as the API's answer. A real download stores none (render
  adds it in memory); the synthesizer should strip it.
- A Notion page's edit time in 6 columns; `tree` repeats each page's
  title, parent and time. A PR's or MR's `updated_at` 4 times. A Drive
  file's version 4 times, one of them the end of `captures.id`.
- Picard's Discord user object in `account`, `users`, both sidecars and
  each server's `members_bookkeeping`.
- Signal keeps two ids per record: the stable `chat_items.author_id`
  and the backup's integer in `payload.author_id` (13 of 13 differ).
  A new phone renumbers the integers (`keys.rs:148`), so after a move
  every payload changes once: one rewrite of the store and one
  re-render, with nothing a person sees change. `chats.recipient_id`
  equals `chats.id` on every row.
- Takeout keeps the voicemail greeting's hash in `voice_greetings` and
  again as a `voice_attachments` row whose owner is no voice message.
- **Payloads Datalib made**: SMS's (`json!{…}` in
  `sms_backup_restore/src/ingest/mod.rs:395-410`, with `box_kind`,
  `when_ts` and `conversation_key` copying it), Takeout Voice's,
  Claude Code's and Codex's `transcripts.payload` (a summary), Claude's
  `_source` and `account`, and YoLink's, which `yolink-make-fixture`
  writes straight into the store as one metric a row, never through
  the ingest, with no `coverage`.

## 7. Raw stores: one idea, many spellings

| idea | spellings |
|---|---|
| the signed-in account | `users`, `me`, `self_identity`, `account`; keyed by upstream's id in some, the literal `'me'` in Notion and Granola |
| a chat | `threads`, `chats`, `chat`, `channels`, `messenger_threads`, `chat_groups`, `conversation_key` |
| an edge to a blob | 18 table names (`*_attachments`, `*_media_files`, `record_blobs`, `media_blobs`, `email_blobs`, `capture_parts`, …), which become URLs (`/ref/<edge>/…`) |
| a size | `size`, `size_bytes`, `byte_len` |
| a device's clock | AirVisual's `ts_ms`, which is local time read as UTC beside YoLink's real epoch `ts_ms`, and `last_ts_ms`, `device_ts_s`, `previous_wall_s` |
| where a folder is | `abs_root` (not absolute: `inputs/tng_pdfs/pdf_tng`) in PDF and Markdown, a `datalib:file/…` link in `server_url` for contacts and calendar |

And single names that mislead: `*_uuid` columns that hold no uuid
(Slack's `thread_root_uuid`, `slack_attachments.message_uuid`, Claude's
`claude_attachments.conversation_uuid`, which holds a Cowork session);
Notion's `page_comments`, which holds page ids; Signal's
`recipients.identifier`, which holds a phone, a bare ACI, a bare PNI,
`me` or NULL; Facebook's tables named after file paths
(`personal_information_profile_information_profile_information`); a
`ingested_files` row with `rel_path = ''` in the email store; and
Garmin's repair flag kept in `sync_scope_state`, the table for
upstream's delta tokens. That one is also a bug: a new or recreated
table clears every row of that table (`doltlite_raw::clear_cursors`),
so the repair runs again and a real store's `garmin:default_since`
moves to a year before that later run.

## 8. Time

- **Stamps after now.** "Now" is 2369-04-15. Slack's messages are
  2369-05-28, 43.6 days after: the fixture's `ts` values start at
  `12604000000`, where April 15 is `12600230400`. ChatGPT's chats are October 2370, the v2 contacts'
  `REV` 2370–71, and 21 AI and forge records are held at versions
  after now.
- **Two wall-clock stamps remain, on purpose**: `_datalib_meta.written_at_utc`
  in every store, and Signal's `ingested_backups.ingested_at_utc`,
  which `backups::top` uses as a sequence. Ordering the snapshots by
  the backup's own time (its folder name carries it) would let that
  row take the run's now.
- **A clock written as known when it is not**: SMS's `when`, a Unix
  millisecond stamp, is written `+00:00`; AGENTS.md says a source that
  names no clock is written `Z`.

## 9. Curated stores

Unchanged since Dec 4:

- Contacts: `labels` is empty and nothing reads it (labels moved to
  Annotations); `not_linked.contact_name` copies `contacts.name`;
  `stopped_working_by` holds `'2364'`; `contacts.agent`,
  `handles.label` and the `copied_from_*` columns are never filled;
  Riker's photo is a 74-byte placeholder.
- `handles.linked_at_utc` and the other curated stamps are the clock of
  whoever built `curated:tng` (2026-12-08 here), not the run's now.
- Three words for "who decided": `linked_how`, `decided_how`,
  `muted_how`.
- Annotations: label names end in " (Datalib)"; the label "Real" with
  value 0 means spam; filings target `mailto:` addresses, while every
  other store spells a handle `email:`; the table `once` is a
  migration journal.
- Home: "Senior staff folder" is empty, and "Senior staff (Datalib)"
  links the Annotations label as `datalib:node/<label uuid>`, which is
  right by `uri/README.md` but is the one Home link whose uuid no grid
  row has.

## 10. The TNG content

The README says Picard holds the account and is "me". The data says
otherwise often enough to confuse a reader:

- **"Me" is nine identities.** `account_handles` names, per source:
  Picard as `picard@enterprise.starfleet` (eight sources),
  `jlpicard@enterprise.starfleet.test` (Claude),
  `jean-luc.picard@enterprise.starfleet.invalid` (Notion), `jlpicard`
  (GitHub, GitLab), `U0PICARD` in one Slack team and `U_PICARD` in
  another; Data as `data@enterprise.starfleet.test` (ChatGPT and
  LinkedIn); and SMS's owner `+12025550100`, who is nobody's number.
  Picard's curated card links 11 handles and still misses Claude's and
  the calendar's (`picard@enterprise.test`).
- **One officer, many numbers.** Picard: `+12025550101` and
  `+12025551701`. Data: `+17015550102`, `+15551234001`. Worf: four
  numbers. Riker: four email domains (`enterprise.starfleet`, `enterprise.org`,
  `enterprise.test`, `alaska.earth`). Two
  Slack teams (`T1701D`, `T_NCC1701D`). `00000003` is Crusher in
  Claude and Data in Notion.
- **Five eras**: 2024 (Discord, Beeper, AirVisual), 2025–26 (Takeout,
  email, both calendars), 2364 (Facebook, Claude, Codex, Signal,
  WhatsApp, PDFs), 2369 (most), and 2370–71 (ChatGPT, the v2 contacts). Signal's backups are named for days before
  the messages in them.
- **The stories do not connect.** GitHub's `replicator-firmware` holds
  the holodeck PR and GitLab's `holodeck` holds the replicator MR; both
  forges carry the same Earl Grey change at the same minutes; Claude
  Code's PR link names a PR no store has; Claude Code and Codex open
  with the same prompt. LinkedIn is Data's and lists Data as his own
  connection.
- **Test intent in the story**: a Claude chat named "Poisoned: a
  message with an unreadable stamp"; `fake1701` in ids; `carddav_work`
  as an address book's name.
- **Real-looking domains**: `enterprise.org`, `starfleet.gov`,
  `memory-alpha.fandom.com`. The Maps photo's latitude and longitude
  are swapped.

Suggestions, in the order they would help:

1. **One crew table in the fixtures README**: each officer's one
   email, one phone and one id per service, used by every fixture.
   Picard holds every source; a source that is someone else's says so
   in its name (`data-chatgpt`). One deliberate mismatch, named in the
   table, for the matching tests.
2. **One week of story before 2369-04-15, seen from several sources.**
   Geordi's replicator fix: the Slack thread where Picard complains his
   Earl Grey is cold, the Granola meeting, Claude Code opening
   `enterprise-d/replicator-firmware#42` (its link naming it), Codex
   reviewing it, the GitHub PR, the Drive design doc. GitLab keeps only
   the holodeck interlock. Keep 2364 as one named flashback.
3. **Move every source into that week**: Slack, ChatGPT, both
   calendars, AirVisual, the contacts' `REV`.
4. **Fill what has a table**: a ChatGPT gizmo named "Away Team Prep";
   one image from another host in a Claude reply, a Notion page and a
   PR body (the seven empty remote-media tables); Troi in Slack's
   `users`; a Signal account frame for Picard; one unread SMS and one
   unread Signal message; one day of data for each Garmin metric. Put
   the TNG Photos library (`apple_photos`) in the library, so `image`,
   `h3` and `source_photos`, empty today, have rows: a photo on Risa at
   Risa's coordinates.
5. **In-universe names for the failure cases**: "Q's stardate prank"
   for the unreadable stamp; `holodeck/moriartys_escape_plan.pdf` for
   the corrupt PDF; a Borg drone card whose problem says it has no
   designation; "Restricted: Internal Affairs only" for the channel
   the account cannot read.
6. **Drop " (Datalib)" and " folder"** from curated names, give Riker
   a real photo, and use `.test` for every made-up domain.

## Proposed order of fixes

1. **Keep the Discord account's phone** (§1.1) and correct its
   `INGEST.md`. Small, and the docs are wrong today.
2. **The ingest bugs** (§1.2, §1.3, §1.6, §1.7): `attempt_count`,
   Drive's part names, and the problems that say nothing or the wrong
   thing. §1.4 can wait.
3. **Give the TNG index the TNG build's now and its raw stores**
   (§1.8), and check stamps on that library. (§1.9 and §4.2 are done.)
4. **The derived stores' names and copies** (§2, §3.1–3.4): each is a
   re-render or a re-index and nothing more.
5. **The tree** (§4): ChatGPT's gizmo names and
   what a person sees at a source's top level.
6. **The raw stores' unused indexes, copies and spellings** (§5–§7),
   one provider at a time, each a rung.
7. **The TNG content** (§10), which makes every later audit shorter.
