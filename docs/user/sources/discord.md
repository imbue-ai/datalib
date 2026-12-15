# Discord (`discord`)

## Discord

`type = "discord"` — Discord's API through latchkey (`api`), signed in
as you. Copies your direct messages, and the channels, threads and forum
posts of the servers you name, with the files in them. Each channel,
thread and direct message becomes one document.

**Discord forbids this, so decide whether the risk is worth it.** Its
rules say that automating a personal account outside its bot API is
forbidden and can get the account terminated. A bot, which is the way
Discord allows, cannot read your direct messages or a server whose admin
has not added it. The download only reads, one request at a time, and
asks for nothing in a conversation with nothing new.

Sign in once in the browser; latchkey keeps your session:

```sh
latchkey auth browser discord
```

An empty `api` table copies your direct messages and no server. Name
servers in `servers`, by name or id, or set `all_servers = true`;
`channels` narrows them to channels you name by name, id or pasted link.
A server with years of history is read 100 messages a request, so set
`since` (a day, or an offset from the sync such as `"-90d"`) on a big
one. Each sync after the first reads only the conversations with
something new, and every 6 hours (`refresh_every_minutes`) re-reads the
last week (`refresh_window_days`) of every conversation holding a
message from that week, for edits, reactions and deletions.

Not copied: who reacted (only how many), the nicknames people use on one
server, what you have and have not read, and a direct message you have
closed, until it opens again.

### Limitations

- **With nothing set, the copy holds the account's direct messages and
  no server.** Cause: Datalib's own defaults (`dms`, `threads` and
  `media` are on; no server is named). Name servers in `servers`, by
  name or id, or set `all_servers = true`; `channels` then narrows those
  servers to the channels (or categories) it names. `dm_conversations`
  narrows the DMs; `dms = false` turns them off.
- **A direct message closed in the Discord app is not read while it is
  closed.** Cause: the API. `/users/@me/channels` lists only the DMs open
  in the account's list. When a message reopens one, the next sync reads
  everything it missed. Nothing else changes it.
- **Each copied server costs requests on every sync, even when nothing
  was posted.** Cause: Datalib's implementation. Every sync lists each
  copied server's channels (one request per server); every
  `list_every_hours` (6 unless set) it also asks each server's roles and
  the account's membership (two requests), and lists the threads of each
  text, announcement, forum and media channel (at least one request per
  channel, 25 threads a page). With `all_servers` on an account in many
  big servers this adds up; `threads = false` drops the thread listings.
  Requests go one at a time.
- **A channel the account's roles do not let it read is not copied, and
  no problem says so.** Cause: Datalib's implementation, by design.
  Discord lists every channel of a server to every member; Datalib works
  out from the roles and the channel's permission overwrites whether the
  account has both "View Channel" and "Read Message History", and never
  asks for one that fails. The channel is still in the `channels` table.
- **A new message in an older thread or forum post can arrive up to 6
  hours late.** Cause: Datalib's implementation. A thread is known to
  have news only from the thread listing, which is asked at most every
  `list_every_hours` (6). A thread started since the last sync is read
  on the same sync, because the message that started it names it.
  `list_every_hours` changes it.
- **An edit, a reaction change or a deletion is seen only for messages
  posted within the last 7 days, and up to 6 hours late.** Cause: the
  API (Discord lists no edits or deletions) and Datalib's
  implementation (the refresh window). A sync re-reads the trailing
  `refresh_window_days` (7 unless set; `0` turns it off) of each
  conversation that holds a message that new, at most every
  `refresh_every_minutes` (360 unless set); what the re-read lacks is
  deleted from the copy. A message edited or deleted after it is older
  than the window stays as it was last read. `when_deleted_upstream` is
  not offered.
- **A deleted channel, thread or server stays in the copy as it was.**
  Cause: the API gives no sign of it; the conversation just stops being
  listed. Nothing changes it.
- **Nothing older than `since` is read.** Cause: Datalib's
  implementation. Unset, `since` is the whole history, read 100 messages
  a request, one request at a time, so a big server takes a long time;
  set `since` (for example `"-90d"`) on one.
- **Some content is not captured.** Who reacted (only how many, and
  whether the account did: naming them is a request per emoji per
  message); how far the account has read (Discord tells only its own
  app); the name a person goes by on one server; pins, calls, events,
  and emoji and sticker pictures; the pictures of link previews and
  bots' cards; channel types other than text, announcement, voice and
  stage chat, forums and media channels; a private thread the account
  is not in. File bytes are not fetched with `media = false`, or for a
  file over `common.blob_size_limit_bytes` (no limit unless set), or
  from any host but Discord's own file host. A file held back by the
  size limit shows as "not downloaded"; right-click it and choose
  **Fetch this file**, and the next sync fetches that one file.
- **Copying a personal account is against Discord's rules.** Cause:
  Discord's terms forbid automating a user account outside its bot API,
  and can terminate the account; a bot cannot read DMs or servers that
  have not added it. Datalib only sends `GET` requests, one at a time.

### Reading the copy

One rendered document is one conversation: a channel, a thread, a forum
post, or a direct message, read as one transcript. Its nodes are one
`Discord Chat` per document, one `Discord Message` per message
and `Discord Reaction`s (the account's own reaction, and one for
everyone else's together). A server and a channel are places the chats
sit in (`Discord Server`, `Discord Channel`); a DM sits in neither.
Every user the store holds has a `Contact` card, with their names, their
avatar's address and, for you, your email, under the source's one
`People` place (kind `People`), which has no record in Discord. No
time series. The raw store is
`<data_root>/<id>/ingest/entities.doltlite_db`: messages in `messages`
(keyed `<channel id>#<message id padded to 20 digits>`), conversations
in `channels`, people in `users`.

- **Me** is `account.id`; a message is the account's when
  `json_extract(payload, '$.author.id')` equals it.
- **A message's author name is not in the message.** The payload keeps
  only `author.id` (and `bot`); the name is in `users` by that id
  (`global_name`, else `username`). A webhook's message is the
  exception: its `author` is whole, since its name exists only there.
- **A thread or forum post is its own conversation**: a `channels` row
  with `kind` 10, 11 or 12 whose `parent_id` is its channel (or
  forum), and its messages have that thread's id as `channel_id`. A
  reply points at what it answers through
  `$.message_reference.message_id`.

## The raw store

Discord's objects are kept as its API returned them, less what changes
from one answer to the next (below): `payload` is the user, server,
member, role, channel or message JSON from `/users/@me`,
`/users/@me/guilds`, `/users/@me/guilds/{id}/member`,
`/guilds/{id}/roles`, `/guilds/{id}/channels`, `/users/@me/channels`,
`/channels/{id}/threads/search` and `/channels/{id}/messages`. Discord's
API calls a server a *guild*; the tables keep that word.

Every id is a Discord *snowflake*: a 64-bit number, unique across the
service, whose top 42 bits are the milliseconds since 2015-01-01 UTC. So
an id says when its record was made, and ids sort as times do. They are
17 to 19 digits long, so a message's key pads its id to 20 digits to
keep a conversation's messages in the order they were sent.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| the account's user id | `account.id`, and a `users` row |
| a user id | `users.id`, a message's `$.author.id` |
| a server (guild) id | `guilds.id`, `members.id`, `roles.guild_id`, `channels.guild_id` |
| a role id | `roles.id` |
| a channel, thread, forum post or DM id | `channels.id`, `messages.channel_id` |
| a message id | `$.id` in `messages.payload`; the row's `id` is `<channel id>#<message id padded to 20 digits>` |
| a file (attachment) id | `discord_attachments.name` |

**Me** is `account.id`. **A message's time** is its payload's
`timestamp`, or from its id:

```sql
SELECT id,
       json_extract(payload, '$.timestamp') AS sent,
       datetime(((CAST(json_extract(payload, '$.id') AS INTEGER) >> 22)
                 + 1420070400000) / 1000, 'unixepoch') AS from_id
  FROM messages LIMIT 5;
```

**Who wrote a message.** The payload keeps only the author's `id` and
`bot`; the rest of the profile is in `users`. A message sent through a
webhook keeps its `author` whole: its name is the message's own.

```sql
SELECT m.id,
       coalesce(json_extract(u.payload, '$.global_name'),
                json_extract(u.payload, '$.username'),
                json_extract(m.payload, '$.author.username')) AS author,
       json_extract(m.payload, '$.author.id') = (SELECT id FROM account) AS is_me,
       json_extract(m.payload, '$.content') AS text
  FROM messages m
  LEFT JOIN users u ON u.id = json_extract(m.payload, '$.author.id')
 WHERE m.channel_id = :channel
 ORDER BY m.id;
```

**A reply and what it answers.** `$.message_reference` names the
message answered (or forwarded) by its channel and id; the copy of it
Discord embeds, `referenced_message`, is set aside (below).

```sql
SELECT m.id, r.id AS answers
  FROM messages m
  JOIN messages r
    ON r.id = json_extract(m.payload, '$.message_reference.channel_id') || '#'
              || printf('%020d', CAST(json_extract(m.payload, '$.message_reference.message_id') AS INTEGER))
 WHERE m.channel_id = :channel;
```

**Threads and DMs.** A thread or a forum post is a `channels` row with
`kind` 10, 11 or 12 and `parent_id` naming its channel or forum; its
messages carry the thread's own id as `channel_id`. A DM is `kind` 1, a
group DM 3, with no `guild_id`; its people are its payload's
`recipients`, by id. `channels` holds every channel of a copied server,
including categories (`kind` 4) and the channels the account may not
read, which have no messages.

**Set aside from the payload** (in `volatile_payload` on the table's
`_bookkeeping` row): a user's profile beyond `id`, `username`,
`global_name`, `discriminator`, `avatar`, `bot`, `system`; the
account's likewise (it keeps `email`, `phone` and `locale`); a
server's approximate counts; the account's member
record's `user`, `bio` and decorations; a channel's `last_message_id`,
`last_pin_timestamp`, counts, `position`, `owner`, whether a thread is
archived now, and the profiles of a DM's people; a message's
`referenced_message`, `thread`, `resolved`, the profiles of its author
and of who it mentions, its files' links (`url`, `proxy_url`, which
Discord signs anew each day) and what Discord works out of a file or a
preview later. A server's `features`, a member's `roles`, a message's
`mentions` and `mention_roles`, and a channel's `permission_overwrites`
and `recipients` are sorted.

### Is the copy complete?

Run each against `<data_root>/<id>/ingest/entities.doltlite_db` with
`datalib-doltlite -readonly`. The download keeps no `held_version` for
messages; what is owed is the part of each conversation from `since` up
to its newest message that `coverage` does not hold.

1. **The last sync's outcome.** `ok` means it ran to its end (what
   failed along the way is in `problems`); `partial` that it stopped
   early; `error` that it failed (a refused sign-in ends the run).

   ```sql
   SELECT run_id, started_at_utc, status, summary FROM sync_runs
    ORDER BY run_id DESC LIMIT 1;
   ```

2. **What failed.** Keys that mean part of the copy is missing:
   `listing:messages of <channel id>` (that conversation was not read
   through), `listing:threads of <channel id>` (its threads were not
   listed), `listing:channels of server <id>` and `listing:roles of
   server <id>` (that server's channels were not read this sync),
   `listing:direct messages`, `listing:servers`,
   `discord_attachments:<id>` with reason `fetch_failed` (a file's bytes
   are missing) or `over_size_limit` (skipped on purpose), and
   `config:servers:<entry>`, `config:channels:<entry>`,
   `config:dm_conversations:<entry>` (a name in the config matches
   nothing). A `listing:` row at `warning` is one Discord refused (403)
   or no longer has (404): asking again gets the same answer.

   ```sql
   SELECT severity, reason, scope_key, sample FROM problems
    WHERE severity IN ('error', 'warning')
    ORDER BY severity, scope_key;
   ```

3. **Conversations whose newest messages are not read.** Each channel's
   newest message, as last listed, is `last_message_id` in its sidecar;
   a walked conversation is held up to the top of its `history:`
   coverage. This lists the walked conversations that are behind. A
   conversation never walked at all has no coverage row; among the
   copied server's channels, that is usually one the account may not
   read.

   ```sql
   SELECT c.id, json_extract(c.payload, '$.name') AS name,
          json_extract(b.volatile_payload, '$.last_message_id') AS newest,
          (SELECT max(hi) FROM coverage v WHERE v.scope = 'history:' || c.id) AS held_to
     FROM channels c JOIN channels_bookkeeping b ON b.id = c.id
    WHERE json_extract(b.volatile_payload, '$.last_message_id') IS NOT NULL
      AND EXISTS (SELECT 1 FROM coverage v WHERE v.scope = 'history:' || c.id)
      AND (SELECT max(hi) FROM coverage v WHERE v.scope = 'history:' || c.id)
          < printf('%020d', CAST(json_extract(b.volatile_payload, '$.last_message_id') AS INTEGER));
   ```

   A thread's `last_message_id` is as fresh as its last listing (at
   most `list_every_hours` old), so a thread can be behind with this
   query returning nothing.

4. **Files without bytes.** With `media` on, a row with no `blake3` is
   owed, unless a `problems` row says it is over the size limit. A file
   over the limit that a person asked for in the app (**Fetch this
   file** on its placeholder in a document) is downloaded by the next
   run whatever its size.

   ```sql
   SELECT count(*) AS files_owed FROM discord_attachments WHERE blake3 IS NULL;
   ```

### `account`

`id` is the account's user id; `payload` is Discord's `/users/@me`
answer: the account's id, names, avatar, `email`, `phone` and `locale`;
the rest of the answer, how it signs in included, is set aside.

### `users`

One row per person a stored message or DM names: its author, who it
mentions, who ran the command it answers, a DM's people.

| column | what it holds |
|---|---|
| `id` | the user id |
| `payload` | who they are: `id`, `username`, `global_name`, `discriminator`, `avatar`, `bot`, `system` |

### `guilds`

One row per copied server.

| column | what it holds |
|---|---|
| `id` | the server id |
| `payload` | the server as `/users/@me/guilds` lists it |

### `account_memberships`

The account's own membership of each copied server: its roles. The
server's other members are not copied.

| column | what it holds |
|---|---|
| `id` | the server id |
| `payload` | Discord's member object for the account, roles sorted |

### `roles`

One row per role of a copied server; a role the server no longer has
is deleted.

| column | what it holds |
|---|---|
| `id` | the role id |
| `payload` | Discord's role object |
| `guild_id` | the server it belongs to |

### `channels`

One row per channel, category, thread, forum post or DM.

| column | what it holds |
|---|---|
| `id` | the channel id |
| `payload` | Discord's channel object |
| `guild_id` | the server it is in; NULL for a DM |
| `parent_id` | a thread's channel, or a channel's category |
| `kind` | Discord's channel type: 0 text, 1 DM, 2 voice, 3 group DM, 4 category, 5 announcement, 10 to 12 thread, 13 stage, 15 forum, 16 media |

### `messages`

One row per message.

| column | what it holds |
|---|---|
| `id` | `<channel id>#<message id padded to 20 digits>` |
| `payload` | Discord's message object |
| `channel_id` | the conversation it is in: a channel, a thread or a DM |

### `discord_attachments`

Which files each message carries, a forwarded message's among them, and
where their bytes are in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<message key>#<attachment id>` |
| `owner_id` | the `messages.id` |
| `name` | Discord's attachment id |
| `blake3` | the `cas_objects.blake3` holding the bytes; NULL until they are stored, or when `media` is off or the file is over the size limit and nobody asked for it |

### `coverage`

The stretches the download has read. Scope `history:<channel id>` is a
stretch of one conversation's messages: everything Discord listed there
is stored. Scope `threads:<channel id>` is a stretch of one channel's
thread listing, by each thread's newest message. Both ends are
included, and are message ids padded to 20 digits, so they sort as
times do. A conversation's history reaches from `since` up to the
newest message its listing named.

| column | what it holds |
|---|---|
| `scope` | `history:<channel id>` or `threads:<channel id>` |
| `lo` | where the stretch starts, padded to 20 digits: the oldest message id read, or, where the walk reached the bottom, the floor it walked to (`since` as an id; 20 zeros with no `since`) |
| `hi` | the newest message id in the stretch, padded to 20 digits |
