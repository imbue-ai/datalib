# Beeper provider — ingest

> **Poorly supported.** Few people use this source, so it does not get
> the attention the others do. Expect rough edges.

Beeper Texts, the desktop app, keeps a cache of every chat it shows in
its data directory (on macOS, `~/Library/Application Support/BeeperTexts`).
This provider mirrors that cache. The app has already pulled the
messages from Beeper's servers (cloud bridges such as Slack and Google
Chat) and from its on-device bridges (Signal, WhatsApp), so the cache is
the one place every network meets.

The cache holds only what the app has fetched, which for most chats is
their latest messages. With `fetch_history = true` a run first makes
Beeper fetch the older ones (§"Fetching older messages"); without it,
the run makes no network request and calls no Beeper API.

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
   # fetch_history = true          # page every chat back first, through Beeper's API
   # token_env_var = "BEEPER_API_TOKEN" # the variable holding the API token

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

With `fetch_history = true`, the run first pages every chat back
through the Beeper Client API, so that Beeper writes the older messages into
`index.db` (§"Fetching older messages"). Then three passes copy into
`<data_root>/<group>/ingest/entities.doltlite_db`, each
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
picks which ones become documents. The download reads every network
alike: `index.db` has one schema for all of them, and the network a
chat came through is only a value in its rows (`threads.accountID`).
Render is where networks differ (`../beeper_render/TRANSLATE.md`).

## Fetching older messages

Beeper downloads a chat's older messages from its servers only when a
client pages back through the chat, and keeps what it downloaded in
`index.db`. Opening a chat in the app pages back a screenful; the
Beeper Client API that the app (and Beeper Server) serves on
`127.0.0.1` pages back as far as a caller asks. With `fetch_history =
true` the run does that for every chat, before it copies `index.db`,
sending the token in the environment variable `token_env_var` names
(`BEEPER_API_TOKEN` when it names none) as `Authorization: Bearer`:

1. It sends `GET /v1/accounts` once (not `/v1/info`, which Beeper
   answers without a token). If no token is set, Beeper is not
   answering, or it refuses the token, the pass ends with one
   `phase:history` row saying which, and the copy runs as usual.
2. For each chat in `index.db`'s `threads` (but Beeper's own spaces,
   whose `accountID` starts with `$`), it sends
   `GET /v1/chats/<chat>/messages`, then again with
   `?cursor=<oldestCursor>&direction=before`, page after page. Each
   page Beeper answers makes it download that page, and it writes the
   messages into `index.db`.
3. When Beeper answers `hasMore: true` with no cursor, it is still
   downloading that page: the same page is asked for again after two
   seconds, up to 15 times.
4. When Beeper answers `hasMore: false`, the chat's first message has
   been reached, and the run adds the chat to `beeper_history_starts`.
   A later run pages such a chat back only until a page reaches the
   newest message the store held before that run, so the messages that
   arrived in between are all downloaded too.

The pass reads the API only to drive the download; every message is
still read from `index.db`. The API names a message by `index.db`'s
local row number (`mx_room_messages.id`), which a re-index renumbers,
while the copy keys it by its Matrix event; and every message the API
returned was in `index.db` with the same content.

Nothing in `index.db` says whether a chat has been paged to its start,
so `beeper_history_starts` is the store's own record of it, written
only when the start is reached. A run stopped halfway records nothing
for the chat it was in, and the next run pages it again from the top;
Beeper answers the pages it already holds without asking its servers.

**How far back a network goes is Beeper's choice, not this run's.**
`hasMore: false` means Beeper will not go further, which is either the
start of the chat or the end of what Beeper's bridge for that network
backfills. Beeper's hosted Slack bridge, for one, stops a channel after
about 550 messages before you connected it (direct messages have no
limit), and a plain Matrix room cannot be paged back past what the
server sent at all. Beeper lists each network's limit at
<https://help.beeper.com/chat-networks/history-import>. A
self-hosted bridge (`bbctl run --no-override-config`) can raise it.

Setup:

1. In Beeper, open Settings, then Beeper Desktop API. Turn on Allow
   connections and create a token, choosing Never under Expires In: a
   token that expires stops the pass until a new one is set. Read
   access is enough.
2. Put the token in an environment variable of the process that runs
   the sync, `BEEPER_API_TOKEN` unless `token_env_var` names another.
   In the source's form, choose "Everything Beeper can download"; it
   writes `token_env_var = "BEEPER_API_TOKEN"`. Name the variable even
   when it is that one: the runner hands a step only the variables its
   params name (`docs/dev/step_protocol.md`).
3. To read from Beeper Server instead of the app, point `path` at the
   server's data folder (`~/.beeper/profiles/server/server`) and `url`
   at the address it prints when it starts. The desktop app's,
   `http://127.0.0.1:23373`, is a constant in the app and the default.

A page is 20 messages: about 3 milliseconds for a page Beeper already
holds, longer for one it downloads from its servers. A first run over a large account can take hours;
later runs ask for little more than what is new.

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
| a cached file that will not read | `beeper_media_files:<path>` |
| the token's variable unset or empty, Beeper not answering, or the token refused | `phase:history`; nothing is paged, the copy runs |
| a chat the API will not page | `beeper_history_starts:<chat>`; the next run tries it again |

## Three Beeper runtimes, two covered

| Runtime | Examples | Where the data lives | This provider? |
|---|---|---|---|
| Cloud bridge | Slack, Google Chat, Telegram | Beeper's servers, end-to-end encrypted, *and* the app's `index.db` | yes, via `index.db` |
| On-device bridge | Signal, WhatsApp | `local-*/megabridge.db`, *and* `index.db`; never on Beeper's servers | yes, via both |
| Platform SDK | iMessage | `~/Library/Messages/chat.db`, read live by the app; **not** in `index.db` | no |

iMessage is the `apple_messages` source's, which mirrors `chat.db`.

The app also serves a local HTTP API (the Beeper Client API, on
`localhost:23373`). A read of it returns what `index.db` holds, and its
one use here is making Beeper download more into `index.db`
(§"Fetching older messages").
