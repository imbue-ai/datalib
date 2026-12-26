# Beeper provider — ingest

Beeper Texts, the desktop app, keeps a cache of every chat it shows in
its data directory. This provider mirrors that cache. The app has
already pulled the messages from Beeper's servers (cloud bridges such as
Slack and Google Chat) and from its on-device bridges (Signal,
WhatsApp), so the cache is the one place every network meets. The cache
holds only what the app has fetched, which for most chats is their
latest messages. With `fetch_history = true` a run first makes Beeper
fetch the older ones (§"Fetching older messages"); without it, the run
makes no network request and calls no Beeper API. Setting it up, what is left out, and each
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
# fetch_history = true          # page every chat back first, through Beeper's API
# token_env_var = "BEEPER_API_TOKEN" # the variable holding the API token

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

With `fetch_history = true`, the run first pages every chat back
through the Beeper Client API, so that Beeper writes the older messages
into `index.db` (§"Fetching older messages"). Then three passes, each
with the shared SQLite mirror's `append_only` set
(`datalib/backend/etl/sqlite_mirror/`). A run that finds nothing new
commits nothing.

1. **`index.db`**, from a `VACUUM INTO` snapshot so the app can keep
   writing; `index_options` in `src/ingest.rs` names the five tables, and
   `INDEXES` the four indexes the render reads them by.
   `mx_room_messages` declares a local `id` as its key (SQLite
   `AUTOINCREMENT`). The app keeps a message's `id` when it rewrites the
   row, but a message it deletes and fetches again gets a new one, and
   a new `index.db` numbers from 1 again. Clearing a chat's messages in
   Beeper's storage settings deletes them; logging out deletes
   `index.db`. So the mirror leaves that column out and keys the table on
   `(roomID, eventID)`: a message is its Matrix event in its room.
2. **Every `local-*/megabridge.db`**, the on-device bridges' own
   databases (`bridge_options`). Its `message` table is what finds the
   same message in a phone's backup.
3. **`media/`**: every cached file the store does not hold yet goes into
   the blob CAS, people's avatars among them. Its type is read from the
   bytes, since the cache's file names have no extension. The app names
   a file by its media id and never rewrites it, so a file already held
   is not read again.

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
local row number (`mx_room_messages.id`), which changes when the app
deletes the message and fetches it again (§"What one run does"), while
the copy keys it by its Matrix event; and every message the API
returned was in `index.db` with the same content.

Nothing in `index.db` says whether a chat has been paged to its start,
so `beeper_history_starts` is the store's own record of it, written
only when the start is reached. A run stopped halfway records nothing
for the chat it was in, and the next run pages it again from the top;
Beeper answers the pages it already holds without asking its servers.
`hasMore: false` can also mean the end of what Beeper's bridge for that
network backfills; the source's page lists that limit.

The desktop app's address, `http://127.0.0.1:23373`, is a constant in
the app and the default; `url` names Beeper Server's instead, with
`path` at the server's data folder (`~/.beeper/profiles/server/server`).

A page is 20 messages: about 3 milliseconds for a page Beeper already
holds, longer for one it downloads from its servers. A first run over
a large account can take hours; later runs ask for little more than
what is new.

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

The app also serves a local HTTP API (the Beeper Client API, on
`localhost:23373`). A read of it returns what `index.db` holds, and its
one use here is making Beeper download more into `index.db`
(§"Fetching older messages").
