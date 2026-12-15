# Signal (`signal`)

## Signal backups

`type = "signal"` — a folder of Android backups (`backup.path`). Mirrors
messages and media. Every backup in the folder is kept as a version of
the store, dated when it was taken, so two days' backups can be compared
for messages that went missing or changed.

Signal stores encrypted backups on the phone. Enable backups in the app
(Settings → Chats → Backups), then pull the backup directory off the
device over `adb`:

```sh
adb pull /sdcard/Signal/SignalBackups ~/backups/SignalBackups
```

You'll also need the 64-character recovery key shown when you enabled
backups.
The provider reads it from the environment variable `aep_env_var` names;
the app writes `SIGNAL_BACKUP_PASSPHRASE` there. Name the variable even
when it is that one: the runner hands a step only the variables its
params name.

### Limitations

- **Only Signal Android's newer local backups are read: a folder of
  `signal-backup-YYYY-MM-DD-HH-MM-SS/` snapshots, unlocked with the
  64-character recovery key.** The classic single `.backup` file with a
  30-digit passphrase is not read, and neither is Signal Desktop or
  Signal on iPhone. Cause: Datalib's implementation reads only that one
  backup format. Nothing in the config changes it.
- **The copy holds the whole account as of the newest backup in the
  folder, and nothing newer.** Datalib never talks to Signal; it reads
  the files you copied off the phone. A message sent after the newest
  backup you copied is not in the copy until you copy a newer backup
  into the folder and sync. Cause: the export format (a local backup on
  the phone). Nothing in the config changes it.
- **There is no `since`: every message the backup holds is read.**
  Cause: Datalib's implementation; the `backup` table takes only `path`
  and `aep_env_var`, and refuses any other key. Nothing can narrow it.
- **The first sync decrypts every backup in the folder, one after
  another.** Each snapshot is read whole and kept as its own version of
  the store, dated when Signal took it. A folder of 30 daily backups
  costs 30 full decrypts on the first sync. Later syncs read only the
  backups the store does not yet hold. Cause: Datalib's implementation
  (it keeps every backup as a version so two can be compared). To make
  the first sync shorter, leave only the backups you want in the folder.
- **An edit is seen at the next backup, as a changed message.** The
  stored message is the one the backup holds, so an edit on the phone
  shows up when a newer backup is read. The rendered page shows only
  the current text. The earlier versions Signal keeps with an edited
  message are stored in the message's `payload` but never shown. Cause:
  Datalib's implementation (the render does not read them). Nothing in
  the config changes it.
- **A deletion is followed at the next backup, and the copy then drops
  the message.** A message no longer in the newest backup is deleted
  from the current copy (it stays in the store's history, one version
  per backup). `when_deleted_upstream` is not offered. A message
  "deleted for everyone" stays, but as a deleted message with no text,
  and it is not shown. Cause: the export format (each backup is the
  whole account) and Datalib's implementation. Nothing in the config
  changes it.
- **When the newest backup the store has read is removed from the
  folder, the copy stays on it.** Datalib will not move back to an older
  backup, because that would look like losing every message only the
  newer backup had. The Manage row shows an error until a newer backup
  arrives. Cause: Datalib's implementation. Copy a newer backup in.
- **Only messages with text or an attachment are shown.** Reactions,
  stickers, calls, group and chat changes ("X joined", timer changes),
  shared contacts, payments, polls, view-once messages, story replies
  and gift badges are stored and counted, but no page shows them and
  search does not find them. One warning on the Manage row lists how
  many of each the last backup held. Cause: Datalib's implementation.
  Nothing in the config changes it.
- **A quoted reply links to the message it quotes, but the quoted text
  is not shown.** When two messages in a chat were sent in the same
  millisecond, the reply is not linked at all. Cause: Datalib's
  implementation (a quote names its target only by send time).
- **Only the attachments of an ordinary message are saved.** The rest
  of a long message (Signal keeps text past its first part in a separate
  file), sticker images, link preview images and quote thumbnails stay
  in the backup and are never decrypted, so a long message shows only
  its first part. Sticker packs, call links, notification profiles and
  chat folders are not stored at all. Cause: Datalib's implementation.
  Nothing in the config changes it.
- **An attachment the phone never downloaded has no bytes.** Signal
  leaves its key out of the backup, and the Manage row shows a warning
  for it. If an earlier backup in the folder had the bytes (for example
  from an old phone, before a switch), the copy keeps them. Cause: the
  export format.
- **Attachments must be in the `files` folder beside the snapshots.**
  There is no option for a `files` tree kept somewhere else. Cause:
  Datalib's implementation (the download has a setting for it that the
  config does not offer).
- **A backup that will not open is skipped, not fatal.** One that is
  half copied (a file missing) or corrupt shows as an error on the
  Manage row and is tried again on the next sync; the others are read.
  If no backup the run tried opens, most likely because the recovery
  key belongs to another account, the whole sync fails. Cause: Datalib's
  implementation.
- **Symbolic links in the backup folder are not followed.** A snapshot
  folder that is a link, or that holds a link in place of one of its
  files, is an error on the Manage row and is not read. An attachment
  whose file under `files` is a link is not saved, and the Manage row
  says so. The folder you configure may itself be a link. Cause:
  Datalib's implementation, for safety: anyone can make a backup folder,
  and a link in one could point at any file on this computer.
- **A backup with a part that would not decode deletes nothing.** The
  messages in that part are missing from the copy, and messages the
  backup seems to have dropped are kept, until a newer backup reads
  cleanly. The Manage row shows an error (`phase:frames`). Cause:
  Datalib's implementation, chosen so a bad read never deletes.
- **A stored message that the render cannot decode disappears from the
  page without a warning.** Cause: Datalib's implementation, an
  accidental limitation (the render treats an unreadable stored message
  as one with no text and drops it).
- **A stop is honoured only between backups.** A backup that has begun
  is read to its end. Cause: Datalib's implementation.
- **Times are to the millisecond with no time zone.** A backup records
  when a message was sent as an instant, so a rendered time ends in `Z`
  (time zone unknown). Cause: the export format.

### Reading the copy

- **One rendered document per chat**: a one-to-one chat, a group, or
  Note to Self, with every message in it. Nodes have kind
  `Signal Chat` (the document) and `Signal Message` (one per message
  shown). No time series.
- **Everyone the backup holds a number or an account id for has a
  `Contact` card**, with the name the backup shows and both, under the
  source's one `People` place (kind `People`), which has no record in
  Signal. A group has no card, and neither have you: the backup does not
  say your number.
- The raw store is `<data_root>/<source id>/ingest/entities.doltlite_db`;
  attachment bytes are in `blobs.sqlite` beside it. Messages are in
  `chat_items`, chats in `chats`, people and groups in `recipients`.
  `docs/user/raw_stores.md` § "Signal (`signal`)" lists every column.
- **"Me"** is the recipient whose id is `self`. A message you sent has
  `author_id = 'self'` in `chat_items`, and the page shows it as "Me".
- **A chat's id is the id of who it is with**: `chats.id` equals
  `chats.recipient_id` (`aci:…`, `e164:+…`, `group:…`, `self`), except
  for the rare chat that has nothing stable to go by.
- **A message's id is `<chat>#<author>#<date_sent>`**, and the node's
  `upstream_id` is that same string. `date_sent` is milliseconds since
  1970.
- **Each backup is a version of the store.** `dolt_log()` has one commit
  per backup, `download signal: backup <folder name>`, dated when Signal
  took it. To see what changed between two backups, diff the two
  commits (`docs/dev/doltlite.md` § "What the upstream deleted on you").

## The raw store

The store holds the newest Signal Android backup in the folder, decrypted:
each `payload` is one frame of the backup (Signal's `backup.proto`),
written as JSON by Datalib. Field names are the proto's in snake_case
(`date_sent`, `directional_details`). A field that can be one of several
kinds is an object with one key naming the kind:
`{"item": {"StandardMessage": {...}}}`, `{"directional_details":
{"Outgoing": {...}}}`, `{"destination": {"Contact": {...}}}`. Byte
fields (an ACI, a key) are arrays of numbers. The frames keep the
backup's own numbers for recipients and chats (`$.id`, `$.chat_id`,
`$.author_id`); those change when the account moves to a new phone, so
**join on the `id` columns, never on those numbers.**

Each backup read is one commit, so `dolt_log()` lists them, newest
first, and `dolt_diff_chat_items('<older>', '<newer>')` lists what one
backup lost or changed against another. A sync that finds no new
backup commits only its `sync_runs` row, under the message `download
<source id>: …`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| the account itself | `recipients.id = 'self'`, `account.id = 'self'` |
| a person's ACI (their Signal account id) | `recipients.id` = `aci:` + its 32 hex digits, no dashes |
| a person with no ACI in the backup | `recipients.id` = `pni:<hex>`, else `e164:+<number>` |
| a phone number | `recipients.phone` = `+<number>` |
| a group | `recipients.id` = `group:` + a hash of its master key |
| a chat | `chats.id`, the same as its `recipient_id`; `chat_items.chat_id` |
| a message | `chat_items.id` = `<chat id>#<author id>#<date_sent>`; the node's `upstream_id` |
| an attachment slot | `chat_item_attachments.id` = `<message id>#<slot>`, slot counting from 0 |
| a backup folder | `ingested_backups.snapshot_dir` |

A recipient or chat with nothing stable to go by, or a second one that
would take an id already taken, is filed as `recipient:<n>` or
`chat:<n>`, the backup's own number. That id holds for that backup only.
A contact first seen by number alone gets a new id (`aci:…`) in the
first backup that carries their ACI.

**Telling "me" from others.** A message you sent has `author_id =
'self'` and an `Outgoing` direction; one someone else sent has
`Incoming`; a chat update or call has `Directionless`.

```sql
SELECT id, datetime(date_sent / 1000, 'unixepoch') AS sent_utc,
       author_id = 'self' AS from_me,
       json_extract(payload, '$.item.StandardMessage.text.body') AS text
  FROM chat_items
 WHERE chat_id = 'e164:+15550100'
 ORDER BY date_sent;
```

**Every chat, with who it is with and how many messages it has:**

```sql
SELECT c.id, r.display_name, r.phone, count(i.id) AS messages
  FROM chats c
  JOIN recipients r ON r.id = c.recipient_id
  LEFT JOIN chat_items i ON i.chat_id = c.id
 GROUP BY c.id
 ORDER BY messages DESC;
```

**A message's attachments, with their bytes** (attach `blobs.sqlite`
as in § "Opening a store"):

```sql
SELECT a.id, a.name, c.content_type, c.size_bytes
  FROM chat_item_attachments a
  LEFT JOIN cas.cas_objects c ON c.blake3 = a.blake3
 WHERE a.owner_id = '<message id>';
```

**Unread messages** (someone else's, not yet read on the phone when the
backup was taken):

```sql
SELECT i.id, i.chat_id FROM chat_items i
  JOIN read_marks m ON m.id = i.id
 WHERE m.read = 0;
```

### Is the copy complete?

The copy can only be as complete as the newest backup in the folder.
Datalib keeps no record of what is owed: there is no `held_version`,
`coverage` or listing table for this source. Check three things
instead.

1. **Problems.** Ignore `skipped:not_shown:…`, which only counts what no
   page shows.

   ```sql
   SELECT scope_key, severity, sample FROM problems
    WHERE scope_key NOT LIKE 'skipped:not_shown:%'
    ORDER BY scope_key;
   ```

   - `ingested_backups:<folder name>`: that backup was not read
     (half copied, corrupt, or wrong key), or it is the newest one read
     and is gone from the folder, so the copy is stuck on it.
   - `phase:frames`: part of the newest backup read would not decode.
     Some messages are missing, and nothing that backup dropped was
     deleted.
   - `chat_item_attachments:<id>`: that attachment has no bytes. A
     `warning` means the backup never had them (the phone never
     downloaded the file); an `error` means the file was there but would
     not read or decrypt.

2. **Which backup the copy holds.** Compare it with the newest
   `signal-backup-*` folder on disk:

   ```sql
   SELECT snapshot_dir, ingested_at_utc FROM ingested_backups
    ORDER BY ingested_at_utc DESC LIMIT 1;
   ```

   The newest commit names it too:
   `SELECT message, date FROM dolt_log() LIMIT 1`.

3. **Attachments without bytes**, counted:

   ```sql
   SELECT count(*) FROM chat_item_attachments WHERE blake3 IS NULL;
   ```

### `account`

A backup names no id for its own account, so `id` is always `self`, the
key `recipients` gives the account too. `payload` is the backup's
account frame: profile name, username, settings.

### `recipients`

One row per person, group, or other address the backup lists: contacts,
groups, the account itself, Signal's release-notes chat, story lists and
call links.

| column | what it holds |
|---|---|
| `id` | who it is: `self`, `aci:<hex>`, `pni:<hex>`, `e164:+<n>`, `group:<hash>`, `list:<hex>`, `call_link:<hash>`, `release_notes`, or `recipient:<n>` when nothing stable is known |
| `payload` | the backup's recipient frame (JSONB); its `id` is the backup's own number |
| `display_name` | a contact's Signal profile name, else the name from the phone's contacts; a group's title; NULL for the account and when none |
| `phone` | a contact's number, `+<number>`, when the backup has one; their ACI and PNI are in `payload` |

### `chats`

One row per chat: a one-to-one chat, a group chat, or Note to Self.

| column | what it holds |
|---|---|
| `id` | the chat's id: the same as `recipient_id`, or `chat:<n>` when the chat has nothing stable to go by |
| `payload` | the backup's chat frame (JSONB): archived, pinned, muted, the disappearing-message timer; its `id` and `recipient_id` are the backup's own numbers |
| `recipient_id` | the `recipients.id` this chat is with |

### `chat_items`

One row per item in a chat: a message, and also each call, chat update,
sticker, deleted message and the rest. A message's reactions are inside
its payload, not rows of their own.

| column | what it holds |
|---|---|
| `id` | `<chat_id>#<author_id>#<date_sent>` |
| `payload` | the backup's chat item frame (JSONB), without the incoming read flag (that is in `read_marks`); earlier versions of an edited message are under `revisions` |
| `chat_id` | the `chats.id` it is in |
| `author_id` | the `recipients.id` who wrote it; `self` for the account |
| `date_sent` | when it was sent, in milliseconds since 1970 (UTC) |

### `chat_item_attachments`

One row per attachment slot of an ordinary message, pointing at its
bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<chat_item_id>#<slot>`, the slot counting from 0 in the message's attachment list |
| `owner_id` | the `chat_items.id` it belongs to |
| `name` | Signal's local media name for the file; for an attachment the backup carried no key for, its own `id` instead |
| `blake3` | the hash of its bytes in `blobs.sqlite`'s `cas_objects`; NULL when no backup read so far held them |

### `read_marks`

One row per message someone else sent: whether the account had read it
when the backup was taken.

| column | what it holds |
|---|---|
| `id` | the `chat_items.id` it is about |
| `read_through` | always NULL for Signal |
| `read` | 1 if read, 0 if not |
| `muted` | always NULL for Signal |

### `ingested_backups`

One row per backup snapshot the store has read: how the next sync knows
which ones to skip, and which one the current copy holds.

| column | what it holds |
|---|---|
| `fingerprint` | the blake3 of each of the snapshot's `metadata`, `main` and `files`, joined with `:`; a folder renamed or copied has the same fingerprint |
| `blake3` | the blake3 of those three files read one after another |
| `snapshot_dir` | the path of the folder it was last read from |
| `size_bytes` | the size of those three files together (attachments not counted) |
| `ingested_at_utc` | when it was last written into the store, in UTC; the newest row names the backup the current copy holds |
| `tz_offset` | the offset for that stamp |
