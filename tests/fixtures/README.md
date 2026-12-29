# The TNG corpus

Datalib's test data is a made-up mirror of the crew of the USS
Enterprise-D, from *Star Trek: The Next Generation*. Every source
Datalib reads has a fixture in that world: Picard's email and Codex
sessions, Data's ChatGPT account, the ship's air-quality monitors. Together they are the **TNG corpus**.

It exists so that:

1. A fresh clone can run every source end to end without anyone's real
   data. Nothing from a real mirror goes into the repo
   ([`AGENTS.md`](../../AGENTS.md) §"Real data stays out of the repo"),
   so a test, a screenshot or a demo uses this instead.
2. Tests have known rows, threads and attachments to assert against.
3. Anything drawn from it is plainly fictional.

Each fixture lives beside the provider it tests, under
`datalib/backend/etl/providers/<provider>/tests/fixtures/`. This
directory holds what turns them into one synced library: the pipeline
driver, the generators, and the tests over the result.

## Start here

| to… | run |
|---|---|
| see the corpus in the app | `bazelisk run //datalib:dev_tng` ([`first_time_dev.md`](../../docs/dev/first_time_dev.md) §"Quickest first run") |
| build the synced corpus | `bazelisk build //tests/fixtures:ingested_tng` |
| sync it from scratch and check it | `bazelisk test //tests/fixtures:ingested_tng_test` |
| sync the library `dev_tng` opens | `bazelisk test //tests/fixtures:tng_library_test` |
| build the sample library a release publishes | `bazelisk build //tests/fixtures:sample_library` ([`sample_library.md`](../../docs/user/sample_library.md)) |

`dev_tng` lays the corpus down as a library in a temporary directory
and opens the app on it, with Picard's curated contacts, annotations and
mutes ([`curated/`](curated/)) in its contacts and Annotations apps, and
the `photos` applet, which draws the Photos library's pictures. Browsing, search,
curating and syncing all work. The library is the synced corpus with
every source's raw stores, in two kinds:

- **Synced.** A source that reads files where they lie (the table below
  says "files") reads a copy of them under the library's `inputs/`
  folder, so a sync really reads them again.
- **Kept.** Every other source stands in for a service or is built from
  a spec, and nothing outside the fixture build can replay that. Its
  download is turned off (`common.download = false`), and it publishes
  what its raw store already holds, as a source whose upstream is gone
  does in a person's library.

The library has no record of having run anything, so the first sync
runs every step, and each finds nothing new. The TNG sample library a
release publishes (`:sample_library`) is the same library with Picard's
curated stores, synced once
([`docs/user/sample_library.md`](../../docs/user/sample_library.md)).
The Docker image's demo is Elizabeth Bennet's library instead
([`examples/pride_and_prejudice/`](../../examples/pride_and_prejudice/README.md)).

## Conventions

- **Picard holds the account** in most sources. His email address is
  `picard@enterprise.starfleet`, his Claude Code projects are under
  `/Users/picard/`, and he is usually "me" in a chat. Some sources
  belong to another officer (Data's ChatGPT account) or to the ship
  (YoLink's sensors, the AirVisual monitors).
- **"Now" is `2369-04-15T00:00:00+00:00`.** The pipeline hands every
  step that instant as `DATALIB_DAG_NOW`, so anything measured from now
  (a "since" window) and every `*_at_utc` stamp a step writes in its
  stores is that instant, the same every build. Four kinds of stamp
  are not, and `ingested_tng_test.py` (`STAMPS_NOT_FROM_THE_RUN`) names
  the columns:
  1. `_datalib_meta.written_at_utc`, when a build opened the store.
  2. The grid's `*_at_utc` twins of a record's own times.
  3. Signal's `ingested_backups.ingested_at_utc`, which orders the
     snapshots one run reads.
  4. What the runner keeps under `system/` and what the app keeps under
     `datalib_curated/`, which the clock stamps.
- **Ids say they are fake.** Hand-written UUIDs follow
  `XXXXXXXX-1701-4d00-8000-…` (1701 is the ship's registry number),
  and ChatGPT's user id is `user-FAKE0DATAANDROID0POSITRONIC1`.
- **Keys are public constants.** The Signal backup passphrase and the
  WhatsApp root key are 64 zeros. They are not secrets; a fixed key
  lets the real decryption code run on made-up backups.
- **Shapes are real; content is not.** A fixture copies the keys,
  tables and quirks of a real export or API answer, and fills them with
  TNG content. The header of each generator, or the provider's
  `INGEST.md`, says what real data its shapes were read from.
- **Some images keep their own licence.** The photos on the contact
  cards are actors' photos from Wikimedia Commons, credited in
  [`carddav_tng/README.md`](../../datalib/backend/etl/providers/contacts/tests/fixtures/carddav_tng/README.md).
  The Photos library's pictures are Library of Congress photographs
  with no known restrictions, credited in
  [`loc_photos/README.md`](loc_photos/README.md).

## How a fixture reaches the index

[`run_sync_pipeline.py`](run_sync_pipeline.py) turns every fixture into
a source in one data root, writes a config with a download step and a
render step for each, and syncs it. What it shares with every other made-up
library on the way from fixture files to a library a person opens (the
config, staging the inputs, the playback tapes, packing the zip, curating
through the applets' routes) is [`library_builder.py`](library_builder.py),
which `make_sample_library.py`, `curated/` and the example libraries
under [`examples/`](../../examples/) take too. A fixture gets in one of four ways:

- **Recorded API answers.** For a source that talks to a web service,
  `datalib-step synthesize <type>` reads the fixture and writes the
  HTTP exchanges the download would make as playback tapes. The
  download then runs its real code against those tapes instead of the
  network. Garmin's and Google Drive's fixtures are a JSON spec the
  synthesizer expands; the others are the answers themselves.
- **Files read where they lie.** For a source that reads an export or
  a local folder, the driver copies the fixture into the data root at
  `inputs/<source>/`, and the download step reads that copy as it would
  read a person's own folder. The copies are real files, because a
  sandbox's inputs are links and some readers follow none, and they are
  the library's `inputs/` too.
  The markdown notes folder is copied the same way and then given the
  symbolic links its manifest lists, since Bazel turns every file into
  a link and follows a link to a folder.
- **A spec expanded into a backup.** Signal's and WhatsApp's fixtures
  are a JSON spec; `signal-make-fixture` and `whatsapp-make-fixture`
  turn each into an encrypted backup in the data root, which the
  download then decrypts. Beeper's is SQL and media, which
  [`make_beeper_texts.py`](make_beeper_texts.py) lays out there as a
  Beeper Texts data directory.
- **A store written for it.** YoLink fetches its data with a plain
  `curl`, which the playback tapes cannot stand in for, so
  `yolink-make-fixture` writes its raw store from a spec and the
  pipeline runs only its render step (`PRESEEDED_RAW` in the driver).

**Paths.** The config names every file and folder a download reads
relative to the data root (`inputs/tng_pdfs/pdf_tng`), which a step
runs in ([`config_model.md`](../../docs/dev/config_model.md) §"Paths:
relative to the library"). A store that records such a path records it
as written, so nothing the build ships holds the folder it ran in, which
would change with the sandbox and name the builder's home directory.
[`check_build_paths.py`](check_build_paths.py) refuses the build if a
store does.

The genrule runs every sync through `datalib-http`, driven over its API
the way the web client drives it ([`sync_drivers.py`](sync_drivers.py)).
`:ingested_tng_test` runs the same driver through `datalib-pipeline`, so
both are covered over the same corpus.

**Free space.** The config the driver writes holds every step under
200 MB free (its `[disk_space]` table, `DISK_FLOOR`), not the 10 GB a
person's root defaults to, so the build runs on a nearly full disk.
Under that floor the loop would wait for space a build never frees, so
either driver fails at once with the loop's own words for the hold
(`:sync_drivers_test`). A sync that is still unfinished after 30 minutes
fails too, naming each step it was waiting on.

## The fixtures

`P` is `datalib/backend/etl/providers`. Every fixture in the first
table is in `:ingested_tng`.

| source type | fixture | how it gets in |
|---|---|---|
| `claude` | `P/claude/tests/fixtures/claude_export/` | recorded API answers |
| `chatgpt` | `P/chatgpt/tests/fixtures/chatgpt_api/` | recorded API answers |
| `slack` | `P/slack/tests/fixtures/slack_api/`, then `slack_api_v2/` | recorded API answers; `v2` is the workspace one sync later |
| `github` | `P/github/tests/fixtures/github_api/` | recorded API answers |
| `gitlab` | `P/gitlab/tests/fixtures/gitlab_api/` | recorded API answers |
| `notion` | `P/notion/tests/fixtures/notion_web/` | recorded API answers, synced with two roots, so a database and a page above a root that is not mirrored are in the tree |
| `garmin` | `P/garmin/tests/fixtures/garmin_tng/tng.json` | spec → recorded API answers |
| `google_drive` | `P/google_drive/tests/fixtures/google_drive_tng/tng.json` | spec → recorded API answers |
| `google_chat` | `P/google_chat/tests/fixtures/google_chat_tng/`, written by [`make_google_chat_fixtures.py`](make_google_chat_fixtures.py) | recorded API answers, from what the account can see; one direct message is with a deleted account, which refuses its members and its events, and one is with an app, whose membership gives no name |
| `discord` | `P/discord/tests/fixtures/discord_tng/`, written by [`make_discord_fixtures.py`](make_discord_fixtures.py) and [`draw_discord_files.py`](draw_discord_files.py) | recorded API answers, from what the account can see; the crew are in 2024, the latest century a Discord id can name |
| `granola` | `P/granola/tests/fixtures/granola_tng/` | recorded API answers: the account, four meetings and their transcript pages |
| `contacts` | `P/contacts/tests/fixtures/carddav_tng/`, then `carddav_tng_v2/` | files; `v2` is the address books one sync later |
| `email` | `P/email/tests/fixtures/mbox/star_trek.mbox` | files (a Google Takeout mbox) |
| `google_takeout` | `P/google_takeout/tests/fixtures/Takeout/` | files |
| `linkedin` | `P/linkedin/tests/fixtures/linkedin_tng/` | files |
| `sms_backup_restore` | `P/sms_backup_restore/tests/fixtures/sms_backup_restore_tng/` | files |
| `facebook` | `P/facebook/tests/fixtures/facebook_tng/` | files |
| `gpx` | `P/gpx/tests/fixtures/gpx_tng/` | files: five recordings, each as a different app writes GPX, and ten all-day ones the build writes with [`make_gpx_fixtures.py`](make_gpx_fixtures.py) |
| `pdf` | `P/pdf/tests/fixtures/pdf_tng/` | files, written by [`make_pdf_fixtures.py`](make_pdf_fixtures.py) |
| `markdown` | `P/markdown/tests/fixtures/markdown_tng/`, and the symbolic links `markdown_tng_links.json` lists beside it | files: notes, images and links; every file last modified at 1980-01-01T00:00:00 UTC (`VAULT_MTIME` in [`run_sync_pipeline.py`](run_sync_pipeline.py)) |
| `claude_code` | `P/claude_code/tests/fixtures/claude_code_tng/` | files, written by [`make_claude_code_fixtures.py`](make_claude_code_fixtures.py) |
| `codex` | `P/codex/tests/fixtures/codex_tng/` | files, written by [`make_codex_fixtures.py`](make_codex_fixtures.py) |
| `calendar` | `P/calendar/tests/fixtures/calendar_tng/` | files (three `.ics` calendars, one event on all three) |
| `calendar` | `P/calendar/tests/fixtures/google_calendar_tng/` | recorded API answers: Picard's Google calendar list and its events, as the source `google-calendar` |
| `airvisual` | `P/airvisual/tests/fixtures/airvisual_tng/` | files (two monitors' data folders) |
| `signal` | `P/signal/tests/fixtures/signal_tng/tng.json` | spec → encrypted backup |
| `whatsapp` | `P/whatsapp/tests/fixtures/whatsapp_tng/tng.json` | spec → encrypted backup |
| `beeper` | `P/beeper/tests/fixtures/beeper_tng/` | SQL and media → a Beeper Texts directory |
| `apple_photos` | `//datalib/backend/etl/providers/apple_photos:tng_library`, built by [`make_apple_photos_library.py`](make_apple_photos_library.py) | files: a Photos library, its database and the JPEGs Photos draws of its photos ([`loc_photos/`](loc_photos/)), which the `photos` applet shows |
| `yolink` | `P/yolink/tests/fixtures/yolink_tng/tng.json` | spec → raw store; render only |

These TNG fixtures are used by their own provider's tests and are not
in `:ingested_tng`:

| source type | fixture | what it is |
|---|---|---|
| `chatgpt` | `P/chatgpt/tests/fixtures/chatgpt_export/` | ChatGPT's data export, split into parts as the real one is |
| `calendar` | `P/calendar/tests/fixtures/calendar_split_tng/` | one calendar before and after a recurring series is split |
| `media` | `P/media/tests/fixtures/media_tng/` | photos, music and video, written by [`make_media_fixtures.py`](make_media_fixtures.py) |
| `file_inventory` | `P/file_inventory/tests/fixtures/file_inventory_tng/` | a folder to list; `materialize_tng_root` also drops it into the root as `file_inventory_scan/` |
| `email` | `//datalib/backend/etl/providers/email:tng_apple_mail` | an Apple Mail folder, built by [`make_apple_mail_folder.py`](make_apple_mail_folder.py) |
| `apple_messages` | `//datalib/backend/etl/providers/apple_messages:tng_chat_db` | a Messages `chat.db`, built by [`make_apple_messages_db.py`](make_apple_messages_db.py) |
| `lightroom` | `//datalib/backend/etl/sqlite_mirror:tng_catalog` | a Lightroom catalog, built by [`make_lightroom_catalog.py`](make_lightroom_catalog.py); also synced on its own as `:ingested_lightroom` (below) |

One fixture is not TNG: `P/perseus/tests/fixtures/perseus_tiny/` is a
page of Thucydides in Greek and English, for the bilingual view
(`bazelisk run //datalib:dev_perseus`).

**Two kinds of generator.** The `make_*.py` scripts named "written by"
above were run by hand and their output is checked in; rerun one with
`uv run python tests/fixtures/<script>` after changing it. Those named
"built by" run as Bazel genrules on every build and nothing they make is
checked in. Both live here, not beside their provider, because
`tests/fixtures` is one of the directories `//:lint_repo` lints as
Python (`PYTHON_LINT_ROOTS` in `scripts/lint_repo.py`). The header of
each one lists the cases its output exists to cover.

## Sources synced on their own

`:ingested_tng` is one action over every source, so a change to any one
of them syncs them all again. A source can instead be synced by itself
with `tng_source` ([`tng_source.bzl`](tng_source.bzl), driven by
[`sync_one_source.py`](sync_one_source.py)): its ingest, its render and
a grid index over it alone, through `datalib-pipeline`, written to
`<name>/index.sqlite`. The build fails if the source leaves no row in
it. Such a source is not in `:ingested_tng`, and the tests that check
it name its index themselves. One source is synced this way:

| target | source | fixture |
|---|---|---|
| `:ingested_lightroom` | `tng_lightroom` (`lightroom`) | `//datalib/backend/etl/sqlite_mirror:tng_catalog` |

## What the build makes

`bazelisk build //tests/fixtures:ingested_tng` writes, under
`bazel-bin/tests/fixtures/ingested/`:

| file | what it is |
|---|---|
| `backend_index.sqlite` | the grid index, a plain SQLite file |
| `rendered.tar` | every source's render tree: markdown, render stores, blobs |
| `rendered_md.tar` | the markdown alone, for the UI's render preview |
| `time_series.tar` | the time-series stores and their index |
| `config_body.toml` | the library's config: every source, the fan-ins and the embeds, with `@INPUTS@` where `materialize_tng_root` writes where the inputs are |
| `library.tar` | every source's raw stores, and the copies of the files the synced sources read |
| `sql_scans.jsonl` | every statement the sync ran: whether its plan walks a whole table or index, the indexes it searches by and the tables it writes, for `sql_scans_test` |
| `store_indexes.jsonl` | every index each store the sync opened declares, but the unique ones, and whether any statement read it, for `sql_scans_test` |

Four more genrules build the search index over it, in steps that Bazel
can cache apart, because embedding is the slow one:
`:ingested_tng_search_index` (`keyword_index.sqlite`,
`search_prompts.tsv`), `:ingested_tng_vectors` (`vectors.tsv`),
`:ingested_tng_inference_cache` (the text's vectors, in
`text/inference_cache.sqlite`) and `:ingested_tng_pictures`
(`inference_cache.sqlite`, with the pictures' vectors beside the
text's, and `search_index.sqlite`, the keyword index marked with what is
embedded, as an `embed` step marks it).

**The pictures' vectors are checked in**, in
[`picture_vectors.tsv`](picture_vectors.tsv), one per picture of the
fixture, keyed by the hash of its pixels, which the `embed_images` step
files it under.
Embedding a picture takes seconds on a CPU, and `rendered.tar` changes
on every build of the fixture (its stamps do), so
`:ingested_tng_pictures` does not embed: it hands the step's own code
the checked-in vectors in place of the model's
(`datalib/backend/datalib_step/lib/tools/fixture_pictures.rs`). It
fails, naming the command below, when a picture of the fixture has no
vector in the file, when the file holds one for a picture the fixture
no longer has, or when the file was embedded with another model than
the one pinned. After changing a picture, or the pin:

```sh
bazelisk run //tests/fixtures:picture_vectors.update
```

`bazelisk test //tests/fixtures:picture_vectors_test` (manual) embeds
them again and checks the file against what the model makes now.
[`lay_tng_root.sh`](lay_tng_root.sh) puts all of it together into a
data root. [`materialize_tng_root.sh`](materialize_tng_root.sh) runs it
on the files in its runfiles, for `dev_tng`, the Playwright suite and
the tests that take a TNG root; `//tests/fixtures/curated:tng` runs it on
their exec paths, then makes Picard's curated stores over that root
through the applets' routes (`curated/datalib_curated.tar`), which
`dev_tng` and the demo lay over theirs.

**Reading what it made.** `backend_index.sqlite` opens in any SQLite.
The render stores in `rendered.tar` are doltlite files, which stock
`sqlite3` cannot open; turn one into a plain SQLite file with
`datalib-doltlite -readonly <store>.doltlite_db .dump | sqlite3 out.sqlite`
([`doltlite.md`](../../docs/dev/doltlite.md#getting-the-data-out-export-to-plain-sqlite)).

**What is stable from build to build.** The rows are; the files are
not. Dump `datalib_nodes`, `documents` and `edges` from two clean builds and
they match byte for byte. The files differ: the index gives itself a
random id (`store_generation`) so a reader can tell a rebuilt index
from the one it read, and doltlite stamps two of its own commits with
the wall clock, so every commit hash after them moves
([`doltlite.md`](../../docs/dev/doltlite.md#plain-sqlite-files-and-sqlite-compatibility)).
The rendered documents are stable too, except the "Store" section of
YoLink's page, which reports the store's commit log. Test the rows, not
the files. To check stability yourself, build into
two fresh roots more than a second apart: two builds in the same second
can agree by luck.

## What checks it

| target | what it asserts |
|---|---|
| `:ingested_tng` itself | refuses to build if a source synced without error but left no rows in the index ([`check_ingested.py`](check_ingested.py)); `:check_ingested_test` proves that check fails |
| `:ingested_tng` itself | refuses to build if a store it ships holds a path under the folder the build ran in ([`check_build_paths.py`](check_build_paths.py)); `:check_build_paths_test` proves that check fails |
| `:ingested_tng_test` | row counts and per-source coverage, over three syncs of one root: fresh, unchanged, and after a `reset` |
| `:render_contract_test` | for every table of every source's raw store: change it, render incrementally and from scratch, and get the same result |
| `//datalib/backend/unified_grid_and_search_index:unified_grid_and_search_index_tests` | `fixture_db_snapshot`, an insta snapshot of the index's rows; `fixture_terms_snapshot`, what each row answers to (`from:`, `to:`, `with:`, `label:`, `pictured:`, …), one snapshot per source, and the handles' names; `fixture_tree_snapshot`, each source's tree of rows and what each row is also filed under, after checking that every parent is a row, `document_uuid` names the row's document and `place_uuid` the nearest place above. All three over `:ingested_tng`, the last two over `:ingested_lightroom` too |
| `//datalib/backend/applets:applet_unittests` | `search_finds_itself_tests`: every row is found by each key's value, each search term, each pasted id and its rarest word; over `:ingested_lightroom`, by each key, term and pasted id, its caption as a phrase and its own H3 cell |
| `//datalib/backend/datalib_step:step_tests` | `index_text`, the text search draws from each fixture document, as one snapshot per source |
| each provider's own tests | its parse and render snapshots, over its own fixture |
| `//datalib/ui:e2e_test` | the Playwright suite, against a root from `materialize_tng_root` |
| `//datalib/backend/curated_overlay:tng_overlay_test` | Picard's curated stores laid over the root `materialize_tng_root` builds: those this build's routes make ([`curated/`](curated/)`:tng`), whose every contact, merge, `me`, label, star, thumb, comment, mute and bookmark fits the corpus; and each set a release left (`curated/shapes/`), which this build must bring to the same shape ([`curated_overlay/README.md`](../../datalib/backend/curated_overlay/README.md)) |
| `:tng_library_test` | the root `materialize_tng_root` lays down syncs as a person's library would: every source that reads files reads the library's own copy, the first sync runs every step and leaves the nodes as the fixture build made them, and a second sync redoes nothing ([`library_sync_test.py`](library_sync_test.py), which each library under [`examples/`](../../examples/) runs too) |
| `:sample_library_test` | the same as `:tng_library_test`, over the sample library a release publishes, unpacked as a person unpacks it: its config's paths are relative to the library ([`make_sample_library.py`](make_sample_library.py)), and it ships the record of the sync its build ran, so its first sync redoes nothing |
| `//datalib/backend/dag:sample_upgrade_test` | each sample library, this build's and each release's, synced by this build, holds what this build makes from the same inputs from nothing, compared store by store ([`store_diff/README.md`](../../datalib/backend/store_diff/README.md)) |
| `:sync_drivers_test` | both sync drivers fail at once, naming the floor, when the loop holds their steps for disk space |
| `:tng_fuzz_test` (manual) | random clicks and killed steps, then a full sync compared with a sync from nothing |

Snapshots are updated through `.update` targets, such as
`//datalib/backend/unified_grid_and_search_index:unified_grid_and_search_index_tests.update`
and `//datalib/backend/datalib_step:index_text.update`
([`testing.md`](../../docs/dev/testing.md)).

## Changing the corpus

**Changing a fixture.** Edit it beside its provider, or edit its
generator and rerun it. Keep it fictional and in the TNG world. Then run
the `.update` targets above and read the snapshot diff: a change to
`index_text` is a change to what search indexes.

**Adding a source to `:ingested_tng`.** In order:

1. A `tng_fixture` filegroup in the provider's `BUILD.bazel`, added to
   `:source_json` here.
2. The fixture's path appended to the `:ingested_tng` genrule's command
   **and** to `_TNG_FIXTURE_ARGS`. Append; don't renumber. The driver
   reads its arguments by position, and those two lists must agree.
3. An entry in the driver's `sources` table, and a line for the new
   argument in its docstring.

`check_ingested.py` fails the build until the new source has rows in
the index, so a source that syncs but indexes nothing cannot slip in.
