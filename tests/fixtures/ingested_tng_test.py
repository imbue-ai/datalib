"""End-to-end pipeline test.

Drives the fixture-backed sync pipeline three times against a single
data root and asserts on what actually landed in the doltlite stores:

  Run 1: fresh data root — full ingest. Every expected provider must
         appear in the grid index, and signal's resume cursor must be
         recorded.
  Run 2: same data root, no flags — a steady-state re-run. Row counts
         must be IDENTICAL to run 1 (re-running must not duplicate or
         drop rows), signal's cursor must be untouched, and the
         `signal_snapshot_already_ingested` event must be emitted.
  Run 3: `reset` every raw store, then sync — the cursor row is wiped
         and signal re-ingests, so the event must NOT be emitted; the
         store must then converge back to exactly the same contents.

The pytest invokes `run_sync_pipeline.py` as a subprocess (same
contract as the prior sh_test).

Stdlib `unittest` rather than third-party pytest to keep the
toolchain dep graph small — one self-contained test doesn't
justify wiring pytest through pip.parse.

Reading the stores directly: `//third-party/doltlite:doltlite` is a
bazel-built sqlite3-shell CLI linked against the same amalgamation the
pipeline uses (doltlite's on-disk format is not sqlite-file-compatible,
so stock sqlite3 cannot open these). It arrives through `data`, so this
stays hermetic — no system binary. Before it existed this test could
only grep the orchestrator's tracing events out of stderr, which meant
"the pipeline re-downloaded everything on run 2" was indistinguishable
from a pass. The stderr assertions are kept: they cover the one
transition (cursor hit / miss) that leaves no trace in the final state,
since run 3 wipes the cursor and then re-creates it.
"""

from __future__ import annotations

import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tomllib
import unittest
import urllib.parse
import uuid as uuidlib
from datetime import UTC, datetime
from pathlib import Path

# Bazel runfiles layout: under bzlmod, the workspace dir is `_main`.
_BAZEL_WORKSPACE_DIR = "_main"

# Tracing event name emitted by signal download when the
# `ingested_backups` cursor short-circuits a fetch. Source of truth:
# providers/signal/src/ingest/mod.rs.
EV_SIGNAL_ALREADY_INGESTED = "signal_snapshot_already_ingested"

# Providers that must appear in `datalib_nodes` after a full fixture run.
#
# These are `datalib_nodes.provider` values, which are provider *types* and
# so don't always match the DAG step names (the carddav source reports
# `contacts`, and every email mode — JMAP, Gmail API, mbox — reports
# `email`).
#
# Keep this exhaustive over the sources run_sync_pipeline.py
# configures. The first draft had to omit `gitlab`, which turned out to
# be a dead fixture rather than an intended exclusion — its records
# spelled the project path `project_path` while every consumer had
# moved to `project_full_path`, so it silently produced nothing for
# three months. A source that stops producing rows should fail here,
# not disappear quietly.
# Providers still minting `datalib_nodes.uuid` values that are not UUIDs.
#
# Empty, and it must stay that way. It held `claude` and `chatgpt`,
# the two that passed an upstream id through verbatim (or lightly
# prefixed) instead of deriving a v5: claude emitted
# `tu-{tool_use_id}` / `tr-{tool_use_id}` / `th-{msg_uuid}-{idx}` /
# `pdesc-{project_uuid}` for its structural blocks, and chatgpt used
# ChatGPT's `conversation_id` / `message_id` directly. Both now mint
# through `datalib_id::entity_id`.
#
# Kept as an empty allowlist rather than deleted so the assertion below
# stays an exact-set comparison: a provider that starts leaking an
# upstream id into `datalib_nodes.uuid` fails here by name, and adding it
# to this set is a deliberate act someone has to justify in review
# rather than a silent drift.
NON_UUID_PK_PROVIDERS: frozenset[str] = frozenset()

# ── datalib_id recipe, reimplemented ────────────────────────────────
#
# Deliberately a second implementation rather than a call into the Rust
# one. Asserting `entity_id(...) == uuid` by invoking the same function
# that produced the uuid proves only that the function is
# deterministic. Recomputing it here from the columns the renderer
# stored pins the actual contract: that `upstream_id` and
# `upstream_entity_kind` really are the inputs `uuid` was derived from,
# that the stamp in the id is the row's `created_at`, and that the wire
# format hasn't drifted. A renderer that stamps a plausible-looking but
# wrong backpointer fails here and nowhere else.
#
# Source of truth: datalib/backend/id/src/lib.rs. If that file's
# namespace, separator, component order or layout changes, this must
# change with it — which is the point.
DATALIB_ID_NS = uuidlib.UUID(bytes=b"datalib-id-ns-v1")
ID_SEP = "\x1f"
MAX_STAMP_MS = (1 << 48) - 1

# Every `problems` row the fixture produces, per source. The ids are
# `datalib_id::problem_id` over (source, stage, scope, item, field,
# reason, rule) and nothing else, which is why they can be written down.
# The columns are `_problems()`'s, `|`-joined by the doltlite shell.
#
# Most are what the fixture's own gaps look like once a download records
# what it could not fetch instead of only logging it: an attachment
# whose bytes the claude fixture never had, the facebook video that is
# deliberately absent from the export, the PDF built to be corrupt.
# One is the record built to fail: conversation `c0000006`'s reply
# carries `created_at = "stardate 47988.1"`, which the claude renderer
# records as a nulled `created_at` on that message. Google Takeout's are
# entries shaped like a real export's: an attachment its message names
# and the export lacks, a watch-history entry that is not a video, a
# saved place with no date; the files no feed reads; and what the
# account's Chat membership says of a space.
#
# A fetch row names only the raw record its download held, in the
# download's own store; render says which node that record belongs
# to (`entity_items`), and the reader links the two when it reads them.
POISONED_PROBLEM = (
    "6df47df9-b6ad-5372-942e-5db5e4d068bb"  # problem_uuid
    "|warning|parse|markdown"
    "|00000000-0000-8fda-8a1d-506771450366"  # the conversation's document_uuid
    # The reply's item uuid. Its `created_at` would not parse, so the
    # item inherited the previous message's stamp — which is what the
    # id's leading bits carry.
    "|0b75c4b3-d900-82bf-a477-9591b8f289e5"
    "|created_at|coercion_failed|stardate 47988.1"
)
CLAUDE_ATTACHMENT_WITHOUT_BYTES = (
    "7e0bd203-7160-5b88-9b5a-40f601984129"
    "|error|fetch|entity"
    "|claude_attachments:c0000004-1701-4d00-8000-00000000c004"
    "#f0000001-1701-4d00-8000-0000000f0001"
    "|||fetch_failed|no recorded response: GET https://claude.ai/api/organizations"
    "/0aa00000-1701-4d00-8000-0000000000aa/files/f0000001-1701-4d00-8000-0000000f0001/contents"
)
FACEBOOK_VIDEO_NOT_IN_EXPORT = (
    "1c9f7753-ba2d-5a9e-8fbb-b9b6a0d5ad13"
    "|warning|fetch|entity"
    "|media_blobs:459de207-00ca-5ade-a05e-095a6835da4d"
    "#your_facebook_activity/posts/media/videos/600000000000001.mp4"
    "|||not_found|media file not in the export"
)
# Facebook's render reports every field it leaves unread, by its shape
# alone, on the document and at the item's section, so a run over a real
# export says what it left out (facebook_render/TRANSLATE.md §"Problems").
FACEBOOK_CALL_DURATION_UNREAD = (
    "7bda7474-935d-53d5-8ee0-9202b4093c5c"
    "|warning|parse|markdown"
    "|00000000-0000-8c82-8a32-5b80abc87553"  # Riker's conversation
    "|0b75aa8d-8300-8a42-b652-9507008d5441"  # the video-chat message
    "|call_duration|uncovered_type|int"
)
# Both photos of one of his messages carry a key the render does not read:
# one problem, found twice.
FACEBOOK_PHOTOS_BACKUP_UNREAD = (
    "fe43f467-e8ec-5d00-960a-e8f681ab7e97"
    "|warning|parse|markdown"
    "|00000000-0000-8c82-8a32-5b80abc87553"  # Riker's conversation
    "|0b75aa88-04c0-89b5-a659-bd6a070a5dd7"  # the message with two photos
    "|backup_uri|uncovered_type|2 times: string(44 chars)"
)
FACEBOOK_TEN_FORWARD = "00000000-0000-8ef0-a5ad-33a9d1bb3c0b"  # its document
FACEBOOK_SENDER_WHO_LEFT = (
    "4351998a-60ae-52f5-a8d4-3721f9bb495c"
    f"|info|parse|markdown|{FACEBOOK_TEN_FORWARD}"
    "|0b75aab9-7500-8649-a7c9-bcf2a91acd15"  # Wesley's message
    "|sender_name|noted|a sender the conversation's participants do not list "
    "(left the conversation?)"
)
FACEBOOK_DELETED_ACCOUNTS_TOGETHER = (
    "0cee67d6-5f70-5431-b534-070a8a93ecec"
    f"|info|parse|markdown|{FACEBOOK_TEN_FORWARD}"
    "|0b75aab3-f6c0-82ed-9976-ca875cebaeb6"  # the conversation's first message
    "|participants|noted|3 deleted accounts among 7 participants; "
    "their messages cannot be told apart"
)
FACEBOOK_EDIT_OF_A_DELETED_POST = (
    "290e595a-6488-5991-a8fc-8039410b070e"
    "|info|parse|markdown"
    "|00000000-0000-8709-9b9f-6daf23a20dfe"  # the post of its own it renders as
    "|0b758cb8-cb00-8cdb-9093-e1e57b64491b"  # its one item, the last version
    "|Text|noted|an edit of a post the export no longer has; rendered as a post "
    "of its own"
)
FACEBOOK_GROUP_LEFT_SINCE = (
    "1c2b2222-725a-568a-9107-f24220ba8f4e"
    "|info|parse|markdown"
    "|00000000-0000-8f4d-b0a7-cfeb302ede83"  # the post in Away Team Photographers
    "|0b754b28-2000-83b2-9916-69a95bb3c612"
    "|title|noted|a group post whose group the membership file does not name"
)
# Tables each export holds that no feed reads, one row a source.
FACEBOOK_TABLES_NOT_READ = (
    "0062f189-273d-5e65-99f6-8209086dad23|info|render|entity|unrendered_tables:all|||"
    "deliberate_loss|Stored and not searchable, 3 rows in table(s): "
    "ads_information_story_views_in_past_7_days, "
    "logged_information_search_your_search_history, "
    "your_facebook_activity_posts_your_videos"
)
# The TNG ride's activity file is not a FIT file, so `render_time_series`
# leaves its time series out and keeps a warning in its own store, which
# `unified_grid_and_search_index` copies into the index under the step's own stage.
GARMIN_RIDE_WITH_NO_FIT = (
    "5692ad7c-fce5-54e6-96af-eb91974cbf89|warning|time_series|entity|17010414002"
    "|0b75b6c5-de60-825f-9377-d4c871ea50f0||render_failed|no .FIT signature"
)
PDFS_WITH_NO_TEXT = (
    "367437b3-10b1-5533-b0b8-4e053e6b1f50|warning|fetch|entity|"
    "skipped:documents_without_text:d87ed6ee29c701a9|||deliberate_loss|"
    "2 PDFs are not searchable, with no text we can read (no OCR yet, or fonts "
    "that do not decode). One is holodeck/scanned_blueprint.pdf"
)
PDF_THAT_WILL_NOT_IDENTIFY = (
    "e34ff8cb-e1ee-5d43-830a-1c652ae990a2"
    "|error|fetch|entity"
    "|pdf_paths:holodeck/corrupt.pdf"
    "|||fetch_failed|classify: Invalid PDF structure"
)
# The TNG backup keeps the message row of a photo deleted off the phone;
# the other attachments resolve and say nothing.
WHATSAPP_PHOTO_NOT_IN_BACKUP = (
    "4a7fcf9d-734b-5848-8e07-f0cd6bcd7491"
    "|warning|parse|markdown"
    "|00000000-0000-8d08-85b0-d2533cc3a460"
    "|0b50e817-2480-8dbf-8855-78fecef33dc9"  # message TNG0013
    "|attachment|fetch_failed|Media/WhatsApp Images/holodeck-poker-night.jpg"
    " is not among the media files the backup holds"
)
# Worf's message of a type the render does not know, with no text: a
# system line in the chat, and this row.
WHATSAPP_TYPE_NOT_DRAWN = (
    "ae76f3d0-fc3d-5122-8a45-66261f6f58a6"
    "|warning|parse|markdown"
    "|00000000-0000-8b1c-9241-3a10a9e8b6d0"
    "|0b50e820-4c40-8003-9028-7c0d756b4da2"  # message TNG0024
    "|message_type|uncovered_type"
    "|message_type 87 with no text, which render does not know how to draw"
)
# A system notice in a chat the backup no longer has (TNG0027): nowhere
# to show it, so it is dropped, and this info row says so.
WHATSAPP_NOTICE_WITHOUT_CHAT = (
    "789d712d-d134-586e-90dc-c64a7db41665"
    "|info|parse|entity|message:27|||deliberate_loss"
    "|a system notice in chat_row_id 999, which the backup no longer has"
)
# The parts of Slack messages the fixture holds that the render does not
# draw: the away team's call, the roster's input box and Worf's
# attachment of buttons alone. Each one's document says so.
SLACK_CALL_NOT_SHOWN = (
    "1860e56d-3cbf-504d-ab0b-df061b1bfe4a"
    "|info|parse|markdown"
    "|00000000-0000-80d6-b5a5-2617d0679dab"
    "|0b7698ff-2340-8846-8c6a-4796fd32ae08"
    "|blocks|uncovered_type|1 message here holds what is not shown: call block"
)
SLACK_INPUT_NOT_SHOWN = (
    "422b80c3-339a-535d-9e2e-b6ec591efab5"
    "|info|parse|markdown"
    "|00000000-0000-8ac1-a181-7b8e737cbd85"
    "|0b7698ff-1788-803e-99f1-66c2a1e051e2"
    "|blocks|uncovered_type|1 message here holds what is not shown: input block"
)
SLACK_BUTTONS_NOT_SHOWN = (
    "99912abf-ac81-583b-86fb-b024266b1050"
    "|info|parse|markdown"
    "|00000000-0000-8d9c-9316-43944fcd9e60"
    "|0b7698ff-1f58-8154-ac8f-29f1f51d27f8"
    "|attachments|uncovered_type"
    "|1 message here holds what is not shown: attachment with nothing to show"
)
TAKEOUT_POST_NOT_A_VIDEO = (
    "50d82e65-dc5d-522f-afdd-0ded04b3d8f0"
    "|warning|fetch|entity"
    "|skipped:youtube_watch_history:e81888464c90ec04"
    "||videoUrl|deliberate_loss|www.youtube.com/post"
)
TAKEOUT_CHAT_ATTACHMENT_NOT_IN_EXPORT = (
    "4cb0e56c-1c2a-5434-99d0-ae3c9838b39e"
    "|warning|fetch|entity"
    "|chat_attachments:TNG-BRIDGE/T2/T2#TNG-BRIDGE/T2/T2/risa-shore-leave.png"
    "|||not_found|<name>.png is not in the export"
)
# A Chat attachment named with no extension, which Google wrote as two
# numbered files; which one it is is not guessed.
TAKEOUT_CHAT_ATTACHMENT_AMBIGUOUS = (
    "b970298b-1c51-5e25-85cb-0c8e22d9dffc"
    "|warning|fetch|entity"
    "|chat_attachments:TNG-BRIDGE/T3/T3#TNG-BRIDGE/T3/T3/File-tricorder-scan"
    "|||not_found|<name> could be any of 2 files in the export"
)
# Every kind of file no feed reads is a row, named by the shape of its
# path: a warning where nothing reads it, a note where it is left out on
# purpose.
TAKEOUT_UNREAD_FILES = [
    (
        "0b9b217a-c9c3-5247-971c-58196290fc61|info|fetch|entity"
        "|skipped:unread_files:0d2eec9b183d1d83||file|noted"
        "|archive_browser.html: 1 file (757 bytes) left out on purpose:"
        " Takeout's own index of the export"
    ),
    (
        "3c9428df-aa3d-591f-a4a8-8a568bc14ace|info|fetch|entity"
        "|skipped:unread_files:2fbca57a07910868||file|noted"
        "|Chrome/History.json: 1 file (27 bytes) left out on purpose:"
        " browser history, bookmarks, settings and autofill"
    ),
    (
        "4d7311bb-8751-593b-a3e2-80c298e0ae3b|warning|fetch|entity"
        "|skipped:unread_files:cdda41ed1b897705||file|uncovered_type"
        "|Tasks/Tasks.json: 1 file (716 bytes) that no feed reads"
    ),
    (
        "e348beb8-1f24-5da7-b962-193299a74a22|warning|fetch|entity"
        "|skipped:unread_files:0bf544a34be30f8f||file|uncovered_type"
        "|Gemini/gemini_scheduled_actions_data.html: 1 file (14 bytes) that no feed reads"
    ),
    (
        "e9c2e034-ddb1-5a2a-871d-79455adc1169|warning|fetch|entity"
        "|skipped:unread_files:b46675de73f27a2b||file|uncovered_type"
        "|Keep/<name>.json: 1 file (419 bytes) that no feed reads"
    ),
    (
        "f67c52ab-bc75-5d8f-a41e-99c4a4f0b8b6|info|fetch|entity"
        "|skipped:unread_files:36e7e4c1c5fd7e8a||file|noted"
        "|Google Play Books/<name>/<name>.pdf: 1 file (18 bytes) left out"
        " on purpose: the books themselves"
    ),
    (
        "eb0f0733-b37b-504e-80a5-d90d38997842|warning|fetch|entity"
        "|skipped:unread_files:e7e2c6623c092428||file|uncovered_type"
        "|Gemini/gemini_gems_data.html: 1 file (14 bytes) that no feed reads"
    ),
]
# Where Google has no location for a place it writes a sentence in its
# `Comment`: a note on the review and on the saved place, not text.
TAKEOUT_NO_LOCATION_NOTES = [
    (
        "42bdbe92-e618-52c7-b981-842c32d5c701|info|parse|markdown"
        "|00000000-0000-84b4-80af-50ab120b27f4"
        "|019d7bfb-e900-8689-b06f-03ee09f0819c"
        "|Comment|noted|Google has no location for this place"
    ),
    (
        "6c79e982-d90c-5ced-b21c-6f1af19ff4f6|info|parse|markdown"
        "|00000000-0000-84b4-80af-50ab120b27f4"
        "|019ca869-5000-8c1e-8c4a-e9f5104df6a9"
        "|Comment|noted|Google has no location for this place"
    ),
]
# What the account's `user_info.json` says of the Ten Forward space,
# noted on its first message.
TAKEOUT_CHAT_SPACE_NOTES = [
    (
        "51769ff0-5881-5d20-ab49-fc6aa76b8e52|info|parse|markdown"
        "|00000000-0000-8e5f-8eb1-967f63ffb4eb"
        "|019573e8-ee00-8ccc-bca0-7b369a4046d2"
        "|membership_state|noted"
        "|the account's membership of this conversation is MEMBER_NOT_A_MEMBER"
    ),
    (
        "46197332-6763-5662-989b-93a88c804f68|info|parse|markdown"
        "|00000000-0000-8e5f-8eb1-967f63ffb4eb"
        "|019573e8-ee00-8ccc-bca0-7b369a4046d2"
        "|starred_group_id|noted|the account starred this conversation"
    ),
]
TAKEOUT_SAVED_PLACE_WITHOUT_KEY = (
    "5e4f794e-967e-5d6e-ac01-3e5031ebe907"
    "|error|fetch|entity"
    "|skipped:maps_saved_places:17f4280e0ea1d5c3"
    "||date|no_identity|"
)
# Discord's 404 for a file, a file over the fixture's 1 MB limit, a server
# the config names and the account is not in, and Q's message of a type no
# build knows.
DISCORD_FILE_GONE = (
    "3ebf1167-47eb-5e00-a32a-0cbec4cd3e45"
    "|error|fetch|entity|discord_attachments"
    ":1224633672007681701#01235186960302081702#1235186960302081701"
    "|||fetch_failed|HTTP 404"
)
DISCORD_FILE_TOO_LARGE = (
    "e2bcbf56-056b-5eea-9842-2bc44dc59d7e"
    "|warning|fetch|entity|discord_attachments"
    ":1224633672007681701#01235186456985601702#1235186456985601701"
    "|||over_size_limit|size 48000000 > limit 1000000"
)
DISCORD_NOT_IN_SERVER = (
    "c5746f44-4125-50f8-bcc1-b776bb1cb088"
    "|warning|fetch|entity|config:servers:Deep Space Nine"
    "||servers|not_found|the account is in no such server; it is in: "
    "USS Enterprise, Starfleet Academy, Ferengi Commerce Authority"
)
DISCORD_UNKNOWN_TYPE = (
    "c729c0ca-afe2-5cbc-b707-8f13abf2c2fa"
    "|info|parse|markdown"
    "|00000000-0000-88dc-9673-98f058735e2a"  # the Enterprise's #bridge
    "|018f38d6-eac0-8bbe-8261-cb05b68e8f33"
    "|type|uncovered_type|a message of type 99, shown as its text alone"
)
NOTE_NOT_UTF8 = (
    "5f31f72e-81b3-586c-8d7c-83ba9aa903d9"
    "|warning|fetch|entity|ingested_files:markdown/files:Sickbay/Medical log.md"
    "||text|coercion_failed"
    "|not UTF-8 from byte 132: each byte that is not is stored as U+FFFD"
)
# Riker's away-team deck shows two images linked from a host that is not
# Google's: the download leaves them out, and the deck lacks both.
DRIVE_DECK = "00000000-0000-82ba-9f1d-9e3d360751f4"
DRIVE_IMAGES_LEFT_OUT = (
    "b23dac23-863a-51d9-8c97-e08c480a4eac"
    "|warning|fetch|entity|files:1RikerAwayTeamBriefing"
    "|||fetch_failed|2 image(s) were left out, their links not on "
    "docs.google.com or googleusercontent.com: "
    "https://holodeck.example/p2_bandi.png, https://holodeck.example/p2_tunnels.png"
)
# Each is a problem of its own, on the slide it is missing from.
DRIVE_SECOND_SLIDE = "00000000-0000-88fd-b596-80c647a4bac4"
DRIVE_IMAGES_MISSING = [
    (
        "97d0f089-3893-5acd-b984-7e9aea359c20"
        f"|warning|render|markdown|{DRIVE_DECK}|{DRIVE_SECOND_SLIDE}"
        "|image|blob_missing|The Bandi city, simulated"
    ),
    (
        "341ff42a-457e-5b05-8a31-1afa4bd87fc0"
        f"|warning|render|markdown|{DRIVE_DECK}|{DRIVE_SECOND_SLIDE}"
        "|image|blob_missing|The tunnels below it, simulated"
    ),
]
# The Klingon reception is on three calendars, and the second and third
# copies each say something else: a problem for each.
CALENDAR_COPIES_DIFFER = [
    f"{problem}|info|parse|markdown|00000000-0000-8809-b2d8-95faeb21f0ec"
    f"|||deliberate_loss|{calendar} holds this event too, and its copy says "
    "something else; that copy is not shown"
    for problem, calendar in [
        ("9656b856-c7a3-5052-9b35-b2cd9b39b59c", "Engineering"),
        ("4a80dff0-88a3-5fd7-9ee9-eeb36f3d7080", "Ten Forward"),
    ]
]
# What each problem a download found is filed under
# (`IngestedTngTest._problem_nodes`).
EXPECTED_DOWNLOAD_FILINGS = {
    "claude-api": [
        "error|Chat|Tricorder Image Diagnostic|c0000004-1701-4d00-8000-00000000c004"
    ],
    "discord": [
        "error|Discord Message||1235186960302081702",
        "warning|Discord Message||1235186456985601702",
        "warning|Step|discord/ingest|",
    ],
    # A feed the render does not draw, so its source holds it.
    "facebook": ["warning|Source Data|facebook|"],
    "google-drive": ["warning|Google Slides|Away team briefing|1RikerAwayTeamBriefing"],
    "google-takeout": [
        "error|Source Data|google-takeout|",
        "warning|Google Chat Message||TNG-BRIDGE/T2/T2",
        "warning|Google Chat Message||TNG-BRIDGE/T3/T3",
        *["warning|Source Data|google-takeout|"] * 5,
    ],
    "tng_notes": ["warning|Note|Medical log|Sickbay/Medical log.md"],
    "tng_pdfs": ["error|Folder|holodeck|holodeck", "warning|Source Data|tng_pdfs|"],
}
# The same of what the steps that render no document found.
EXPECTED_STEP_FILINGS = {
    "render_time_series": {
        "garmin": [
            "warning|Garmin Activity|Cycling: Deck 12 to Engineering|17010414002"
        ]
    },
}
EXPECTED_PROBLEMS = {
    "claude-api": [POISONED_PROBLEM, CLAUDE_ATTACHMENT_WITHOUT_BYTES],
    "garmin": [GARMIN_RIDE_WITH_NO_FIT],
    "discord": sorted(
        [
            DISCORD_FILE_GONE,
            DISCORD_FILE_TOO_LARGE,
            DISCORD_NOT_IN_SERVER,
            DISCORD_UNKNOWN_TYPE,
        ]
    ),
    "facebook": sorted(
        [
            FACEBOOK_TABLES_NOT_READ,
            FACEBOOK_VIDEO_NOT_IN_EXPORT,
            FACEBOOK_CALL_DURATION_UNREAD,
            FACEBOOK_PHOTOS_BACKUP_UNREAD,
            FACEBOOK_SENDER_WHO_LEFT,
            FACEBOOK_DELETED_ACCOUNTS_TOGETHER,
            FACEBOOK_EDIT_OF_A_DELETED_POST,
            FACEBOOK_GROUP_LEFT_SINCE,
        ]
    ),
    "google-drive": sorted([DRIVE_IMAGES_LEFT_OUT, *DRIVE_IMAGES_MISSING]),
    "tng_calendar": sorted(CALENDAR_COPIES_DIFFER),
    "tng_notes": [NOTE_NOT_UTF8],
    "tng_pdfs": [PDFS_WITH_NO_TEXT, PDF_THAT_WILL_NOT_IDENTIFY],
    "whatsapp": [
        WHATSAPP_PHOTO_NOT_IN_BACKUP,
        WHATSAPP_NOTICE_WITHOUT_CHAT,
        WHATSAPP_TYPE_NOT_DRAWN,
    ],
    "slack": sorted(
        [SLACK_CALL_NOT_SHOWN, SLACK_INPUT_NOT_SHOWN, SLACK_BUTTONS_NOT_SHOWN]
    ),
    "google-takeout": sorted(
        [
            TAKEOUT_POST_NOT_A_VIDEO,
            TAKEOUT_SAVED_PLACE_WITHOUT_KEY,
            TAKEOUT_CHAT_ATTACHMENT_NOT_IN_EXPORT,
            TAKEOUT_CHAT_ATTACHMENT_AMBIGUOUS,
            *TAKEOUT_UNREAD_FILES,
            *TAKEOUT_CHAT_SPACE_NOTES,
            *TAKEOUT_NO_LOCATION_NOTES,
        ]
    ),
}


def datalib_entity_id(namespace, source_id, account, entity_kind, natural_key, at_ms):
    """The v8 layout: `at_ms` in the leading 48 bits (0 for none), the
    version nibble 8, and the rest of a UUIDv5 over the five-component
    recipe joined with \x1f.

    `namespace` is `IdNamespace::as_str`, which for every provider
    equals its `datalib_nodes.provider` tag — they are still two
    vocabularies, and a provider added later may differ. `source_id` is
    the group id the row rendered under, which is why two sources cannot
    share an id; `account` is `upstream_account`, empty when the record
    names no account.
    """
    name = ID_SEP.join([namespace, source_id, account, entity_kind, natural_key])
    b = bytearray(uuidlib.uuid5(DATALIB_ID_NS, name).bytes)
    ms = min(max(at_ms or 0, 0), MAX_STAMP_MS)
    b[0:6] = ms.to_bytes(6, "big")
    b[6] = 0x80 | (b[6] & 0x0F)
    return str(uuidlib.UUID(bytes=bytes(b)))


def stamp_of(uuid_str: str) -> int:
    """The unix milliseconds in a datalib id's leading 48 bits."""
    return int.from_bytes(uuidlib.UUID(uuid_str).bytes[0:6], "big")


def stored_stamp_ms(created_at_utc: str) -> int | None:
    """What `created_at_utc` (`2026-06-05T19:18:39.123000Z`) reads as in
    unix milliseconds, clamped the way the id layout clamps it."""
    if not created_at_utc:
        return None
    dt = datetime.fromisoformat(created_at_utc)
    ms = int(dt.timestamp() * 1000)
    return min(max(ms, 0), MAX_STAMP_MS)


# Canonical 8-4-4-4-12 hex form. Deliberately not a version-specific
# pattern: the point is that the column holds an opaque fixed-width
# identifier we minted, not which v5 recipe produced it.
UUID_SQL_REGEX = (
    "^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$"
)

# The diff groups run_sync_pipeline.py adds between each of two stores'
# first and second commits. Not sources: they mirror nothing and so
# measure nothing, and their rows carry the underlying provider with
# `diff_status` set.
# Everyone a row shows, with the name beside them: its author, on its own
# columns, and the rest of its people, in `row_people`.
ROWS_PEOPLE = (
    "(SELECT g.rowid AS row_id, 'author' AS role, g.author_handle AS handle, "
    "nullif(trim(g.author), '') AS name FROM datalib_nodes g "
    "WHERE trim(g.author_handle) > '' "
    "UNION ALL SELECT row_id, role, handle, name FROM row_people)"
)

CONTACTS_DIFF_GROUP = "tng_contacts-diff"
SLACK_DIFF_GROUP = "slack-diff"
DIFF_GROUPS = (CONTACTS_DIFF_GROUP, SLACK_DIFF_GROUP)

EXPECTED_PROVIDERS = frozenset(
    {
        # File-backed, from two Pros' data folders; one page of plots.
        "airvisual",
        "claude",
        # File-backed: the fixture is a `~/.claude/projects` tree.
        "claude_code",
        # File-backed: the fixture is a `~/.codex` home.
        "codex",
        "beeper",
        # File-backed: two `.ics` calendars.
        "calendar",
        "contacts",
        "github",
        "gitlab",
        "google_takeout",
        "email",
        # File-backed: the TNG export's posts, album, comments, reactions
        # and friends.
        "facebook",
        "linkedin",
        "notion",
        "chatgpt",
        # file_inventory and lightroom scan trees too but produce no rows;
        # `pdf` converts what it scans, so it must show up here.
        "pdf",
        # File-backed: a notes folder with images and symbolic links.
        "markdown",
        "signal",
        "slack",
        "sms_backup_restore",
        "whatsapp",
        # This fixture seeds yolink's raw store with
        # `yolink-make-fixture` rather than downloading it, so the
        # generated config has no yolink download step. Rows here prove
        # the render step ran over that store — see
        # run_sync_pipeline.py's PRESEEDED_RAW.
        "yolink",
        # Ingested through playback like the chat providers; its pages,
        # days, activities and records are what land in the grid.
        "garmin",
        # Ingested through playback; each Doc and each of its comments.
        "google_drive",
        # Ingested through playback: two servers' channels and threads,
        # and the direct messages.
        "discord",
        # Ingested through playback: a space, a group chat and two
        # direct messages, one with a deleted account.
        "google_chat",
        # Ingested through playback: four meetings, their summaries, notes
        # and transcripts.
        "granola",
        # File-backed: a Photos library, its albums, people and photos.
        "apple_photos",
        # Not a source: the rows the index makes from the config, for the
        # Library's areas, each group and step, and each source's data.
        "datalib",
    }
)


def _sql_in(names) -> str:
    """Render a set of provider names as a SQL IN-list literal.

    Provider names are compile-time constants in this file, never user
    input, so quoting them inline is safe; the doltlite CLI takes one
    SQL string and has nowhere to bind parameters.
    """
    return ", ".join(f"'{n}'" for n in sorted(names))


def _argv():
    """sys.argv layout, matching `args = [...]` in BUILD.bazel:

    [0]: run_sync_pipeline.py path
    [1]: datalib_dag path
    [2]: datalib_step path
    [3]: signal_make_fixture path
    [4]: whatsapp_make_fixture path
    [5]: doltlite CLI path
    [6]: --now stamp
    [7..]: fixture paths, forwarded verbatim as run_sync_pipeline.py's
           args 7..33 (yolink-make-fixture and its spec among them; see
           that script's docstring for why the numbering runs as it does)
    """
    return sys.argv[1:]


# The `*_at_utc` columns a step does not stamp from the run's now: when
# the build that wrote a store opened it, the grid's UTC twins of a
# record's own times (docs/dev/datalib_nodes.md), and the order Signal read
# its snapshots in, of which one run reads several.
STAMPS_NOT_FROM_THE_RUN = frozenset(
    {
        ("_datalib_meta", "written_at_utc"),
        ("datalib_nodes", "created_at_utc"),
        ("datalib_nodes", "modified_at_utc"),
        ("datalib_nodes", "touched_at_utc"),
        ("ingested_backups", "ingested_at_utc"),
    }
)


# Run 2's `--now`: the pinned fixture stamp (argv[6], `2369-04-15T00:00:00+00:00`)
# plus five minutes, same day, so anything the driver keys on the date
# (garmin's window) agrees between the runs.
FIVE_MINUTES_ON = "2369-04-15T00:05:00+00:00"
# Run 3's: later again, as a real clock would be. The Manage screen takes
# a step's newest count by its run's start, so a reset stamped before
# run 2 would lose to run 2's count however right its own was.
TEN_MINUTES_ON = "2369-04-15T00:10:00+00:00"


# A full pipeline run prints ~0.5 MB of runner events, and bazel drops a
# failing test's log from the CI output once it passes 1 MB — assertion
# message included. So the full streams go to the test's outputs.zip and
# the log gets only the end of stderr.
_KEPT_TAIL_LINES = 40
_kept_runs = 0


def _keep_output(label: str, result: subprocess.CompletedProcess) -> None:
    global _kept_runs
    _kept_runs += 1
    out_dir = Path(
        os.environ.get("TEST_UNDECLARED_OUTPUTS_DIR") or os.environ["TEST_TMPDIR"]
    )
    stem = out_dir / f"{_kept_runs:02d}-{label.replace('/', '-')}"
    Path(f"{stem}.stdout").write_text(result.stdout)
    Path(f"{stem}.stderr").write_text(result.stderr)
    tail = result.stderr.splitlines()[-_KEPT_TAIL_LINES:]
    print(
        f"--- {stem.name}: exit {result.returncode}, full output in {stem}.std{{out,err}}"
    )
    print("\n".join(tail), flush=True)


class IngestedTngPipelineTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        argv = _argv()
        cls.driver_script = argv[0]
        cls.dag_bin = argv[1]
        cls.step_bin = argv[2]
        cls.signal_bin = argv[3]
        cls.whatsapp_bin = argv[4]
        cls.doltlite_bin = argv[5]
        cls.now = argv[6]
        cls.fixture_paths = argv[7:]

        cls.workspace = Path(os.environ["TEST_TMPDIR"]) / "sync_workspace"
        cls._after_reset_file = Path(os.environ["TEST_TMPDIR"]) / "after_reset.json"
        cls.workspace.mkdir(parents=True, exist_ok=True)

        runfiles_root = os.environ.get("TEST_SRCDIR")
        if runfiles_root:
            cls.cwd = Path(runfiles_root) / _BAZEL_WORKSPACE_DIR
        else:
            cls.cwd = Path.cwd()

    # ── doltlite store access ───────────────────────────────────────

    def _ingest_steps(self) -> list[str]:
        """Every download step the pipeline's config declares."""
        config = tomllib.loads((self.workspace / "dag.toml").read_text())
        return sorted(
            s["id"]
            for s in config.get("steps", [])
            if s["id"].split("/", 1)[1:] == ["ingest"]
        )

    def _index_step_inputs(self) -> tuple[str, ...]:
        """What the config's `unified_grid_and_search_index` reads: every source's render.
        The runner always hands a fan-in all of these, and a source
        missing from them is one the config dropped, which leaves the
        index."""
        config = tomllib.loads((self.workspace / "dag.toml").read_text())
        steps = config.get("steps", [])
        (step,) = [
            s
            for s in steps
            if s["id"].split("/", 1)[1:] == ["unified_grid_and_search_index"]
        ]
        ids = [s["id"] for s in steps]
        # A pattern (`*/render_markdown`) stands for every step of its
        # function, as the loader expands it before the step sees it.
        out: list[str] = []
        for written in step["inputs"]:
            named = (
                [i for i in ids if i.split("/", 1)[-1] == written[2:] and "/" in i]
                if written.startswith("*/")
                else [written]
            )
            out.extend(i for i in named if i not in out)
        return tuple(out)

    @property
    def _index_db(self) -> Path:
        """The grid index the `unified_grid_and_search_index` fan-in step writes."""
        return (
            self.workspace
            / "unified_grid_and_search_index"
            / "unified_grid_and_search_index"
            / "db.sqlite"
        )

    @property
    def _signal_entities_db(self) -> Path:
        """Signal's raw entity store, which holds `ingested_backups`."""
        return self.workspace / "signal" / "ingest" / "entities.doltlite_db"

    @property
    def _claude_entities_db(self) -> Path:
        """Claude's raw entity store, where run 5 stages a deletion."""
        return self.workspace / "claude-api" / "ingest" / "entities.doltlite_db"

    @property
    def _github_entities_db(self) -> Path:
        """GitHub's raw entity store, where run 6 stages a deletion."""
        return self.workspace / "github" / "ingest" / "entities.doltlite_db"

    def _query(self, db: Path, sql: str) -> list[str]:
        """Run one SQL statement, returning stripped non-empty lines."""
        self.assertTrue(db.is_file(), f"expected a store at {db}")
        result = subprocess.run(
            [str(Path(self.cwd) / self.doltlite_bin), str(db), sql],
            check=True,
            capture_output=True,
            text=True,
        )
        return [ln.strip() for ln in result.stdout.splitlines() if ln.strip()]

    def _scalar(self, db: Path, sql: str) -> str:
        rows = self._query(db, sql)
        self.assertEqual(len(rows), 1, f"expected one row from {sql!r}, got {rows}")
        return rows[0]

    def _count(self, db: Path, table: str) -> int:
        return int(self._scalar(db, f"SELECT COUNT(*) FROM {table};"))

    def _index_shape(self) -> dict[str, int]:
        """The index contents that a re-run must leave unchanged."""
        return {
            "datalib_nodes": self._count(self._index_db, "datalib_nodes"),
            "documents": int(
                self._scalar(
                    self._index_db,
                    "SELECT COUNT(*) FROM datalib_nodes WHERE is_document = 1;",
                )
            ),
        }

    def _index_ids(self) -> dict[str, list[str]]:
        """Every id in the index, so a re-run can be checked id-by-id.

        Counts are not enough, and the gap is specific rather than
        theoretical. `apply_markdown` deletes `datalib_nodes` by
        `document_uuid` and then re-inserts, so within a markdown whose
        id is unchanged, every row id could move and the count would not
        budge — the delete takes the old ones away and the insert puts
        the same number back. Only `document_uuid` instability shows up
        in a count, and then only because the delete misses the old rows
        and they accumulate.

        That matters because ids are the durable thing: they are what
        `feedback.target_uuids` stores unqualified and what a
        `/chat/{uuid}` URL that has been handed out resolves through. An
        id that silently moves on re-ingest breaks both, and nothing
        else in this suite would notice — the checked-in golden pins row
        ids against a *snapshot*, which catches a change between commits
        but not one between two runs of the same build.

        Sorted rather than a set so a failure diff reads in a stable
        order.
        """
        return {
            "datalib_nodes": sorted(
                self._query(self._index_db, "SELECT uuid FROM datalib_nodes;")
            ),
            "documents": sorted(
                self._query(
                    self._index_db,
                    "SELECT uuid FROM datalib_nodes WHERE is_document = 1;",
                )
            ),
        }

    def _providers(self) -> frozenset[str]:
        return frozenset(
            self._query(self._index_db, "SELECT DISTINCT provider FROM datalib_nodes;")
        )

    def _diff_shape(self, group: str) -> dict[str, tuple[str, str]]:
        """A contacts diff group's rows: contact → (status, changed columns).

        The contacts diff is one add, one delete and one edit, every
        `diff_status` a changed row can have (docs/dev/datalib_nodes.md); the
        edit names the columns that moved. A real source's rows carry
        NULL, and the diff's rows carry their own ids — the source's
        Picard and the diff's Picard are two rows, or the index would
        have refused the second as a duplicate claim.
        """
        rows = self._query(
            self._index_db,
            "SELECT g.name || '|' || g.diff_status || '|' || coalesce(g.diff_changed_columns, '') "
            "FROM datalib_nodes g JOIN datalib_nodes m ON m.uuid = g.document_uuid AND m.is_document = 1 "
            f"WHERE m.source_id = '{group}' AND g.is_document = 1 ORDER BY g.name;",
        )
        out: dict[str, tuple[str, str]] = {}
        for row in rows:
            contact, status, changed = row.split("|", 2)
            out[contact] = (status, changed)
        return out

    def _diff_fates(self, group: str) -> dict[str, int]:
        """A diff group's rows counted by `diff_status`."""
        rows = self._query(
            self._index_db,
            "SELECT g.diff_status || '|' || COUNT(*) FROM datalib_nodes g "
            "JOIN datalib_nodes m ON m.uuid = g.document_uuid AND m.is_document = 1 "
            f"WHERE m.source_id = '{group}' GROUP BY g.diff_status ORDER BY g.diff_status;",
        )
        return {status: int(n) for status, n in (r.split("|") for r in rows)}

    def _diff_rows_by_text(self, group: str, needle: str) -> list[tuple[str, str, str]]:
        """A diff group's rows whose preview contains `needle`:
        (kind, status, changed columns)."""
        rows = self._query(
            self._index_db,
            "SELECT g.kind || '|' || g.diff_status || '|' || coalesce(g.diff_changed_columns, '') "
            "FROM datalib_nodes g JOIN datalib_nodes m ON m.uuid = g.document_uuid AND m.is_document = 1 "
            f"WHERE m.source_id = '{group}' AND g.preview LIKE '%{needle}%' ORDER BY g.kind;",
        )
        return [tuple(r.split("|", 2)) for r in rows]  # type: ignore[misc]

    def _document(self, group: str, uuid: str) -> str | None:
        """A document's markdown as `datalib-step markdown` prints it from
        its render store; `None` when the store does not hold it."""
        result = subprocess.run(
            [
                str(Path(self.cwd) / self.step_bin),
                "markdown",
                str(self.workspace),
                "--source",
                group,
                "--document",
                uuid,
            ],
            check=False,
            capture_output=True,
            text=True,
        )
        return result.stdout if result.returncode == 0 else None

    def _spelled(self, group: str, uuid: str) -> str:
        text = self._document(group, uuid)
        self.assertIsNotNone(text, f"{group}'s render store does not hold {uuid}")
        assert text is not None
        return text

    def _markdown(self, group: str, needle: str) -> str:
        """A group's one document whose rows' preview carries `needle`."""
        uuid = self._scalar(
            self._index_db,
            "SELECT DISTINCT m.uuid FROM datalib_nodes g JOIN datalib_nodes m "
            "ON m.uuid = g.document_uuid AND m.is_document = 1 "
            f"WHERE m.source_id = '{group}' AND g.preview LIKE '%{needle}%';",
        )
        return self._spelled(group, uuid)

    def _contact_markdown(self, group: str, contact: str) -> str:
        """A contacts group's page for `contact`."""
        uuid = self._scalar(
            self._index_db,
            "SELECT DISTINCT m.uuid FROM datalib_nodes g JOIN datalib_nodes m "
            "ON m.uuid = g.document_uuid AND m.is_document = 1 "
            f"WHERE m.source_id = '{group}' AND g.is_document = 1 "
            f"AND g.name = '{contact}';",
        )
        return self._spelled(group, uuid)

    def _pdf_shape(self) -> dict[str, int]:
        """The `pdf` source's contribution, by datalib_nodes kind.

        Pinned rather than merely non-empty because this source is the
        one whose output feeds the search index by *page*: silent growth
        here shows up as a slower fixture build for everyone, and a
        silent drop to zero would mean PDFs stopped being searchable
        without any test going red.
        """
        rows = self._query(
            self._index_db,
            "SELECT kind, COUNT(*) FROM datalib_nodes WHERE provider = 'pdf' "
            "GROUP BY kind ORDER BY kind;",
        )
        out: dict[str, int] = {}
        for r in rows:
            kind, n = r.rsplit("|", 1)
            out[kind] = int(n)
        return out

    def _misfiled_rows(self) -> list[str]:
        """Rows filed under a source other than their document's.

        `source:` compares `datalib_nodes.source_id`, which the writer fills
        from the group whose render store holds the document. A row filed
        anywhere else is in the grid, but the source it came from
        does not find it.
        """
        return self._query(
            self._index_db,
            "SELECT DISTINCT g.provider, g.source_id, m.source_id "
            "FROM datalib_nodes g JOIN datalib_nodes m "
            "  ON m.uuid = g.document_uuid AND m.is_document = 1 "
            "WHERE g.source_id IS NOT m.source_id;",
        )

    def _duplicate_uuids(self) -> list[str]:
        """`datalib_nodes.uuid` values held by more than one row.

        `datalib_nodes` declares `PRIMARY KEY (uuid)`, so this can only ever
        come back empty from a store the index actually wrote — which is
        exactly why it is worth asserting from the outside. A duplicate
        here would mean the PK is not being enforced by doltlite, and
        every collision guarantee in the pipeline rests on it being
        enforced. Cheap check, load-bearing assumption.
        """
        return self._query(
            self._index_db,
            "SELECT uuid, COUNT(*) FROM datalib_nodes GROUP BY uuid HAVING COUNT(*) > 1;",
        )

    def _non_uuid_pk_providers(self) -> frozenset[str]:
        """Providers whose `datalib_nodes.uuid` is not UUID-shaped.

        `uuid` is the primary key of the union table, the `id=` /
        `data-section-uuid` anchor the renderer bakes into the markdown
        body, and the value `feedback.target_uuids` stores unqualified.
        A provider that passes an upstream string through instead of
        minting its own is one upstream id-reuse away from colliding
        with another source in a keyspace nothing can disambiguate
        after the fact.

        Asserted as an exact set against `NON_UUID_PK_PROVIDERS`, in
        both directions: a *new* offender fails, and so does a provider
        left on the allowlist after it has been cleaned up — so the
        list cannot rot into a permanent exemption.
        """
        return frozenset(
            self._query(
                self._index_db,
                "SELECT DISTINCT provider FROM datalib_nodes "
                f"WHERE uuid NOT REGEXP '{UUID_SQL_REGEX}';",
            )
        )

    def _cross_source_shared_documents(self) -> list[str]:
        """`document_uuid`s claimed by more than one `source_id`.

        The failure this catches is silent by construction:
        `apply_markdown` DELETEs `datalib_nodes` by `document_uuid` before
        inserting, so when two configured sources mint the same id the
        sidecar applied second erases the first one's rows and writes
        the document's own row with its own `source_id`.
        The run reports success and the row count looks plausible — one
        source has simply vanished from the index.

        `IdClaims` in `datalib_etl_render::grid_index` now fails the run when
        it sees this, so in a green pipeline this is a second, external
        witness rather than the primary check. It is asserted here
        anyway because it reads the store rather than the code path:
        if the in-process tracker is ever bypassed (a caller reaching
        `apply_one` directly, a partial re-index), this still sees it.
        """
        return self._query(
            self._index_db,
            "SELECT document_uuid, COUNT(DISTINCT source_id) FROM datalib_nodes "
            "WHERE document_uuid IS NOT NULL "
            "GROUP BY document_uuid HAVING COUNT(DISTINCT source_id) > 1;",
        )

    def _roundtrip_failures(self) -> list[str]:
        """Rows whose backpointer does not regenerate their uuid.

        For every row from a provider in `EXPECTED_PROVIDERS`, recompute
        `entity_id(provider, source, upstream_account,
        upstream_entity_kind, upstream_id, stamp)` from the row's own
        columns and compare to the stored `uuid`. A mismatch means the
        backpointer is decorative — it names something that would not
        produce this row — and the round-trip back to the upstream API
        is broken in a way nothing else would notice, because both
        columns still look perfectly plausible.

        The stamp in the id's leading bits is checked on its own: it is
        the row's `created_at_utc`, or zero. Zero is allowed beside a
        non-null `created_at` because a document's stamp is derived from
        its items and a provider may decline to embed it; a non-zero
        stamp that is not the row's is the bug this catches.

        A diff group's rows are included: the source's processors ran
        under the diff group's name, so its rows carry the source's
        provider and backpointer and regenerate under the diff group's
        id, like any other source's.

        A problem's uuid is minted from the row it is under, not from a
        record, so it has no backpointer to check.
        """
        rows = self._query(
            self._index_db,
            "SELECT g.provider, g.uuid, IFNULL(g.upstream_entity_kind, ''), "
            "       IFNULL(g.upstream_id, ''), IFNULL(g.upstream_account, ''), "
            "       IFNULL(g.created_at_utc, ''), m.source_id "
            "FROM datalib_nodes g JOIN datalib_nodes m ON m.uuid = g.document_uuid AND m.is_document = 1 "
            f"WHERE g.provider IN ({_sql_in(EXPECTED_PROVIDERS)}) "
            "AND g.kind <> 'Problem' "
            "ORDER BY g.uuid;",
        )
        failures = []
        stamped = 0
        for line in rows:
            (
                provider,
                row_uuid,
                entity_kind,
                native_id,
                row_scope,
                created,
                source_id,
            ) = line.split("|", 6)
            if not entity_kind or not native_id:
                failures.append(
                    f"{provider} {row_uuid}: ported provider left "
                    f"upstream_entity_kind={entity_kind!r} "
                    f"upstream_id={native_id!r}"
                )
                continue
            at_ms = stamp_of(row_uuid)
            if at_ms != 0:
                stamped += 1
                if at_ms != stored_stamp_ms(created):
                    failures.append(
                        f"{provider} {row_uuid}: stamp {at_ms} is not the "
                        f"row's created_at_utc {created!r}"
                    )
                    continue
            want = datalib_entity_id(
                provider, source_id, row_scope, entity_kind, native_id, at_ms
            )
            if want != row_uuid:
                failures.append(
                    f"{provider} {row_uuid}: ({entity_kind!r}, "
                    f"{native_id!r}, {at_ms}) regenerates {want}"
                )
        # A layout that embeds nothing would pass every check above
        # vacuously; most rows in this fixture are dated messages.
        if rows and stamped < len(rows) // 2:
            failures.append(
                f"only {stamped} of {len(rows)} rows carry a stamp; the "
                "v8 layout is not being used"
            )
        return failures

    def _ported_provider_row_counts(self) -> dict[str, int]:
        out: dict[str, int] = {}
        for line in self._query(
            self._index_db,
            "SELECT provider, COUNT(*) FROM datalib_nodes "
            f"WHERE provider IN ({_sql_in(EXPECTED_PROVIDERS)}) "
            "GROUP BY provider;",
        ):
            name, n = line.rsplit("|", 1)
            out[name] = int(n)
        return out

    def _signal_cursor(self) -> list[str]:
        """Signal's `ingested_backups` rows as `<snapshot_dir>|<blake3>`."""
        return self._query(
            self._signal_entities_db,
            "SELECT snapshot_dir, blake3 FROM ingested_backups ORDER BY snapshot_dir;",
        )

    # ── pipeline driver ────────────────────────────────────────────

    def _render_stores(self) -> dict[str, int]:
        """Per-source render stores, as `source -> datalib_nodes count`.

        Each source's render step writes
        `<source>/render_markdown/indexed_markdown.doltlite_db` holding the
        same rows that stack into the unified grid and search index — same derived DDL,
        same writer (`grid_index::apply_one`). Asserted from the outside
        with the doltlite CLI, so a store that exists but is empty, or
        holds a shape the CLI cannot read, fails here rather than
        silently indexing nothing.
        """
        out: dict[str, int] = {}
        for store in sorted(
            self.workspace.glob("*/render_markdown/indexed_markdown.doltlite_db")
        ):
            source = store.parent.parent.name
            out[source] = self._count(store, "datalib_nodes")
        return out

    def _nodes_not_one_row(self) -> list[str]:
        """Each row of a render store that breaks what `document_uuid` and
        `is_document` promise, as `source|what|uuid`: a node emitted on its
        own with no row in no document, a row in no document that no
        emitted node is, a row of a document the store does not hold, a
        parent that is no row, a document that does not name itself, a row
        that names a document that is none, or a `data_nodes` table left
        beside the rows. A problem in no document may be under its source's
        data or a step, which only the index holds."""
        out: list[str] = []
        for store in sorted(
            self.workspace.glob("*/render_markdown/indexed_markdown.doltlite_db")
        ):
            source = store.parent.parent.name
            checks = {
                "rowless": "SELECT n.uuid FROM node_renders n WHERE NOT EXISTS "
                "(SELECT 1 FROM datalib_nodes g WHERE g.uuid = n.uuid "
                "AND (g.document_uuid IS NULL OR g.is_document = 1))",
                "not emitted": "SELECT g.uuid FROM datalib_nodes g "
                "WHERE g.document_uuid IS NULL "
                "AND NOT EXISTS (SELECT 1 FROM node_renders n WHERE n.uuid = g.uuid)",
                "no document": "SELECT g.uuid FROM datalib_nodes g "
                "WHERE g.document_uuid IS NOT NULL AND NOT EXISTS "
                "(SELECT 1 FROM node_renders d WHERE d.uuid = g.document_uuid)",
                "no node": "SELECT DISTINCT c.parent_uuid FROM datalib_nodes c "
                "WHERE c.parent_uuid IS NOT NULL AND NOT EXISTS (SELECT 1 FROM datalib_nodes n "
                "WHERE n.uuid = c.parent_uuid) "
                "AND (c.kind <> 'Problem' OR c.document_uuid IS NOT NULL)",
                "not itself": "SELECT g.uuid FROM datalib_nodes g WHERE (g.is_document = 1) "
                "!= (g.document_uuid IS NOT NULL AND g.document_uuid = g.uuid)",
                "names no document": "SELECT g.uuid FROM datalib_nodes g "
                "WHERE g.document_uuid IS NOT NULL AND NOT EXISTS "
                "(SELECT 1 FROM datalib_nodes d WHERE d.uuid = g.document_uuid "
                "AND d.is_document = 1)",
                "copy": "SELECT name FROM sqlite_master WHERE name = 'data_nodes'",
            }
            for what, sql in checks.items():
                out.extend(
                    f"{source}|{what}|{u}" for u in self._query(store, sql + ";")
                )
        return sorted(out)

    def _render_units_never_emitting(self) -> list[str]:
        """Each render unit that recorded what it read but emitted no
        document and no node in any source of its type, as `type|unit`.
        A diff group's unit for a document that did not change emits
        nothing by design, so the diff groups are left out."""
        config = tomllib.loads((self.workspace / "dag.toml").read_text())
        types = {g["id"]: g["type"] for g in config["groups"] if "type" in g}
        emitted: dict[tuple[str, str], bool] = {}
        for store in sorted(
            self.workspace.glob("*/render_markdown/indexed_markdown.doltlite_db")
        ):
            source = store.parent.parent.name
            if source in DIFF_GROUPS:
                continue
            for line in self._query(
                store,
                "SELECT k || '|' || EXISTS (SELECT 1 FROM node_renders n "
                "WHERE n.render_unit_key = k) "
                "FROM (SELECT DISTINCT render_unit_key AS k FROM render_inputs);",
            ):
                unit, did = line.rsplit("|", 1)
                key = (types[source], unit)
                emitted[key] = emitted.get(key, False) or did == "1"
        self.assertNotEqual(emitted, {}, "the render stores recorded no render unit")
        return sorted(f"{t}|{u}" for (t, u), did in emitted.items() if not did)

    def _whatsapp_attachments(self) -> tuple[list[str], list[str]]:
        """WhatsApp's rendered attachments, as (held, not held).

        Each is a key address, `/data/<step>/ref/wa_media_files/<path>`,
        the markdown links an attachment by; `held` are those whose
        step's blob store resolves the key to bytes, `not held` the rest.

        WhatsApp is the source where a broken attachment is invisible
        from the outside: ingest registers the bytes in the CAS whether
        or not anything can reach them, so a registry keyed on a path
        msgstore never uses leaves every attachment unresolved while the
        store still looks full and the pipeline still exits 0. The
        fixture carries three reachable files and one the phone deleted,
        which is what makes both halves of this assertable.
        """
        held: list[str] = []
        not_held: list[str] = []
        for md in self._query(
            self._index_db,
            "SELECT uuid FROM datalib_nodes WHERE source_id = 'whatsapp' AND is_document = 1 "
            "ORDER BY uuid;",
        ):
            body = self._spelled("whatsapp", md)
            for step, ref in re.findall(
                r"\(/data/([^/)]+/[^/)]+)/ref/wa_media_files/([^/)\s]+)\)", body
            ):
                path = urllib.parse.unquote(ref)
                (
                    held if self._key_held(step, "wa_media_files", path) else not_held
                ).append(path)
        return held, not_held

    def _key_held(self, step: str, edge: str, ref: str) -> bool:
        """Whether `step`'s blob store resolves the key `(edge, ref)` to
        bytes, as the server answers a key address."""
        store = self.workspace / step / "blobs.sqlite"
        if not store.is_file():
            return False
        con = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
        try:
            row = con.execute(
                "SELECT 1 FROM refs AS k JOIN cas_objects AS o ON o.blake3 = k.blake3 "
                "WHERE k.edge = ? AND k.ref = ?",
                (edge, ref),
            ).fetchone()
        finally:
            con.close()
        return row is not None

    def _blob_held(self, step: str, digest: str) -> bool:
        """Whether `step`'s blob store holds the bytes `digest` names."""
        store = self.workspace / step / "blobs.sqlite"
        if not store.is_file():
            return False
        con = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
        try:
            row = con.execute(
                "SELECT 1 FROM cas_objects WHERE blake3 = ?", (digest,)
            ).fetchone()
        finally:
            con.close()
        return row is not None

    def _problems(self) -> dict[str, list[str]]:
        """Per-source `problems` rows, as `source -> [summary…]`.

        Each entry names the id, the severity, the stage, the scope, the
        item, the field, the reason and the sample, so a failure message
        says what was dropped rather than only how many — and so the id
        can be pinned across runs.
        """
        out: dict[str, list[str]] = {}
        # Every store a step keeps problems in: the download's, the
        # render's, and the time-series and occurrences steps' own.
        stores = [
            *self.workspace.glob("*/ingest/entities.doltlite_db"),
            *self.workspace.glob("*/render_markdown/indexed_markdown.doltlite_db"),
            *self.workspace.glob("*/render_time_series/time_series.doltlite_db"),
            *self.workspace.glob("*/render_occurrences/occurrences.doltlite_db"),
        ]
        for store in sorted(stores):
            rows = self._query(
                store,
                "SELECT problem_uuid, severity, stage, scope_kind, scope_key, "
                "item_uuid, field, reason, sample "
                "FROM problems ORDER BY problem_uuid;",
            )
            if rows:
                source = store.parent.parent.name
                out[source] = sorted(out.get(source, []) + rows)
        return out

    def _linked_fetch_problems(self) -> dict[str, str]:
        """`problem_uuid -> item_uuid` for each download problem its
        source's render links to a node: the raw store's fetch rows
        joined, by the record they name, to the render store's
        `entity_items`, as the problems reader joins them."""
        out: dict[str, str] = {}
        for raw in sorted(self.workspace.glob("*/ingest/entities.doltlite_db")):
            render = (
                raw.parent.parent / "render_markdown" / "indexed_markdown.doltlite_db"
            )
            if not render.exists():
                continue
            items = dict(
                line.split("|", 1)
                for line in self._query(
                    render, "SELECT entity_key, item_uuid FROM entity_items;"
                )
            )
            for line in self._query(
                raw,
                "SELECT problem_uuid, scope_key FROM problems "
                "WHERE stage = 'fetch' AND scope_kind = 'entity';",
            ):
                problem, scope_key = line.split("|", 1)
                if scope_key in items:
                    out[problem] = items[scope_key]
        return out

    def _problem_nodes(self, step: str) -> dict[str, list[str]]:
        """`group -> [what each problem its `step` found is under]`: the
        severity, then the parent's kind, name and upstream id."""
        out: dict[str, list[str]] = {}
        for line in self._query(
            self._index_db,
            "SELECT p.source_id, p.severity, d.kind, "
            "COALESCE(d.name, ''), COALESCE(d.upstream_id, '') "
            "FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid "
            "LEFT JOIN datalib_nodes d ON d.uuid = n.parent_uuid "
            f"WHERE p.step_id = p.source_id || '/{step}' "
            "ORDER BY 1, 2, 3, 4, 5;",
        ):
            source, under = line.split("|", 1)
            out.setdefault(source, []).append(under)
        return out

    def _problems_with_no_node(self) -> list[str]:
        """What a step's row says and no node of the tree does, and the
        other way about."""
        rows = (
            "SELECT step_id, scope_key, severity, COALESCE(rule, reason) AS code, "
            "count(*) AS n FROM step_problems WHERE severity <> 'info' "
            "GROUP BY 1, 2, 3, 4"
        )
        nodes = (
            "SELECT p.step_id, p.scope_key, p.severity, p.code, count(*) AS n "
            "FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid "
            "GROUP BY 1, 2, 3, 4"
        )
        return self._query(
            self._index_db,
            f"SELECT * FROM ({rows} EXCEPT {nodes}) "
            f"UNION ALL SELECT * FROM ({nodes} EXCEPT {rows});",
        )

    def _index_problems(self) -> list[str]:
        """The index's own problems, same columns: none of a source's."""
        return self._query(
            self._index_db,
            "SELECT problem_uuid, severity, stage, scope_kind, scope_key, "
            "item_uuid, field, reason, sample "
            "FROM problems ORDER BY problem_uuid;",
        )

    def _source_cursors(self) -> dict[str, str]:
        """`source_id -> store_commit` from the index's cursor table."""
        rows = self._query(
            self._index_db,
            "SELECT source_id, store_commit FROM source_cursors ORDER BY source_id;",
        )
        out: dict[str, str] = {}
        for line in rows:
            name, _, commit = line.partition("|")
            out[name] = commit
        return out

    def _store_heads(self) -> dict[str, str]:
        """`source_id -> HEAD` of each source's render store."""
        out: dict[str, str] = {}
        for store in sorted(
            self.workspace.glob("*/render_markdown/indexed_markdown.doltlite_db")
        ):
            out[store.parent.parent.name] = self._scalar(
                store,
                "SELECT commit_hash FROM dolt_log() ORDER BY date DESC LIMIT 1;",
            )
        return out

    # The step's tracing event, as it reaches stderr: JSON nested inside
    # the NDJSON envelope, so the inner quotes arrive backslash-escaped.
    _INDEX_STEP_READ = re.compile(r'the index is built.*?\\?"read\\?":\s*(\d+)')

    def _index_step_reads(self, stderr: str) -> list[int]:
        """How many documents each `unified_grid_and_search_index` step in a run READ.

        Not `loaded`: that was already 0 on a steady-state run before
        the index kept cursors, because the fingerprint compare happened
        after paying to read every document out of every source's store.
        `read` is the number the cursors actually move.
        """
        return [int(n) for n in self._INDEX_STEP_READ.findall(stderr)]

    def _run_pipeline(
        self, *, reset: bool, now: str | None = None
    ) -> subprocess.CompletedProcess:
        now = now or self.now
        env = {**os.environ}
        if reset:
            env["INGESTED_TNG_RESET"] = "1"
            env["INGESTED_TNG_AFTER_RESET"] = str(self._after_reset_file)
        else:
            env.pop("INGESTED_TNG_RESET", None)
            env.pop("INGESTED_TNG_AFTER_RESET", None)
        argv = [
            sys.executable,
            self.driver_script,
            self.dag_bin,
            self.step_bin,
            self.signal_bin,
            self.whatsapp_bin,
            now,
            str(self.workspace),
            *self.fixture_paths,
        ]
        result = subprocess.run(
            argv,
            check=False,
            cwd=str(self.cwd),
            env=env,
            capture_output=True,
            text=True,
        )
        # `check=False` plus an explicit raise, rather than `check=True`:
        # raising inside `subprocess.run` skipped the keep below, so a
        # pipeline exiting non-zero left none of its output behind.
        _keep_output("pipeline", result)
        result.check_returncode()
        return result

    def _run_step(
        self,
        group: str,
        function: str,
        group_type: str | None = None,
        inputs: tuple[str, ...] = (),
    ) -> subprocess.CompletedProcess:
        """Run one `datalib-step` invocation the way the runner would.

        A step takes its function and its group's type on the command
        line, and its id (the tree it writes) and the trees it reads from
        the environment. So a single step is drivable without the
        runner. Used to re-render and re-index one source without the
        ingest step in front of it — `datalib-pipeline sync` cannot express
        that, since it only accepts source steps (those with no inputs)
        and pulls in everything downstream of them.
        """
        env = {
            **os.environ,
            "DATALIB_DAG_DATA_ROOT": str(self.workspace),
            "DATALIB_DAG_STEP": f"{group}/{function}",
            "DATALIB_DAG_INPUTS": "\n".join(inputs),
            "DATALIB_DAG_NOW": self.now,
        }
        argv = [str(Path(self.cwd) / self.step_bin), "run", function]
        if group_type is not None:
            argv.append(group_type)
        result = subprocess.run(
            argv,
            check=False,
            cwd=str(self.cwd),
            env=env,
            capture_output=True,
            text=True,
        )
        _keep_output(f"{group}-{function}", result)
        result.check_returncode()
        return result

    def test_pipeline_resume_and_reset(self) -> None:
        self.maxDiff = None
        # --- Run 1: fresh workspace. Full ingest.
        run1 = self._run_pipeline(reset=False)
        self.assertNotIn(
            EV_SIGNAL_ALREADY_INGESTED,
            run1.stderr,
            "run 1 is a fresh ingest — signal must NOT report already_ingested",
        )

        shape1 = self._index_shape()
        ids1 = self._index_ids()
        self.assertGreater(
            shape1["datalib_nodes"], 0, "run 1 must load nodes into the index"
        )
        self.assertGreater(
            shape1["documents"], 0, "run 1 must load documents into the index"
        )
        # Every calendar lists its occurrences, as a person's does: the
        # wizard gives each one a `render_occurrences` step.
        occurrences = {
            store.parent.parent.name: self._scalar(
                store, "SELECT COUNT(*) FROM occurrences;"
            )
            for store in self.workspace.glob(
                "*/render_occurrences/occurrences.doltlite_db"
            )
        }
        self.assertEqual(sorted(occurrences), ["google-calendar", "tng_calendar"])
        for source, count in occurrences.items():
            self.assertGreater(int(count), 0, f"{source} listed no occurrence")
        # Slack downloads a message's files, as it does for a person, and
        # the one the fixture holds bytes for lands in the blob store.
        (shield,) = self._query(
            self.workspace / "slack" / "ingest" / "entities.doltlite_db",
            "SELECT COALESCE(blake3, '') FROM slack_attachments "
            "WHERE name = 'F_DELTA_SHIELD';",
        )
        self.assertTrue(
            self._blob_held("slack/ingest", shield),
            f"Slack's delta_shield.png is not in the blob store ({shield!r})",
        )
        # Every source that renders must be represented. An exact set
        # comparison (not a subset check) is deliberate: it catches a
        # source silently dropping out of the pipeline, which is the
        # failure this test previously could not see at all.
        self.assertEqual(
            self._providers(),
            EXPECTED_PROVIDERS,
            "datalib_nodes providers after a full run",
        )
        # Who a handle is, as each source that mentions it says: the
        # rows a chip reads. One address, nine sources. Five keep a card
        # holding it: Slack through his profile, which ties his Slack user
        # to the address, Discord and Google Drive because the account is
        # his, Google Chat because he is a member of its spaces, and the
        # address book, whose photo is what his chips draw.
        # The other four only show it on their rows, beside the name they
        # showed, or as their account's; `/people` weighs those names (docs/dev/contacts.md).
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT c.source_id || '|' || c.name "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "WHERE h.handle = 'email:picard@enterprise.starfleet' ORDER BY 1;",
            ),
            [
                "discord|Jean-Luc Picard",
                "google-chat|Jean-Luc Picard",
                "google-drive|Jean-Luc Picard",
                "slack|Jean-Luc Picard",
                "tng_contacts|Jean-Luc Picard",
            ],
            "the cards holding Picard's address",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                f"SELECT DISTINCT g.source_id FROM {ROWS_PEOPLE} p "
                "JOIN datalib_nodes g ON g.rowid = p.row_id "
                "WHERE p.handle = 'email:picard@enterprise.starfleet' "
                "AND NOT EXISTS (SELECT 1 FROM contact_record_handles h "
                "JOIN contact_records c ON c.record_id = h.record_id "
                "WHERE h.handle = p.handle AND c.source_id = g.source_id) ORDER BY 1;",
            ),
            ["facebook", "google-takeout", "granola", "tng_email"],
            "the sources whose rows show Picard's address and keep no card for it",
        )
        # Every person a source keeps is one card: a chat writes the names
        # it showed on its rows, never a record of its own.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT source_id || '|' || contact_key || '|' || count(*) "
                "FROM contact_records GROUP BY source_id, contact_key "
                "HAVING count(*) > 1 ORDER BY 1;",
            ),
            [],
            "the people the index holds more than one record of",
        )
        # Whose account each source is: the user Slack's `auth.test` names,
        # with the address on his profile; the mailbox's address; the
        # forges' signed-in user; Beeper's own person; Facebook's owner, by
        # name and address; the address an AI
        # chat's account names, tied to its "Me"; the address a Takeout's
        # Chat, a Drive, a LinkedIn export or a Granola account names as its
        # owner; the address latchkey names Google Chat's sign-in by, with
        # the account id its card holds; the owner of Notion's token; the
        # number
        # an SMS backup's sent MMS came from. A card marks the account
        # (Slack, Discord, Beeper, GitHub, GitLab, Google Chat, Google
        # Drive, Notion);
        # every other source's documents name it.
        # The search reads these handles as `me` (docs/dev/contacts.md).
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT source_id || '|' || handle FROM account_handles ORDER BY 1;",
            ),
            [
                "beeper|slack:T1701D/U0PICARD",
                "chatgpt-api|email:data@enterprise.starfleet.test",
                "chatgpt-api|me:self",
                "claude-api|email:jlpicard@enterprise.starfleet.test",
                "claude-api|me:self",
                "discord|discord:170100000000000001",
                "discord|email:picard@enterprise.starfleet",
                "facebook|email:picard@enterprise.starfleet",
                "facebook|facebook:name/Jean-Luc Picard",
                "github|github:jlpicard",
                "gitlab|gitlab:gitlab.com/jlpicard",
                "google-calendar|email:picard@enterprise.starfleet",
                "google-chat|email:picard@enterprise.starfleet",
                "google-chat|google:id/110000000000000001701",
                "google-drive|email:picard@enterprise.starfleet",
                "google-takeout|email:picard@enterprise.starfleet",
                "granola|email:picard@enterprise.starfleet",
                "granola|me:self",
                "linkedin|email:data@enterprise.starfleet.test",
                "notion|email:jean-luc.picard@enterprise.starfleet.invalid",
                "slack|email:picard@enterprise.starfleet",
                "slack|slack:T_NCC1701D/U_PICARD",
                "sms-backup-restore|me:self",
                "sms-backup-restore|tel:+12025550100",
                "tng_email|email:picard@enterprise.starfleet",
            ],
            "the handles each source marks as its account's own",
        )
        # A phone's backup records no recipient for a message it received;
        # every one someone else sent is to the account, so `to:me` finds
        # it, and none the account sent is. A Granola meeting is to the
        # account when its invitation lists it.
        to_me = (
            "FROM datalib_nodes, json_each(datalib_nodes.people) p "
            "WHERE json_extract(p.value, '$.role') = 'to' "
            "AND json_extract(p.value, '$.handle') = 'me:self'"
        )
        self.assertEqual(
            self._query(
                self._index_db, f"SELECT DISTINCT source_id {to_me} ORDER BY 1;"
            ),
            ["google-takeout", "granola", "signal", "sms-backup-restore", "whatsapp"],
            "the sources whose incoming messages are to the account",
        )
        self.assertEqual(
            self._scalar(
                self._index_db,
                f"SELECT count(*) {to_me} AND author_handle = 'me:self';",
            ),
            "0",
            "a message the account sent is not to it",
        )
        # One number written two ways — the address book's with dashes (a
        # vCard 4 `tel:` URI, read as its number), the SMS backup's and
        # Google Voice's bare digits — is one handle, so a link made
        # through either reaches both.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT c.source_id || '|' || c.name || '|' "
                "|| json_extract(j.value, '$.value') "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id, "
                "json_each(c.contact_json, '$.handles') j "
                "WHERE h.handle = 'tel:+12025550101' "
                "AND json_extract(j.value, '$.handle') = h.handle ORDER BY 1;",
            ),
            ["tng_contacts|Jean-Luc Picard|+1-202-555-0101"],
            "the card holding Picard's number, as it wrote it",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                f"SELECT DISTINCT g.source_id FROM {ROWS_PEOPLE} p "
                "JOIN datalib_nodes g ON g.rowid = p.row_id "
                "WHERE p.handle = 'tel:+12025550101' ORDER BY 1;",
            ),
            ["google-takeout", "sms-backup-restore"],
            "the sources whose rows show Picard's number, written as digits",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT c.source_id FROM contact_records c ORDER BY 1;",
            ),
            [
                "beeper",
                "discord",
                "facebook",
                "github",
                "gitlab",
                "google-calendar",
                "google-chat",
                "google-drive",
                "linkedin",
                "notion",
                "signal",
                "slack",
                "tng_contacts",
                "whatsapp",
            ],
            "every source that keeps cards put them in the index",
        )
        # Beeper knows a bridged Slack user by their Slack id, and links
        # the avatar the app had cached by its key, since its blob store
        # holds it. The avatar is on the person's card.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT c.contact_key || '|' || "
                "max(coalesce(json_extract(c.contact_json, '$.photo_url'), '') LIKE "
                "'/data/beeper/ingest/ref/beeper_media_files/%') "
                "FROM contact_records c WHERE c.source_id = 'beeper' "
                "AND c.contact_key LIKE 'slack:%' GROUP BY c.contact_key ORDER BY 1;",
            ),
            ["slack:T1701D/U0PICARD|0", "slack:T1701D/U0WORF|1"],
            "Beeper's Slack people, Worf with his avatar",
        )
        self._assert_beeper_signal_ids_match_the_backup()
        # WhatsApp's account of a person is the phone's address book:
        # every name its entries give, then the name they gave
        # themselves, keyed by the number — reached through a linked id
        # (Data writes as `…@lid`, mapped to his number) as well as the
        # number itself. Geordi has only a `wa_name`, and it still counts.
        # Each is the person's card under `People`.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT h.handle || '|' || json_extract(c.contact_json, '$.names') "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "WHERE c.source_id = 'whatsapp' AND h.handle IN "
                "('tel:+17015550101', 'tel:+17015550102', 'tel:+17015550103') "
                "ORDER BY 1;",
            ),
            [
                'tel:+17015550101|["William Riker","Will Riker (Starfleet)","Number One"]',
                'tel:+17015550102|["Data"]',
                'tel:+17015550103|["Geordi La Forge"]',
            ],
            "WhatsApp's address book, as each person's card",
        )
        # What only the provider's account says, on the person's card: an
        # address-book entry's company and title, and a name from given and
        # family name.
        # Troi only reacts, and has her card all the same.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT h.handle || '|' "
                "|| coalesce(json_extract(c.contact_json, '$.org'), '') || '|' "
                "|| coalesce(json_extract(c.contact_json, '$.title'), '') "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "WHERE c.source_id = 'whatsapp' AND h.handle = 'tel:+17015550102';",
            ),
            ["tel:+17015550102|Starfleet|Second Officer"],
            "Data's company and title, from the address book alone",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT h.handle || '|' || json_extract(c.contact_json, '$.names') || '|' "
                "|| json_extract(c.contact_json, '$.org') || '|' "
                "|| json_extract(c.contact_json, '$.title') "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "JOIN datalib_nodes m ON m.uuid = c.document_uuid AND m.is_document = 1 "
                "WHERE m.source_id = 'whatsapp' AND h.handle = 'tel:+17015550105';",
            ),
            ['tel:+17015550105|["Deanna Troi"]|Starfleet|Counselor'],
            "a WhatsApp reactor who writes nothing, under her address-book entry",
        )
        # How much she wrote is the grid's rows by her, the one count:
        # her reactions, and no message.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT kind || '|' || count(*) FROM datalib_nodes "
                "WHERE source_id = 'whatsapp' AND author_handle = 'tel:+17015550105' "
                "GROUP BY kind;",
            ),
            ["WhatsApp Reaction|1"],
            "a reactor's count is her reactions",
        )
        # A stranger WhatsApp knows by a linked id alone, mapped to no
        # number and named nowhere: still a handle, so their message is a
        # chip and their chat is titled as a person, not by the raw id.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT g.author_handle || '|' || d.name FROM datalib_nodes g "
                "JOIN datalib_nodes d ON d.uuid = g.document_uuid AND d.is_document = 1 "
                "WHERE g.provider = 'whatsapp' AND g.author_handle LIKE 'whatsapp:%';",
            ),
            ["whatsapp:100000000000108|WhatsApp user …0108"],
            "a linked id with no number or name",
        )
        # A 1:1 chat leaves an incoming reaction's sender empty, as it does
        # a message's: the chat's person reacted. The account's own
        # reaction is the account's one chip, `me:self`. A chat draws each
        # emoji as a pill, its reactors inside it.
        riker_chat = self._markdown("whatsapp", "private word about Commander Data")

        def pill(emoji: str, chip: str) -> str:
            return (
                re.escape(f'{emoji} 1<span class="msg-reactors"> ')
                + r'<span id="m-[^"]+" data-section-uuid="[^"]+">'
                + re.escape(f"{chip}</span></span></span>")
            )

        self.assertRegex(
            riker_chat,
            pill(
                "🖖", '[William Riker](tel:+17015550101 "William Riker (+17015550101)")'
            ),
            "a 1:1 reaction is the chat's person, as a chip",
        )
        self.assertRegex(
            riker_chat,
            pill("👍", '[Me](datalib:handle/me/self "Me")'),
            "the account's own reaction is the Me chip",
        )
        # A Slack reactor with no profile and no message: in the document
        # all the same, under the id Slack gave.
        self.assertEqual(
            self._query(
                self._index_db,
                f"SELECT DISTINCT p.role || '|' || p.name FROM {ROWS_PEOPLE} p "
                "WHERE p.handle = 'slack:T_NCC1701D/U_TROI' ORDER BY 1;",
            ),
            ["author|U_TROI", "reacted|U_TROI"],
            "a Slack reactor who writes nothing",
        )
        # A card's photo is in its source's blob store, where the download
        # put it, and the index holds its address there, so a chip can
        # draw it; a card without one carries no URL. The Borg cards, from
        # a Google export, have none.
        photos = dict(
            row.split("|", 1)
            for row in self._query(
                self._index_db,
                "SELECT c.name || '|' || coalesce(json_extract(c.contact_json, '$.photo_url'), "
                "'none') "
                "FROM contact_records c WHERE c.source_id = 'tng_contacts' "
                "AND c.name IN ('William T. Riker', 'Jean-Luc Picard', 'Hugh') ORDER BY 1;",
            )
        )
        self.assertEqual(photos.pop("Hugh"), "none")
        self.assertEqual(sorted(photos), ["Jean-Luc Picard", "William T. Riker"])
        for name, url in photos.items():
            address = re.fullmatch(
                r"/data/(tng_contacts/ingest)/blob/([0-9a-f]{64})", url
            )
            if address is None:
                self.fail(f"{name}'s photo URL: {url}")
            self.assertTrue(
                self._blob_held(*address.groups()),
                f"{name}'s photo is in the blob store",
            )
        # Signal ties a number to an ACI: Riker's card carries both,
        # so a link made through either finds the other; Q, whom the
        # backup knows by ACI alone, has the ACI as his handle; Guinan,
        # known by PNI alone, has none and is not a person the index
        # knows.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT h.handle || '|' || c.name || '|' "
                "|| (SELECT group_concat(json_extract(j.value, '$.handle'), ' ') "
                "    FROM json_each(c.contact_json, '$.handles') j) "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "WHERE c.source_id = 'signal' AND c.name IN ('Will Riker', 'Q', 'Guinan') "
                "ORDER BY 1;",
            ),
            [
                (
                    "signal_aci:0195683a-d140-87f9-bdf6-234da6d6880c|Will Riker|"
                    "tel:+17015550101 signal_aci:0195683a-d140-87f9-bdf6-234da6d6880c"
                ),
                (
                    "signal_aci:0195683a-d140-87f9-bdf6-234da6d6880f|Q|"
                    "signal_aci:0195683a-d140-87f9-bdf6-234da6d6880f"
                ),
                (
                    "tel:+17015550101|Will Riker|"
                    "tel:+17015550101 signal_aci:0195683a-d140-87f9-bdf6-234da6d6880c"
                ),
            ],
            "Signal's account of a person: number and ACI together",
        )
        # Google Chat knows each person by their account's id: beside the
        # address on a member's card, and alone for Guinan, a guest whose
        # membership gives no address, and for Yar's deleted account. Her
        # message, Crusher's mention of her and the group chat named after
        # its members find her by it.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT h.handle || '|' || c.name || '|' "
                "|| (SELECT group_concat(json_extract(j.value, '$.handle'), ' ') "
                "    FROM json_each(c.contact_json, '$.handles') j) "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "WHERE c.source_id = 'google-chat' AND h.handle LIKE 'google:id/%' "
                "AND c.name IN ('Jean-Luc Picard', 'Guinan', 'Deleted User') "
                "ORDER BY 1;",
            ),
            [
                (
                    "google:id/110000000000000001701|Jean-Luc Picard|"
                    "email:picard@enterprise.starfleet google:id/110000000000000001701"
                ),
                (
                    "google:id/110000000000000001707|Deleted User|"
                    "google:id/110000000000000001707"
                ),
                (
                    "google:id/110000000000000001708|Guinan|"
                    "google:id/110000000000000001708"
                ),
            ],
            "Google Chat's account of a person: address and account id together",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                f"SELECT DISTINCT p.role || '|' || coalesce(p.name, '') "
                f"FROM {ROWS_PEOPLE} p "
                "WHERE p.handle = 'google:id/110000000000000001708' ORDER BY 1;",
            ),
            ["author|Guinan", "mentioned|", "subject|Guinan"],
            "a Google Chat member with no address, by her account's id",
        )
        # The Signal fixture is two phones: the backup the account moved
        # from, holding the PNG's bytes, and the one it moved to, which
        # numbers everyone anew and never downloaded the PNG. Keyed by who
        # a chat is with and who wrote a message, the switch removes
        # nothing, and the PNG keeps the old phone's bytes.
        signal = self._signal_entities_db
        commits = self._query(
            signal,
            "SELECT commit_hash FROM dolt_log "
            "WHERE message LIKE 'download signal: backup %' ORDER BY date;",
        )
        self.assertEqual(len(commits), 2, "one commit per phone's backup")
        self.assertEqual(
            self._query(
                signal,
                "SELECT diff_type || '|' || count(*) FROM dolt_diff_chat_items("
                f"'{commits[0]}', '{commits[1]}') GROUP BY diff_type ORDER BY diff_type;",
            ),
            ["added|1", "modified|12"],
            "the new phone adds its one new message and renumbers the rest",
        )
        self.assertEqual(
            self._query(
                signal,
                "SELECT c.recipient_id || '|' || a.id || '|' || (a.blake3 IS NOT NULL) "
                "FROM chat_item_attachments a JOIN chat_items i ON i.id = a.owner_id "
                "JOIN chats c ON c.id = i.chat_id;",
            ),
            [
                (
                    "aci:0195683ad14087f9bdf6234da6d6880c|"
                    "aci:0195683ad14087f9bdf6234da6d6880c#self#12442118940000#0|1"
                )
            ],
            "the PNG on Picard's order keeps the old phone's bytes",
        )
        # Facebook names people and never numbers them: a Messenger
        # author is a `facebook:name/` handle, and a deleted account is
        # told apart only in a conversation where it is the one deleted
        # account, by that conversation (docs/dev/contacts.md). Ten
        # Forward has three, and none of them gets a handle.
        self.assertEqual(
            self._query(
                self._index_db,
                f"SELECT DISTINCT p.handle || '|' || p.name FROM {ROWS_PEOPLE} p "
                "JOIN datalib_nodes g ON g.rowid = p.row_id "
                "WHERE g.source_id = 'facebook' AND (p.handle LIKE 'facebook:deleted/%' "
                "OR p.handle = 'facebook:name/William Riker') ORDER BY 1;",
            ),
            [
                "facebook:deleted/1000000002|Facebook user",
                "facebook:deleted/1000000003|Facebook user",
                "facebook:deleted/1000000005|Facebook user",
                "facebook:name/William Riker|William Riker",
            ],
            "a Facebook person by name, a deleted one by its conversation",
        )
        # A LinkedIn member is their profile: the connection and the
        # message sender meet on one `linkedin:` handle, so Riker and Data,
        # who share no address, are chips too.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT h.handle || '|' || c.name "
                "FROM contact_record_handles h JOIN contact_records c "
                "ON c.record_id = h.record_id "
                "WHERE c.source_id = 'linkedin' AND h.handle LIKE 'linkedin:%' ORDER BY 1;",
            ),
            [
                "linkedin:datasoong|Data Soong",
                "linkedin:jlpicard|Jean-Luc Picard",
                "linkedin:wriker|William Riker",
            ],
            "a LinkedIn connection and a message sender by their profile",
        )
        # The skills on a LinkedIn profile are one page, a row per skill,
        # where they were once stored and never shown.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT kind || '|' || preview FROM datalib_nodes "
                "WHERE provider = 'linkedin' AND kind LIKE 'LinkedIn Skill%' ORDER BY 1;",
            ),
            [
                "LinkedIn Skills|Diplomacy Starship Command Tactical Analysis",
                "LinkedIn Skill|Diplomacy",
                "LinkedIn Skill|Starship Command",
                "LinkedIn Skill|Tactical Analysis",
            ],
            "a LinkedIn export's skills are searchable",
        )
        # Drive names a comment's author and nothing else, so a comment
        # author is a `google:name/` handle; the account's own comments
        # are its address, which the file's owner entry gives.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT author_handle || '|' || trim(author) FROM datalib_nodes "
                "WHERE source_id = 'google-drive' AND kind = 'Google Doc Comment' "
                "AND trim(author_handle) > '' ORDER BY 1;",
            ),
            [
                "email:picard@enterprise.starfleet|Jean-Luc Picard",
                "google:name/Data|Data",
                "google:name/Deanna Troi|Deanna Troi",
                "google:name/Geordi La Forge|Geordi La Forge",
            ],
            "a Drive comment's author by name, the account by its address",
        )
        # A forge author is their account (a GitLab one on its host), and
        # a Notion author their address where Notion gave one: the grid's
        # Author chip and `from:` reach them.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT provider || '|' || author_handle FROM datalib_nodes "
                "WHERE provider IN ('github', 'gitlab', 'notion') "
                "AND author_handle IS NOT NULL ORDER BY 1;",
            ),
            [
                "github|github:data-soong",
                "github|github:geordi-laforge",
                "github|github:jlpicard",
                "github|github:worf-rozhenko",
                "github|github:wtriker",
                "gitlab|gitlab:gitlab.com/bcrusher",
                "gitlab|gitlab:gitlab.com/data-soong",
                "gitlab|gitlab:gitlab.com/geordi-laforge",
                "gitlab|gitlab:gitlab.com/jlpicard",
                "gitlab|gitlab:gitlab.com/worf-rozhenko",
                "gitlab|gitlab:gitlab.com/wtriker",
                "notion|email:beverly.crusher@enterprise.starfleet.invalid",
                "notion|email:data@enterprise.starfleet.invalid",
                "notion|email:geordi.laforge@enterprise.starfleet.invalid",
                "notion|email:jean-luc.picard@enterprise.starfleet.invalid",
            ],
            "forge and Notion authors by their handles",
        )
        # A Slack mention is a chip link: the viewer resolves the href to
        # the person, and any other markdown viewer shows a link whose
        # title says who it names (docs/dev/chips.md).
        self.assertIn(
            "[@Jean-Luc Picard](slack://user?team=T_NCC1701D&id=U_PICARD "
            '"@Jean-Luc Picard (slack:T_NCC1701D/U_PICARD)"), I must object',
            self._markdown("slack", "beaming down unarmed"),
            "a <@U…> mention in a Slack body renders as a chip link",
        )
        self.assertEqual(
            self._diff_shape(CONTACTS_DIFF_GROUP),
            {
                "Data": ("removed", ""),
                "Jean-Luc Picard": (
                    "modified",
                    "body_hash_blake3|modified_at|preview|touched_at",
                ),
                "Kalita": ("removed", ""),
                "Ro Laren": ("removed", ""),
                "Worf": ("added", ""),
            },
            "the contacts diff between the two fixture commits",
        )
        # #898: the second sync deleted `Maquis.vcf`, and its contacts left
        # the source with it; `Borg.vcf`, untouched, kept all four.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT g.name || '|' || b.name FROM datalib_nodes g "
                "JOIN contact_records c ON c.document_uuid = g.uuid "
                "JOIN datalib_nodes b ON b.uuid = g.parent_uuid "
                "WHERE c.source_id = 'tng_contacts' "
                "AND b.name IN ('Borg', 'Maquis') ORDER BY g.name;",
            ),
            [
                "Hugh|Borg",
                "Locutus of Borg|Borg",
                "Seven of Nine|Borg",
                "drone.4.of.12@unimatrix01.borg|Borg",
            ],
            "the source's Borg and Maquis contacts after the second sync",
        )
        self.assertEqual(
            self._scalar(
                self._index_db,
                "SELECT COUNT(*) FROM datalib_nodes g JOIN datalib_nodes m "
                "ON m.uuid = g.document_uuid AND m.is_document = 1 "
                "WHERE g.diff_status IS NOT NULL "
                f"AND m.source_id NOT IN ({_sql_in(DIFF_GROUPS)});",
            ),
            "0",
            "diff_status is NULL on every real source's rows",
        )
        picard = self._contact_markdown(CONTACTS_DIFF_GROUP, "Jean-Luc Picard")
        self.assertIn('<div class="diff-modified">', picard)
        self.assertIn("<del>NCC-1701-D</del><ins>NCC-1701-E</ins>", picard)
        self.assertIn("<dd><ins>+33-555-LABARRE</ins></dd>", picard)
        self.assertIn(
            '<div class="diff-removed">',
            self._contact_markdown(CONTACTS_DIFF_GROUP, "Data"),
        )
        self.assertIn(
            '<div class="diff-added">',
            self._contact_markdown(CONTACTS_DIFF_GROUP, "Worf"),
        )

        # The Slack diff, which is chat-common under a diff: three #bridge
        # threads moved between the two captures. A new thread (its chat
        # row and message added); the "status report" thread grown by a
        # reply (the reply added, the chat row modified, its three
        # messages and three reactions unchanged as rows, though the
        # root's page now counts one more reply); Worf's one-message
        # thread edited (the message and chat row modified, the new
        # reaction added). Nothing removed: an incremental sync cannot
        # carry a deletion, which is the contacts diff's job.
        self.assertEqual(
            self._diff_fates(SLACK_DIFF_GROUP),
            {"added": 4, "modified": 3, "unchanged": 6},
            "the slack diff between the two captures",
        )
        self.assertEqual(
            self._diff_rows_by_text(SLACK_DIFF_GROUP, "raising shields"),
            [
                (
                    "Slack Message",
                    "modified",
                    "body_hash_blake3|people|preview|size_bytes",
                ),
                (
                    "Slack Thread",
                    "modified",
                    "body_hash_blake3|name|preview|size_bytes|supplied_terms",
                ),
            ],
            "the edited message names its text (and its length) and the new "
            "reaction's author among its people, and its thread follows, its "
            "participants joined by that author; the thread is named for its "
            "first line, which is the edited message",
        )
        self.assertEqual(
            self._diff_rows_by_text(SLACK_DIFF_GROUP, "Warbird, decloaking"),
            [
                ("Slack Message", "added", ""),
                (
                    "Slack Thread",
                    "modified",
                    (
                        "body_hash_blake3|item_count|modified_at|preview|size_bytes"
                        "|supplied_terms|touched_at"
                    ),
                ),
            ],
            "the reply added to the grown thread, whose own row grew with it "
            "and names the reply's author among those who took part",
        )
        status_report = self._markdown(SLACK_DIFF_GROUP, "Warbird, decloaking")
        self.assertEqual(
            status_report.count('<div class="diff-added">'),
            1,
            "one added section in the grown thread",
        )
        self.assertIn(
            '<span class="msg-replies"><del>2</del><ins>3</ins> replies</span>',
            status_report,
            "the root counts the reply its thread gained",
        )
        self.assertEqual(
            status_report.split('<div class="diff-added">')[0].count("<ins>"),
            1,
            "the reply count is the one change before the added reply",
        )
        worf = self._markdown(SLACK_DIFF_GROUP, "raising shields")
        self.assertIn(
            "raising <del>shields,</del><ins>shields **now**,</ins> Captain.",
            worf,
            "a word edit inside a chat message",
        )
        # The reactor is a chip link (docs/dev/chips.md), so the
        # added reaction carries Picard's Slack handle; a chat draws it as
        # a pill, whose count and reactor are each added.
        self.assertIn("<ins>🛡️ 1</ins>", worf, "the reaction added")
        self.assertIn(
            "<ins>[Jean-Luc Picard](slack://user?team=T_NCC1701D&id=U_PICARD "
            '"Jean-Luc Picard (slack:T_NCC1701D/U_PICARD)")</ins>',
            worf,
            "the reactor added",
        )
        # A diff keeps the tree of what it compares, pruned to what
        # changed: every parent its rows and nodes name is one of its own
        # nodes. The rows the index makes from the config (provider
        # `datalib`) hang from the Library's areas instead.
        for group in DIFF_GROUPS:
            self.assertGreater(
                int(
                    self._scalar(
                        self._index_db,
                        "SELECT COUNT(*) FROM datalib_nodes "
                        f"WHERE source_id = '{group}' AND parent_uuid IS NOT NULL "
                        "AND provider <> 'datalib';",
                    )
                ),
                0,
                f"{group}'s rows name parents, or the checks below prove nothing",
            )
            self.assertEqual(
                self._query(
                    self._index_db,
                    "SELECT c.kind || '|' || c.uuid || '|' || c.parent_uuid FROM datalib_nodes c "
                    f"WHERE c.source_id = '{group}' AND c.parent_uuid IS NOT NULL "
                    "AND c.provider <> 'datalib' "
                    "AND NOT EXISTS (SELECT 1 FROM datalib_nodes n "
                    "WHERE n.uuid = c.parent_uuid "
                    "AND n.source_id = c.source_id) "
                    "ORDER BY 1;",
                ),
                [],
                f"every parent {group}'s rows name is one of its own nodes",
            )
        # Each container above a change, and how what lies under it
        # differs: Maquis.vcf went with all its contacts, and the Bridge
        # book and #bridge saw a mix.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT source_id || '|' || kind || '|' || name || '|' "
                "|| diff_status FROM datalib_nodes "
                f"WHERE source_id IN ({_sql_in(DIFF_GROUPS)}) AND document_uuid IS NULL "
                "AND provider <> 'datalib' ORDER BY 1;",
            ),
            [
                "slack-diff|Slack Channel|bridge|modified",
                "slack-diff|Slack Workspace|USS Enterprise NCC-1701-D|modified",
                "tng_contacts-diff|Address Book|Bridge|modified",
                "tng_contacts-diff|Address Book|Maquis|removed",
            ],
            "the diffs' containers",
        )

        # PDFs specifically: 4 renderable documents, 5 pages between
        # them (the scanned blueprints are recorded but not rendered,
        # and the corrupt file is skipped). The mixed hull survey is one
        # of the four and contributes one page, not two — its image-only
        # second page becomes a note in the markdown rather than a row.
        # The five folders are each one a PDF is in, at any depth:
        # engineering/, archive/ and the two below it, where a copy of the
        # log sits, and holodeck/, whose PDFs never render. The problems are
        # the corrupt file's, and the one counting the PDFs with no text.
        self.assertEqual(
            self._pdf_shape(),
            {"Folder": 5, "PDF Document": 4, "PDF Page": 5, "Problem": 2},
            "pdf datalib_nodes shape",
        )
        # Cross-provider: every row is filed under its document's source.
        # Asserted over the whole
        # index so a new source inherits the check.
        self.assertEqual(
            self._misfiled_rows(),
            [],
            "every node's source_id must be its document's source",
        )
        # ...and the join must actually have matched something, or the
        # emptiness above would prove nothing.
        self.assertGreater(
            int(
                self._scalar(
                    self._index_db,
                    "SELECT COUNT(*) FROM datalib_nodes g JOIN datalib_nodes m "
                    "  ON m.uuid = g.document_uuid AND m.is_document = 1 "
                    "WHERE g.provider = 'pdf' AND g.source_id IS NOT NULL;",
                )
            ),
            0,
            "the source_id join must cover pdf rows",
        )

        # ── the per-source render stores ────────────────────────
        # Each source's render step writes its rows into
        # `<source>/render_markdown/indexed_markdown.doltlite_db` — the same
        # rows, same derived DDL and same writer as the unified grid and search index,
        # so "what stacks into the index" needs no second projection to
        # keep in step.
        #
        # Asserted against the index rather than against a number: a
        # store that silently wrote nothing would still pass a
        # "file exists" check, and a bare row count would drift with
        # every fixture tweak.
        stores = self._render_stores()
        self.assertNotEqual(stores, {}, "every rendering source must write a store")
        for source, rows in stores.items():
            self.assertGreater(rows, 0, f"{source}'s render store holds no rows")
        # A render unit that reads a whole table to make containers (a
        # ChatGPT project, a Notion database, a calendar account's card)
        # emits nothing when the corpus has no rows of that shape, and
        # then its code runs on every build and is checked by none. Each
        # unit emits something in some source of its type.
        self.assertEqual(
            self._render_units_never_emitting(),
            [],
            "render units that emitted nothing in any source of their type",
        )
        # A data node no document holds a row for has a row of its own
        # (`document_uuid` null) in its render store as in the index. The
        # index's rows made from the config (provider `datalib`), and the
        # problems it filed itself, are in no store.
        self.assertEqual(
            sum(stores.values()),
            int(
                self._scalar(
                    self._index_db,
                    "SELECT COUNT(*) FROM datalib_nodes WHERE provider <> 'datalib' "
                    "AND uuid NOT IN (SELECT uuid FROM problems_filed_here);",
                )
            ),
            "the stores and the index must hold the same number of rows — "
            f"per-source: {stores}",
        )
        # A document names itself in `document_uuid`, a row inside one
        # names it, and a row in no document is a node emitted on its own.
        self.assertEqual(
            self._nodes_not_one_row(),
            [],
            "render-store rows that break what document_uuid promises",
        )
        self.assertGreater(
            int(
                self._scalar(
                    self._index_db,
                    "SELECT COUNT(*) FROM datalib_nodes WHERE document_uuid IS NULL "
                    "AND provider <> 'datalib';",
                )
            ),
            0,
            "the fixture's places (a Slack channel, a label) have no document row",
        )

        # ── WhatsApp attachments reach the CAS ──────────────────
        # The fixture's four on-disk media files each live in the
        # subtree WhatsApp really puts them in (`Media/WhatsApp Images`,
        # `Media/WhatsApp Video/Private`, `Media/WhatsApp Voice
        # Notes/<id>`) and msgstore names them with the `Media/` prefix
        # it really uses, because the whole join is those two strings
        # agreeing. Register them relative to `Media/` instead and every
        # attachment becomes a placeholder, with no failure anywhere
        # else in this test.
        # The Bridge Crew chat is read through message 12 (its
        # `last_read_message_row_id`), so Data's later sweep report is the
        # one unread message, and the chat's only one.
        bridge = self._markdown("whatsapp", "Sensor sweep complete")
        unread = [
            s for s in bridge.split('<div id="m-') if " unread" in s.split(">", 1)[0]
        ]
        self.assertEqual(len(unread), 1, bridge)
        self.assertIn("first-unread", unread[0].split(">", 1)[0])
        self.assertIn("Sensor sweep complete", unread[0])

        held, not_held = self._whatsapp_attachments()
        self.assertEqual(
            len(held),
            4,
            "each WhatsApp media file whose bytes are on disk must be linked "
            f"by a key its blob store resolves; got {held}",
        )
        # The viewscreen capture Picard forwarded to Data is a second file
        # with the same bytes, as WhatsApp files a forward under `Sent/`.
        # The registry was keyed by those bytes, so it kept the first file
        # only and the forward's message found none; both resolve now.
        forwarded = "Media/WhatsApp Images/Sent/bridge-viewscreen.jpg"
        self.assertIn("Media/WhatsApp Images/bridge-viewscreen.jpg", held)
        self.assertIn(forwarded, held, "the forwarded copy resolves")
        data = self._markdown("whatsapp", "a question about humour")
        self.assertIn(
            "/ref/wa_media_files/" + urllib.parse.quote(forwarded, safe=""),
            data,
            "Data's chat links the forward by its own path's key",
        )
        # The fifth media message names a file the phone deleted. Its key
        # must not resolve — otherwise the assertion above could be
        # satisfied by a store that answers every key.
        self.assertEqual(
            len(not_held),
            1,
            "the one media message with no file behind it must be linked "
            f"by a key that resolves to nothing; got {not_held}",
        )

        # Only the records in `EXPECTED_PROBLEMS` may land in the problem
        # sink: the one built to fail, and the ones its downloads cannot
        # fetch or skip. Every renderer drops-and-records a row
        # it cannot build instead of failing the step, which is what
        # stops one bad record from poisoning `unified_grid_and_search_index` for every
        # other source — but the same change means a projection that
        # quietly started dropping rows would no longer show up as a
        # failure anywhere. Here it does: any row outside the expected
        # rows is a regression and the message names it. The poisoned
        # row is what proves the sink works end to end — through the
        # real render, into the source's store, where a reader finds it
        # — and every id is pinned so a later run mints the same one
        # (asserted after run 2 and run 4).
        problems1 = self._problems()
        self.assertEqual(
            problems1,
            EXPECTED_PROBLEMS,
            "the TNG fixture renders clean apart from its poisoned reply "
            "and the entries its downloads cannot fetch or skip; any other row "
            "here means a projection started dropping or nulling data",
        )
        self.assertEqual(
            self._index_problems(),
            [],
            "the index step copies no source's problems; each is read in its own store",
        )
        # A download names only its raw record; render says which node
        # that record belongs to, and the reader links the two. These are
        # the rows a person opens from the problem: the claude
        # conversation (its uuid minted from the raw key), Riker's and
        # Data's Takeout messages (found by their upstream ids), Riker's
        # deck, the note not in UTF-8, the folder of the PDF nobody could
        # read, and the Discord message each file is on.
        self.assertEqual(
            self._linked_fetch_problems(),
            {
                CLAUDE_ATTACHMENT_WITHOUT_BYTES.split("|")[0]: (
                    "00000000-0000-89b3-8bed-0eecc97d45ce"
                ),
                TAKEOUT_CHAT_ATTACHMENT_NOT_IN_EXPORT.split("|")[0]: (
                    "0195683a-d140-87f9-bdf6-234da6d6880c"
                ),
                TAKEOUT_CHAT_ATTACHMENT_AMBIGUOUS.split("|")[0]: (
                    "01956840-4f80-8afb-8f82-3320564eac1a"
                ),
                DRIVE_IMAGES_LEFT_OUT.split("|")[0]: DRIVE_DECK,
                NOTE_NOT_UTF8.split("|")[0]: "00000000-0000-8a8b-b97f-9bc9dc02c83c",
                PDF_THAT_WILL_NOT_IDENTIFY.split("|")[0]: (
                    "00000000-0000-81cd-9a3c-f96f5d70722f"
                ),
                DISCORD_FILE_GONE.split("|")[0]: (
                    "018f33da-ac00-8cd8-95e0-e67cf1265158"
                ),
                DISCORD_FILE_TOO_LARGE.split("|")[0]: (
                    "018f33d8-d740-8ed1-8e31-2f810f5c8a20"
                ),
            },
            "each download problem whose record has a row links to it",
        )
        # Each of a download's problems is a node of the index: under the
        # record it names, else under what would hold it (a PDF nobody
        # could read is in its folder), and what is about the run rather
        # than a record under the download's own step. One that says
        # nothing was lost (`info`) is none.
        filed = self._problem_nodes("ingest")
        self.assertEqual(
            {s: len(nodes) for s, nodes in filed.items()},
            {
                s: n
                for s, problems in EXPECTED_PROBLEMS.items()
                if (n := sum("|fetch|" in p and "|info|" not in p for p in problems))
            },
            "a download's problem is in the index or it is not",
        )
        self.assertEqual(filed, EXPECTED_DOWNLOAD_FILINGS)
        # So is each any other step found, under the record it names.
        self.assertEqual(
            {step: self._problem_nodes(step) for step in EXPECTED_STEP_FILINGS},
            EXPECTED_STEP_FILINGS,
        )
        self.assertEqual(
            self._problems_with_no_node(), [], "each problem is one node of the tree"
        )
        self._assert_problems_reach_the_log(EXPECTED_PROBLEMS)

        # ── id-space guardrails ─────────────────────────────────
        # Every row uuid is unique. The PK makes this true by
        # construction; asserting it from outside the writer is what
        # confirms the PK is real in doltlite, which is the assumption
        # the whole collision story rests on.
        self.assertEqual(
            self._duplicate_uuids(), [], "datalib_nodes.uuid must be unique"
        )
        # An item has one place on its document's page: the TNG Doc's
        # comment threads each numbered their first comment 0.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT document_uuid, message_index FROM datalib_nodes "
                "WHERE message_index IS NOT NULL "
                "GROUP BY document_uuid, message_index HAVING COUNT(*) > 1;",
            ),
            [],
            "message_index must be unique within a document",
        )
        # One document row per rendered document, across every
        # provider: `is_document` is what a Browse opens on and what the
        # store enforces per document, and this is the check that no
        # renderer got past that with a document the index never saw.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT DISTINCT g.document_uuid FROM datalib_nodes g "
                "WHERE g.document_uuid IS NOT NULL AND NOT EXISTS "
                "  (SELECT 1 FROM datalib_nodes m "
                "    WHERE m.uuid = g.document_uuid AND m.is_document = 1);",
            ),
            [],
            "every document must have its own is_document row",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT uuid FROM datalib_nodes "
                "WHERE is_document = 1 AND uuid IS NOT document_uuid;",
            ),
            [],
            "a document's own row is named by the document's uuid",
        )
        # Every renderer hands a document the one way: as sections, the
        # first opening with its front matter, which it hands as facts the
        # render store keeps (`etl/render/src/front_matter.rs`). Without
        # sections the store keeps none of what the document says.
        self.assertEqual(
            [
                f"{store.parent.parent.name}|{line}"
                for store in sorted(
                    self.workspace.glob(
                        "*/render_markdown/indexed_markdown.doltlite_db"
                    )
                )
                for line in self._query(
                    store,
                    "SELECT g.provider || '|' || COUNT(*) FROM node_renders r "
                    "JOIN datalib_nodes g ON g.uuid = r.uuid AND g.is_document = 1 "
                    "WHERE r.front IS NULL OR r.text_hash_blake3 IS NULL "
                    "GROUP BY g.provider ORDER BY g.provider;",
                )
            ],
            [],
            "these providers hand documents without front matter or sections",
        )
        # A document row was created no later than it was modified, on
        # every provider.
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT g.provider, g.kind, g.created_at, g.modified_at "
                "FROM datalib_nodes g "
                "WHERE g.is_document = 1 AND g.created_at_utc > g.modified_at_utc;",
            ),
            [],
            "a document row's stamps are ordered",
        )
        # No two sources may claim one markdown. This is the overlap
        # that used to erase a source's rows without an error.
        self.assertEqual(
            self._cross_source_shared_documents(),
            [],
            "a document_uuid claimed by two source_ids means one "
            "source's rows were silently overwritten",
        )
        # Exactly the known offenders still mint non-UUID primary keys.
        # Equality (not a subset check) in both directions: a new
        # offender fails, and so does a stale allowlist entry.
        self.assertEqual(
            self._non_uuid_pk_providers(),
            NON_UUID_PK_PROVIDERS,
            "providers minting non-UUID datalib_nodes.uuid values; shrink "
            "NON_UUID_PK_PROVIDERS as each is ported, and do not grow it",
        )
        # Guard against the regex silently matching nothing — a typo
        # that made it match zero rows would satisfy the empty-set
        # assertion above for entirely the wrong reason. Every row must
        # be UUID-shaped, and there must be rows.
        self.assertEqual(
            self._scalar(
                self._index_db,
                f"SELECT COUNT(*) FROM datalib_nodes WHERE uuid REGEXP '{UUID_SQL_REGEX}';",
            ),
            str(shape1["datalib_nodes"]),
            "every datalib_nodes.uuid must match the UUID shape — if this "
            "equals 0 the regex itself is broken, not the data",
        )

        # Ported providers must round-trip: the backpointer columns
        # regenerate the row's own uuid. See `datalib_entity_id` for why
        # this is reimplemented rather than delegated.
        self.assertEqual(
            self._roundtrip_failures(),
            [],
            "a ported provider's (upstream_entity_kind, upstream_id) "
            "must regenerate its uuid",
        )
        # ...and every ported provider must actually have rows, or the
        # emptiness above proves nothing.
        counts = self._ported_provider_row_counts()
        self.assertEqual(
            frozenset(counts),
            EXPECTED_PROVIDERS,
            "every ported provider must contribute rows to check",
        )
        for name, n in counts.items():
            self.assertGreater(n, 0, f"{name} must have rows")

        # The index sealed what it wrote, so its generation moved.
        self.assertGreater(
            int(
                self._scalar(self._index_db, "SELECT generation FROM store_generation;")
            ),
            0,
            "the index step must seal, raising the index's generation",
        )
        # Signal recorded both phones' snapshots in its resume cursor.
        cursor1 = self._signal_cursor()
        self.assertEqual(
            len(cursor1), 2, f"expected two ingested_backups rows, got {cursor1}"
        )

        self.assertEqual(
            self._stamps_off_the_runs_now(),
            [],
            "every stamp a step wrote is the run's now (tests/fixtures/README.md)",
        )
        self.assertEqual(
            self._attempts_over_one(),
            [],
            "a sync counts one attempt per record (docs/user/raw_stores.md)",
        )

        # --- Run 2: same data root, no flags, five minutes on. Signal's
        # ingested_backups cursor MUST short-circuit the second
        # download. A later `now` than run 1's, deliberately: a run
        # under the same stamp cannot tell a stamp that is content from
        # one that is bookkeeping, since it writes the same value either
        # way, and that is how a scan stamp on an input row re-rendered
        # every pdf on every real run while this test stayed green.
        run2 = self._run_pipeline(reset=False, now=FIVE_MINUTES_ON)
        self.assertIn(
            EV_SIGNAL_ALREADY_INGESTED,
            run2.stderr,
            "run 2 must hit signal's ingested_backups cursor and emit "
            f"the {EV_SIGNAL_ALREADY_INGESTED!r} event",
        )
        # The load-bearing state assertion: a steady-state re-run is
        # idempotent. Re-rendering and re-loading the same documents
        # must not duplicate rows (upserts keyed correctly) or drop
        # them (a cursor short-circuit skipping too much).
        # Checked before the shape assertion below, which would also
        # fail but only as an opaque row-count mismatch.
        #
        self.assertEqual(
            self._index_shape(), shape1, "run 2 must leave the index unchanged"
        )
        self.assertEqual(
            self._problems(),
            problems1,
            "run 2 re-rendered nothing, and the poisoned row — its id "
            "included — is exactly what run 1 left",
        )
        # Ids specifically, not just how many of them there are.
        #
        # Note what this does and does not prove. A steady-state re-run
        # reads nothing from an unmoved raw store, so almost nothing is
        # re-rendered and almost no id is re-derived — this is "the index
        # sat still", which is worth pinning but is weaker than it looks.
        # Re-derivation is tested by run 4.
        self.assertEqual(
            self._index_ids(),
            ids1,
            "run 2 must leave every id in place: a moved uuid orphans "
            "filed feedback and breaks any /chat/{uuid} URL already "
            "handed out",
        )
        self.assertEqual(self._providers(), EXPECTED_PROVIDERS, "run 2 providers")

        # The index consumed each source's render store up to that
        # store's current commit, and recorded where it got to.
        self.assertEqual(
            self._source_cursors(),
            self._store_heads(),
            "every source's index cursor must name that source's render "
            "store HEAD; a source missing here is one the index will "
            "re-read whole on every run",
        )
        # And the payoff: a steady-state run reads nothing out of those
        # stores at all.
        #
        # `documents_read`, not `documents_loaded` — loaded was already
        # 0 before the cursors existed, because the fingerprint compare
        # happened *after* paying to read every document from every
        # store. Asserting on it would pass either way and prove
        # nothing.
        # Every pass, not one pass: since `render` streams, a producer
        # finishing can dispatch `unified_grid_and_search_index` before its siblings are done,
        # so a run has one pass per source whose version moved plus the
        # final one. What must hold either way is that each of them reads
        # nothing — that is the claim, and it does not depend on how many
        # times the step was dispatched.
        reads2 = self._index_step_reads(run2.stderr)
        self.assertTrue(reads2, "run 2 recorded no index step pass at all")
        self.assertEqual(
            set(reads2),
            {0},
            "every one of run 2's index step passes must read 0 documents: "
            "nothing changed, so every source's dolt_diff should have come "
            f"back empty (got {reads2})",
        )
        self.assertEqual(
            self._signal_cursor(), cursor1, "run 2 must not disturb signal's cursor"
        )
        # The stronger claim, one level up from the index: nothing was
        # re-rendered either. The index reading nothing only says the
        # render stores did not move, and a document re-rendered to the
        # same bytes does not move them — which is how pdf re-converted
        # every document on every run for months while this passed: a
        # scan stamp on a row the documents declared as an input.
        self.assertEqual(
            self._documents_rendered_in_newest_run(),
            {},
            "a steady-state run must render no document in any source",
        )

        # --- Run 3: reset, then sync. The reset empties signal's
        # ingested_backups row, so the cursor MUST NOT short-circuit. (If
        # the reset were silently dropped, this run would behave like
        # run 2.)
        run3 = self._run_pipeline(reset=True, now=TEN_MINUTES_ON)
        # Between the reset and the sync: every download store is empty,
        # so every Problems cell must read zero. A reset that reported no
        # count left the one from before it standing — claude-api's and
        # facebook's fetch warnings here — until the step's next run.
        after_reset = json.loads(self._after_reset_file.read_text())
        zero = {"severity=error": 0, "severity=warning": 0}
        self.assertEqual(
            {step: after_reset.get(step) for step in self._ingest_steps()},
            {step: zero for step in self._ingest_steps()},
            "right after a reset, each download's Problems cell counts its "
            "emptied store",
        )
        self.assertNotIn(
            EV_SIGNAL_ALREADY_INGESTED,
            run3.stderr,
            "after the reset empties ingested_backups, "
            "signal must NOT report already_ingested on run 3",
        )
        # A reset re-downloads from scratch and must converge to the
        # same store, not to a duplicated or partial one.
        self.assertEqual(
            self._index_shape(),
            shape1,
            "run 3 (reset, then sync) must converge to the same index",
        )
        # The strongest form of the check: run 3 threw the raw stores
        # away and fetched again, so these ids were derived a second
        # time from a fresh download rather than read back off an
        # existing index.
        self.assertEqual(
            self._index_ids(),
            ids1,
            "run 3 re-downloaded from scratch and must still mint byte-identical ids",
        )
        self.assertEqual(self._providers(), EXPECTED_PROVIDERS, "run 3 providers")
        # The cursor is wiped mid-run, so by the end it must be back —
        # same snapshot, same fingerprint.
        self.assertEqual(
            self._signal_cursor(),
            cursor1,
            "run 3 must re-record the same signal snapshot fingerprint",
        )

        # --- Run 4: a brand-new data root over the same fixture.
        #
        # The one run that actually re-derives every id. Runs 2 and 3
        # both find their raw stores unmoved, so no id in them is
        # recomputed — they pin that the index sits still, not that the
        # recipes are reproducible. Wiping the root removes every cursor
        # along with the index, so every renderer runs again from scratch.
        #
        # What this catches: a recipe that reads the clock, an RNG, or
        # anything whose order is not fixed (HashMap iteration, readdir)
        # — and a renderer that reads an id back off the existing index
        # instead of deriving it, since there is no index to read.
        #
        # What it does NOT catch, because both runs see them identically:
        #
        #   * an id that reads more of `config.toml` than the source's
        #     group id, which every id carries by design. The driver
        #     regenerates the same group ids every run. What stands in
        #     for it is the round-trip check above: a uuid has to come
        #     back from the row's own columns and its source, so
        #     anything else a recipe folded in fails there.
        #   * an id derived from the data-root path, which is the same
        #     directory both times.
        #   * anything that varies between upstream *responses* rather
        #     than within one. The fixture replays fixed tapes, so the
        #     two known instabilities — slack's count-only reactions and
        #     claude's positional thinking-block index — cannot
        #     surface here. See `docs/dev/entity_ids.md`.
        shutil.rmtree(self.workspace)
        self.workspace.mkdir(parents=True, exist_ok=True)
        self._run_pipeline(reset=False)
        self.assertEqual(
            self._index_shape(), shape1, "run 4 must rebuild the same index"
        )
        self.assertEqual(
            self._problems(),
            problems1,
            "run 4 re-derived everything from scratch, and the poisoned "
            "row's id is a function of the record, so it is the same id",
        )
        self.assertEqual(
            self._index_ids(),
            ids1,
            "a fresh data root over the same fixture must mint "
            "byte-identical ids — an id recipe that reads the clock, the "
            "scan order, or the config would differ here and nowhere else",
        )

        # --- Run 5: the upstream lost a conversation.
        #
        # Everything above proves the pipeline ADDS and KEEPS. This proves
        # it can SUBTRACT, which is a separate mechanism and was missing
        # entirely: render only ever had `emit_doc`, so a raw row that went
        # away left its markdown on disk and its rows in the grid forever.
        #
        # The deletion is made in the raw store rather than in the fixture
        # because the two halves are independent. Whether claude's DOWNLOAD
        # can notice that claude.ai dropped a conversation is a question
        # about re-enumeration and pruning; this is the question downstream
        # of it — given a raw store that lost a row, does the loss reach the
        # grid? Simulating it directly is what keeps this test honest about
        # which half it covers.
        victim = self._scalar(
            self._index_db,
            "SELECT upstream_id FROM datalib_nodes "
            "WHERE provider = 'claude' AND upstream_entity_kind = 'conversation' "
            "ORDER BY upstream_id LIMIT 1;",
        )
        doomed_docs = self._query(
            self._index_db,
            "SELECT DISTINCT document_uuid FROM datalib_nodes "
            f"WHERE provider = 'claude' AND upstream_id = '{victim}' "
            "AND document_uuid IS NOT NULL;",
        )
        self.assertTrue(
            doomed_docs,
            f"fixture must have rendered claude conversation {victim}, "
            "or this run asserts nothing",
        )
        for doc in doomed_docs:
            self._spelled("claude-api", doc)
        survivors = set(self._index_ids()["datalib_nodes"]) - set(
            self._query(
                self._index_db,
                "SELECT uuid FROM datalib_nodes "
                f"WHERE document_uuid IN ({_sql_in(doomed_docs)});",
            )
        )

        # Delete it the way an upstream loss reaches us: the row goes, and
        # the store commits, so the render step's `dolt_diff` names the
        # render unit as changed and finds nothing behind it.
        self._query(
            self._claude_entities_db,
            f"DELETE FROM conversations WHERE id = '{victim}'; "
            f"DELETE FROM conversations_bookkeeping WHERE id = '{victim}'; "
            "SELECT dolt_commit('-Am', 'test: upstream dropped a conversation');",
        )

        # Render + index only. A full pipeline run would replay the
        # playback tape and put the conversation straight back — correct
        # behavior for the download step, and it would make this assert
        # nothing.
        self._run_step(
            "claude-api", "render_markdown", "claude", inputs=("claude-api/ingest",)
        )
        # The fan-in reads every source, as the runner hands them over;
        # only this one has moved.
        self._run_step(
            "unified_grid_and_search_index",
            "unified_grid_and_search_index",
            inputs=self._index_step_inputs(),
        )

        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT uuid FROM datalib_nodes "
                f"WHERE document_uuid IN ({_sql_in(doomed_docs)});",
            ),
            [],
            "every node of a conversation the raw store lost must go",
        )
        self.assertEqual(
            self._query(
                self._index_db,
                "SELECT uuid FROM datalib_nodes "
                f"WHERE is_document = 1 AND uuid IN ({_sql_in(doomed_docs)});",
            ),
            [],
            "and so must its document rows",
        )
        for doc in doomed_docs:
            self.assertIsNone(
                self._document("claude-api", doc),
                f"{doc} outlived the conversation it renders in its render "
                "store. The grid no longer lists it, but an export still "
                "writes it — a deletion the user can read",
            )
        # Nothing else moved. A sweep that takes the neighbours with it is
        # worse than one that never fires.
        self.assertEqual(
            set(self._index_ids()["datalib_nodes"]),
            survivors,
            "removing one conversation must leave every other row alone",
        )
        self.assertEqual(
            self._providers(),
            EXPECTED_PROVIDERS,
            "run 5 removed one conversation, not a provider",
        )

        # --- Run 6: the same, for a whole-store renderer.
        #
        # A separate mechanism, so it needs its own coverage. Claude's
        # renderer is narrowed by a `dolt_diff` scan and names the vanished
        # ids it found; github's walks its whole raw store every run and
        # instead declares the complete set it saw, letting the driver
        # sweep the difference. The two cannot share a test: what proves
        # one says nothing about the other.
        #
        # The sweep is the more dangerous of the two — it deletes on the
        # *absence* of a name rather than the presence of one — so what
        # matters most here is the second assertion, that the untouched PRs
        # survived. A renderer that reported only what it re-rendered
        # would pass the first and wipe the source on the second.
        victim_pr = self._scalar(
            self._github_entities_db,
            "SELECT id FROM pull_requests ORDER BY id LIMIT 1;",
        )
        github_docs_before = set(
            self._query(
                self._index_db,
                "SELECT uuid FROM datalib_nodes WHERE source_id = 'github' AND is_document = 1;",
            )
        )
        self.assertGreater(
            len(github_docs_before),
            1,
            "the fixture needs more than one github document, or 'the sweep "
            "kept the others' is not a claim this can check",
        )

        self._query(
            self._github_entities_db,
            f"DELETE FROM pull_requests WHERE id = '{victim_pr}'; "
            f"DELETE FROM pull_requests_bookkeeping WHERE id = '{victim_pr}'; "
            "SELECT dolt_commit('-Am', 'test: upstream dropped a pull request');",
        )
        self._run_step("github", "render_markdown", "github", inputs=("github/ingest",))
        self._run_step(
            "unified_grid_and_search_index",
            "unified_grid_and_search_index",
            inputs=self._index_step_inputs(),
        )

        github_docs_after = set(
            self._query(
                self._index_db,
                "SELECT uuid FROM datalib_nodes WHERE source_id = 'github' AND is_document = 1;",
            )
        )
        self.assertEqual(
            len(github_docs_after),
            len(github_docs_before) - 1,
            "the deleted PR's document must be swept out of the index, and "
            "exactly one document with it",
        )
        # The sweep deletes on the ABSENCE of a name, so a renderer that
        # under-reports what it saw takes the whole source with it. This is
        # the assertion that catches that, and it matters more than the one
        # above.
        self.assertTrue(
            github_docs_after < github_docs_before,
            "the survivors must be the same documents, not re-minted ones",
        )
        self.assertEqual(
            self._providers(),
            EXPECTED_PROVIDERS,
            "run 6 removed one pull request, not a provider",
        )

        self._assert_run_store_hygiene()

    # ── the run store ───────────────────────────────────────────────

    def _documents_rendered_in_newest_run(self) -> dict[str, int]:
        """`step → documents (re)rendered` for the newest run of the
        pipeline, only the steps that rendered any."""
        store = self.workspace / "system" / "runs" / "runs.sqlite"
        con = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
        try:
            rows = con.execute(
                "SELECT step, fields FROM log "
                # Each run of the pipeline pins its own `--now` (run 2 is
                # five minutes on), which every invocation it starts is
                # handed: the newest invocation's says which run is newest.
                "WHERE invocation_id IN (SELECT invocation_id FROM invocations WHERE now = "
                "(SELECT now FROM invocations ORDER BY rowid DESC LIMIT 1)) "
                "AND msg = 'docs (re)rendered'"
            ).fetchall()
        finally:
            con.close()
        rendered = {}
        for step, fields in rows:
            docs = json.loads(fields).get("docs", 0)
            if docs:
                rendered[step] = rendered.get(step, 0) + docs
        return rendered

    def _stamps_off_the_runs_now(self) -> list[str]:
        """Every `*_at_utc` value a step wrote that is not the run's now,
        as `store|table.column|value`. A step stamps from the run's now
        (`DATALIB_DAG_NOW`), so a pinned run lands on one date every
        build; the clock it read instead is the leak."""
        utc = datetime.fromisoformat(self.now).astimezone(UTC)
        pinned = utc.strftime("%Y-%m-%dT%H:%M:%S.%f+00:00")
        stores = sorted(
            p
            for p in self.workspace.rglob("*")
            if p.is_file()
            and (p.suffix == ".doltlite_db" or p.name == "db.sqlite")
            # The runner's records, and what a person did in the app.
            and not {"system", "datalib_curated"}
            & set(p.relative_to(self.workspace).parts)
        )
        self.assertTrue(stores, f"no stores under {self.workspace}")
        off = []
        for store in stores:
            columns = self._query(
                store,
                "SELECT m.name || '|' || p.name FROM sqlite_master m, "
                "pragma_table_info(m.name) p WHERE m.type = 'table' "
                "AND p.name LIKE '%\\_at\\_utc' ESCAPE '\\';",
            )
            for table, column in (c.split("|") for c in columns):
                if (table, column) in STAMPS_NOT_FROM_THE_RUN:
                    continue
                for value in self._query(
                    store,
                    f'SELECT DISTINCT "{column}" FROM "{table}" '
                    f'WHERE "{column}" IS NOT NULL AND "{column}" != \'{pinned}\';',
                ):
                    off.append(
                        f"{store.relative_to(self.workspace)}|{table}.{column}|{value}"
                    )
        return off

    def _attempts_over_one(self) -> list[str]:
        """Every sidecar row of every raw store that counts more than one
        attempt, as `store|table|id|count`. Run 1 is one sync's stamp, its
        second Slack and contacts syncs included, so none should."""
        off = []
        for store in sorted(self.workspace.glob("*/ingest/entities.doltlite_db")):
            tables = self._query(
                store,
                "SELECT name FROM sqlite_master WHERE type = 'table' "
                "AND name LIKE '%\\_bookkeeping' ESCAPE '\\' ORDER BY name;",
            )
            for table in tables:
                for row in self._query(
                    store,
                    f"SELECT id || '|' || attempt_count FROM \"{table}\" "
                    "WHERE attempt_count > 1 ORDER BY id;",
                ):
                    off.append(f"{store.relative_to(self.workspace)}|{table}|{row}")
        return off

    def _assert_beeper_signal_ids_match_the_backup(self) -> None:
        """A Signal message Beeper bridged and the same message in the
        phone's Signal backup share an id: the bridge stores
        `<sender ACI>|<sent ms>`, the backup the sender's ACI on their
        recipient and the sent time on the message. Nothing joins them
        yet; this keeps the join possible (beeper/INGEST.md §"Matching a
        message to a phone's backup")."""
        signal = self._signal_entities_db
        beeper = self.workspace / "beeper" / "ingest" / "entities.doltlite_db"
        recipient_of: dict[str, str] = {}
        for line in self._query(
            signal, "SELECT id || '|' || json(payload) FROM recipients;"
        ):
            recipient, frame = line.split("|", 1)
            contact = json.loads(frame).get("destination", {}).get("Contact") or {}
            if contact.get("aci"):
                aci = str(uuidlib.UUID(bytes=bytes(contact["aci"])))
                recipient_of[aci] = recipient
        sent = set(
            self._query(signal, "SELECT author_id || '|' || date_sent FROM chat_items;")
        )
        matched = []
        for line in self._query(
            beeper,
            "SELECT mxid || '|' || id FROM message WHERE bridge_id = 'local-signal';",
        ):
            mxid, aci, sent_ms = line.split("|")
            if aci in recipient_of and f"{recipient_of[aci]}|{sent_ms}" in sent:
                matched.append(mxid)
        self.assertEqual(
            sorted(matched),
            [
                "$tng-crew-002:ba_TNG.local-signal.localhost",
                "$tng-crew-003:ba_TNG.local-signal.localhost",
            ],
            "Riker's and Q's bridged messages are the backup's, by ACI and sent time",
        )

    def _assert_problems_reach_the_log(self, expected: dict[str, list[str]]) -> None:
        """Every problem a step stores reaches its log at the row's level
        (an `info` finding at debug).

        Once, most writers stored a row and logged nothing, and the rest
        logged every row as a `warn!`. Each step now logs one
        `problems_recorded` line per kind of problem with its `count`, at
        its loudest row's level, and never a row's sample. So in run 1,
        where every row is new, a source's counts at `error` and at
        `warn` add up to its error and warning rows: a writer that skips
        `datalib_problems::note_recorded`, or a level that drifts, fails
        here by name.
        """
        store = self.workspace / "system" / "runs" / "runs.sqlite"
        con = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
        try:
            lines = con.execute(
                "SELECT group_id, level, fields FROM log "
                # Run 1's invocations: those handed the first one's `--now`.
                "WHERE invocation_id IN (SELECT invocation_id FROM invocations WHERE now = "
                "(SELECT now FROM invocations ORDER BY rowid LIMIT 1)) "
                "AND json_extract(fields, '$.event') = 'problems_recorded'"
            ).fetchall()
        finally:
            con.close()
        logged: dict[tuple[str, str], int] = {}
        for group, level, fields in lines:
            key = (group, level)
            logged[key] = logged.get(key, 0) + json.loads(fields)["count"]
            self.assertNotIn(
                "sample", json.loads(fields), "a log line carries a sample"
            )
        stored: dict[tuple[str, str], int] = {}
        for source, rows in expected.items():
            for row in rows:
                # An `info` row is a finding, logged at debug.
                level = {"error": "error", "warning": "warn", "info": "debug"}[
                    row.split("|")[1]
                ]
                stored[(source, level)] = stored.get((source, level), 0) + 1
        self.assertEqual(
            logged,
            stored,
            "problems_recorded counts in run 1, per (source, level), against "
            "the rows each source stored",
        )

    # How often one message may repeat within one step attempt at `info`
    # or above before it counts as spam. The number is a policy, not a
    # measurement: a walk that says the same thing per page is fine at
    # tens, and a fan-in that said the same thing per source per pass
    # reached six hundred.
    _SPAM_CEILING = 100

    # A field value that is Rust's `Debug` rendering of an Option, a
    # struct or a list: `?value` at the call site. Nothing can filter on
    # it; the site wanted `%value`, `.as_deref()` or a join.
    _DEBUG_FORMATTED = re.compile(r"^Some\(|^None$|^\w+ \{ .* \}$|^\[\".*\"\]$")

    def _assert_run_store_hygiene(self) -> None:
        """What every run of the real pipeline must leave in the run store.

        Every rule here was broken by a line seen in a live bake: a
        streaming pass whose process never ended, a runner line with
        no target, a field holding `Some(Origin)`, a fan-in saying the
        same thing per source per pass. Plain SQLite, so the reader is
        stdlib `sqlite3` and not doltlite.
        """
        store = self.workspace / "system" / "runs" / "runs.sqlite"
        self.assertTrue(store.exists(), f"no run store at {store}")
        con = sqlite3.connect(f"file:{store}?mode=ro", uri=True)
        try:
            open_processes = con.execute(
                "SELECT step, count(*) FROM processes WHERE process = 'step' "
                "AND (finished_at_utc IS NULL OR (exit_code IS NULL AND signal IS NULL)) "
                "GROUP BY step"
            ).fetchall()
            self.assertEqual(
                open_processes,
                [],
                "every step process the runner started has an end and an exit "
                "(a streaming pass included)",
            )
            untargeted = con.execute(
                "SELECT count(*), min(msg) FROM log WHERE target IS NULL OR target = ''"
            ).fetchone()
            self.assertEqual(
                untargeted[0], 0, f"a line has no target, e.g. {untargeted[1]!r}"
            )
            silent = con.execute(
                "SELECT p.step FROM processes p LEFT JOIN log l USING (process_id) "
                "WHERE p.process = 'step' GROUP BY p.process_id HAVING count(l.seq) = 0"
            ).fetchall()
            self.assertEqual(silent, [], "a step process wrote no line at all")
            debug_formatted = []

            def walk(msg: str, prefix: str, obj: dict) -> None:
                # `span` is the current span's fields, nested one level.
                for key, value in obj.items():
                    if key.startswith("log."):
                        debug_formatted.append(
                            (msg, prefix + key, "bridged log.* field")
                        )
                    elif isinstance(value, dict):
                        walk(msg, prefix + key + ".", value)
                    elif isinstance(value, str) and self._DEBUG_FORMATTED.search(value):
                        debug_formatted.append((msg, prefix + key, value[:60]))

            for msg, fields in con.execute(
                "SELECT msg, fields FROM log WHERE fields IS NOT NULL"
            ):
                walk(msg, "", json.loads(fields))
            self.assertEqual(
                debug_formatted[:10],
                [],
                f"{len(debug_formatted)} field(s) carry a Debug rendering or a "
                "bridged log.* duplicate",
            )
            # One per request or per pass: hundreds at `info` on a real sync,
            # though the fixture has too few to reach the ceiling below.
            per_call = con.execute(
                "SELECT step, msg, count(*) FROM log "
                "WHERE level IN ('info', 'warn', 'error') AND msg IN ("
                "'fetched one page of history', 'read a thread', "
                "'fetched a batch of files', \"walked one channel's history\", "
                "'sealed the index', 'read the render stores', "
                "'the render stores the graph names') GROUP BY 1, 2"
            ).fetchall()
            self.assertEqual(
                per_call, [], "a per-request or per-pass line is above debug"
            )
            seen = con.execute(
                "SELECT count(*) FROM log WHERE msg = 'read a thread'"
            ).fetchone()[0]
            self.assertGreater(
                seen, 0, "the fixture no longer reads a thread, so this checks nothing"
            )
            spam = con.execute(
                "SELECT invocation_id, step, attempt, target, msg, count(*) n FROM log "
                "WHERE level IN ('info', 'warn', 'error') "
                "GROUP BY invocation_id, step, attempt, target, msg HAVING n > ? "
                "ORDER BY n DESC",
                (self._SPAM_CEILING,),
            ).fetchall()
            self.assertEqual(
                spam,
                [],
                f"a message repeats more than {self._SPAM_CEILING} times in one "
                "step attempt at info or above",
            )
        finally:
            con.close()


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0]])
