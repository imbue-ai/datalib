# Beeper (`beeper`)

## Beeper (Local)

`type = "beeper"` — mirrors the Beeper Texts desktop app's local data
directory (`texts.path`): every chat the app holds, from Signal, Google
Chat, Slack and the rest Beeper bridges. The render step's `networks`
picks which networks to show; unset, it shows them all.

On macOS the directory is `~/Library/Application Support/BeeperTexts`;
no credentials. Install Beeper Texts, sign in, connect your networks
and let it run long enough to fill its cache, then add the source
under "On this computer" in "Add source", choosing the Beeper folder.
`texts.media` (default on) also copies the files the app has cached.

With `texts.fetch_history = true`, each sync first pages every chat
back through Beeper's local API, which makes the app download the older
messages it has not cached. That needs a token:

1. In Beeper, open Settings, then Beeper Desktop API. Turn on Allow
   connections and create a token, choosing Never under Expires In: a
   token that expires stops the paging until a new one is set. Read
   access is enough.
2. Put the token in an environment variable of the process that runs
   the sync. In the source's form, choose "Everything Beeper can
   download"; it writes `texts.token_env_var = "BEEPER_API_TOKEN"`.
   Name the variable even when it is that one: the runner hands a step
   only the variables its params name.
3. For Beeper Server instead of the app, point `texts.path` at the
   server's data folder (`~/.beeper/profiles/server/server`) and
   `texts.url` at the address it prints when it starts.

Lightly used — expect rough edges.

### Limitations

- **The copy holds only what the Beeper Texts desktop app has cached on
  this computer.** Datalib reads the app's data directory. Without
  `texts.fetch_history` the app holds only what it loaded, which for
  most chats is their latest messages. Cause: Datalib's own design (the
  source reads the app's local files). `texts.fetch_history = true`
  makes the app download each chat's older messages before the copy.
- **History goes back only as far as Beeper's bridge for the network
  fetches it,** even with `texts.fetch_history`. Beeper's hosted Slack
  bridge, for one, stops a channel at about 550 messages from before
  you connected it, and a direct message has no limit. Cause: Beeper's
  bridges (each network's limit is at
  https://help.beeper.com/chat-networks/history-import). Nothing in the
  config changes it; a self-hosted bridge
  (`bbctl run --no-override-config`) can raise it.
- **There is no `since`: everything the cache holds is mirrored, from
  every network.** `networks` limits only which networks become
  documents; the download copies all of them either way. Cause:
  Datalib's implementation.
- **iMessage chats are not here, even when Beeper shows them.** The app
  reads iMessage live from `~/Library/Messages/chat.db` and does not
  keep it in its cache. Cause: how the app stores iMessage. Use the
  `apple_messages` source for those.
- **Chats on a network the render does not recognize are left out of
  the documents.** A chat is shown only when its account id names one
  of a fixed list of bridges (Signal, Google Chat, Slack, WhatsApp,
  Telegram, Discord, LinkedIn, Twitter, Instagram, Facebook, Google
  Messages). Every other chat is counted in a problem row
  (`unlisted_bridges:<bridge>`), a warning, Beeper's own `hungryserv`
  and `$space` threads included. Its rows are
  still in the raw store. Cause: Datalib's implementation. Nothing in
  the config changes it.
- **Nothing is ever removed from the copy.** A message, chat or person
  the app drops from its cache stays, which is the point of mirroring
  it. A message deleted on its network therefore stays in the copy too,
  unless the app rewrites its row. `when_deleted_upstream` is not
  offered. Cause: Datalib's implementation (the mirror only adds and
  replaces rows). Nothing changes it.
- **A message the app marks as edited or deleted is drawn like any
  other.** The mirror keeps the app's `isEdited` and `isDeleted` columns
  and replaces a row when the app rewrites it, but the render reads
  neither column, so a document shows no "edited" or "deleted" mark.
  What the app writes into a deleted message's row has not been
  checked. Cause: Datalib's implementation. The earlier versions of a
  row are only in the store's history.
- **No message is drawn unread.** The cache has read-state columns
  (`seenByMeAt`, `countsAsUnread`), but what they mean on a real cache
  has not been checked, so render ignores them. Cause: Datalib's
  implementation.
- **Only a Slack chat links back to its network; no message does.** A
  Slack room links to its channel through Slack's `app_redirect`. Other
  networks' chats, and every message, have no link, because the cache
  holds no id that builds one. Cause: the app's cache.
- **An attachment has bytes only if the app had cached the file.** The
  download copies every file under the app's `media/` folder into the
  blob store; an attachment whose file the app never downloaded draws
  as a placeholder. With `texts.media` off, every attachment draws
  without bytes. Cause: the app's cache.
- **`blob_size_limit_bytes` is not applied: every cached file is copied
  whatever its size.** Cause: Datalib's implementation (the media copy
  never reads the limit).
- **An attachment whose id is not an `mxc://` or `localmxc://` link
  cannot be placed** and is a problem on its chat's document. Cause:
  Datalib's implementation.
- **Every sync copies the whole of the app's `index.db` before reading
  it.** The download takes a `VACUUM INTO` snapshot (a compacted copy)
  in a temporary folder each run, so a run's cost grows with the size
  of the cache even when nothing changed. If the snapshot fails, the
  file is copied as it stands, which can be inconsistent while the app
  is writing to it. Cause: Datalib's implementation.
- **A run stops the copy where the app's database changes how a table
  is keyed.** The mirror cannot re-key rows it already holds, so a
  Beeper update that changes a table's key fails the run until someone
  fixes it. Cause: Datalib's implementation.
- **Matching a Signal or WhatsApp message to the same message in a
  phone backup is not done.** The ids that would join them are kept
  (the bridge's `message` table), but nothing joins them yet, so a
  conversation mirrored both here and by the `signal` or `whatsapp`
  source appears twice. Cause: Datalib's implementation.
- **Only the macOS location is a default.** On another system,
  `texts.path` must name the app's data directory. Cause: Datalib's
  implementation.

### Reading the copy

- **One document per chat** (a Beeper "room"). Nodes are labelled
  by network: `source_label` is `Beeper:<Network>` (`Beeper:Signal`,
  `Beeper:Google Chat`), so `source_label LIKE 'Beeper:%'` is everything
  from Beeper. The chat has kind `<Network> Chat`; a message's
  kind follows Beeper's message type: `<Network> Message` (text and
  notices), `<Network> Image`, `<Network> Video`, `<Network> File`,
  `<Network> Audio`, `<Network> Membership`, `<Network> Hidden` (events
  the app hides, drawn as a one-line note), or `<Network> <TYPE>` for
  any other type. Reactions are `<Network> Reaction` rows. Reactions to
  a message the copy does not hold sit under a `Part` named "A message
  not in this mirror", at the end of the chat. No time series, no
  occurrences.
- **Everyone in a chat that renders has a `Contact` card**, with their
  names, the numbers and addresses Beeper lists for them, and the
  avatar the app cached, under the source's one `People` place (kind
  `People`), which has no record in Beeper. A person is known by a
  number, an address or a Slack user; one Beeper knows only by their
  Matrix id has no card. Your own card is marked as you.
- A node's `upstream_id` is the Matrix id: the event id for a
  message, the thread id for a chat.

## The raw store

The store is `<data_root>/<group>/ingest/entities.doltlite_db`, a copy
of Beeper Texts' own cache, so it has no `payload`
column. Its main tables are the app's own SQLite tables, copied table
for table by the shared SQLite mirror. They are not listed below because
their columns are whatever the installed version of the app writes, and
Datalib creates them on the first sync rather than when the store is
made: **the store has no tables of its own for the messages**, only
`beeper_media_files` and `beeper_history_starts`. `.schema` in `datalib-doltlite` shows the columns
a given store has.

How the mirrored tables are named and kept:

- **A mirrored table has the app's name for it, unchanged**, and the
  app's column names and declared types, with no prefix. There are six:
  five from `index.db` and one from the on-device bridges.
- **Only these tables are copied**; the app's other tables are not.
- **Rows are only added or replaced, never deleted.** A row is replaced
  when the app rewrites it under the same key, and kept when the app
  drops it. A column the app adds later is added to the mirror as a
  nullable column; a column the app drops stays, NULL in new rows.
  Column defaults are not copied.
- **Every on-device bridge writes the same `message` schema**, so all
  bridges' rows share one `message` table, told apart by `bridge_id`.
  Cloud bridges (Slack, Google Chat, Telegram) have no bridge database
  and no `message` rows.

| mirrored table | from | one row is | key in the mirror |
|---|---|---|---|
| threads | `index.db` | one chat; `thread` is JSON with its title, type and the network's own ids under `extra.bridge.channel` | `threadID` |
| participants | `index.db` | one person in one chat: `full_name`, `nickname`, `img_url`, `is_self` | `room_id`, `id` |
| participant_identifiers | `index.db` | one phone number, address or username the app knows for a person (`identifier_type`: `phone`, `email`, `username`) | `account_id`, `participant_id`, `identifier` |
| mx_room_messages | `index.db` | one Matrix event in a chat: `type`, `timestamp` (ms), `senderContactID`, `text_content`, and the full event as JSON in `message` | `roomID`, `eventID` |
| mx_reactions | `index.db` | one reaction: `eventID` is the message it is on, `description` the emoji | `roomID`, `reactionID` |
| message | each `local-*/megabridge.db` | an on-device bridge's record of one message: the network's own id (`id`, `part_id`) beside its Matrix event (`mxid`) | `bridge_id`, `mxid` |

The app's `mx_room_messages.id` column and the bridge's `message.rowid`
are left out. `id` is a local row number: a message the app deletes and
fetches again gets a new one, which happens after clearing a chat's
messages in Beeper's storage settings, or after logging out, which
deletes the app's `index.db`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a chat (Matrix room id, `!…`) | `threads.threadID`, `participants.room_id`, `mx_room_messages.roomID`, `mx_reactions.roomID` |
| a message (Matrix event id, `$…`) | `mx_room_messages.eventID`; `message.mxid` for an on-device bridge |
| a person (Matrix user id, `@…`) | `participants.id`, `participant_identifiers.participant_id`, `mx_room_messages.senderContactID`, `mx_reactions.senderID` |
| the network's account | `threads.accountID`; its first part names the bridge (`local-signal_…`, `slackgo.…`, `googlechat`) |
| Signal's own id for a message | `message.id`, `<sender ACI>\|<sent ms>` |
| an attachment `mxc://<server>/<id>` | `beeper_media_files.name = '<server>/<id>'` |
| an on-device attachment `localmxc://<bridge>/<id>` | `beeper_media_files.name = 'localhost<bridge>/<id>'` |

The JSON columns (`threads.thread`, `mx_room_messages.message`) are
stored as text, as the app wrote them, so `json_extract` reads them
directly.

**"Me"** is the `participants` row with `is_self = 1` in each chat; a
message the account sent has `mx_room_messages.isSentByMe = 1`.

**A chat** is the `mx_room_messages` rows whose `roomID` is its
`threads.threadID`, in `timestamp` order, with reactions from both
`mx_reactions` and `mx_room_messages` rows of type `REACTION`. A reply
names the event it answers in `inReplyToID`.

A chat's messages, oldest first, with who sent them:

```sql
SELECT m.timestamp, coalesce(p.full_name, p.nickname, m.senderContactID) AS sender,
       m.type, coalesce(m.text_content, json_extract(m.message, '$.text')) AS text
  FROM mx_room_messages m
  LEFT JOIN participants p ON p.room_id = m.roomID AND p.id = m.senderContactID
 WHERE m.roomID = :thread_id
 ORDER BY m.timestamp, m.hsOrder;
```

Chats by network account, with their titles:

```sql
SELECT threadID, accountID, json_extract(thread, '$.title') AS title
  FROM threads ORDER BY accountID;
```

An attachment's bytes: the attachment ids are in
`json_extract(mx_room_messages.message, '$.attachments')`; map each to a
`rel_path` as in the table above, then look its `blake3` up in
`blobs.sqlite`.

### Is the copy complete?

Beeper keeps no record of what is owed: it copies whatever the app has
cached. With `fetch_history`, `beeper_history_starts` names the chats a
sync has paged back to their first message. The newest `sync_runs` row says how the last sync ended; what
it could not copy is in `problems`:

```sql
SELECT scope_key, severity, sample, changed_at_utc
  FROM problems
 WHERE scope_key LIKE 'phase:%'
    OR scope_key LIKE 'beeper_media_files:%'
    OR scope_key LIKE 'beeper_history_starts:%'
 ORDER BY changed_at_utc DESC;
```

- `phase:source`: the app's `index.db` held no table to copy (an empty
  or wrong file), or a table named like one the store keeps for itself.
  The copy kept what it had and took in nothing new.
- `phase:megabridge local-<bridge>`: that on-device bridge's database
  did not read; its earlier `message` rows stay. `phase:megabridge`
  alone: the app's data directory could not be listed.
- `phase:media`: some folders under `media/` would not list, so files
  under them were not copied.
- `beeper_media_files:<path>`: one cached file would not read.
- `phase:history`: the token's variable was unset or empty, Beeper's API
  did not answer, or it refused the token, so no chat was paged back;
  the copy still ran.
- `beeper_history_starts:<chat>`: the API would not page that chat; the
  next run tries it again.

A row stays until a later run does the same thing without failing. A
missing `index.db` fails the step outright and writes nothing; one that
will not read fails it too. Chats
left out of the documents because their network is not recognized are
reported by the render step (`unlisted_bridges:<bridge>`), in the
render's problems, not in this store.

To see whether every cached file is held, compare `beeper_media_files`
with a listing of the app's `media/` folder.

### `beeper_media_files`

One row per file copied out of the app's `media/` folder. A file the app
later evicts keeps its row. It is the blob store's edge table for these
files: a page links a cached file by its key,
`/data/<group>/ingest/ref/beeper_media_files/<rel_path>`, whether or not
it is held. Its size is `cas_objects.size_bytes`.

| column | what it holds |
|---|---|
| `id` | `<server>#<rel_path>` |
| `owner_id` | the first part of the path, the server or `localhost<bridge>` |
| `name` | the file's path under `media/`, `<server>/<media id>` |
| `blake3` | the hash of its bytes, the key of its row in `blobs.sqlite`'s `cas_objects` |

### `beeper_history_starts`

One row per chat a sync with `fetch_history` paged back until Beeper
answered that there was nothing older: the chat's first message, or the
oldest one Beeper's bridge for that network will fetch. A later sync
pages such a chat back only to the messages the store already holds.

| column | what it holds |
|---|---|
| `room_id` | the chat, as `threads.threadID` |
| `oldest_message_at` | the time of the oldest message the API returned, as Beeper wrote it; empty when it returned none |
