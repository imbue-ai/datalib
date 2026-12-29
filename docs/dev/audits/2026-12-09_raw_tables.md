# Audit: every raw and curated table of the TNG library, 2026-12-09

A dated record, not reference. It reads every row of every raw store,
blob store and curated store in the TNG library, the day after the
[2026-12-08 audit](2026-12-08_tng_tables.md), which spent most of its
attention on the derived stores. The question is the same one: could
someone who has never seen Datalib open these tables and understand
them without a diagram? It also checks keys and indexes, says which of
the last audit's raw-store findings have been fixed, and lists what is
still open or new. The read was made at `88bfa5f7`. Check the tables
and the code before you repeat a finding as current.

**What was read.**

1. The v0.61.0 release's sample library (`star_trek_tng_demo_library.zip`).
   Every raw store, blob store and curated store was exported to plain
   SQLite:
   - 28 raw stores
   - 18 blob stores
   - the contacts, Annotations, Home and problem-mutes stores
   
   That is 52 files, 560 tables and 7,704 rows.
2. `bazelisk build //tests/fixtures:ingested_tng //tests/fixtures/curated:tng`
   at `88bfa5f7`, exported the same way and compared table by table and
   index by index. Only two things differ:
   - Slack's blob store holds a third object, because #2400 now
     downloads the one file attachment;
   - WhatsApp has two indexes that #2402 added.
   
   Everything below holds at HEAD.
3. Every row was read, with JSONB payloads decoded, in five groups. The
   repetitive rows were profiled by query instead:
   - YoLink's 2,304 readings and their sidecars;
   - Garmin's 300 `garmin_daily` rows;
   - Discord's 112 message sidecars.
4. The following were checked by query:
   - every promoted column against the payload field it was copied from;
   - every implied foreign key inside a store;
   - every reference from a curated store into the library: handles
     against the render stores and the grid index, Annotations and Home
     targets against `datalib_nodes`, mutes against every store's
     `problems`.
   
   Each index was looked up in the code by name, and in `INDEXED BY`.

**How far to trust it.** The numbers are this corpus's. Nothing was
measured on a real library. Each finding names the rows or the code
that show it.

## The short answer

**Each store, read alone, mostly explains itself.** A newcomer opening
`slack/ingest/entities` sees `messages`, `channels` and `users`, keyed
by Slack's own ids, with Slack's JSON in `payload`. Every promoted
column agrees with its payload, apart from the two named in §1.
Every table that has a `_bookkeeping` sidecar has exactly one sidecar
row per record, apart from three tables named in §2. Every
`attempt_count` is 1 after one clean sync. The curated stores'
references all resolve.

**Read side by side, the stores do not explain each other.** What
Datalib adds to every store is spelled differently from store to store
(§2), so a reader who has learnt one store cannot predict the next:

- Who owns a blob is named 22 ways, and the file's own name 17 ways.
- "A record could not be fetched" is written as three different
  `scope_key` shapes.
- The signed-in account is in a table with one of five names.
- A missing file is `ok` in one store and `dropped` in the next.

That is where a diagram is still needed, and it is the main thing to
fix.

**Some rows are wrong or incomplete** (§1):

- Raw stores lose upstream fields that are not volatile: SMS's message
  status, Claude Code's non-message lines, AirVisual's device settings,
  and Google's calendar entry.
- They keep fields that are volatile: Cowork's live status, Discord
  profiles inside a forwarded message, Garmin's `lastSyncTimestampGMT`,
  and Maps' `imageViews`.
- Facebook stores each reaction twice.
- The Annotations seed has drifted, so Picard's five-star "Make it so."
  is on Quark's bar tab.

## Fixed since Dec 8

Each was checked against the rows.

- **`attempt_count` is 1 on every sidecar** after one sync (#2389), in
  Notion's `tree` too.
- **The Discord account's phone is in `account`** (#2389). A copy also
  remains, see §1.21.
- **Drive's blob names are unique per file** (`native:<id>`, #2386). No
  two files share a `refs` row any more.
- **`emails.blob_id` is gone** (#2382). An email's hash is now written
  8 times rather than 9.
- **18 unread raw indexes are dropped, and the used ones are named**
  (#2385). This covers Claude, ChatGPT, Notion, GitHub, GitLab, the PDF
  store's `idx_pdf_*`, Markdown's and WhatsApp's `*_by_folder`, and
  Garmin's `*_by_file_kind`. GitHub's `*_by_pr`, GitLab's
  `discussions_by_mr` and Notion's `comments_page` are named through
  the prune statement's `Scope::By`. Drive's `captures_by_file` and
  Garmin's `garmin_weigh_ins_by_date` are named too. §3 lists the ones
  #2385 missed.
- **Garmin's FIT-repair flag moved out of `sync_scope_state`** into
  `garmin_kept_values` (#2381), so a schema change no longer clears it.
- **WhatsApp's message in chat 999 is intended.** `INGEST.md` documents
  it. It comes off the list of rows that point at nothing.

## Fixed in this change

- **`raw_stores.md` gave agents a wrong "threads owed" query for
  Slack.** Since #2388, a thread's `held_version` is
  `<latest_reply>/<reply_count>` (`12604001100.001100/3`), but the doc's
  query still compared it with `latest_reply` alone. Run on the TNG
  store, it reported both fully held threads as owed. This doc is
  compiled into `datalib-step help`, so agents got this answer.
  - **Now:** the query compares against both fields and reports 0.
  - **Also corrected:** the four sentences that described the old
    version, and when a thread is read again (a deleted reply anywhere
    in it now counts).
  - **Still missing:** a test that runs these doc queries against the
    TNG library. Nothing ran the wrong query, so nothing failed.
- **Discord's `coverage.lo` was described as "the oldest message id in
  the stretch".** All 29 rows hold 20 zeros, which is the floor the walk
  reached. The doc now says so.

## 1. Rows that are wrong, or lose or keep the wrong thing

A raw store keeps what upstream sent, minus volatile fields: fields
that change without the record changing. Each item below breaks that
rule, or writes a fact that is false.

### Upstream data lost

1. **SMS Backup & Restore:**
   - **Some sent messages read as received.** A draft, outbox, failed
     or queued message is stored as `box = inbox` and `is_me = false`
     (`sms_backup_restore/src/ingest/mod.rs:585-599`). The backup's
     `type` and `msg_box` numbers are not kept, so the truth cannot be
     recovered. An unknown call type becomes `"call"` (`:601`).
   - **The payload is built by Datalib** (`mod.rs:404`, `:481`, `:526`).
     It drops attributes that are not volatile:
     - a message's `status`, `locked`, `sub_id` (which SIM), `subject`,
       `seen`, `protocol` and `service_center`;
     - an MMS part's metadata;
     - a call's `presentation`, `subscription_id` and `post_dial_digits`.
   - **Fix:** store each element's attributes as the backup wrote them,
     with the derived fields beside them. A rung clears the source's
     `ingested_files` so the backups are read again.
2. **Claude Code keeps only `user`, `assistant` and `system` lines.**
   - It counts and drops `attachment`, `mode`, `last-prompt`,
     `file-history-snapshot` and the rest (`claude_code/src/ingest/parse.rs:157-168`).
   - Two kept records point at dropped lines through `parentUuid`
     (`8331f9d5→2561120d`, `ac651f69→f061c0a3`).
   - Claude Code deletes old sessions on its own schedule, so what is
     dropped is gone for good. Codex, which shares `etl/agent_sessions/`,
     keeps every line.
   - **Fix:** keep every line, as Codex does. A rung clears the
     `claude_code/sessions` checkpoints.
3. **AirVisual keeps 6 fields of a device's
   `latest_config_measurements.json`.**
   - It drops settings that are not volatile (`is_indoor`,
     `sensor_mode`, `followed_station`, `sensor_pm25_serial`), and
     stores `model` as the text `"30"`.
   - `airvisual_clock_changes` drops `history.txt`'s `previous_timezone`.
   - **Fix:** keep the payload. This needs a rung.
4. **Google Calendar keeps no calendar-list entry.** `calendars` has no
   `payload`.
   - `display_name` is `summaryOverride`, falling back to `summary`
     (`calendar/src/ingest/google.rs:185`). Once a person renames a
     shared calendar, upstream's own name is lost.
   - `accessRole`, `primary` and `defaultReminders` are dropped.
   - **Fix:** a `payload` column, with `etag` set aside as volatile, as
     `google_events` does.
5. **Notion keeps two fetched objects only in part.** It fetches the
   anchor block (`GET /v1/blocks/{id}`) and the data source, but keeps
   only their type, text, title and parent (`notion/src/ingest/db.rs:87-95`).
   - A database's description and property schema are lost.
   - The `data_source_id` is in no table of its own.
   - **Fix:** give `comment_anchors` and `tree` a `payload` column.
     Adding a column needs no rung.
6. **Markdown replaces a note that is not UTF-8.**
   - The text is stored with U+FFFD in place of the bad bytes, and the
     original bytes are kept nowhere (`markdown/src/ingest/mod.rs:198-211`).
   - The problem row says `nulled`, which means "the field is empty".
   - **Fix:** put the bytes in the blob store, and make the problem a
     `deliberate_loss` with a rule.
7. **Granola drops why a transcript is missing.** The engineering
   meeting says `<transcript available="true">`, but has no
   `transcripts` row and no problem. Upstream answered
   `transcript_deleted`, and `Unavailable::None(_) => Ok(None)` drops it
   (`granola/src/ingest/mod.rs:408`).
8. **Signal's payload is Datalib's spelling of the backup frame.** The
   frame is serialized with prost's serde:
   - Rust variant names (`Self_`, `StandardMessage`);
   - every bytes field as an array of numbers, so an ACI is 16 numbers;
   - `e164` as a number.
   
   Nothing is lost, but no reader can match an ACI to Beeper's. Its
   keys also write ACIs without dashes (`aci:0195683ad140…`), while
   Beeper and `uuid_text` dash them.

### Volatile fields kept, so an unchanged record is rewritten

9. **Claude `cowork_sessions.payload`** keeps `connection_status`,
   `worker_status`, `status`, `status_bucket`, `unread` and
   `updated_at` (`claude/src/ingest/cowork.rs:42-53`).
10. **A forwarded Discord message** keeps whole user profiles under
    `message_snapshots[0].message.mentions`, with snapshot embeds'
    `proxy_url` and `content_scan_version`. Top-level `mentions` are
    cut to `{id}`. `split_message`
    (`discord/src/ingest/schema_raw.rs:310-356`) applies the profile
    paths inside a snapshot only to attachments.
11. **Garmin `garmin_devices.payload.lastSyncTimestampGMT`** moves on
    every sync, as Garmin's own `INGEST.md:244-248` says, and nothing
    sets it aside.
12. **Maps `maps_photos.payload.imageViews`** is a view count.
13. **`.ics` objects keep `DTSTAMP`.** For an exported calendar this is
    the time of the export, so every re-export rewrites every event.
    That Google writes the export time there is from memory, not
    checked.

### Facts written wrong

14. **Facebook stores each reaction twice.**
    - `likes_and_reactions` has 4 rows for 2 reactions: one row from
      `likes_and_reactions.json` (keyed by `fbid`) and one from
      `likes_and_reactions_1.json` (keyed by a content uuid), with the
      same timestamps.
    - The rule that strips `_<digits>` treats the second file as a
      chunk of the first. It is a different file, with a different
      shape.
15. **A Facebook record's key depends on its neighbours**
    (`facebook/src/ingest/mod.rs:623-651`).
    - A record is keyed by its `fbid` unless another record shares that
      `fbid`; then both are keyed by a uuid over their content.
    - So a second saved edit of post `…202` deletes row `…202` and adds
      it again under a uuid.
    - A record with no `fbid` (an album, the profile) is keyed by its
      content, so adding a photo to an album gives the album a new id.
    - **Fix:** key `*_edits` tables by `fbid` and `timestamp`, and a
      one-object file by its path.
16. **Facebook's `ingested_files` lists each Messenger file twice**, under
    `messenger_messages` and `messenger_threads` (14 rows for 7 files).
17. **Takeout files the Voice greeting as a message attachment.**
    `voice_attachments` row `51d07f46…#Bridge Greeting.mp3` names a
    `message_id` that is in no table. Its hash is already
    `voice_greetings.blake3`. This is the only foreign key in the
    group that fails.
18. **Garmin stores a 23-byte text file as an activity's FIT**, typed
    `application/vnd.ant.fit`, with no problem row. `fit_from_zip`
    (`garmin/src/ingest/mod.rs:1388-1414`) falls back to the zip's first
    entry, whatever it is.
19. **Garmin's `garmin_account.display_name`** is filled on the
    `user_settings` row, whose payload has no `displayName`; the value is
    copied from the social profile (`mod.rs:477-482`).
20. **Notion's `pages.parent_type = 'data_source_id'`** sits beside a
    `parent_id` that holds the database id (`db.rs:241-248`). A root
    page's `parent_id` is the word `workspace`.
21. **Discord's account is still copied into `users`.** `/users/@me` is
    also written through `split_user` (`discord/src/ingest/mod.rs:213`),
    so `users_bookkeeping.volatile_payload` holds the phone, email and
    `authenticator_types` a second time.
22. **Slack's `sync_runs.summary.deltas` misses the custom-emoji fetch**,
    which runs after the run is closed (`slack/src/ingest/processor.rs:136-147`).
23. **Slack reactor `U_TROI` has no `users` row.** The download looks up
    authors, not reactors.
24. **Google Takeout `maps_photos.when_ts`** is copied from
    `creationTime.timestamp`, which a real Takeout writes in Unix
    seconds and the TNG fixture writes as ISO text. The render accepts
    both (`google_takeout_render/src/render/feeds.rs:218-236`).
25. **SMS `when`** is a Unix-millisecond stamp written `+00:00`
    (`mod.rs:613`). AGENTS.md says a time whose clock the source does not
    name is written `Z`.

### Problems that say the wrong thing, or nothing

26. **A file whose bytes are missing gets four different outcomes:**
    - a Discord 404 is `dropped`;
    - a Discord file over the size limit is `ok`;
    - a Facebook or Takeout file missing from the export is `ok`, with
      reason `not_found`;
    - a non-UTF-8 Markdown note is `nulled`.
    
    `Outcome::Ok` is documented as "nothing was lost", and `NotFound` as
    "a configured entry upstream does not have"
    (`step_protocol/src/problems.rs`). The bytes are gone in every case.
    One outcome and one reason for "the record is here and its file is
    not" would say it once.
27. **Problems that say nothing:**
    - Takeout's `skipped:maps_saved_places:…` has `no_identity` and an
      empty `sample`.
    - The PDF store's `deliberate_loss` row has no `rule`.
    - Claude's failed attachment leaves `upstream_entity_kind` and
      `upstream_id` NULL, though both are known.
28. **Fallbacks recorded only in the log:**
    - The SQLite mirror keys `ZDETECTEDFACE` by `Z_PK` because one row's
      `ZUUID` is NULL, and says so only in a `warn!`
      (`sqlite_mirror/src/mirror.rs:683`; also `:281`, `:556`, `:632`).
    - A vCard with no name and no UID also gets only a `warn!`
      (`contacts/…/vcf_dir.rs:283-291`).

## 2. Datalib's own structure, spelled many ways

Every raw store carries tables Datalib adds:

- `_datalib_meta`;
- `problems`, `sync_runs` and `sync_scope_state`;
- sometimes `coverage`, `ingested_files` and `listed_*`;
- a sidecar per record table;
- an edge table per kind of blob.

Each is consistent within its own store. Across stores, they are not:

1. **The blob edge tables.** Every one has four columns: `id`, the
   owner, the owner's name for the file, and `blake3`. The two middle
   columns have no shared names:

   | | spellings |
   |---|---|
   | table | `<source>_attachments` (7), `record_blobs`, `media_blobs`, `email_blobs`, `capture_parts`, `revision_exports`, `*_media_files`, `contact_photos`, `maps_photo_files`, `custom_emoji_images`, `chat_item_attachments`, `garmin_*_files` |
   | owner | `conversation_id`, `conversation_uuid` (holds a Cowork `cse_` id too), `transcript_id`, `message_key`, `message_uuid` (a key, not a uuid), `message_id`, `owner_id`, `chat_item_id`, `page_id`, `pull_request_id`, `merge_request_id`, `capture_id`, `revision_id`, `activity_id`, `calendar_date`, `photo_id`, `email_id`, `contact_id`, `person_id`, `name`, `server`, `folder` |
   | the file's name | `file_id`, `file_uuid`, `attachment_id`, `attachment`, `ref_id` (Signal's holds a 64-hex `media_name` that reads as a blake3), `ref_name`, `uri`, `url`, `path`, `rel_path`, `relative_path`, `part`, `file`, `file_kind`, `card`, `photo_source`, `blob_id` |
   | `id` | `owner#ref` almost everywhere; `chat_item#slot` in Signal; `M#M/name` in Takeout Chat |

   In Beeper and WhatsApp the owner (`server`, `folder`) is a directory
   that nothing else names, and `id` repeats it. Some edge tables have
   a sidecar (Signal, Facebook, Takeout) and some do not (Beeper,
   WhatsApp, Markdown, Claude Code's `record_blobs`). Contacts' photo
   table and Garmin's file tables write no `refs` rows (still true,
   §1.4 of Dec 8), so 8 blobs are reachable only by hash.

   **Proposal:** one name for each of the two middle columns in every
   edge table: `owner_id` and `name`. The table names can stay, since
   they become URLs (`/ref/<edge>/…`). Each source needs a rung, so this
   is the change to make when a source next gets one.
2. **"This record could not be fetched" has three `problems.scope_key`
   shapes**:
   - `<table>:<id>`, written by `record_object_error` (Discord,
     Facebook, Claude);
   - `record:<table>:<id>`, written by `report_records` (PDF, Beeper,
     WhatsApp, AirVisual);
   - `file:<scope>:<path>` (Markdown).
   
   The prefix records which function wrote the row, so that each can
   sweep its own rows. It says nothing about what the row is about.
   `raw_stores.md` lists the shapes as "some sources write other
   forms". `scope_kind` is `entity` on all 18 rows in the library, so it
   distinguishes nothing. **Proposal:** one shape per kind of subject,
   with the code that sweeps a row read the row's stage or reason
   instead.
3. **The signed-in account has five table names:**
   - `users` (Claude);
   - `me` (ChatGPT);
   - `self_identity` (GitHub, GitLab, Notion);
   - `account` (Discord, Granola, Signal);
   - `accounts` (email, calendar, contacts, where it means a login or a
     method rather than a person).
   
   It is keyed by upstream's id in some, and by the literal `'me'` in
   Notion and Granola. `accounts` takes a different shape and key in
   each store: an address, `ics`/`google`, or `local`.
4. **"This listing was read" has four shapes:**
   - `listed_<x>` (`listed_pages`, `listed_change_requests`);
   - `<x>_listings` (Claude's `project_docs_listings`, which
     `sync_scope_state` repeats as `claude:sweep:project_docs:<id>`);
   - a bare noun (Notion's `page_comments`, which holds only page ids);
   - Slack's `coverage_checked`.
   
   Discord records one thread listing both as `coverage` scope
   `threads:<id>` and as `sync_scope_state` scope
   `discord:sweep:threads:<id>`.
5. **Which tables exist but are never written depends on the source.**
   - `sync_runs` has rows in 11 stores and none in 17. `tng_calendar`
     reads `.ics` files and writes it. Email (mbox), contacts (vcf),
     Claude Code and Codex read files too and do not. `raw_stores.md`
     says "most that read local files keep none", which is true but
     not a rule a reader can predict.
   - `sync_scope_state` is empty in 22 stores. `ingested_files` is
     empty in ChatGPT's API store.
   - Ten empty tables sit in each calendar store and six in the
     contacts store, one set for each method the source does not use
     (`calendly_*`, `dav_*`, `google_*`).
   
   **Proposal:** every download writes `sync_runs`; it is the one place
   a reader can learn when the source last ran and with what
   settings.
6. **Sidecars that exist and are never written:**
   - `cowork_events_bookkeeping` (0 rows for 16 events);
   - Notion's `self_identity_bookkeeping` (0 for 1);
   - email's `email_remote_media_bookkeeping` (0 for 2).
   
   For the first two this was found on Dec 8 and is still true; the
   third is new. Each of these tables either gets a row per record or
   goes.
7. **`read_marks` is filled three ways:**
   - Slack fills only `read_through`;
   - SMS and Signal fill only `read`, one row per message, SMS's sent
     messages included;
   - no store fills `muted`, though Signal has `mute_until_ms` in its
     payload.
   
   Nothing enforces "one of `read_through`/`read`", while
   `sync_scope_state` does have a CHECK of that kind.
8. **Sizes are written as `size`, `size_bytes`, `byte_len` and
   `total_byte_size`.** A device's clock is written as `ts_ms` in two
   stores:
   - AirVisual's is local time read as UTC;
   - YoLink's is real epoch time.
   
   AirVisual also writes the same clock as `last_ts_ms`,
   `previous_wall_s`, `after_wall_s` and `device_ts_s`. A device is
   named `device_id`, `device_name` or `id`. A GMT time is TEXT in one
   Garmin table and integer milliseconds in the next.
9. **Payloads Datalib made, not upstream.** Each of these is
   documented, and none says so in the row:
   - SMS's message payload (§1.1);
   - Takeout Voice's, whose `when` equals `when_raw` on 12 of 12 rows;
   - Claude Code's and Codex's `transcripts.payload`, which is a summary;
   - email's `threads.payload`, which invents `upstreamEmailCount` and
     repeats `emails.thread_id` as `emailIds`;
   - the mbox `accounts` and `mailboxes` payloads;
   - Drive's `file_parents`, which repeats `files.payload.parents` on
     4 of 4 rows;
   - Facebook's Messenger wrappers;
   - WhatsApp's `wa_db_contacts.rows`, which is text JSON where every
     other payload is JSONB;
   - YoLink's whole store, which `yolink-make-fixture` writes directly,
     never through the ingest. Its payload `{Time, _fixture, …}` is not
     what the ingest writes, and its 288 `temperature_f` rows are a
     metric the ingest never reads.
   
   Claude's conversations carry `_source` and `account` objects that the
   TNG fixture adds and the synthesizer serves back. A real store holds
   neither, and `raw_stores.md` says so.
10. **One fact, many copies.** All still true from Dec 8:
    - an email's hash, 8 times;
    - a Notion page's edit time, 7 times;
    - a Drive file's version, 5 times;
    - a GitHub PR's `updated_at`, 4 times;
    - Picard's Discord user object, 6 times;
    - Signal's two ids per record;
    - the Voice greeting, twice (§1.17).
11. **`_datalib_meta.git_hash` is `unknown` in all 32 stores of the
    release's sample library**, though the release's binaries ship a
    `git-hash` file. The sample library is built by a Bazel genrule,
    which knows no commit. A newcomer reads `unknown` as a fault. Either
    the sample build passes the release's commit in, or the row is left
    out when the build has no commit to name.

## 3. Keys, types and indexes

- **Primary keys hold, and every implied foreign key resolves**, apart
  from these:
  - Takeout's greeting edge (§1.17);
  - Slack's `U_TROI` (§1.23);
  - Claude's conversation `c0000004` in account `00000003`, and the
    project creator `00000002`, who are not in `users`;
  - Beeper's `@googlechatbot`, which sends and is no participant, and
    its bridge row `$tng-data-000`, which has no `mx_room_messages` row;
  - Discord's `internal-affairs` channel, which has a last message and
    no messages, coverage or problem;
  - the PDF problem `record:pdf_paths:holodeck/corrupt.pdf`, with no
    `pdf_paths` row;
  - Codex's `transcripts.rel_path`, which joins `ingested_files` only
    with `codex/` prepended (`agent_sessions/src/lib.rs:329`).
- **Two sources share one crate and key `records` two ways.** Claude
  Code has `PRIMARY KEY (transcript_id, id)` plus a unique index on `id`.
  Codex has `PRIMARY KEY id` plus an index on `transcript_id`. Both
  work; a reader of one will misread the other. Codex also stores
  `line_no`, which Claude Code does not.
- **Facebook's keys** depend on other rows (§1.15).
- **One contact has three keys**: raw `local!Bridge.vcf#tng-riker`,
  grid `contact_key` `Bridge#tng-riker`, and curated
  `fields.copied_from_key`, which is the grid's. A curated row cannot
  be joined to its raw card. A vCard's `href` is its position in the
  file (still true, Dec 8 §1.7).
- **Types that do not match:**
  - GitHub's `pr_review_comments.in_reply_to_id` and
    `pull_request_review_id` are INTEGER and name TEXT ids;
  - Claude's `cowork_events.sequence_num` is the integer 1 beside the
    payload's `"1"`;
  - ChatGPT's `conversations.update_time` is TEXT holding `"12648384300.0"`;
  - `payload` is declared `TEXT NULL` and holds JSONB in every store
    (documented). No payload in the library is NULL except Slack's
    not-yet-fetched `users` and `bots`.
  - `problems` declares `VARCHAR(n)` where every other table says `TEXT`.
- **Indexes a statement uses without naming them.** AGENTS.md says a
  statement names the index it relies on (`INDEXED BY`). #2385 named
  most of them; these were missed:
  - email: `emails_by_thread`, `emails_by_account_received`,
    `mailboxes_by_account`, `email_mailboxes_by_email`,
    `email_mailboxes_by_mailbox`, `email_keywords_by_email`;
  - Discord: `roles_by_guild`, `channels_by_parent`,
    `discord_attachments_by_message_key`;
  - Garmin's render: `garmin_daily_by_metric_date`,
    `garmin_activity_files_by_activity_id`;
  - PDF: `idx_pdf_paths_blake3`;
  - Signal's render: `chat_item_attachments_by_chat_item_id`;
  - calendar: `calendly_events_by_calendar`;
  - curated contacts: `fields_by_contact`.
- **Indexes nothing reads:**
  - Slack's `saved_items_by_item`;
  - Beeper's `beeper_media_files_by_server`;
  - Garmin's `garmin_wellness_files_by_calendar_date`;
  - contacts' `contact_categories_by_category`,
    `contact_group_members_by_member` and `addressbooks_by_account`;
  - Annotations' `labels_by_parent`;
  - curated contacts' `labels_by_label`, on a table that is itself
    dead (§5).
  
  Each goes in a rung, as #2385 did for the others.

## 4. Names a newcomer will misread

- **`*_uuid` columns that hold no uuid:** Slack's `thread_root_uuid` and
  `slack_attachments.message_uuid`, and Claude's
  `claude_attachments.conversation_uuid` and
  `claude_remote_media.conversation_uuid`, which hold Cowork session ids
  too.
- **`_ts` and `_at` that are not what they say:**
  - SMS's and Takeout's `when_ts` hold RFC 3339 text;
  - AirVisual's `ts_ms` is local time (§2.8);
  - `pdf_scan_meta.abs_root` and Markdown's `abs_root` are relative
    paths.
- **Slack's `is_thread_root`** is 1 on 13 of 17 messages, with 2
  threads. It means "top-level".
- **Discord's `members`** is one row per server for the account's own
  membership. The payload names no user, because `user` goes to the
  sidecar.
- **Slack's `channel_read_states.payload`** is `{"id": …}` on all six
  rows, so the table is a shell for its sidecar.
- **Signal's `recipients.identifier`** holds a phone, a bare ACI, a bare
  PNI, `me` or NULL, and `display_name` "Me" is made up.
- **SMS's group `conversation_key`** runs its members' digits together
  (`normalize_tel`, `mod.rs:556`), so two groups can collide.
- **`email` `ingested_files` row `rel_path = ''`** is the hash of the
  read's settings, not a file (`read_stamp.rs`). The settings
  themselves are stored nowhere.
- **Contacts' `uid` column** holds Datalib-made values on 4 of 12 cards
  (three v5 uuids and `Borg:Borg:3`). `contact_photos.card` is a
  position.
- **`held_version` takes six forms:**
  - `+00:00` with microseconds;
  - integer epoch seconds;
  - `Z`;
  - `.000Z`;
  - a time joined with a title (Cowork);
  - `latest_reply/reply_count` (Slack).
  
  Each is whatever upstream's version is, and `raw_stores.md` does not
  say so in one place.

## 5. The curated stores

**Contacts** (`datalib_curated/datalib_contacts`):

1. **`agent` means three things.** It is:
   - the agent that made a contact, in `contacts`, never filled;
   - the agent that made a link, in `handles`;
   - the agent whose proposal a person refused, in `not_linked`.
2. **`labels` is empty and dead, with its index.** Labels moved to
   Annotations. `contacts/src/schema.rs:197` says "a later rung drops
   it". The store is at rung 4 and the table is still there.
3. **Columns never filled:**
   - `handles.label` and `handles.copied_from_*` are NULL on 57 of 57
     rows;
   - `contacts.agent` is never filled.
   
   `fields.copied_from_*` is now filled on one row.
4. **Still true from Dec 8:**
   - `stopped_working_by = '2364'`, a year written as text;
   - `not_linked.contact_name` copies `contacts.name`;
   - Riker's photo is a 74-byte placeholder;
   - every stamp is the builder's clock (2026-12-08T18:30), not the
     run's now.

**Annotations** (`datalib_curated/datalib_annotations`):

5. **The seed's targets have drifted.**
   - `curate_tng_annotations.py:27` takes "the newest email thread",
     which is now Quark's "Your bar tab".
   - So Picard's five-star, bookmarked, "First contact" document with
     his comment "Make it so." is a bar tab.
   - The agent's rating sits on a one-message holosuite spam.
   - The "handbook" is a Notion comment thread, not a page.
   
   **Fix:** pick targets by name.
6. **`shown_as` is filled on 1 of 30 rows.** The README says it keeps
   the target's name for when the target is gone. The UI sends it; the
   seed does not.
7. **A handle target is written `mailto:`/`tel:`**
   (`annotations::target_name`), where the contacts store and the grid
   write `email:`/`tel:`. The two stores do not join on it.
8. **`value` holds four scales by `kind`:**
   - 0/1 for a filing;
   - 1–5 for a rating;
   - ±1 for a pick;
   - NULL for a comment.
   
   The kind called `rating` is called "stars" in AGENTS.md.
9. **Still true from Dec 8:**
   - label names end in " (Datalib)";
   - "Real" with value 0 means spam;
   - `once` is a migration journal.

**Who decided** is `linked_how` in contacts, `decided_how` in
Annotations and `muted_how` in mutes, with two enums for the same
values.

**Home** (`datalib_curated/datalib_home`):

- `entries` has no stamp and no "who", unlike every other curated
  table.
- "Senior staff folder" is empty.

**Problem mutes** (`datalib_curated/datalib_problem_mutes`):

- `mutes` keeps only `problem_uuid`, so it cannot be read without every
  step's `problems`.
- It has no `reason`.
- An agent's mute takes effect at once, where in contacts and
  Annotations an agent's word waits for a person.
- `tz_offset` is nullable here and NOT NULL in the others.

## 6. The TNG content

Still true from Dec 8 §10, and more of it:

- **Times after "now" (2369-04-15):**
  - Slack (43.6 days after; its own fallback text says "April 15th,
    2369 4:00 AM" for a later `ts`);
  - ChatGPT (October 2370);
  - four Claude conversations;
  - every GitHub, GitLab and Notion record (later the same day);
  - the v2 contacts' `REV`.
- **Fixture data that contradicts itself:**
  - SMS's `readable_date` disagrees with `date` by 0, 1, 59 and 60
    minutes;
  - Voice file names are 8 hours from their markup;
  - Gemini has "Feb … PDT";
  - Garmin weigh-in dates fall the day before `calendarDate`;
  - Beeper's `isEdited = 1` sits beside `edit_count = 0`;
  - Beeper's and Claude's attachment sizes are not their bytes;
  - the Maps photo's latitude and longitude are swapped.
- **Whose data it is:**
  - LinkedIn holds Data's e-mail addresses, lists Data as his own
    connection, and holds messages between Picard and Riker;
  - Beeper's "same chat as Signal" is in a different conversation in
    Signal.
- **One officer, many numbers:** Data is `+15551234001` in Beeper and
  `+17015550102` in Signal and WhatsApp.

The Dec 8 audit's suggestion stands: one crew table in the fixtures
README, one week of story before now, and every source moved into it.

## Proposed order of fixes

1. **Lost data and volatile fields** (§1.1–§1.13). Each is one
   provider and one rung, and each is something a person's real store
   is losing or rewriting today. The order to take them in:
   - SMS, Claude Code and Facebook (§1.14–§1.16) first, since their
     losses cannot be re-downloaded;
   - then Cowork, Discord forwards, Garmin and Takeout's volatile
     fields.
2. **Problems** (§1.26–§1.28): one outcome and reason for "file
   missing", fill the empty samples, and record the mirror's fallbacks.
3. **Name the used indexes and drop the unread ones** (§3). This is
   mechanical. Naming needs no rung; each drop does.
4. **The curated seed and stores** (§5): pick Annotations targets by
   name, fill `shown_as`, and spell a handle one way in both stores.
   Drop contacts' `labels` and rename the three `agent` columns.
5. **One spelling for the shared structure** (§2): first the edge
   tables' `owner_id`/`name`, then one `scope_key` shape and
   `sync_runs` for every download. Each source gets the change with its
   next rung, rather than one release rewriting every store.
6. **A test that runs `raw_stores.md`'s "is the copy complete?" queries
   against the TNG library** and expects nothing owed. It would have
   caught the Slack query this change fixes.
7. **The TNG content** (§6).
