# Apple Messages (`apple_messages`)

## Apple Messages (Local)

`type = "apple_messages"` — reads the Messages app's own `chat.db` on a
Mac, or a copy of it (`messages.path`). Mirrors iMessage and SMS chats
with tapbacks; attachments are listed by name, their bytes are not
copied.

Point it at the folder, `~/Library/Messages`, or at a `chat.db` file
directly. An iPhone backup's `3d0d7e5fb2ce288813306e4d4636395e047a3d28`
is the same database and works too. macOS protects `~/Library/Messages`:
in the app, choose the folder with the picker — that is what grants
Datalib access (Cmd-Shift-G in the dialog reaches it). Choosing
`chat.db` alone is not enough, because the database's `chat.db-wal`
sits beside it and has to be read too. From a terminal, the terminal needs
Full Disk Access (System Settings → Privacy & Security); an ingest that
reports "Operation not permitted" is missing that, not the file.

The whole database is mirrored table for table with its history, and
rows are only ever added, so a message deleted on the Mac stays in the
copy.
Every chat renders as one page, however long it runs.

### Limitations

- **A message deleted on the Mac, or let go by "Keep messages", stays in
  the copy and keeps showing on its chat's page.** Cause: Datalib's own
  implementation, on purpose. The store is upserted (each table's rows
  are written by their key and none is ever removed), because Messages
  deletes old messages when "Keep messages" is set to 30 days or a year
  and keeping them is the reason to mirror the database. A deletion is
  never noticed and `when_deleted_upstream` is not offered. Nothing
  changes it.
- **Nothing older than what `chat.db` holds on this Mac is in the copy.**
  Cause: the file format. The source reads the Messages database on
  disk and nothing else, so a message the Mac never had, or deleted
  before the first sync, is not there. There is no `since` option: every
  row `chat.db` holds is mirrored. Nothing changes it.
- **Attachments are listed, not copied.** Each one shows its name, type,
  size and the path it had under `~/Library/Messages/Attachments/`, with
  a "not downloaded" placeholder; no bytes are kept. Cause: Datalib's
  implementation (that folder is often tens of gigabytes, and nothing
  copies it yet). Nothing changes it.
- **People appear as phone numbers and email addresses, not names.**
  Cause: the file format. `chat.db` holds only each handle's number or
  address; contact names live in the Contacts app. A chat with no name
  of its own is titled by its members' numbers. Linking a handle to a
  person in the contacts app is the only way to get a name.
- **An inline reply is linked to the first message of its thread, not
  to the message it answered.** Cause: the file format. `chat.db`
  records only the guid of the thread's first message
  (`thread_originator_guid`) on a reply. A database old enough to have
  no such column shows no reply links at all. Nothing changes it.
- **A message that no chat holds is left out of every page.** Cause:
  Datalib's implementation (a page is a chat). It is reported as a
  problem on `message:<rowid>`, saying whether no join row names it or
  the join names a chat the `chat` table lacks. It reappears if a later
  sync finds it in a chat.
- **Some message bodies come out empty.** Since macOS Ventura most
  bodies are in `attributedBody`, an archived NSAttributedString, rather
  than `text`. Cause: Datalib's implementation, which decodes the two
  layouts it knows. A body it cannot decode renders as a message with no
  text and is reported as a problem on that message, with the body's
  size and none of its bytes. Formatting, mentions and other attribute
  runs inside the archive are never read.
- **A tapback whose target message is not in the same chat's copy is
  dropped without a word.** Cause: Datalib's implementation. A
  withdrawn tapback is removed from the page rather than shown struck
  out. Nothing changes it.
- **A message you sent does not record who it was sent to.** Messages
  from others are marked as sent to you (`to:me`); your own carry no
  recipients. Cause: Datalib's implementation. Nothing changes it.
- **The copy is only as fresh as the last sync, and the app's own
  bookkeeping is left out by default.** `skip_churn` (on by default)
  leaves out the app's counters and settings, the Spotlight and CloudKit
  work queues, the cloud-sync tombstone tables (`sync_*`, `unsynced_*`)
  and every `index_state` column. Cause: Datalib's implementation; with
  it off, every sync makes a new commit even when nobody messaged.
  `recoverable_message_part` (the "recently deleted" text) is kept.
- **If the snapshot of the live database fails, the copy may be torn,
  and only the log says so.** Datalib reads `chat.db` through a
  `VACUUM INTO` copy; when that fails it falls back to copying the file
  and its `-wal`/`-shm` files, which can be caught mid-write while
  Messages runs. Cause: Datalib's implementation. The warning goes to
  the log, not to `problems`. Quitting Messages before a sync avoids it.

### Reading the copy

Each chat is one rendered document, however long it runs. Its nodes
are one `Messages Chat` for the chat, one `Messages Message` per
message (a group event, such as someone added or the group renamed, is a
message too, drawn as a note), and one `Messages Tapback` per
tapback. Nothing is rendered as time series or occurrences.

The raw store, `<data_root>/<source id>/ingest/entities.doltlite_db`, is
`chat.db` itself, table for table: `message`, `chat`, `handle`,
`attachment` and the join tables `chat_message_join`, `chat_handle_join`
and `message_attachment_join`, under Apple's own names.

- **Me**: `message.is_from_me = 1`. A message from someone else names
  them by `message.handle_id` → `handle.ROWID`, whose `id` is the phone
  number or address.
- **A chat's messages** are the `message` rows that `chat_message_join`
  puts in it (`chat_id` → `chat.ROWID`, `message_id` → `message.ROWID`).
  The upstream identity is the guid: `chat.guid` for a chat,
  `message.guid` for a message.
- **The text** is usually NULL in `message.text`; the body is the
  archived `attributedBody` blob, which SQL cannot decode. Read bodies
  from the rendered document, not the raw store.
- **Dates** in `message.date` are nanoseconds since 2001-01-01 UTC
  (seconds in a database from before about 2011); `0` means no date.

## The raw store

The store holds a copy of the Messages app's `chat.db`, the SQLite file
on a Mac at `~/Library/Messages/chat.db`, **table for table, with no
tables of its own**. Every table `chat.db` has is mirrored under its own
name and with its own columns, as Apple's schema has them on the Mac it
was read from, so the tables differ between macOS versions;
`.tables` and `.schema <table>` in `datalib-doltlite` list them. There
is no `payload` column: each row is the row `chat.db` had. Besides the
mirrored tables the store has only the shared `problems`, `sync_runs`
and `sync_scope_state`.

What is not copied: indexes, triggers and views; a virtual table's
backing tables; generated columns; column defaults and CHECK or foreign
key rules. With `skip_churn` on (the default) the app's counters and
settings (`_SqliteDatabaseProperties`, `kvtable`), the work queues
(`index_state_metrics`, `message_processing_task`, `persistent_tasks`,
`scheduled_messages_pending_cloudkit_delete`), the tables named
`sync_*` and `unsynced_*`, and every `index_state` column are left out.
`include_tables`, `exclude_tables` and `exclude_columns` narrow it
further.

**Keys.** Each table is keyed as `chat.db` declares it: by `ROWID` for
`message`, `chat`, `handle` and `attachment`. A table with no declared
key and exactly one UNIQUE index with no NULLs in it is keyed on that
index; `chat_message_join` and `chat_handle_join` are keyed this way, on
their pair of ids. A table with neither is kept keyless.

**Nothing is ever removed.** Each sync writes every row `chat.db` has
over the row with the same key, so an edited row is replaced and a row
`chat.db` no longer has stays. A table `chat.db` dropped stays, and a
column it dropped stays, NULL in new rows; a column it gained is added.
A keyless table gains every row it does not already hold whole, so an
edited row there is kept twice. Each sync that changed anything is one
commit; `dolt_log()` lists them and `dolt_history_<table>` holds every
earlier version of a row.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a chat's guid (`iMessage;-;+1…` for a one-to-one chat, `iMessage;+;chat…` for a group) | `chat.guid` |
| a message's guid | `message.guid` |
| a phone number or Apple ID address | `handle.id` |
| a tapback's target | `message.associated_message_guid`, as `p:<part>/<guid>` or `bp:<guid>` |
| the thread an inline reply was sent in | `message.thread_originator_guid`, the guid of the thread's first message |
| an attachment's file | `attachment.filename`, a path under `~/Library/Messages/Attachments/` |

**Me** is `message.is_from_me = 1`; anyone else is `message.handle_id`
joined to `handle.ROWID`. A tapback is a `message` row whose
`associated_message_type` is between 2000 and 2006 (3000–3006 withdraws
one); `item_type` other than 0 is a group event.

A chat's messages, oldest first, with who sent each:

```sql
SELECT m.guid,
       datetime(m.date / 1000000000 + 978307200, 'unixepoch') AS sent_utc,
       CASE WHEN m.is_from_me = 1 THEN 'me' ELSE h.id END AS sender,
       m.text
  FROM chat c
  JOIN chat_message_join j ON j.chat_id = c.ROWID
  JOIN message m ON m.ROWID = j.message_id
  LEFT JOIN handle h ON h.ROWID = m.handle_id
 WHERE c.guid = :chat_guid
   AND m.associated_message_type = 0
 ORDER BY m.date, m.ROWID;
```

`text` is NULL for most messages written since macOS Ventura; the body
is in `attributedBody`, an encoded blob SQL cannot read. The
`sent_utc` arithmetic assumes nanoseconds; a database from before about
2011 stores seconds.

Who is in each chat:

```sql
SELECT c.guid, c.display_name, h.id
  FROM chat c
  JOIN chat_handle_join ch ON ch.chat_id = c.ROWID
  JOIN handle h ON h.ROWID = ch.handle_id
 ORDER BY c.ROWID;
```

### Is the copy complete?

This source keeps no record of what is owed: each sync reads the whole
of `chat.db`. The copy is as complete as the last sync that ended
without a problem.

1. **Problems the download recorded.** A `phase:source` row means the
   last sync read nothing: `chat.db` held no table (a 0-byte copy, the
   wrong file), the filters matched none, or a table in it is named like
   one the store keeps for itself. The copy is then as the sync before
   left it.

   ```sql
   SELECT scope_key, severity, sample, changed_at_utc
     FROM problems
    ORDER BY changed_at_utc DESC;
   ```

   A sync that failed outright (no access to `~/Library/Messages`, a
   file that is not SQLite) records nothing here and commits nothing; it
   shows as a failed step on the Manage row.

2. **When the copy last changed, and when the last sync ran.**
   The newest commit of the branch `datalib_content` is the last sync that
   changed anything. Every sync, one that found nothing included,
   commits its `sync_runs` row to `main`, so the newest row there is the
   last sync that finished:

   ```sql
   SELECT commit_hash, date, message FROM dolt_log('datalib_content') LIMIT 1;
   SELECT started_at_utc, status FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

   A sync that failed outright commits no row; the step's row in
   `<data_root>/system/supervisor.sqlite` says how it ended
   (`SELECT last_status, last_success_at_utc, last_error FROM steps WHERE step = '<source id>/ingest'`).

3. **What render left out** is in the render step's own store, not this
   one: a `message:<rowid>` problem for each message in no chat, and a
   problem on each message whose body would not decode. Both count on
   the source's Manage row.
