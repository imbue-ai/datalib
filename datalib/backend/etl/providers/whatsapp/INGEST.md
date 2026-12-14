# whatsapp — a mirrored msgstore, plus the media beside it

WhatsApp for Android backs its message store up as
`Databases/msgstore.db.crypt15`: an ordinary SQLite database, encrypted
with a 32-byte key the user can read off the app. This provider decrypts
it to a tempfile and mirrors that file into a doltlite store with the
engine `lightroom`, `apple_photos`, `apple_messages` and `beeper` use,
[`datalib_etl_sqlite_mirror`](/datalib/backend/etl/sqlite_mirror/) —
every table, dropped and refilled each run, doltlite keeping only what
changed. **Read [`lightroom/INGEST.md`](../lightroom/INGEST.md) first**;
this document covers only what is WhatsApp-shaped, and the one thing the
engine does not do here: the attachments.

It **renders documents**: the render crate
(`datalib_etl_whatsapp_render`) reads the mirrored tables straight off
the pinned commit and turns them into the chat-common markdown, so the
messages reach `datalib_nodes`.

## What a backup looks like

Measured on a test phone's backup from 2026 (`whatsapp_msgstore_probe`,
below, prints this for any backup):

| | |
| --- | --- |
| tables | 277 plain + 1 virtual (`ai_thread_info_fts`, with 5 shadow tables the engine skips) |
| keys | 83 tables on `_id INTEGER PRIMARY KEY`, 87 `AUTOINCREMENT`, 5 composite |
| indexes | **none** — WhatsApp drops every secondary index before backing up; the 27 that remain are the auto-indexes of PRIMARY KEY / UNIQUE constraints. The mirror adds the two the render reads by (below) |
| the graph | `chat.jid_row_id → jid._id`; `message.chat_row_id → chat._id`; `message_text` / `message_media` keyed on `message_row_id`; `message_add_on_reaction` keyed on `message_add_on_row_id` |
| the body | `message.text_data` only for plain text; captions, link previews and add-ons live in the child tables |
| attachments | `message_media.file_path` is `Media/WhatsApp Images/IMG-….jpg` — a path under the backup root, into the plaintext `Media/` tree beside `Databases/` |

## Keys: `_id` is a rowid, and it is stable

Every reference in msgstore is a rowid, and the natural identity of a
message is composite *and cross-table*: `(jid.raw_string, key_id,
from_me)` reached through `chat`. The engine's stable-key rewrite is
single-column and intra-table, so it cannot express that, and the
backup carries no UNIQUE index to hang it on anyway. So the mirror keys
every table on what msgstore declares — the rowid.

That is fine because **the rowids do not move between backups of one
phone.** Measured on two real backups a week apart, joining `jid`, `chat` and `message` across them on their natural
keys: `_id` differed for 0 of 13, 0 of 4 and 0 of 10 rows. The tables
are `AUTOINCREMENT`, and a restore copies the database file rather than
re-importing it. The events that would renumber — a schema migration
that rebuilds a table, a phone-to-phone transfer — read as one commit
that rewrites every renumbered row, which is the honest record of what
happened.

The one table that *does* renumber is `props`, which WhatsApp rewrites
wholesale, and it is excluded by default (below).

Identity lives where it is used: render resolves the rowid graph to
natural keys and mints the uuids from those
(`whatsapp_render/src/render/ids.rs`; a message is
`(chat jid, key_id, from_me)`), so a uuid never contains a rowid even
though the store is keyed on them.

## Read state: one mark per chat

msgstore has no per-message "read" flag. Each `chat` row carries a read
mark instead, `last_read_message_row_id`: an incoming message whose
`_id` is past it is unread. Checked on the real backup above: that rule
counts exactly each chat's
`unseen_message_count`. A chat nothing was read in points the mark at
the seed row, `_id` 1, so everything in it counts; a chat with only the
account's own messages leaves it NULL. `last_read_message_sort_id` is
the same mark in `sort_id` terms, and `sort_id` equals `_id` on every
row we have seen. Render reads the row-id form (`whatsapp_render`'s
`parse.rs`).

The fixture (`whatsapp_make_fixture`) builds `chat` with the real
table's columns in the real order, and fills the message pointers the
way the phone does: newest message for last/display, the spec's
`last_read_message_id` (else the newest) for the read mark and the read
receipt, the unseen counters from the mark.

## Names: `wa.db`, beside msgstore

msgstore knows almost nothing about who people are: `lid_display_name`
names some linked ids, and on the real test phone it was empty, so every
chat rendered as a phone number or a raw `…@lid`. The names the phone
shows live in `wa.db`, which WhatsApp backs up as
`Backups/wa.db.crypt15`, encrypted with the same key. Its `wa_contacts`
holds `display_name` (the phone's address book), `given_name` /
`family_name`, and `wa_name` (the name the person set themselves), one
row per address-book entry, keyed by jid.

The mirror engine mirrors one source per store, so `wa.db` is not
mirrored: the ingest decrypts it and copies `wa_contacts` into
`wa_db_contacts`, one row per jid holding all that jid's rows as JSON
(`schema_raw.rs` says why). A backup without `Backups/wa.db.crypt15`
leaves the stored contacts as they were, as a missing `Media/` does.

Render names a jid by the first of: its address-book name, its
`lid_display_name`, the name the person set, its phone number, the raw
jid — each looked up under the jid and, for a linked id, under the phone
number `jid_map` gives it. The same rows are each person's card under
the source's `People` (`JidNames::directory`): every name the entries
give, the name they set, company and title, keyed by the number.

Profile photos are not in any backup: `wa_contacts` has only their
timestamps (`photo_ts`, `thumb_ts`), and the images stay in the app's
private storage. `Media/WhatsApp Profile Photos` holds only photos
someone saved by hand.

## `skip_churn`: what moves when nothing happened

Between the two backups above, with no message sent, three tables
changed:

| table | what it is |
| --- | --- |
| `props` | the app's own key/value settings; rewritten and renumbered on every backup |
| `backup_changes` | WhatsApp's "what changed since the last backup" log — the `ACHANGE` of msgstore, and superseded by the mirror's own `dolt_log` |
| `frequent` | per-contact usage counters |

`skip_churn = true` — the default — excludes them
(`CHURN_TABLE_PATTERNS` in `whatsapp_config`). Everything else that
moved in a week of use was a message, a chat, a contact mapping or a
device row: real data. With the three excluded, mirroring the same
backup twice produces no commit, which is what makes an unchanged phone
an unchanged store.

`exclude_tables`, `exclude_columns` and `include_tables` take globs
exactly as `apple_photos` does.

## Media: the part the engine does not do

The database names attachments; the bytes are in `Media/`, in the
clear. After the mirror run, the ingest walks `Media/` (through the host
fingerprint cache, so an unchanged tree is a stat per file), puts any
new bytes into the sidecar blob CAS keyed by blake3, and drops-and-
refills `wa_media_files` (`schema_raw.rs`). It and `wa_db_contacts` are
the two tables this provider authors; they sit in the same store as the
mirrored tables and survive the engine's per-run drop because they are
named in `MirrorOptions::sidecar_tables`.

`wa_media_files.name` is anchored at the backup root, with the
`Media/` prefix, because that is exactly how `message_media.file_path`
spells it and the join is the only thing linking a message to its bytes.
The table is an edge of the blob store's, one row per path (rung 1 of
`schema_raw::LADDER` gave it the shape, keeping every row), so a
document links each attachment by its key, the path, whether or not the
file is held. A backup pulled without `Media/` mirrors fine and every
attachment is drawn as not downloaded; copying `Media/` in later and
re-running fills them in, under the links the documents already have.

## When part of a backup will not read

msgstore is the backup: if it will not decrypt or mirror, the step
fails. The things beside it cost only themselves, as `problems` rows,
and every run tries them again:

| what failed | its row | what is kept |
| --- | --- | --- |
| msgstore decrypts to a database with no table in it | `phase:source` | every mirrored table, which a refill from nothing would have emptied (the engine's refusal: [lightroom/INGEST.md](../lightroom/INGEST.md#a-source-with-nothing-in-it-is-refused)) |
| `wa.db` will not decrypt or read | `phase:wa.db contacts` | the stored `wa_db_contacts` |
| part of `Media/` will not list | `listing:media` | the whole registry: it is not dropped and refilled that run, since a file the walk could not see is not gone |
| a media file will not open to be hashed | `media:<path under Media/>` | its registry row; the refill goes on for every other file |
| a media file's bytes will not read | `wa_media_files:<relative_path>` | its registry row, so the message names the file and says it is not fetched |

A backup folder can be made by anyone (`etl/files/README.md` § "An
export can be made by anyone"), so no symbolic link below the folder a
person chose is followed. A link under `Media/` is a walk error, so a
`listing:media` row naming it, and the registry is kept whole that run.
`Media`, `Backups/wa.db.crypt15` and `Databases/msgstore.db.crypt15`
are fixed names, checked part by part (`export_files::refuse_links_below`)
before anything is read: a link at `Media` is that `listing:media` row
with `Media/` not walked, one at `wa.db` is `phase:wa.db contacts`, and
one at msgstore fails the step.

A run reads again every file whose bytes the CAS lacks, so the
`<table>:<id>` rows are replaced whole each run that walks `Media/`; a run
without `Media/` leaves them as they were.

## What render does with it

`whatsapp_render/src/render/parse.rs` reads up front only what every
chat looks up: `chat`, `jid`, and for names `lid_display_name`,
`jid_map` and `wa_db_contacts`. It finds from their keys alone, reading
no message's text, the rows no page will show (a chat with no jid, a
message in no such chat or a second with one's natural key, a reaction
to a message no page shows), so their `problems` are whole every pass.
Then it reads a page of chats at a time: their `message` rows, and
for those messages `message_media` ⋈ `wa_media_files`,
`message_call_log` ⋈ `call_log`, `message_location` and
`message_add_on` ⋈ `message_add_on_reaction`. A page is cut by how many
messages its chats hold, counted without reading one.

msgstore's own indexes are not in a backup, and the mirror copies only
keys, so the ingest names two for the mirror to make each time it fills
the table (`schema_raw::MSGSTORE_INDEXES`): `message_by_chat_row_id`,
which a page's messages and their count are read by, and
`message_add_on_by_parent`, which their reactions are. Rung 3 of
`schema_raw::LADDER` made them on a store mirrored before. A message's
body is `message.text_data`: `message_text` and
`message_media.media_caption` are not rendered.

What a message draws as depends on its `message_type` and on which of
those tables has a row for it:

| the message | draws as |
| --- | --- |
| has a `message_media` row | an attachment, whatever its type |
| has a `message_call_log` row (type 90) | a system line: "Missed voice call from Riker", "Video call to Riker, 4:12" |
| has a `message_location` row (type 5, or 16 for a live location) | a message: "Location: [Ten Forward, Deck 10](geo:37.8,-122.47)", the place's name and address where it has them and its coordinates otherwise, and a live location where its sharing ended; the message's row is placed there |
| type 15, deleted | a system line: "Riker deleted a message" |
| type 99, an album (the media messages after it are its photos) | a system line: "Riker sent an album" |
| type 7, a system notice | a system line, its text if it has one |
| a media type (1–4, 9, 13, 20) with no media row and no text | a message: "Photo, not in this backup" |
| any type with text | a message (a system line from type 50 up) |
| any other type with no text | a system line naming the type, and an `uncovered_type` problem on the document |

A system notice whose chat the backup no longer has is dropped, with an
info-level `deliberate_loss` problem. The TNG backup
(`tests/fixtures/whatsapp_tng/tng.json`) has a message for each row of
the table and one for that dropped notice: TNG0006 and on for media,
TNG0020–TNG0033 for the rest.

The type codes and where each comes from are beside `body_of` in
`parse.rs`; WhatsApp publishes none of them.
The incremental scan (`render.rs`) asks
`dolt_diff_<table>` for each table's changed rows, walks them up to a
`chat._id` — at HEAD for a row that still exists, at the previous
commit for one that was removed, since a rowid is the same row at
either — and then to a JID the same way. A chat that only the previous
commit can name is one the phone deleted, and its documents are
dropped.

## Running it

As a DAG step — the `whatsapp` stanza in
[`docs/user/config_examples/all_sources.toml`](/docs/user/config_examples/all_sources.toml):

```toml
[[groups]]
id = "whatsapp"
type = "whatsapp"

[[steps]]
id = "whatsapp/ingest"
command = "datalib-step run ingest whatsapp"
network = "any"
[steps.params.backup]
path = "~/backups/WhatsApp"      # holds Databases/msgstore.db.crypt15 and Media/
key_env_var = "WHATSAPP_BACKUP_DECRYPTION_KEY"  # the variable holding the key

[[steps]]
id = "whatsapp/render_markdown"
command = "datalib-step run render_markdown whatsapp"
network = "any"
inputs = ["whatsapp/ingest"]
reads = "pinned"
```

The key comes from the environment variable `key_env_var` names, which
the wizard sets to `WHATSAPP_BACKUP_DECRYPTION_KEY`; the runner hands a
step only the variables its params name. How to get it is in
[`getting_your_data.md`](/docs/user/getting_your_data.md#whatsapp-backups).

## Measuring a backup

```sh
bazelisk build //datalib/backend/etl/providers/whatsapp:whatsapp_msgstore_probe
p=bazel-bin/datalib/backend/etl/providers/whatsapp/whatsapp_msgstore_probe

# Inventory: table count, key shapes, largest tables.
$p ~/backups/WhatsApp/Databases/msgstore.db.crypt15

# Rowid stability between two backups, joined on natural keys.
$p Databases/msgstore-2026-06-01.1.db.crypt15 Databases/msgstore-2026-06-07.1.db.crypt15

# Just the plaintext, for the engine's own CLI or sqlite3.
$p --decrypt Databases/msgstore.db.crypt15 /tmp/msgstore.db
```

Nothing it prints is message content: table names, row counts, key
columns, and match counts.
