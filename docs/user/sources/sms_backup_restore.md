# SMS Backup & Restore (`sms_backup_restore`)

## SMS Backup and Restore

`type = "sms_backup_restore"` — the app's XML export on disk
(`backup.path`). Mirrors Android SMS, MMS and call logs, one chat per
number.

Android texts and call logs come from the free **SMS Backup & Restore**
app by SyncTech: <https://www.synctech.com.au/sms-backup-restore/>
(also on the
[Play Store](https://play.google.com/store/apps/details?id=com.riteshsahu.SMSBackupRestore)).
It exports messages and calls as XML — `sms-<timestamp>.xml` (SMS + MMS)
and `calls-<timestamp>.xml`.

In the app, tap **Set up a backup**, select **Messages** and **Call
logs**, and back up to **local storage** (not just the cloud). Leave
**Include MMS attachments / media** enabled — the app inlines photos,
audio recordings, etc. as base64 directly in the XML, which is how we
pick them up as attachments.

Then pull the XML files off the device into one directory:

```sh
adb pull /sdcard/SMSBackupRestore ~/backups/SMSBackupRestore
```

(Or copy them over MTP / a file manager / the app's share sheet.) Point
the source's `backup.path` at that directory — it walks every `*.xml`
inside, so keeping multiple dated backups there is fine; re-ingesting a
newer export deduplicates against what's already there, except a
message whose type changed between backups (queued, then sent), which
is stored twice.

### Limitations

- **The copy holds only what the backup files in the folder hold, and is as fresh as the newest file you copied over.** Datalib reads `.xml` files on disk; it does not talk to the phone or to the app, and cannot ask for a new backup. Cause: the export format (the source is a folder of files). What changes it: running a new backup in the app and copying it into `backup.path`.
- **Every message and call in every backup file is mirrored; there is no way to mirror less.** The source has no `since` and no filter by contact or date; its only option is `backup.path`, and the config refuses any other key. Cause: Datalib's implementation. Nothing in the config changes it; to mirror less, keep fewer files in the folder.
- **A message you delete on the phone stays in the copy as long as any backup file in the folder still holds it.** Datalib deletes a message or call only when no file in the folder holds it any more, and only on a run that read every file without an error. Backups are snapshots, so an older backup still holds what you deleted later. Cause: the export format. What changes it: removing the older backup files from the folder. `when_deleted_upstream` is not offered.
- **If any backup file fails to read, nothing is deleted on that run.** A file that cannot be opened, does not parse, is cut off before its closing tag, or is empty holds deletions back until it reads cleanly; the store records this as a problem. Cause: Datalib's implementation, on purpose (an unreadable file may hold any message). What changes it: fixing or removing the bad file.
- **A symbolic link in the folder is not read.** A link named `.xml` is reported as a `listing:files` problem and holds deletions back, as a file that fails to read does. The path you configure may itself be a link. Cause: Datalib's implementation, for safety: anyone can make an export, and a link in one could point at any file on this computer. What changes it: putting the file itself in the folder.
- **A backup file that does not parse adds none of its messages.** A file cut off part way (a copy that stopped early) is refused whole, not read up to where it stops. Cause: Datalib's implementation. What changes it: copying the file again in full.
- **A draft, a queued message, or a message that failed to send is shown as one you received.** Only Android's "sent" type (2) counts as yours; every other type, outbox, draft, failed and queued included, is filed as incoming from the other number. Cause: Datalib's implementation (an accidental limitation). Nothing can change it today.
- **The same message can appear twice if two backups record it with different types**, for example once as queued and once as sent. A text's identity is its number, time, type and body, so a change of type makes a second record, and both stay while both files are in the folder. Cause: Datalib's implementation. What changes it: removing the older file.
- **The same person can be split across two conversations.** A conversation is keyed on the number as the backup wrote it, reduced to `+` and digits, so `+12025550101` and `2025550101` are two conversations. Cause: Datalib's implementation. Nothing can change it today.
- **A number written without its country code is not linked to a person.** Only a number that starts with `+` (and, under `+1`, has ten digits after it) becomes a phone handle; a number without one still shows its digits but is not found by `with:` and is not matched to a contact. Short codes (`8880`) and named senders (`VERIZON`) are not handles either. Cause: Datalib's implementation. Nothing can change it today.
- **A group MMS is its own conversation, keyed on all its members' digits run together in the order the phone listed them.** A text one member sent you alone is in a different conversation. If the phone lists the members in another order, that is another conversation. Cause: the export format (a group's address is the members' numbers joined by `~`) and Datalib's implementation. Nothing can change it today.
- **MMS pictures, audio and video are only there if the backup was taken with media.** A part with no data is not stored; the store records one warning per file saying how many parts were empty. A part whose base64 does not decode is an error on that attachment. Cause: the export format (the app inlines media only when "Include MMS attachments" is on). What changes it: a new backup with media turned on.
- **An MMS's layout (SMIL) is dropped; its text parts are joined into one body.** Cause: Datalib's implementation. Nothing can change it.
- **Reactions, read receipts and delivery reports are not captured as such.** Android's text-message "reactions" arrive as ordinary text messages and are shown that way. Cause: the export format holds no reaction records. Nothing can change it.
- **Contact names are the ones the phone had when the backup was taken.** The app writes a `contact_name` on each record; Datalib keeps it and does not look the number up anywhere else. Cause: the export format. What changes it: a newer backup.
- **A message's time of day in the phone's own time zone is not kept as a time.** The backup gives an instant in milliseconds, which Datalib stores in UTC; the phone's zone survives only as the app's `readable_date` text. Cause: the export format. Nothing can change it.
- **Whether a message was read comes from the backup, and is shown only for a message someone else sent that the backup marks unread.** A backup that says nothing leaves no mark. Cause: the export format. What changes it: a newer backup.
- **Nothing is readable until a whole run finishes.** A run reads every changed file, holds all of it in memory, media included, and writes once at the end; there are no checkpoints part way. A first run over a large folder of backups with media can need a lot of memory. Cause: Datalib's implementation. Nothing can change it today.

### Reading the copy

One rendered document per conversation: every text, MMS and call with one number (or one group), its whole history in one document, oldest first. Calls appear in the conversation as notes ("Missed call", "Outgoing call · 1:35"). The nodes are kind `SMS Conversation` for the document and `SMS Message` for each text, MMS and call; the Source column says `SMS`. It renders no time series and no occurrences.

The raw store is `<data_root>/<source id>/ingest/entities.doltlite_db`. Texts and MMS are in `sms_messages`, calls in `sms_calls`, both with a `conversation_key` that is the number reduced to `+` and digits; MMS media bytes are in `blobs.sqlite`, joined through `sms_attachments`.

- **Telling "me" from others:** a message you sent has `box_kind = 'sent'` (and `is_me` true in its payload); everything else is `'inbox'`. In the rendered document your messages are by "Me". An MMS's sender is the `addrs` entry with `type` 137.
- **Assembling a conversation:** take `sms_messages` and `sms_calls` rows with the same `conversation_key` and order them by `occurred_at`. A node's `upstream_id` is the `sms_messages.id` or `sms_calls.id` it came from.

## The raw store

The store holds what SyncTech's SMS Backup & Restore app wrote into its
XML backups: `sms-*.xml` files (an `<smses>` root holding `<sms>` and
`<mms>` elements) and `calls-*.xml` files (a `<calls>` root holding
`<call>` elements). Every `*.xml` under `backup.path` is read, at any
depth. There is no service behind it, so `payload` is not an API
response: it is a JSON object Datalib builds from one element's XML
attributes, with the fields named below. The same message is usually
in several backups; it is stored once, and its payload is the one from
the file read last.

The ids are Datalib's own. The export gives no stable id for a text or
a call, so each row's `id` is a UUID made from the number, the time and
a hash of the body (a text), the carrier's message id where there is
one (an MMS), or the type and duration (a call). An identical record in
two backups gets the same id.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a phone number | `sms_messages.conversation_key`, `sms_calls.conversation_key`, as `+` and digits (`+12025550101`); `address` or `number` in the payload as the backup wrote it |
| a group MMS's members | `address` in the payload, the numbers joined by `~`; `conversation_key` is their digits run together |
| an MMS's carrier message id (`m_id`) or transaction id (`tr_id`) | `m_id`, `tr_id` in the payload |
| an MMS part's file name (`image000000.jpg`) | the end of `sms_attachments.name`, which is `<message id>/<part name>` |
| a node's `upstream_id` | `sms_messages.id` or `sms_calls.id`; a conversation's is `sms:<conversation_key>` |

**Telling "me" from others.** `box_kind = 'sent'` is a message the
phone's owner sent (Android's type 2, or `msg_box` 2 for an MMS); every
other type, draft, outbox, failed and queued included, is stored as
`'inbox'`. The payload's `is_me` says the same. For a call,
`call_type = 'outgoing'` is one you placed. In an MMS's `addrs`, the
entry with `type` 137 is the sender (151 is to, 130 cc, 129 bcc), and
Android writes `insert-address-token` for the phone's own side.

**A conversation, texts and calls together, in order:**

```sql
SELECT occurred_at, kind, box_kind AS direction,
       coalesce(payload ->> '$.body', payload ->> '$.text') AS text
  FROM sms_messages WHERE conversation_key = '+12025550101'
UNION ALL
SELECT occurred_at, 'call', call_type, (payload ->> '$.duration') || ' s'
  FROM sms_calls WHERE conversation_key = '+12025550101'
ORDER BY occurred_at;
```

`occurred_at` is always UTC with milliseconds (`2026-05-08T21:53:18.761+00:00`),
so it sorts as text. It is NULL for a record whose backup gave no time.

**Who sent each MMS:**

```sql
SELECT m.id, m.occurred_at, a.value ->> '$.address' AS sender
  FROM sms_messages m, json_each(m.payload, '$.addrs') a
 WHERE m.kind = 'mms' AND a.value ->> '$.type' = 137;
```

**MMS media, with its bytes' type and size:**

```sh
datalib-doltlite -readonly sms/ingest/entities.doltlite_db \
  "ATTACH 'file:sms/ingest/blobs.sqlite?mode=ro' AS cas;
   SELECT a.owner_id, a.name, c.content_type, c.size_bytes
     FROM sms_attachments a JOIN cas.cas_objects c ON c.blake3 = a.blake3"
```

**Incoming messages the backup marks unread:**

```sql
SELECT m.id, m.conversation_key, m.occurred_at
  FROM sms_messages m JOIN read_marks r ON r.id = m.id
 WHERE r.read = 0 AND m.box_kind = 'inbox';
```

`ingested_files` has one row per backup file read, under the scope
`sms_backup_restore/xml`.

### Is the copy complete?

This source keeps no record of what is still owed: there is no service
to owe anything. A copy is complete when
every backup file in the folder was read and nothing in `problems` says
otherwise.

1. Anything the download could not do:

   ```sql
   SELECT severity, outcome, scope_key, sample FROM problems
    WHERE stage = 'fetch' ORDER BY severity, scope_key;
   ```

   What the `scope_key` prefixes mean:

   - `ingested_files:sms_backup_restore/xml:<path>` with `outcome = 'dropped'`: that backup file did not parse, or is XML but not a backup, so none of its records are in the copy. With `outcome = 'nulled'` (a warning): the file is read, but some MMS parts in it held no media.
   - `listing:file <path>`: the file could not be opened; it is read again on the next run.
   - `listing:files`: the folder walk hit an entry it could not read, or a link, which it does not follow. Nothing was deleted that run.
   - `files:<path>`: a file the scan found and could not open.
   - `listing:removed_records`: files were removed or rewritten but some file could not be read, so no deletion was made; the copy may still hold messages that no backup holds.
   - `sms_attachments:<id>`: one MMS part whose bytes did not decode; the message is there without it.

2. Which backup files the copy is built from, to compare with the folder:

   ```sql
   SELECT rel_path, size_bytes, last_finished_at_utc
     FROM ingested_files WHERE scope = 'sms_backup_restore/xml' ORDER BY rel_path;
   ```

   A file in the folder that is not listed here has not been read yet
   (or was added after the last sync). The newest backup's file name and
   the newest `occurred_at` in `sms_messages` say how recent the copy is:

   ```sql
   SELECT max(occurred_at) FROM sms_messages;
   ```

### `sms_messages`

One text (`<sms>`) or multimedia message (`<mms>`) from a backup.

| column | what it holds |
|---|---|
| `id` | the message's id, a UUID Datalib makes from the number, the time and a hash of the body (text) or the carrier's message id (MMS) |
| `payload` | the message as JSON (JSONB): `id`, `kind`, `conversation_key`, `conversation_display` (the contact name, or the number), `when`, `date` (milliseconds since 1970), `box`, `is_me`, `address`, `date_sent`, `readable_date`, `contact_name`, `attachments` (the `ref_name`s of its media); a text has `body`, an MMS has `text`, `m_id`, `tr_id` and `addrs` (each `{address, type}`) |
| `conversation_key` | the other side's number as `+` and digits; a group MMS's members' digits run together; `unknown` where the backup gave no address |
| `occurred_at` | when it was sent or received, UTC with milliseconds; NULL where the backup gave no time |
| `kind` | `sms` or `mms` |
| `box_kind` | `sent` for a message the phone's owner sent, `inbox` for anything else |

### `sms_calls`

One call from a `calls-*.xml` backup.

| column | what it holds |
|---|---|
| `id` | the call's id, a UUID Datalib makes from the number, the time, the type and the duration |
| `payload` | the call as JSON (JSONB): `id`, `kind` (`call`), `conversation_key`, `conversation_display`, `when`, `date` (milliseconds since 1970), `call_type`, `number`, `duration` (seconds), `readable_date`, `contact_name` |
| `conversation_key` | the other side's number as `+` and digits, the same key its texts carry |
| `occurred_at` | when the call was, UTC with milliseconds; NULL where the backup gave no time |
| `call_type` | `incoming`, `outgoing`, `missed`, `voicemail`, `rejected`, `blocked`, or `call` for a type the build does not know |

### `sms_attachments`

One media part of an MMS (a picture, a recording, a video), linking the
message to its bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<message id>#<ref_name>` |
| `owner_id` | the `sms_messages.id` it belongs to |
| `name` | `<message id>/<part name>`, the part name as the backup gave it (`image000000.jpg`), or `part<n>.<ext>` where it gave none |
| `blake3` | the hash its bytes are filed under in `blobs.sqlite`; NULL where the part's base64 did not decode |

### `read_marks`

Whether the backup says a message someone else sent was read, one row
per such message it says anything about. A message the account sent has
no mark.

| column | what it holds |
|---|---|
| `id` | the `sms_messages.id` it is on |
| `read_through` | always NULL here; this source marks single messages |
| `read` | 1 read, 0 unread, as the backup file read last says |
| `muted` | always NULL here; the backup says nothing of muting |
