# Audit: the code the TNG corpus never reaches, 2026-12-08

A dated record, not reference. It measures which code in ingest, render
and search the TNG corpus never runs, and asks of each piece: does the
corpus lack a shape real data has, or is the code not needed? It was
made at `83ea8bd60`. Read the code before repeating a finding as
current.

## What was measured

LLVM region coverage (the pinned compiler cannot produce branch
coverage; [`coverage.md`](../coverage.md) §"Branch coverage"). A region
is a block, an `if` or `else` arm, a `match` arm or a closure, so an
untaken region inside a function that ran is an untaken branch. Two
measurements:

1. **TNG.** `//tests/fixtures:ingested_tng_test`, which syncs every
   fixture in `:ingested_tng` three times (fresh, unchanged, after a
   reset), plus the applet's searches over the TNG index
   (`//datalib/backend/applets:applet_unittests
   --test_filter=unified_grid_and_search_index::search_`). No `embed`
   step runs in either.
2. **Unit.** Every rust_test under `etl/`,
   `unified_grid_and_search_index/`, `search_index/`, `query/` and
   `datalib_step/` that is not tagged manual, requires-network,
   external or no-sandbox: 177 tests.

A gap is a region the TNG measurement never ran, inside a function it
did run, or a function it never entered. The `?` error return of a
statement that ran was set aside: there are thousands, and none is a
question of data shape. About a third of what was left was also not a
real gap:

- a lone brace;
- the arguments of a `tracing` macro, evaluated only when that level is
  on;
- an error-context closure;
- `DataProcessor::id`, read only to label an error.

**The harness lost every step's profile.** `run_sync_pipeline.py` set
`DATALIB_CHILD_ENV` outright since `5c2e68b41` (2026-11-25), replacing
the `LLVM_PROFILE_FILE` entry `tools/run_coverage.sh` adds. The steps
wrote no profiles, so every download read 0% while the report looked
complete: 156 profiles instead of 1,106. The driver now adds its names
to the value it was given, and `sync_one_source.py` does the same.

### Lines run, per source, under TNG

| lines | sources |
|---|---|
| 0% | not in `:ingested_tng`: apple_messages, apple_photos, baby_connect, file_inventory, lightroom, linear, media, perseus, todoist |
| 30–50% | email 32%, yolink 36% (raw store preseeded), calendar 42%, contacts 45% |
| 60–80% | chatgpt 62%, slack 65%, claude 73%, notion 74%, github 76%, google_drive 76% |
| 80–95% | pdf, garmin, gitlab, airvisual, signal, sms_backup_restore, google_takeout, granola, discord, facebook, beeper, linkedin, whatsapp, claude_code, markdown, codex |

The shared `etl/` crates read 70%, the grid and search index 72%, the
search applet 83%. The low ones are low mostly by design: email,
calendar and contacts each have download modes the corpus does not use
(JMAP, the Gmail API, Apple Mail, CalDAV, CardDAV). Each of those modes
has playback tests of its own, and a unit test reaches 60–80% of the
untaken regions in those sources.

## Verdicts

Each gap was put in one of three classes:

- **A.** The corpus lacks a shape real data has.
- **B.** No real input reaches the code.
- **C.** Fine as is: error handling, an interrupted run, a config
  option, a probe, or a mode tested elsewhere.

Most of the gaps are C. The A and B items are below. Those marked
**Done** were fixed in the change that added this audit; the rest are
open.

### 1. The corpus is synced unlike a person's library

These are not missing records. In each, the fixture's config leaves out
something every real library has. They are the cheapest fixes for the
most code.

1. **No calendar gets `render_occurrences`.** The wizard gives every
   calendar source that step (`ui/src/config/sourceSteps.ts:1385`). The
   driver never does, so `calendar_render/src/occurrences/` never runs
   under TNG, and `ingested_tng_test.py:1229` globs for its store and
   finds nothing without failing. **Done:** the driver adds the step
   for every `calendar` source, and the test requires an
   `occurrences` store with rows for both TNG calendars. Requiring
   rows found that neither calendar listed any: their events are
   dated 2026, the pipeline's clock is 2369, and the window is counted
   from the clock (the rule follower also stops at 2200,
   `calendar-common/src/recur.rs`). The driver gives each calendar's
   step a window reaching back to 2024.
2. **Slack's media download is off** (`run_sync_pipeline.py:1141`),
   because the Slack synthesizer writes no tape for a file's bytes. It
   is on by default for a person. The fixture's PNG is already in
   `slack_api/media/F_DELTA_SHIELD/`. **Done:** the synthesizer serves
   each `media/<file id>/` file at the URL its recorded message names,
   media is on, and the test requires that file in the blob store.
3. **GitHub, GitLab and Notion lists never page.** The synthesizers
   write every list as one answer: no `Link: rel="next"` header
   (`forge-ingest-common/src/client.rs:217`), no Notion `has_more:
   true` (`notion/src/ingest/official.rs`, `walk.rs`), no Cowork
   `next_cursor` (`claude/src/ingest/api.rs:32`). Teach each
   synthesizer to split a list longer than two items.
4. **A second sync with changes** exists only for Slack and contacts.
   Drive, Notion and the forges have incremental branches that only a
   `_v2` fixture would run.

### 2. Shapes to add to the fixtures

In order of how much code each runs and how surely real data has it.
`P` is `datalib/backend/etl/providers`.

1. **Notion database properties.** Rows carry only `title`,
   `rich_text` and `select`. Add status, multi_select, people, a date
   with an end, checkbox, number, url, email and phone
   (`notion_render/src/render/render.rs:236-312`). The `_` arm there
   renders formula, relation, rollup and files as nothing; decide
   whether that is wanted.
2. **Google Drive: a Sheet, a deck, and a richer Doc.** `tng.json`
   holds Docs only. Add a third list level, headings 3–6, a rule,
   superscript, a positioned image, a Drawing (no unsupported element
   exists in the corpus now), a table with an empty cell, and a
   comment reply that reopens a thread (`google_drive_render/src/doc.rs`,
   `comments.rs`).
3. **Signal: what every real backup holds**, in
   `signal_make_fixture.rs`: an `AccountData` frame; the ReleaseNotes,
   My Story and CallLink recipients; chat updates, remote deletes,
   stickers; and a second snapshot from the same phone
   (`signal/src/ingest/keys.rs`, `mod.rs`, `not_shown.rs`).
4. **Garmin.** Daily metrics beyond the four the spec has (respiration,
   spo2, training readiness, fitness age), `wellnessStartTimeGmt`, a
   manual activity with `"no_file": true`; and FIT records with signed
   and 16-bit fields and a developer field (`garmin/src/synthesize.rs:309`,
   `garmin_render/src/render/fit.rs`).
5. **Email quoting and headers** in `star_trek.mbox`: a reply with an
   "On … wrote:" line and `>` lines (`email_render/src/render/render.rs:1022-1067`),
   a bare address with no display name, a message with no Subject, and
   a `text/calendar` invitation.
6. **Beeper.** The same person on two networks, VIDEO, VOICE,
   MEMBERSHIP and STICKER rows, and a reaction whose target is not in
   the room. The last also runs chat-common's orphan-reaction path,
   which no other source produces.
7. **Calendar.** In the `.ics` files: a floating time with no
   `X-WR-TIMEZONE`, an all-day event with no `DTEND`, an `RDATE`, and
   rules like `BYDAY=3TH`. In the Google calendar fixture, which is two
   single events: a recurring series with a changed and a cancelled
   occurrence, a Meet link and an HTML description.
8. **LLM sessions.** A Console org and a Team org whose `/projects`
   answers 403 (claude); a `system` record with content and a tool
   result given as a list of blocks (`make_claude_code_fixtures.py`); a
   `web_search_call` (codex); a chat with no title (chatgpt, claude);
   an attachment whose bytes now answer 404.
9. **Messaging media.** WhatsApp stickers, documents, a contact card
   and a location with a URL; Facebook gifs, videos, audio and an
   `archived_threads/` folder; SMS call types 4–7 and MMS parts other
   than JPEG.
10. **PDF strings the content hash reads.** Every string in the
    generator is in the Info dict, which the hash skips, so its Real,
    Boolean and String encodings (`pdf/src/ingest/content_hash.rs:130-153`)
    run for every real PDF and for no test.
11. **Search queries no test sends** (`applets/src/unified_grid_and_search_index/search_tests.rs`):
    value suggestions for `channel:`, `subject:`, `project:` and
    `label:`; `-channel:*`, which `searching.md` documents and nothing
    runs as SQL; `rating:>5`; a free-text query with no word.
12. **Smaller:** a PR body that opens with an HTML comment (GitHub,
    GitLab), a GitLab diff note on a removed line, a Granola participant
    known only by email, LinkedIn `Profile.csv` and a group
    conversation, a vCard with a photo URL or no `N`, Takeout Voice
    received and recorded calls, a My Maps layer with custom columns,
    Lightroom picks.

### 3. Code nothing needs

Each was checked by grepping for callers. Those marked ✓ were checked
again for this write-up; the others were checked once.

**No callers:**

- ✓ `etl/src/doltlite_raw.rs:3113-3190`: `write_event_to_raw_storage_layer`,
  `write_events_to_raw_storage_layer`, `bulk_upsert_events`.
- ✓ `etl/files/src/file_changes_scan.rs:384` `could_not_see` (duplicates
  `unseen`); `FileChanges::walk_problems` (duplicates `walk_problems_as`).
- ✓ `etl/render/src/indexed_markdown.rs`: `document_version` (1399),
  `problems_at_pin` (2545).
- ✓ `schema/src/search_terms.rs:126-152` `SearchTermKind::affinity`.
  It ranked the results of a names-and-ids matcher that `5b4b9000d`
  removed. **Done:** deleted.
- ✓ `unified_grid_and_search_index/src/hits/index_state.rs:38` `IndexStamp::last_change`.
- ✓ `P/claude/src/ingest/db.rs:221-227` `RawDb::load_projects`,
  `load_project_docs`.
- `etl/web/src/synthesize.rs:17` `Synthesizer::name` and its 12
  implementations.
- `etl/src/blob_cas.rs:639-655` `BlobBundle::total_bytes`, `iter`,
  `extend`; `chat-common/src/types.rs` `RecipientRole::label`,
  `Replies::missing`.
- `P/slack_render/src/render/mod.rs:172,176` `Message::key`,
  `thread_key`; `P/notion/src/ingest/db.rs:67` `PageUpsert::listed`;
  `P/notion/src/ingest/official.rs` `NotionOfficialClient::new`,
  `network_seconds`; `P/email/src/ingest/db.rs:571` `block_on_load_all`;
  `P/email/src/ingest/schema_raw.rs:531` `RemoteMediaRow::new`.

**Branches that cannot be taken:**

- ✓ `P/whatsapp_render/src/render/parse.rs:149-154`: a second check
  for the `jid` table four lines after the first. The `Runtime::new()`
  fallback at 117-120 is never reached either; it would also drop a
  runtime after a store call, which AGENTS.md forbids. **Done:** both
  gone; parse and the diff scan run on `indexed_markdown::blocking`.
- Trait defaults every implementation overrides, which should become
  required methods: `IndexRepo`'s eleven
  (`unified_grid_and_search_index/src/repo.rs:142-302`), the
  agent-sessions render's `blob_projection` and `render_unit_query`,
  forge-ingest-common's `record_unchanged`. **Done:** `IndexRepo`'s
  and `record_unchanged` are required; the agent-sessions two are gone,
  since both implementations gave the same answer.
- `forge-render-common/src/markdown.rs:155-167`: every caller passes a
  header, so the `Option` and its `*(empty)*` arm go.
- `P/github/src/ingest/db.rs:137`, `P/gitlab/src/ingest/db.rs:106,131`,
  `P/notion/src/ingest/db.rs:1121`: a `continue` on a missing payload
  that the query's own `WHERE payload IS NOT NULL` rules out. If it
  could happen it would drop a record silently; make it an error.
  **Done**, and the same for the Claude download's sessions, events,
  conversations, projects and project docs: a NULL or unparsable
  payload now fails the run with an error naming the row.
- `P/google_takeout/src/ingest/time.rs:117-124`: a `%d` parse after
  `%e` that cannot succeed where `%e` failed.
- `P/slack_render/src/processor.rs:76-104`: rendering from a legacy
  `raw_api/` JSONL tree. Nothing writes that tree. Its reader
  (`parse.rs:806-1070`) is still used by two Slack tests, which would
  need a store instead. `P/chatgpt_render/src/render/parse.rs:800-890`
  is the same for ChatGPT. **Done:** both readers are deleted, and the
  Slack and ChatGPT tests that used them download the same recordings
  through playback into a store and render from it.
- Six extension → content-type tables in google_takeout and markdown.
  The blob store keeps the type it reads from the bytes' signature
  (`etl/src/sniff.rs`), so their image and PDF arms decide nothing.

### 4. Bugs found on the way

These are bugs, not coverage gaps.

- ✓ `P/whatsapp_render/src/render/parse.rs:353`: a media row with no
  `file_path` gets its caption as its `source_url`.
- `P/google_takeout` Voice: Google names every group file "Group
  Conversation - …" and that label is kept as the title. So every real
  group thread is titled "Group Conversation", and the `Group (N
  people)` naming never runs.
- `P/airvisual_render/src/render/parse.rs:253` turns a failed query
  into an empty list, against "No fallbacks".
- `P/google_takeout` Voice `audio_beside` guesses when two recordings
  match; INGEST.md says that case is a `not_found` warning.

## Not covered by this audit

- `embed` and `embed_images`, which no test over TNG runs with the
  model.
- The sources not in `:ingested_tng`. Baby Connect, Linear and Todoist
  have no TNG fixture at all; Apple Messages, Apple Photos, Lightroom,
  media and file_inventory have one that only their own tests read.
- The runner (`dag/`), the config crate and the server, which are not
  questions of data shape.

## How to run it again

The two scripts and the analysis were scratch files; the steps are:

1. `tools/run_coverage.sh //tests/fixtures:ingested_tng_test --
   //datalib/backend/dag:datalib_pipeline_bin
   //datalib/backend/datalib_step:datalib_step` for the sync. Check
   that a download's `processor.rs` reads well above 0%.
2. The same `bazelisk coverage` flags on `applet_unittests` with
   `--test_filter=unified_grid_and_search_index::search_`, and on the
   unit tests above.
3. The wrapper writes lcov, which has line counts only, and deletes its
   merged profile. For regions, merge the profiles yourself and run
   `llvm-cov export --format=text` (JSON) over the result. A region
   whose source text is only `?` is an error return.
