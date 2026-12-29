# apple_messages: the Messages app's own database

The `apple_messages` source mirrors `~/Library/Messages/chat.db` — the
SQLite file Apple's Messages app keeps on a Mac — table for table into
doltlite, through the same engine as `lightroom`, `apple_photos` and
`whatsapp` (`datalib/backend/etl/sqlite_mirror/`, explained in
[`lightroom/INGEST.md`](../lightroom/INGEST.md)). This file covers only
what Messages adds. Granting access, the options, what the copy leaves out
and the tables are on the source's page,
[`docs/user/sources/apple_messages.md`](../../../../../docs/user/sources/apple_messages.md)
(`datalib-step help apple_messages`). How the rows read as chats, the
body archived in `message.attributedBody` among them, is in
[`TRANSLATE.md`](../apple_messages_render/TRANSLATE.md).

## The database

`chat.db` is plain, unencrypted SQLite in WAL mode, held open by the app
whenever it is running.

Every reference is a rowid, and the rowids are stable: the tables are
`AUTOINCREMENT` and nothing renumbers them. The identity that holds
across copies of one Apple ID's database is the guid beside each
(`chat.guid`, `message.guid`). The mirror keys the two join tables
declared `UNIQUE` but not `PRIMARY KEY` on that index so that
`dolt_diff` can name their rows (a keyless table diffs by position:
[doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)).

The mirror adds the indexes by which a message finds its chats, the
message it answers and its tapbacks (`schema_raw::INDEXES`).

## Nothing is deleted

This source mirrors append-only (`MirrorOptions::append_only`,
explained in
[`lightroom/INGEST.md`](../lightroom/INGEST.md#a-source-that-evicts-append_only)).

## `skip_churn`

`CHURN_TABLE_PATTERNS` and `CHURN_COLUMN_PATTERNS`
(`apple_messages_config`) are the daemon tables by name, from one
database; they have not been measured across two snapshots the way
WhatsApp's `skip_churn` was, so a table that still moves between two
untouched runs is not a surprise.

## Attachments are named, not copied

No attachment bytes reach the CAS. A registry like WhatsApp's
`wa_media_files` is the shape if copying them is wanted; whether the
folder the wizard picks also opens `Attachments/` to the app has not
been measured.

## macOS permissions

Choosing a path in the picker grants access to what was picked
(`docs/dev/wizard_file_pickers.md`), which is why the wizard has
`messages.path` name the folder and the database is found inside it.
Choosing `chat.db` alone grants that one file: the snapshot's `VACUUM
INTO` then fails, since SQLite has to open `chat.db-wal` and
`chat.db-shm` to read a WAL database, and so does the file copy it
falls back to, on the `-wal`.
