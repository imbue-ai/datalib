# Audit: every table of the TNG and Pride and Prejudice libraries, 2026-12-15

A dated record, not reference. It reads every row of every table in the two
libraries Datalib builds from made-up data: the TNG library that every
source is tested on, and Elizabeth Bennet's library from
`examples/pride_and_prejudice/`. The question is the one the
[2026-12-08](2026-12-08_tng_tables.md) and
[2026-12-09](2026-12-09_raw_tables.md) audits asked: could someone who has
never seen Datalib open these tables and understand the system without a
diagram? This read also checks primary keys, the foreign keys the columns
imply, the tree, and the indexes. The read was made at `0d533d05`. Check
the tables and the code before you repeat a finding as current.

**What was read.**

1. `bazelisk build //tests/fixtures:materialize_tng_root
   //tests/fixtures/curated:tng //examples/pride_and_prejudice:library
   //tests/fixtures:sample_library` at `0d533d05`. Every store in both
   libraries was exported to plain SQLite with `datalib-doltlite -readonly
   <store> .dump`:

   | library | files | tables | rows |
   |---|---|---|---|
   | Pride and Prejudice | 41 | 485 | 32,445 |
   | TNG | 95 | 1,233 | 36,277 |

2. The bodies of the pull requests that last reshaped these tables: #2124,
   #2135, #2163, #2250, #2297, #2412, #2474, #2482, #2486, #2488 and
   #2499. Most of them remove a copy of a container or a contact.

## The answer

**Mostly yes for the tree, no for some names and some copies.**
`datalib_nodes` now explains itself: one row per thing, a parent, a
document and a place, with `is_document` and `is_place` saying which
columns to follow. Every check of the tree below passed in both
libraries. What still takes a diagram:

1. **A column whose name means two things.** `text_hash_blake3` is the
   hash of a document's text in a render store's `node_renders`, but in
   the index's `search_documents` and the inference cache's
   `search_chunked` it is the hash of the text the keyword index was
   given (P&P: they differ on 72 of 98 documents; TNG: 211 of 272).
   Still open from 12-08 §3.1.
2. **Copies of a contact card and of a document's own row.** Listed
   under "Open" below.
3. **Raw payloads Datalib builds itself** (SMS, Google Voice, the Google
   Chat account) and **ids that change when a record does** (SMS,
   LinkedIn, Facebook edits). Listed under "Open".

## What passed

Every check ran on both libraries' grid index and render stores.

1. **The tree holds together.** Every `parent_uuid`, `place_uuid` and
   `document_uuid` names a row that exists. Every `place_uuid` names a
   row with `is_place = 1`. `is_document = 1` exactly when
   `document_uuid = uuid`. A row inside a document has its parent in the
   same document. Every row with no parent is an Area.
2. **The derived tree tables agree with it.** Both ends of every
   `node_filings`, `node_descendants` and `node_counts` row exist, and
   every filing is under a place.
3. **Search agrees with the nodes.** `row_people`, `terms`, `vals`,
   `search_documents`, `search_nodes` and `search_sections` name only
   nodes that exist. `contact_records`, `contact_record_handles`,
   `row_images`, `source_photos` and `problem_nodes` do too.
4. **Keys.** `uuid` is unique in every node table. `message_index` is
   unique within a document.
5. **Render stores and the index.** Every render store's node is in the
   index. The only columns that differ are `parent_uuid` and `place_uuid`
   on a source's top rows, which the index files under the source's
   place: 33 of 171 such rows in P&P, 122 of 141 in TNG.
6. **Curated stores.** Every annotation's target and every Home entry's
   target resolve, in both libraries. Every TNG mute names a problem that
   exists.
7. **Raw stores, against the 12-09 audit.** These are fixed:
   - every blob edge table is `(id, owner_id, name, blake3)` with
     `_by_owner_id` and `_by_name` indexes, except contacts (below);
   - promoted columns match their payloads (Slack, Discord, Signal, SMS,
     Google Chat, Takeout: 0 mismatches each);
   - the renames 12-09 §4 asked for (Slack `is_top_level`, Signal
     `phone`, `occurred_at`, Discord `account_memberships`);
   - SMS `read_marks` hold only inbox messages;
   - ChatGPT, GitHub, GitLab, Notion and Granola each have an `account`
     row.

## Fixed in this change

1. **An email's `author` was "Name <address>".** Every other source, and
   email's own recipients, store the name alone; the address is the
   row's `author_handle`. `datalib_nodes.author` now holds the name (P&P:
   23 rows, TNG: 8). Search text still reads "Name <address>": it is
   built from the name and the handle.
2. **Apple Messages named no account.** The chat's `account_login`
   (`E:elizabeth@longbourn.example`) was never read, so the account was
   `me:self` alone and `account_handles` named nothing for the `texts`
   source. It now names `me:self` and the Apple ID, as email and Claude
   do.
3. **A run's summary counted `sqlite_sequence`.** Every resync that
   changed nothing reported `sqlite_sequence: modified 1` in
   `sync_runs.summary.deltas`, in every raw store. SQLite's
   AUTOINCREMENT counter is left out now, as `tables_changed` already
   left it out.
4. **Calendar occurrences stopped in 2200.** A guard against a rule that
   matches no date stopped every series in the year 2200 with no
   problem row. TNG's `tng_calendar` listed nothing after 2200-12-26
   though its window runs to 2370. A rule is now followed until it has
   matched nothing for `400 × INTERVAL` years, the span in which the
   Gregorian calendar and the rule's periods repeat. TNG's occurrences
   store roughly doubles as a result.
5. **TNG's annotations drifted.** `curate_tng_annotations.py` picked "the
   newest document of a source", so each new fixture document moved
   them. The 5-star rating and "Make it so." had landed on Quark's
   "Your bar tab", and the "handbook" on a Notion comment thread. It now
   names each target by its subject and fails when the name matches
   anything but one document.
6. **`document_sizes`' header** named the `documents` table that #2412
   removed.
7. **The P&P corpus.** Each change is in the story or its generator:
   - "Papa", "Mama" and "Kitty" were stored as given names, and Apple
     Photos called Lady Catherine "Lady" and Mrs. Reynolds "Mrs.". The
     cast now has a `nickname`, written as the vCard's `NICKNAME` and as
     the Photos person's short name.
   - Charlotte and Lydia kept their maiden addresses after marrying.
     `email_since` in the cast says when the new one took over.
   - Message-IDs named the generator's file and line
     (`3_derbyshire.toml-34@…`). They are now the date and the subject.
   - `In-Reply-To` named the last letter in the thread even when its
     writer never had it: Mr. Collins "replied" to Jane's private
     express to Elizabeth. A letter now answers the last one in its
     thread that its writer sent or received.
   - Mr. Collins's first letter was addressed to Mr. Bennet with every
     daughter in Cc, though Mr. Bennet's next message says he forwarded
     it. It is now his forward. Mr. Collins's stay ends on 30 November,
     after the ball and his proposal, not on the 23rd.
   - The Brighton photo carried Lydia's coordinates and a caption about
     a message that the chat showed differently. It is now saved from
     the chat, after it arrived, with no place.
   - Lady Catherine declines the wedding (`PARTSTAT=DECLINED`).
   - Elizabeth's "❤️ Papa" is a reaction on her father's message, not
     a message.
   - Apple Messages gave a +44 number the region `US`.

## Open

Ordered by how much each would confuse a newcomer or lose data.

### Bugs

1. **Drive reports never-requested images as a failed fetch.** An image
   whose link is not on Google's hosts is skipped by the allow-list, and
   the problem says `fetch_failed` with outcome `ok`
   (`google_drive/src/ingest/mod.rs`, `left_out`). Nothing failed. The
   step protocol has no reason for "the allow-list said no"; adding one,
   or reporting it as `deliberate_loss` with a `rule`, is a protocol
   decision. Fixed the same day by imbue-ai/datalib#2529: one row per
   cause, `deliberate_loss` with rule `google_hosts_only` for this one,
   and outcome `nulled` or `dropped` in place of `ok`.
2. **Garmin stores a non-FIT text as FIT** when it cannot tell which
   file is the activity (`garmin/src/ingest/mod.rs`, the
   `.or_else(|| names.iter().next())` fallback), and only the time-series
   render notices.
3. **SMS ids include the message's box.** A message backed up while
   queued and again once sent gets two rows (`sms_backup_restore`,
   `sms:{tel}:{date}:{type}:…`), and anything not sent reads as
   received. SMS also keeps only a chosen subset of each element's
   attributes, and its `occurred_at` ends in `+00:00` for a clock it
   does not know (`Z` by our convention).
4. **AirVisual drops a placed sample's own fields** (date, time, the
   since-boot timestamp, Fahrenheit) and keys by wall time, so two
   readings in the hour a clock falls back overwrite each other.
5. **A WhatsApp file the database names and the backup lacks is recorded
   nowhere.** Facebook and Takeout write `not_found` for the same case.
6. **LinkedIn messages and comments are keyed by a hash of the row**, so
   an edit makes a new record, and an unknown CSV is only logged.
7. **Discord keeps profiles inside forwarded messages' mentions**, which
   the top-level mentions strip as volatile.

### Names a newcomer will misread

1. `text_hash_blake3`, above.
2. `search_sources.read_at` holds a commit; the index file has two
   "generation" tables (`store_generation`, `search_state`). Open from
   12-08 §3.2–3.3.
3. The render store's `problems` says `reason` and `stage` where its
   `problem_nodes` says `code` and `step_id`.
4. Garmin's `garmin_items` mixes badges, gear, records and workouts, told
   apart only by an id prefix; 9,695 of P&P's 9,700 and 295 of TNG's 300
   `garmin_daily` payloads are JSON `null`.
5. Contacts' `contact_photos` looks like a blob edge table, but `name` is
   the card's position, there is no `_by_name` index, and the blob store
   holds no `refs` for the faces (P&P: 15 objects, 0 refs).
6. Delta tokens live in three places: `sync_scope_state.token`,
   calendar's `calendars.sync_token`, and contacts' `addressbooks`.
7. A Garmin Day has no `name`, and its preview says each figure twice.

### Copies

1. **`node_renders.front` repeats the row.** Name, provider and
   `document_uuid` on every document in both libraries; some keys reuse
   a column's name with another meaning (a calendar's `created_at` is
   the last edit, the row's is the event's start). Open from 12-08 §2.1;
   #2412 kept it on purpose.
2. **A contact card's name is stored four times in the index**
   (`datalib_nodes.name`, `contact_records.name`, the first of
   `contact_json.names`, `front`), its source three times, and
   `contact_key` equals `upstream_id`. One TNG card has
   `contact_records.name` NULL while the node's name is the address.
3. **Each calendar occurrence row repeats its series' whole payload**:
   TNG's 4,860 rows carried 11 payloads, 1.6 MB.
4. The email blob's hash is written eight times; a Drive file's version
   five; a Notion page's edit time seven.
5. The supervisor spells one step's state four ways (`steps.succeeded`,
   `state`, `last_status`, the `last_*` copies of its invocation), and
   copies `turned_off_by` from `turned_off` on every pass.

### The curated stores

1. Curated stamps use the build machine's clock (2026-12-15), not the
   story's now (P&P: 1813-01-28; TNG: 2369-04-15).
2. `contacts.agent`, `handles.label` and the `copied_from_*` columns are
   never filled in either library; `not_linked.contact_name` copies
   `contacts.name`.
3. TNG's Annotations filings use `mailto:` where the contacts store uses
   `email:`. TNG's Home folder "Senior staff folder" is empty, and
   Riker's photo is a 74-byte placeholder.
4. TNG's labels end " (Datalib)". Discord and Google Chat both have an
   upstream "Senior Staff", so the suffix may be on purpose; nothing
   says so.

### TNG content

The library's now is 2369-04-15, but its data sits in five eras (1980 for
every markdown note's mtime, 2021 for Garmin's FIT points, 2024, 2026 and
2364), and some of it is after now (ChatGPT in 2370). Picard's address is
spelled five ways. The Signal fixture has no AccountData frame, so the
account path is never exercised. None of this is wrong for a test, but a
newcomer reading the tables will think the clock is broken.

### P&P corpus: worth doing next

1. **A step count and resting heart rate for every day**, derived from
   the walks, so the Steps chart tells the story and `garmin_daily` stops
   being 99.9% `null`.
2. **Drive's account.** The raw store records no `about.user`, so the
   render recognizes Elizabeth's comments only on files whose owner or
   editor is her: she is `google:name/Elizabeth Bennet` on the Pemberley
   guide and the accounts sheet and her address on her tour doc. The
   fixture also gives comment authors an address and permission id,
   which the real API leaves out.
3. **A recurring event** (the Rosings dinners, with an `EXDATE` the night
   of her headache), to fill the occurrences store's `series_id`.
4. **Unread state**: leave the family's messages after the wedding
   unread, and label one of Mr. Collins's letters `Unread`.
5. **Address book**: `ADR` from the cast's places, and the people the
   story writes to but the address book lacks (Caroline Bingley, Colonel
   Fitzwilliam).
6. **Photos**: keywords, an EXIF camera, and Wickham's photo moved to
   the trash the morning she reads Mr. Darcy's letter.
