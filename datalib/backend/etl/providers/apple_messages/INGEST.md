# apple_messages: the Messages app's own database

The `apple_messages` source mirrors `~/Library/Messages/chat.db` — the
SQLite file Apple's Messages app keeps on a Mac — table for table into
doltlite, through the same engine as `lightroom`, `apple_photos` and
`whatsapp` (`datalib/backend/etl/sqlite_mirror/`, explained in
[`lightroom/INGEST.md`](../lightroom/INGEST.md)). Then it renders every
chat through chat-common, one page per chat. This file covers only what
Messages adds.

## The database

`chat.db` is plain, unencrypted SQLite in WAL mode, held open by the app
whenever it is running, so the default is a `VACUUM INTO` snapshot per
run. The tables the render reads:

| table | what |
|---|---|
| `chat` | one row per conversation; `guid` is `iMessage;-;+1…` for a 1:1 and `iMessage;+;chat…` for a group, `display_name` is the group's name (empty for a 1:1) |
| `handle` | one row per phone number or address; `id` is the number or address itself — contact names are not in this database |
| `message` | one row per message, tapback or group event |
| `attachment` | one row per file, `filename` under `~/Library/Messages/Attachments/` |
| `chat_message_join`, `chat_handle_join`, `message_attachment_join` | the rowid joins between them |

Every reference is a rowid, and the rowids are stable: the tables are
`AUTOINCREMENT` and nothing renumbers them. Identity still comes from the
guids beside them (`chat.guid`, `message.guid`), both minted by Messages
and the same in every copy of one Apple ID's database, so they are the
keys the render mints ids from (`docs/dev/entity_ids.md`). Two of the
join tables are declared `UNIQUE` but not `PRIMARY KEY`; the mirror keys
a table with no declared key on its only UNIQUE index, so `dolt_diff`
can name their rows (a keyless table diffs by position:
[doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)).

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

## The body is not in `message.text`

Since macOS Ventura the `text` column is usually NULL and the body is in
`attributedBody`: Apple's `typedstream` archive of an NSAttributedString.
Measured on a macOS 26 database, 3 of 4 rows had no `text`. The archive
is a fixed prefix, the class name, then the string as a length-prefixed
UTF-8 run:

```
… NSString 01 94 84 01 2b <len> <utf-8 bytes> 86 …
```

The `94` is a back-reference to NSObject, the third class the archive
named. Some bodies are an NSMutableAttributedString holding an
NSMutableString instead; that names two more classes first, the
reference is `95`, and the rest is the same. So the decoder takes any
back-reference there (`0x92` and up), not one fixed byte.

`<len>` is one byte below 0x80, else `0x81` and two little-endian bytes,
else `0x82` and four. `typedstream.rs` reads exactly that and nothing
else; the attribute runs after it (message parts, mentions, the
attachment's transfer guid) are not needed. A message that is only an
attachment has the body `U+FFFC`, which render drops. A body that is not
such an archive renders as a message with no text, and a problem on that
message says so, with the size of the body and none of its bytes.

A tapback carries an `attributedBody` too ("Liked “…”"), and it can be
mutable as well. Render folds a tapback onto its target before reading
any body, so an undecodable one costs nothing and reports nothing. A
count of undecodable bodies over the whole table is therefore larger
than the problem count by the tapbacks among them.

### Diagnosing an undecodable body without reading it

The problem says only the body's size, so a person can share what is
wrong without sharing what was said. Group the bodies that fail by their
structure: the header, the five bytes after the `NSString` class name
(they end at `+`, before the length and the text) and the classes the
archive names. Run against the source's store, read-only:

```sql
SELECT count(*) AS n,
       associated_message_type BETWEEN 2000 AND 3999 AS tapback,
       hex(substr(attributedBody, 1, 16)) AS header,
       hex(substr(attributedBody,
                  instr(attributedBody, CAST('NSString' AS BLOB)) + 8, 5)) AS after_NSString,
       instr(attributedBody, CAST('NSMutableString' AS BLOB)) > 0 AS mutable
  FROM message
 WHERE (text IS NULL OR text = '') AND attributedBody IS NOT NULL
 GROUP BY 2, 3, 4, 5;
```

```sh
datalib-doltlite -readonly <root>/<source>/ingest/entities.doltlite_db < probe.sql
```

A header that is not `040B73747265616D7479706564…` ("streamtyped") is a
different format; an `after_NSString` other than `01 9x 84 01 2B` is a
layout the decoder does not know. That is how the mutable archive was
found: six warnings, every one `019584012B` with `NSMutableString` in
it, and a seventh such body on a tapback.

## A message in no chat

A page is a chat, so a `message` row that no `chat_message_join` row
puts in a chat has nowhere to go. Render leaves it out and reports it
as a problem on `message:<rowid>`: dropped, with no identity, saying
whether no join row names it or the join names a chat the `chat` table
lacks. Every pass looks for these among the keys of the whole `message`
table, reading no message, so a message that later gets a chat loses
its problem on the next pass.

A message that a damaged `chat.db` joins to two chats is the chat with
the larger rowid's, so that one item is never in two documents.

## How the render reads it

A page at a time (`docs/dev/data_architecture_parse_and_render.md`
§"Memory: a page at a time"). Up front it reads the rows that are one
per chat or per person, `chat`, `handle` and `chat_handle_join`, and no
row per message. A pass then picks the chats it renders: every chat, or
on a narrowed pass the ones the diff since its cursor names, a changed
message mapped to its chat through `chat_message_join`. It counts each
chosen chat's messages from `chat_message_join`'s key, which leads with
the chat, cuts the chats into pages by that count, and for each page
reads the page's join rows, then its messages and their attachments by
rowid. So a pass that re-renders one chat reads that chat's messages
and no other's.

## Timestamps

`message.date` is nanoseconds since 2001-01-01 (seconds in a database
older than about 2011; render tells the two apart by magnitude). `0` is
"no date" and becomes a null `created_at`, not the epoch.

## Tapbacks and group events

A tapback is a `message` row whose `associated_message_type` is
2000–2005 (love, like, dislike, laugh, emphasize, question; 2006 is a
custom emoji in `associated_message_emoji`) with
`associated_message_guid` naming the target as `p:<part>/<guid>`. A
3000-series row withdraws one; render applies them in date order, so a
withdrawn tapback is absent from the page rather than shown and struck.

An inline reply carries `thread_originator_guid`, the guid of the
message that started the thread it was sent in; render makes it a reply
edge to that message when the chat holds it. A database with no such
column renders without the edges. The fixture sets none; the round-trip
test sets one.
`item_type != 0` marks a group event (participant added or removed, a
rename, someone leaving), rendered as a system note.

## `skip_churn`

On by default. It drops the app's counters and settings
(`_SqliteDatabaseProperties`, `kvtable`), the Spotlight and CloudKit work
queues (`message_processing_task`, `persistent_tasks`,
`index_state_metrics`, `scheduled_messages_pending_cloudkit_delete`),
the cloud-sync tombstones (`sync_*`, `unsynced_*`), and every
`index_state` column. This list is the daemon tables by name, from one
database; it has not been measured across two snapshots the way
WhatsApp's `skip_churn` was, so a table that still moves between two
untouched runs is a finding, not a surprise. `recoverable_message_part`
(the "recently deleted" text) is kept: it is a message.

## Attachments are named, not copied

The rendered page lists each attachment by name, size and path and
draws chat-common's "not downloaded" placeholder; no bytes reach the
CAS. The tree under `~/Library/Messages/Attachments/` is often tens of
gigabytes of video, so nothing copies it yet. A registry like WhatsApp's
`wa_media_files` is the shape if it is wanted; whether the folder the
wizard picks also opens `Attachments/` to the app has not been measured.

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
