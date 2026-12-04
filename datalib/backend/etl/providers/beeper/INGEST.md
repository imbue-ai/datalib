# Beeper provider — ingest

> **Poorly supported.** Few people use this source, so it does not get
> the attention the others do. Expect rough edges.

Beeper Texts, the desktop app, keeps a cache of every chat it shows in
its data directory (on macOS, `~/Library/Application Support/BeeperTexts`).
This provider mirrors that cache. **No network, no auth, no Beeper API
calls.** The app has already pulled the messages from Beeper's servers
(cloud bridges such as Slack and Google Chat) and from its on-device
bridges (Signal, WhatsApp), so the cache is the one place every network
meets.

The download keeps the files' rows as they are and reads no meaning into
them; `../beeper_render/TRANSLATE.md` says how render turns them into
chats.

## Setup

1. Install Beeper Texts, sign in, connect the networks you want, and let
   it run long enough to fill its cache.
2. Add it from the "Add source" dialog (Beeper, under "On this
   computer"), choosing the Beeper folder, or by hand in `config.toml`:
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
   network = "none"
   inputs = ["beeper/ingest"]
   reads = "pinned"
   [steps.params]
   # networks = ["signal", "googlechat"]  # unset: every network
   ```

## What one run does

Three passes into `<data_root>/<group>/ingest/entities.doltlite_db`, each
**append-only**: a row the app drops from its cache stays here, because
keeping what the cache lets go is the reason to mirror it. A run that
finds nothing new commits nothing.

1. **`index.db`**, through the shared SQLite mirror
   (`datalib/backend/etl/sqlite_mirror/`), from a `VACUUM INTO` snapshot
   so the app can keep writing. Five tables, the ones render reads:
   `threads` (one row per chat), `participants`,
   `participant_identifiers` (the numbers and addresses the app knows
   for a person), `mx_room_messages` and `mx_reactions`. `mx_room_messages` declares a local `id` as its key,
   which a re-index renumbers, so the mirror leaves that column out and
   keys the table on `(roomID, eventID)`: a message is its Matrix event
   in its room.
2. **Every `local-*/megabridge.db`**, the on-device bridges' own
   databases. Only `message` is mirrored, keyed on `(bridge_id, mxid)`:
   it pairs each Matrix event with the network's own id for the message
   (`id`, `part_id`; Signal's is `<sender ACI>|<sent ms>`), which is
   what finds the same message in a phone's backup. Every bridge writes
   the same schema, so their rows share the one table, told apart by
   `bridge_id`. Cloud bridges have no local file.
3. **`media/`**: every cached file the store does not hold yet goes into
   the blob CAS, people's avatars among them, with a `beeper_media_files` row naming it by its path
   under `media/`. That row is an edge of the blob store's (rung 2 of
   the ladder gave it the shape, keeping every row), so a document
   links an attachment by its key, the path, whether or not the file is
   held. The app names a file by its media id and never
   rewrites it, so a file already held is not read again. With
   `media = false` this pass is skipped and attachments render without
   bytes.

Every network the app holds is mirrored; the render step's `networks`
picks which ones become documents.

## Matching a message to a phone's backup

A Signal or WhatsApp chat can reach Datalib twice: through Beeper's
on-device bridge, and through the phone's own backup (the `signal` and
`whatsapp` sources). Nothing joins the two yet, but the ids that would
are kept on both sides:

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

Only an on-device bridge keeps these ids. A network Beeper bridges in
its cloud has no local `megabridge.db`, so its messages carry only Matrix
ids.

## When part of a run fails

The step fails when `index.db` is missing (before the store is opened,
so a source that never downloaded has no store to render) or a read of
it fails. Everything else is a `problems` row, and the next run tries
again.

| what failed | its row |
|---|---|
| an `index.db` with no table to copy, or with a table named like one the store keeps | `phase:source`; the store keeps what it had |
| the data directory, which will not list | `phase:megabridge` |
| a `megabridge.db` that will not read | `phase:megabridge local-<bridge>`; its earlier rows stay |
| `media/` entries that will not list | `phase:media` |
| a cached file that will not read | `record:beeper_media_files:<path>` |

## Three Beeper runtimes, two covered

| Runtime | Examples | Where the data lives | This provider? |
|---|---|---|---|
| Cloud bridge | Slack, Google Chat, Telegram | Beeper's servers, end-to-end encrypted, *and* the app's `index.db` | yes, via `index.db` |
| On-device bridge | Signal, WhatsApp | `local-*/megabridge.db`, *and* `index.db`; never on Beeper's servers | yes, via both |
| Platform SDK | iMessage | `~/Library/Messages/chat.db`, read live by the app; **not** in `index.db` | no |

iMessage is the `apple_messages` source's, which mirrors `chat.db`.

The app also serves a local HTTP API (Beeper Desktop API, on
`localhost:23373`). It reads the same cache, has no history `index.db`
lacks, and names a message by `index.db`'s local `id` rather than its
Matrix event, so the files are the better source.
