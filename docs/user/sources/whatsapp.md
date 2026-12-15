# WhatsApp (`whatsapp`)

## WhatsApp backups

`type = "whatsapp"` — an Android `crypt15` backup (`backup.path`).
Mirrors messages and media.

Only the end-to-end-encrypted `crypt15` format with a 64-digit key is
read; a backup protected by a password cannot be decrypted offline.

**Get the key.** No root is needed. In WhatsApp, go to Settings → Chats
→ Chat backup → End-to-end encrypted backup, turn it on and choose the
**64-digit key** option, not a password. Write that key down. If you
already turned it on with a password, turn it off and on again with the
64-digit key. The sync reads the key from the environment variable
`key_env_var` names; the app writes `WHATSAPP_BACKUP_DECRYPTION_KEY`
there. Name the variable even when it is that one: the runner hands a
step only the variables its params name.

**Pull the backup.** Trigger a fresh local backup first (Settings →
Chats → Chat backup → Back Up) so it is current, then plug the phone in
with USB debugging on and pull WhatsApp's whole folder off over `adb`
(or copy it through MTP or a file manager):

```sh
adb pull /sdcard/Android/media/com.whatsapp/WhatsApp/ ~/backups/WhatsApp/
```

Point `backup.path` at that folder. It holds
`Databases/msgstore.db.crypt15`, the messages, which is required;
`Backups/wa.db.crypt15`, the names your phone shows for each contact
(without it chats are named by phone number); and `Media/`, the
attachments (without it they show as placeholders, and copying it in
later fills them in). Profile photos are in no backup.

The whole decrypted database is kept — every table, versioned across
backups, the way the Lightroom and Apple Photos sources keep theirs —
so a message you delete on the phone is still in an earlier commit of
the store. Three tables WhatsApp rewrites on every backup (`props`,
`backup_changes`, `frequent`) are left out by default (`skip_churn`),
so a backup with no new messages makes no new commit.

### Limitations

- **The copy is only as new as the backup folder you last copied off
  the phone.** Datalib reads a folder on this computer; it never
  reaches the phone or WhatsApp's servers. A message sent after the
  last backup you pulled is not in the copy. Cause: Datalib's
  implementation (the one ingest method, `backup`, reads local files).
  What changes it: make a new backup on the phone (Settings → Chats →
  Chat backup → Back Up), pull the folder again, and sync.
- **Symbolic links inside the backup folder are not followed.** A link
  under `Media/` is reported as a `listing:media` problem, and while one
  is there no attachment is removed from the copy. `Media`,
  `Backups/wa.db.crypt15` or `Databases/msgstore.db.crypt15` as a link,
  or under a folder that is one, is not read: the first two are
  problems on the Manage row, and the third fails the sync. The folder
  you configure may itself be a link. Cause: Datalib's implementation,
  for safety: anyone can make a backup folder, and a link in one could
  point at any file on this computer.
- **Only Android backups in the `crypt15` format with the 64-digit key
  can be read.** An iPhone backup, an older `crypt14`/`crypt12` file, or
  a backup protected by a password is refused. Cause: the export
  format; a password-protected backup's key is held by WhatsApp's
  servers, and Datalib reads only the 64-digit-key form. Nothing in
  the config changes it.
- **By default every table of the message database is copied, except
  three that WhatsApp rewrites on every backup.** `props`,
  `backup_changes` and `frequent` are left out (`skip_churn`, `true`
  unless set). Everything else in `msgstore.db` is copied
  (`include_tables`, `["*"]` unless set; `exclude_tables` and
  `exclude_columns`, empty unless set). Cause: Datalib's choice, so
  that a backup with no new messages makes no new version of the
  store.
- **A message deleted on the phone disappears from the copy at the
  next sync, and a chat deleted on the phone loses its document.** Each
  sync replaces every table with what the newest backup holds. The
  earlier version of the store still holds the deleted rows, and they
  can be read from there, but they are no longer rendered or searched.
  The same applies when a phone is set up again without restoring its
  history: the next sync empties the chats it no longer has. Cause:
  Datalib's implementation (the mirror drops and refills every table).
  `when_deleted_upstream` is not offered for this source, and nothing
  else keeps a deleted message in the rendered copy.
- **Changes between two backups are seen; anything that happened and
  was undone between them is not.** Each sync records the state of
  one backup. Cause: the export format (a backup is a snapshot).
- **There is no `since`: the whole backup is read on every sync.**
  Whatever history the phone holds is copied, however old. Cause:
  Datalib's implementation (the mirror has no date filter). Nothing
  changes it.
- **Only the plain text of a message is shown.** The document shows
  `message.text_data` alone. A media caption kept in
  `message_media.media_caption`, and the link preview kept in
  `message_text`, are copied into the store but not rendered. Where a
  backup keeps a message's body only in those tables, the message
  shows with no text. Cause: Datalib's implementation (an accidental
  limitation of the render). Nothing changes it; the raw store holds
  the full rows.
- **A reply is not linked to the message it quotes, and @-mentions are
  not recognised.** The quoted message is copied into the store but not
  drawn. Cause: Datalib's implementation (the render sets no reply or
  mention). Nothing changes it.
- **Some kinds of message are copied but not drawn as what they
  are.** Messages, their attachments and reactions, system notices,
  calls ("Missed voice call from …"), deleted messages ("… deleted a
  message"), locations and album headers are drawn. Group membership,
  polls and contact cards, and business templates (types 27 and 28),
  are not: such a message with text shows its text, and one without
  text shows as a system line naming its type, with an
  `uncovered_type` problem on the chat's document. A media message
  whose file is not in the backup shows as, for example, "Photo, not in
  this backup". Cause: Datalib's implementation. Nothing changes it;
  the tables are in the raw store.
- **Times are shown in UTC with the local clock marked as unknown.**
  WhatsApp stores milliseconds since 1970 with no time zone, so a
  rendered time ends in `Z`. Cause: the export format.
- **Without `Backups/wa.db.crypt15`, chats are named by phone number or
  by a raw `…@lid` id.** The names your phone shows live in that second
  file. A backup copied without it keeps whatever names an earlier sync
  stored. Cause: the export format (names are not in the message
  database). What changes it: copy the `Backups/` folder too.
- **Profile photos are never copied.** They are in no backup;
  `Media/WhatsApp Profile Photos` holds only photos someone saved by
  hand. Cause: the export format. Nothing changes it.
- **Without the `Media/` folder, every attachment shows as a
  placeholder.** Copying `Media/` in later and syncing again fills them
  in. Cause: the export format (media sit beside the database, not in
  it).
- **Of two media files with identical bytes, only one is linked to its
  message; the other message shows a placeholder and a "not among the
  media files the backup holds" problem.** This happens when WhatsApp
  keeps two copies of one picture, for example a forwarded photo.
  Cause: Datalib's implementation (an accidental limitation: the media
  registry keeps one row per distinct content, so the second path is
  not recorded). Nothing in the config changes it. The bytes are in
  the store under the first path.
- **A whole sync stops if the message database will not decrypt.** A
  wrong key, a truncated file or an unknown format fails the sync, and
  the copy stays as the last good sync left it. Cause: Datalib's
  implementation. A `wa.db` or a `Media/` file that will not read costs
  only itself and is recorded as a problem.
- **A large backup is read whole into memory on every sync.** The
  message database is decrypted in memory before it is written to a
  temporary file, so memory use grows with the size of
  `msgstore.db`. Media are hashed only when their size or time changed
  since the last sync. Cause: Datalib's implementation.

### Reading the copy

One rendered document is one chat, with every message in it, whatever
its age. Its nodes carry the kinds `WhatsApp Chat` (the chat),
`WhatsApp Message` and `WhatsApp Reaction`. No time series and no
occurrences.

Everyone the phone's address book lists, where the backup has its
`wa.db`, has a `Contact` card, with every name the book gives and the
name they set themselves, their company and title, under the source's
one `People` place (kind `People`), which has no record in WhatsApp. A
group has no card.

The raw store, `<data_root>/<group>/ingest/entities.doltlite_db`, holds
WhatsApp's own message database (`msgstore.db`) table for table, under
WhatsApp's table names (`jid`, `chat`, `message`, `message_media`, …),
plus two tables of Datalib's: `wa_db_contacts` (the names from
`wa.db`) and `wa_media_files` (the attachments found in `Media/`).

- **Me**: a `message` row with `from_me = 1` is one you sent. The
  backup does not say your own number.
- **Who sent it**: in a group, `message.sender_jid_row_id` points at
  `jid._id`; in a one-to-one chat it is empty, and the sender is the
  chat's own `jid`.
- **Every reference is a row number**: `message.chat_row_id → chat._id`,
  `chat.jid_row_id → jid._id`. A chat's lasting identity is
  `jid.raw_string`; a message's is that plus `message.key_id` and
  `message.from_me`.

## The raw store

A WhatsApp store is WhatsApp's message database, `msgstore.db`,
decrypted from the backup's `Databases/msgstore.db.crypt15` and copied
table for table. **It has no tables of its own for messages**: the
message tables are WhatsApp's, under WhatsApp's names, with WhatsApp's
columns, and their shape changes when WhatsApp's does. They are not
listed here. `.tables` shows them; a 2026 backup had 277. Every sync
drops and refills them from the newest backup, so the store's history
is the history of your backups: a row the phone deleted is in an
earlier commit (`dolt_at_message('<hash>')`), not in `main`.

What the copy leaves out of `msgstore.db`: secondary indexes (the
backup carries none anyway), triggers, views, the storage tables behind
a virtual table, and by default the tables `props`, `backup_changes`
and `frequent`. Each table is keyed on what `msgstore.db` declares,
which is almost always `_id`, a row number. Row numbers do not change
between backups of one phone.

There is no `payload` column. Two tables are Datalib's:
`wa_db_contacts`, copied from the backup's second database `wa.db`,
and `wa_media_files`, the registry of the files under `Media/`, whose
bytes are in `blobs.sqlite`. Neither has a `_bookkeeping` sidecar.

**Which id is which**

| upstream id | where it is |
|---|---|
| a chat's or person's WhatsApp id (`15550100001@s.whatsapp.net`, `…@g.us` for a group, `…@lid` for a linked id) | `jid.raw_string`; `wa_db_contacts.jid` |
| a chat | `chat._id`, pointing at `jid._id` through `chat.jid_row_id` |
| a message | `message._id`; its lasting key is `(jid.raw_string, message.key_id, message.from_me)` |
| an attachment | `message_media.message_row_id` → `message._id`; its file is `message_media.file_path`, the same text as `wa_media_files.name` |
| a reaction | `message_add_on._id`, its message `message_add_on.parent_message_row_id`; the emoji is `message_add_on_reaction.reaction`, by `message_add_on_row_id` |
| a linked id's phone number | `jid_map.lid_row_id` → `jid_map.jid_row_id`, both `jid._id` |

**Me** is `message.from_me = 1`. Nothing in the backup names your own
number. In a group, `message.sender_jid_row_id` is the sender's
`jid._id`; in a one-to-one chat it is empty, and the sender of an
incoming message is the chat's `jid`.

**The text** of a plain message is `message.text_data`. A media
message's caption may be in `message_media.media_caption`, and a link
preview is in `message_text`. `message.timestamp` is milliseconds since
1970, UTC.

A chat's messages, oldest first:

```sql
SELECT m._id, datetime(m.timestamp / 1000, 'unixepoch') AS sent_utc,
       m.from_me, coalesce(s.raw_string, j.raw_string) AS sender, m.text_data
  FROM message m
  JOIN chat c ON c._id = m.chat_row_id
  JOIN jid j ON j._id = c.jid_row_id
  LEFT JOIN jid s ON s._id = m.sender_jid_row_id
 WHERE j.raw_string = '15550100001@s.whatsapp.net'
 ORDER BY m.sort_id;
```

On a row with `from_me = 1`, `sender` is not you (it falls back to the
chat's id), so read `from_me` first.

The name your phone shows for a jid (`rows` is JSON text, not JSONB):

```sql
SELECT jid, json_extract(rows, '$[0].display_name') AS address_book,
       json_extract(rows, '$[0].wa_name') AS own_name
  FROM wa_db_contacts WHERE jid = '15550100001@s.whatsapp.net';
```

An attachment's bytes, joining into `blobs.sqlite`:

```sh
datalib-doltlite -readonly whatsapp/ingest/entities.doltlite_db \
  "ATTACH 'file:whatsapp/ingest/blobs.sqlite?mode=ro' AS cas;
   SELECT mm.message_row_id, mm.file_path, f.blake3, c.size_bytes
     FROM message_media mm
     LEFT JOIN wa_media_files f ON f.name = mm.file_path
     LEFT JOIN cas.cas_objects c ON c.blake3 = f.blake3 LIMIT 5"
```

A row with `blake3` empty is an attachment whose file the backup's
`Media/` did not hold.

### Is the copy complete?

The store keeps no record of what is owed: each sync copies the whole
backup, so the copy is complete for that backup or the sync failed.
Two questions remain.

1. **Did the last sync leave anything out?** Read `problems`:

   ```sql
   SELECT scope_key, severity, sample FROM problems ORDER BY scope_key;
   ```

   - `phase:source`: the decrypted database had no table to copy, or a
     table named like one of Datalib's. Nothing was copied, and every
     message table is as an earlier sync left it.
   - `phase:wa.db contacts`: `wa.db` would not decrypt or read; names
     are as an earlier sync left them.
   - `listing:media`: part of `Media/` could not be listed; the media
     registry was kept whole rather than refilled.
   - `media:<path under Media/>` and
     `wa_media_files:Media/<path>`: one media file whose bytes
     could not be read; its message shows a placeholder.

   A wrong key or a backup that will not decrypt fails the sync before
   anything is written, so it leaves no row here; the app shows the
   step as failed.

   The render step records the rest in its own store under
   `<data_root>/<group>/render_markdown/`: a message whose attachment
   has no file (`fetch_failed`, field `attachment`), and a message,
   chat or reaction it dropped (`chat:<_id>`, `message:<_id>`,
   `message_add_on:<_id>`, reason `no_identity`).

2. **How recent is the backup the copy was made from?** The newest
   `sync_runs` row says when the last sync read the folder, not how old
   the backup was. The newest message is the best measure of the
   backup's age:

   ```sql
   SELECT datetime(max(timestamp) / 1000, 'unixepoch') AS newest_message_utc FROM message;
   ```

   and `SELECT date, message FROM dolt_log() LIMIT 1` is when the store
   last changed.

### `wa_db_contacts`

One row per WhatsApp id that `wa.db`'s `wa_contacts` table names: the
phone's address-book entries for that id. Refilled whole from each
backup that has `Backups/wa.db.crypt15`; a backup without it, or one
whose `wa.db` will not read, leaves the rows as they were.

| column | what it holds |
|---|---|
| `jid` | the WhatsApp id, as `jid.raw_string` spells it |
| `rows` | every `wa_contacts` row for that id, in `_id` order, as a JSON array of objects with every column (text, not JSONB): `display_name` (the address book's name), `given_name`, `family_name`, `wa_name` (the name the person set), `company`, `title`, and the rest; a BLOB column is in hex |

### `wa_media_files`

One row per file found under the backup's `Media/` folder, refilled
whole on each sync that has `Media/`. Folders whose name starts with a
dot (WhatsApp's thumbnails and trash) are skipped. Two files with
identical bytes are two rows over one blob. It is the blob store's edge
table for these files: a page links a file by its key,
`/data/<group>/ingest/ref/wa_media_files/<relative_path>`, whether or not
it is held. Its size and type are `cas_objects.size_bytes` and
`cas_objects.content_type`.

| column | what it holds |
|---|---|
| `id` | `<folder>#<relative_path>` |
| `owner_id` | the folder the file is in, `Media/WhatsApp Images` and the like |
| `name` | the file's path under the backup folder, starting `Media/`, exactly as `message_media.file_path` spells it |
| `blake3` | the blake3 hash of the bytes, lowercase hex: the key of the bytes in `blobs.sqlite`'s `cas_objects` |
