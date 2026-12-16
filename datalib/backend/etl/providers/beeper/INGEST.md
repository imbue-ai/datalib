# Beeper provider — ingest

Beeper Texts, the desktop app, keeps a cache of every chat it shows in
its data directory. This provider mirrors that cache. **No network, no
auth, no Beeper API calls.** The app has already pulled the messages
from Beeper's servers (cloud bridges such as Slack and Google Chat) and
from its on-device bridges (Signal, WhatsApp), so the cache is the one
place every network meets. Setting it up, what is left out, and each
table's columns are on the source's page,
[`docs/user/sources/beeper.md`](../../../../../docs/user/sources/beeper.md)
(`datalib-step help beeper`); this file is how the download works.

The download keeps the files' rows as they are and reads no meaning into
them; [`TRANSLATE.md`](../beeper_render/TRANSLATE.md) says how they read
as chats.

## Setup

By hand in `config.toml`:

```toml
[[groups]]
id = "beeper"
type = "beeper"

[[steps]]
id = "beeper/ingest"
command = "datalib-step run ingest beeper"
network = "any"
[steps.params.texts]
media = true
# path = "~/Library/Application Support/BeeperTexts"   # the default

[[steps]]
id = "beeper/render_markdown"
command = "datalib-step run render_markdown beeper"
network = "any"
inputs = ["beeper/ingest"]
reads = "pinned"
[steps.params]
# networks = ["signal", "googlechat"]  # unset: every network
```

## What one run does

Three passes, each with the shared SQLite mirror's `append_only` set
(`datalib/backend/etl/sqlite_mirror/`). A run that finds nothing new
commits nothing.

1. **`index.db`**, from a `VACUUM INTO` snapshot so the app can keep
   writing; `index_options` in `src/ingest.rs` names the five tables.
   `mx_room_messages` declares a local `id` as its key, which a re-index
   renumbers, so the mirror leaves that column out and keys the table on
   `(roomID, eventID)`: a message is its Matrix event in its room.
2. **Every `local-*/megabridge.db`**, the on-device bridges' own
   databases (`bridge_options`). Its `message` table is what finds the
   same message in a phone's backup.
3. **`media/`**: every cached file the store does not hold yet goes into
   the blob CAS, people's avatars among them. Its type is read from the
   bytes, since the cache's file names have no extension. The app names
   a file by its media id and never rewrites it, so a file already held
   is not read again.

## Matching a message to a phone's backup

A Signal or WhatsApp chat can reach Datalib twice: through Beeper's
on-device bridge, and through the phone's own backup (the `signal` and
`whatsapp` sources). The ids that would join them are kept on both
sides:

- **Signal.** The bridge's `message.id` is `<sender ACI>|<sent ms>`,
  Signal's own name for a message. The `signal` source keeps the same
  two facts: `chat_items.author_id` and `date_sent`, and the author's
  ACI in their `recipients` row (the stored frame's
  `destination.Contact.aci`, as bytes). A message matches when the
  bridge's ACI is its author's and the times are equal.
  `ingested_tng_test` joins the two TNG fixtures this way, so a change
  that loses either side fails there. The owner's own messages carry the
  account's ACI, which the TNG backup does not list, so those match only
  where a backup does.
- **WhatsApp.** The `whatsapp` source keys a message by
  `(chat_jid, key_id, from_me)`, and `key_id` is WhatsApp's own id for
  it, the same on every device. The bridge's `message.id` should carry
  it, but its format has not been seen on a populated bridge; check one
  before relying on it.

## Three Beeper runtimes, two covered

| Runtime | Examples | Where the data lives | This provider? |
|---|---|---|---|
| Cloud bridge | Slack, Google Chat, Telegram | Beeper's servers, end-to-end encrypted, *and* the app's `index.db` | yes, via `index.db` |
| On-device bridge | Signal, WhatsApp | `local-*/megabridge.db`, *and* `index.db`; never on Beeper's servers | yes, via both |
| Platform SDK | iMessage | `~/Library/Messages/chat.db`, read live by the app; **not** in `index.db` | no |

The app also serves a local HTTP API (Beeper Desktop API, on
`localhost:23373`). It reads the same cache, has no history `index.db`
lacks, and names a message by `index.db`'s local `id` rather than its
Matrix event, so the files are the better source.
