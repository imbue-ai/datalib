# apple_messages: the Messages app's own database

The `apple_messages` source mirrors `~/Library/Messages/chat.db` — the
SQLite file Apple's Messages app keeps on a Mac — table for table into
doltlite, through the same engine as `lightroom`, `apple_photos` and
`whatsapp` (`datalib/backend/etl/sqlite_mirror/`, explained in
[`lightroom/INGEST.md`](../lightroom/INGEST.md)). This file covers only
what Messages adds; how the rows read as chats, the body archived in
`message.attributedBody` among them, is in
[`TRANSLATE.md`](../apple_messages_render/TRANSLATE.md).

## The database

`chat.db` is plain, unencrypted SQLite in WAL mode, held open by the app
whenever it is running, so the default is a `VACUUM INTO` snapshot per
run. The tables that hold the messages:

| table | what |
|---|---|
| `chat` | one row per conversation; `guid` is `iMessage;-;+1…` for a 1:1 and `iMessage;+;chat…` for a group, `display_name` is the group's name (empty for a 1:1) |
| `handle` | one row per phone number or address; `id` is the number or address itself — contact names are not in this database |
| `message` | one row per message, tapback or group event |
| `attachment` | one row per file, `filename` under `~/Library/Messages/Attachments/` |
| `chat_message_join`, `chat_handle_join`, `message_attachment_join` | the rowid joins between them |

Every reference is a rowid, and the rowids are stable: the tables are
`AUTOINCREMENT` and nothing renumbers them. The identity that holds
across copies of one Apple ID's database is the guid beside each
(`chat.guid`, `message.guid`). Two of the join tables are declared
`UNIQUE` but not `PRIMARY KEY`; the mirror keys a table with no declared
key on its only UNIQUE index, so `dolt_diff` can name their rows (a
keyless table diffs by position: [doltlite.md §
Diffs](/docs/dev/doltlite.md#diffs)).

An iPhone backup's `3d0d7e5fb2ce288813306e4d4636395e047a3d28` is this
same database and can be pointed at directly.

## Nothing is deleted

With "Keep messages" set to 30 days or a year, Messages deletes older
messages from `chat.db`, and keeping them is the reason to mirror the
database. So this source mirrors append-only
(`MirrorOptions::append_only`, explained in
[`lightroom/INGEST.md`](../lightroom/INGEST.md#a-source-that-evicts-append_only)):
each table is upserted by its key, a row `chat.db` no longer has stays,
and no table is dropped. The cost is that a message deleted on purpose
stays too. A `chat.db` with no table in it (a 0-byte copy) changes
nothing and is a `phase:source` problem.

## `skip_churn`

On by default. It drops the app's counters and settings
(`_SqliteDatabaseProperties`, `kvtable`), the Spotlight and CloudKit work
queues (`message_processing_task`, `persistent_tasks`,
`index_state_metrics`, `scheduled_messages_pending_cloudkit_delete`),
the cloud-sync tombstones (`sync_*`, `unsynced_*`), and every
`index_state` column. This list is the daemon tables by name, from one
database; it has not been measured across two snapshots the way
WhatsApp's `skip_churn` was, so a table that still moves between two
untouched runs is not a surprise. `recoverable_message_part`
(the "recently deleted" text) is kept: it is a message.

## Attachments are named, not copied

The `attachment` row names a file, its size and its path; no bytes reach
the CAS. The tree under `~/Library/Messages/Attachments/` is often tens
of gigabytes of video. A registry like WhatsApp's `wa_media_files` is
the shape if copying it is wanted; whether the folder the wizard picks
also opens `Attachments/` to the app has not been measured.

## macOS permissions

`~/Library/Messages` is a location macOS protects: a process without
access gets `Operation not permitted` on a plain `ls`, and `sudo` does
not help. In the app, choosing the folder in the picker is what grants
access (`docs/dev/wizard_file_pickers.md`; Cmd-Shift-G in the dialog
reaches it), which is why `messages.path` names the folder and the
database is found inside it. Choosing `chat.db` alone grants that one
file: the snapshot's `VACUUM INTO` then fails, since SQLite has to open
`chat.db-wal` and `chat.db-shm` to read a WAL database, and so does the
file copy it falls back to, on the `-wal`. Full Disk Access (System Settings → Privacy &
Security) is the durable fallback, and what a terminal needs to run
`datalib-pipeline` against the config directly — Finder already has it, so
dragging a copy out works when the terminal cannot.
