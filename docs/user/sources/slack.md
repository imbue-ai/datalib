# Slack (`slack`)

## Slack

`type = "slack"` — web API through latchkey (`api`). Mirrors the
channels the account is in and their file attachments; DMs and the
channels it has not joined when the config asks for them.

Built into latchkey — no manual export:

```sh
latchkey auth browser slack
```

An empty `api` table copies every channel the account is a member of,
public and private, over the whole history. The options in `api`:

- `since`: the oldest message to mirror: a day (`"2025-01-01"`), an
  RFC 3339 instant, or an offset from the sync (`"-30d"`). Unset, or
  any date before 1970, is the whole history.
- `channels`: only these channels, by name without `#`, joined or not,
  archived or not.
- `all_channels = true`: also every channel the account can see but has
  not joined. Ignored when `channels` is set.
- `archived = true`: also archived channels. Set it together with
  `all_channels = true`: Slack drops almost everyone from a channel it
  archives, so without `all_channels` it adds almost nothing. With
  `dms` it also brings in a DM Slack marks archived.
- `dms = true`: also 1:1 and group DMs; off unless set.
  `dm_conversations` takes only the DMs it names, each by Slack's id
  (`D…` for a 1:1, `G…` or `C…` for a group DM) or a pasted link
  (`https://<workspace>.slack.com/archives/<id>`). A
  `dm_conversations` list without `dms = true` is refused.
- `media` (on unless set): download the files messages carry.
- `custom_emoji` (on unless set): download the workspace's custom emoji
  and their pictures; off, a message shows one as its `:name:`, and
  what an earlier sync downloaded stays.
- `refresh_window_days` (30 unless set; `0` turns it off) and
  `refresh_every_minutes` (1380, which is 23 hours, unless set; `0` is
  every sync): re-read that many trailing days of each conversation, at
  most that often, for edits, reactions and deletions. Lower it to see
  those sooner, at the cost of at least one more request per
  conversation each time. It never narrows what a sync fetches;
  `since` does.
- `list_every_hours` (6 unless set; `0` is every sync): how often the
  user list, the bookmarks and the custom emoji list are read again.
- `scope = "involves_me"` (default `"every_conversation"`): walk only
  the channels where something involves the account. With it,
  `involves_me` lists what counts: `mention`, `from_me` and `broadcast`
  (`@here` and `@channel`), all three unless set; `context_before`, an
  offset (`"-1d"` unless set), is how long before the oldest such
  message a channel is walked from; `context_after`, an offset such as
  `"+1d"`, walks only that long after each (unset walks up to now).
  These three are refused without `scope = "involves_me"`. DMs follow
  `dms` either way.
- `common.blob_size_limit_bytes` (no limit unless set): leave out a
  file larger than this.

### Limitations

- **With nothing set, the copy holds only the channels the account is a
  member of, public and private, and no direct messages and no archived
  channels.** Cause: Datalib's own defaults. `dms`, `all_channels`,
  `archived` and `channels` widen it. With `dms` off, Datalib never asks
  Slack for DMs, so none are in the store at all.
- **A channel that stops matching the config keeps its copy and is not
  read again, so what was posted in it between the last sync and the
  change is never copied.** This happens when Slack archives it and
  `archived` is off, or when the account leaves it and `all_channels`
  is off; for a channel the account left, that includes what was
  posted while it could still read it. Cause: Datalib's implementation,
  on purpose: the config says which channels to read now. (Slack stops
  serving a private channel's history to an account that left it
  anyway.)
- **Every channel added with `all_channels` or `channels` that the
  account has not joined costs a request on every sync, even when
  nothing was posted.** Cause: Datalib's implementation. A sync learns
  which conversations have news from one `client.counts` call, which
  names only the conversations in the account's sidebar; a channel it
  does not name is asked through `conversations.history`. One measured
  workspace took 80 seconds for 126 quiet channels asked this way. The
  same happens for every conversation when the token may not call
  `client.counts`. Nothing changes it but mirroring fewer channels, or
  `scope = "involves_me"`.
- **The refresh window re-reads the last 30 days of every mirrored
  conversation about once a day, so with a wide scope one sync a day
  takes much longer than the rest.** Cause: Datalib's implementation;
  Slack has no "what changed" call. `refresh_window_days` and
  `refresh_every_minutes` set the size and how often.
- **An edit or a new reaction on a reply in a thread is not seen until
  someone posts a new reply in that thread.** Cause: the API, plus
  Datalib's implementation. `conversations.history` lists only a
  thread's root, and Datalib reads a thread's replies again
  (`conversations.replies`) only when the root's `latest_reply` or
  `reply_count` changes; an edit or a reaction changes neither, and the
  search for new
  replies looks only for replies newer than the one already held. This
  holds however recent the reply is, and the refresh window does not
  help. A reply that was also sent to the channel is the exception: it
  is listed in the channel's history, so its edits are seen inside the
  refresh window. Nothing else changes it.
- **An edit or a new reaction on a top-level message is seen only if the
  message was posted within the last 30 days, and up to a day late.**
  Cause: Datalib's implementation (the refresh window). The window is
  counted back from the sync's own time by when the message was posted,
  not when it was edited. Older top-level messages are read again only
  when their thread gets a new reply: then the root is read again with
  it. A top-level message with no replies, older than the window, is
  never read again. `refresh_window_days` and `refresh_every_minutes`
  change it.
- **A DM closed in the account's Slack sidebar is checked once a day,
  so its new messages, edits and deletions can be up to a day late.**
  Cause: `client.counts` names only conversations open in the sidebar,
  and Slack's search cannot prove a DM empty. Slack reopens a DM when a
  message arrives, and the next sync reads it; one closed again before
  that sync waits for the daily check. A closed DM is walked on the
  first sync that finds it closed and then once a day; between those
  checks it is not read at all, refresh window included. Nothing
  changes it.
- **An archived channel is read once and never again while it stays
  archived.** Cause: Datalib's implementation (archived channels take no
  new messages, and `client.counts` rarely lists them). If Slack
  unarchives it, the next sync reads it as usual.
- **A deleted top-level message is dropped from the copy only if it was
  posted within the last 30 days; an older deletion is never noticed.**
  Cause: the API. Slack keeps no record of deletions; a message just
  stops being listed, so Datalib can only see a deletion by re-reading
  the stretch (the refresh window). A deleted root that had replies is
  the exception: Slack leaves a stand-in from `USLACKBOT` (subtype
  `tombstone`, "This message was deleted.") at its place, which
  replaces the copy when the root is read again, and the replies stay.
  A root that goes takes its stored replies with it.
  `refresh_window_days` changes how far back.
  `when_deleted_upstream` is not offered: a deletion that is seen is
  always copied (the store's history keeps the old row).
- **A deleted reply is noticed only while its root is inside the
  refresh window, or once someone posts in that thread.** Cause: as for
  reply edits above. Deleting a reply lowers the root's `reply_count`,
  but the root is listed again only by a re-read of the refresh window;
  outside it, the search for new replies looks only for replies newer
  than the one already held.
- **A new reply to an old thread arrives at least 30 minutes after it
  was posted.** Cause: Datalib's implementation. A root older than the
  refresh window is never listed again, so new replies to it are found
  with Slack's `search.messages`, which Datalib asks only for replies
  posted more than 30 minutes before the sync (Slack indexes a reply a
  little after it is posted). A token that may not search gets a
  `listing:search.messages` problem, and then a new reply to a root
  inside the refresh window is found only when the window is re-read
  (`refresh_every_minutes`), and one to an older root not at all.
- **Nothing older than `since` is read.** Cause: Datalib's
  implementation. Unset, `since` is the whole history, and a first sync
  of a big workspace then takes hours. Moving `since` earlier later reads
  the gap once; moving it later, or an offset sliding forward, deletes
  nothing.
- **Some content is not captured.** Slack Lists (the session token is
  refused `slackLists.*`); files hosted outside Slack (for example a
  linked Google Drive file) and deleted files, which carry no bytes to
  fetch; file bytes when `media = false`; file bytes over
  `common.blob_size_limit_bytes`, until you
  right-click the "not downloaded" file and choose **Fetch this file**,
  which has the next sync fetch that one file; custom emoji pictures
  when `custom_emoji = false`; link-preview pictures. Turning `media`
  on, or raising the size limit, has the next sync fetch the files
  left out without reading any channel again.
  Profiles change in the copy at most every `list_every_hours`; a
  bot's name is asked once and not again.
- **With `scope = "involves_me"`, a channel where nothing mentions the
  account, is posted by it, or says `@here` / `@channel` is not read at
  all, and a read channel starts only `context_before` before the
  oldest such message (and, with `context_after`, stops that long after
  each).** Cause: Datalib's implementation, through
  Slack search. Measured on one account over 14 days: 103 of 104
  involving messages were found; the one missed was the account's own
  "joined the channel" notice, which search does not list. Mentions of
  a user group the account is in are not searched for. A search that
  fails fails the sync. DMs are read as with the default scope.
- **How far the account has read a followed thread is only as fresh as
  that thread's last reply.** Cause: the read mark comes on the thread
  read, which happens only when a new reply arrives. A conversation's
  own read mark comes from `client.counts` on every sync.

### Reading the copy

One rendered document is one thread: a top-level message and all its
replies; a message no one replied to is a thread of one. Its nodes
are one `Slack Thread` per document, one `Slack Message` per
message and one `Slack Reaction` per reaction; the workspace, and the
channel or DM, are places the threads sit in (`Slack Workspace`,
`Slack Channel`, `Slack DM`). Every DM and group DM of a workspace sits
under one place of its own, `DMs` (`Slack DMs`), which has no record in
Slack. Everyone Slack lists in the workspace has a `Contact` card, with
their names, email where Slack gives it, title and avatar's address,
under the workspace's `People` place (kind `People`), which has no
record in Slack either. No time series. A thread's document says "N
not mirrored yet" while Slack counts replies the copy does not hold.

## The raw store

Slack's objects are kept as its API returned them: `payload` is the
user, bot, channel or message JSON from `users.list`, `bots.info`,
`conversations.list`, `conversations.history` and
`conversations.replies`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a workspace (team) id `T…` | `workspaces.id`, and `team_id` on users and messages |
| a user id `U…` | `users.id`, `messages.user_id` |
| a bot id `B…` | `bots.id`, and `bot_id` in a message's payload |
| a conversation id `C…`, `D…`, `G…` | `channels.id`, `messages.channel_id` |
| a message's `ts` in a conversation | `messages.ts`; the row's `id` is `<team id>#<channel id>#<ts>` |
| a thread (its root's `ts`) | `messages.thread_key`, equal to the root's `messages.id` |
| a file id `F…` | `slack_attachments.name` |

**A message's permalink**, as Slack's `chat.getPermalink` builds it: on
the workspace's own host, and for a reply, with the thread it is in.

```sql
SELECT m.id,
       rtrim(w.team_url, '/') || '/archives/' || m.channel_id
         || '/p' || replace(m.ts, '.', '')
         || CASE WHEN m.thread_ts IS NOT NULL AND m.thread_ts != m.ts
                 THEN '?thread_ts=' || m.thread_ts || '&cid=' || m.channel_id
                 ELSE '' END AS permalink
  FROM messages m JOIN workspaces w ON w.id = m.team_id;
```

`workspaces.self_user_id` is the account the mirror signs in as, which
is how to tell "me" from everyone else. A direct message is a
`channels` row with `is_dm = 1`; `dm_user_ids` lists who is in it.
`channels` holds every channel Slack listed, archived ones
(`is_archived = 1`) too, whether or not their messages are mirrored.

**Threads.** `is_top_level = 1` is set on **every top-level
message**, whether anyone replied or not; a reply has 0. Every message,
root or reply, has `thread_key` set to the `id` of the top-level
message it belongs under, so `WHERE thread_key = <root id>`
gives a whole thread, root included. A reply that was also sent to the
channel is stored as a reply. A root's payload carries Slack's
`reply_count` and `latest_reply`; the mirror holds every reply up to
`latest_reply` when the root's `threads_bookkeeping.held_version` is
`<latest_reply>/<reply_count>` from that payload (`12604001100.001100/3`),
so a deleted reply, which lowers the count, moves it too.

**What has been mirrored: `coverage`.** "No messages in this channel
on Tuesday" and "Tuesday was never fetched" look the same in
`messages`. The `coverage` table tells them apart. Each row is a
stretch of one conversation that the download has walked: everything
Slack listed in it is stored.

- Scope `history:<channel id>` covers top-level messages, and the
  replies also sent to the channel, from `conversations.history`.
- Scope `replies:<channel id>` covers the stretches whose new replies
  the download has searched for (a reply to an old root is found this
  way).
- Scope `involving:<search>` (with `scope = "involves_me"`) covers the
  stretches of time one search for messages that involve the account
  has searched, across the whole workspace.
- `lo` and `hi` are `ts` values left-padded with zeros to 19
  characters (`001712345678.123456`), so they sort as times do. Both
  ends are inside the stretch.

A conversation's history reaches back to the source's `since` (to its
first message when the config sets none) and up to the newest top-level
message the last walk saw. With `scope = "involves_me"`, a channel's reaches back
only to `context_before` ahead of the oldest message that involves the
account, and a channel where nothing does is not walked at all. A conversation walked and found empty has one row with
`lo = hi`, the point the walk began.

**`hi` is not a time, and a stored message can lie past it.** It stays
put through any number of walks that find nothing new, and a reply newer
than the channel's last top-level message is stored above it. When the
download last looked is in `coverage_checked`: at `checked_at_utc`, Slack
had no top-level message in that conversation newer than its spans,
because a walk reached the top or `client.counts` showed nothing newer
(`client.counts` skips a join or leave notice, which the next walk picks
up). The time is when the sync was asked for, before the walk began, so it errs early. A
conversation that fell behind keeps its older time: a DM closed in the
sidebar between its daily checks, a walk that failed, a sync stopped
before reaching it. With `context_after` set, a stretch has a top of its
own and says nothing about the present, so there is usually no row.

So, for what `conversations.history` would list: a `ts` inside a
`history:` span is mirrored. One past every span and no later than
`checked_at_utc` is mirrored too, there being no top-level message there.
Anything else, ask Slack.

```sql
WITH q(scope, ts, key) AS (
  SELECT 'history:' || :channel, :ts, substr('0000000000000000000' || :ts, -19))
SELECT EXISTS (SELECT 1 FROM coverage c, q
                WHERE c.scope = q.scope AND c.lo <= q.key AND q.key <= c.hi)
    OR EXISTS (SELECT 1 FROM coverage_checked k, q
                WHERE k.scope = q.scope
                  AND CAST(q.ts AS REAL) <= unixepoch(k.checked_at_utc)
                  AND q.key > COALESCE(
                        (SELECT max(hi) FROM coverage WHERE scope = q.scope), ''));
```

This does not say a thread's replies are held; that is the root's
`threads_bookkeeping.held_version` against its `latest_reply` and
`reply_count` (above).

**Set aside from the payload** (in `volatile_payload`): a user's
`updated` and `profile.status_*`, `profile.huddle_*`; a bot's
`updated`; a channel's
`updated` and `num_members`; a message's `subscribed` and the
`block_id` of each block; everything in `channel_read_states` but
`last_read`, which is in `read_marks`.

A problem with a channel's history is keyed by the conversation's
name, not its id: `listing:conversations.history <name>`.

### Is the copy complete?

Run each against `<data_root>/<id>/ingest/entities.doltlite_db` with
`datalib-doltlite -readonly`.

1. **The last sync's outcome.** `ok` means it ran to its end (what
   failed along the way is in `problems`); `partial` means it stopped
   early.

   ```sql
   SELECT run_id, started_at_utc, status, summary FROM sync_runs
    ORDER BY run_id DESC LIMIT 1;
   ```

2. **What failed.** Prefixes that mean part of the copy is missing:
   `listing:conversations.list` (the channel list is stale),
   `listing:conversations.history <name>` (that conversation's newest
   history was not read), `listing:search.messages` (new replies to old
   threads may be missing), `threads:<team>#<channel>#<ts>` (that
   thread's replies were not read), `slack_attachments:<id>` with
   reason `fetch_failed` (a file's bytes are missing) or
   `over_size_limit` (skipped on purpose), `users:<id>` and `bots:<id>`
   (a name is missing), `silent:channels` (every channel read came back
   empty: check `since` and `channels`), `config:channels:<name>` and
   `config:dm_conversations:<id>` (a name in the config matches nothing).
   A call Slack refuses this token (`client.counts`, `saved.list`,
   `emoji.list`) is not a problem row: its refusal is the
   `sync_scope_state` row `slack:sweep:refused:<method>`, the download's
   log says what the copy goes without, and it is asked again a week
   later.

   ```sql
   SELECT severity, reason, scope_key, sample FROM problems
    WHERE severity IN ('error', 'warning')
    ORDER BY severity, scope_key;
   ```

3. **Threads owed.** A thread is held when its sidecar has a landed
   fetch at the root's current `latest_reply` and `reply_count`. The query agents use is
   right, as the download computes it; grouped by conversation it also
   names where they are. It counts threads in every stored conversation,
   including ones no longer mirrored (a channel taken out of `channels`),
   which the download no longer reads.

   ```sql
   SELECT m.channel_id, c.name, count(*) AS threads_owed
     FROM messages m
     LEFT JOIN threads_bookkeeping b ON b.id = m.id
     LEFT JOIN channels c ON c.id = m.channel_id
    WHERE m.is_top_level = 1
      AND json_extract(m.payload, '$.reply_count') > 0
      AND (b.fetched_at_utc IS NULL
           OR b.held_version IS NOT
                json_extract(m.payload, '$.latest_reply') || '/' ||
                json_extract(m.payload, '$.reply_count'))
    GROUP BY m.channel_id;
   ```

   It cannot see a reply Slack has that the stored root does not know
   of yet; those are found by the reply search, so also check for a
   `listing:search.messages` problem.

4. **Replies missing from a thread**, as the document's "not mirrored
   yet" line counts them:

   ```sql
   SELECT m.id,
          json_extract(m.payload, '$.reply_count') AS listed,
          (SELECT count(*) FROM messages r
            WHERE r.thread_key = m.id AND r.is_top_level = 0) AS held
     FROM messages m
    WHERE m.is_top_level = 1
      AND json_extract(m.payload, '$.reply_count') >
          (SELECT count(*) FROM messages r
            WHERE r.thread_key = m.id AND r.is_top_level = 0);
   ```

5. **Files without bytes, and authors not yet named.** With `media`
   on, a `slack_attachments` row with no `blake3` is owed, unless a
   `problems` row says it is over the size limit. A file over the limit
   that a person asked for in the app (**Fetch this file** on its
   placeholder in a document) is downloaded by the next run whatever
   its size.

   ```sql
   SELECT (SELECT count(*) FROM slack_attachments WHERE blake3 IS NULL) AS files_owed,
          (SELECT count(*) FROM users WHERE payload IS NULL) AS users_unnamed,
          (SELECT count(*) FROM bots WHERE payload IS NULL) AS bots_unnamed;
   ```

6. **Conversations never read.** A mirrored conversation with no
   `history:` coverage has not been walked yet. For the default scope
   (joined, open channels):

   ```sql
   SELECT c.id, c.name FROM channels c
    WHERE c.is_dm = 0 AND c.is_member = 1 AND c.is_archived = 0
      AND NOT EXISTS (SELECT 1 FROM coverage v WHERE v.scope = 'history:' || c.id);
   ```

   Whether a given message time is covered is the `coverage` /
   `coverage_checked` query in the existing raw-store section.

### `workspaces`

One row per Slack workspace the account signs in to.

| column | what it holds |
|---|---|
| `id` | the team id, `T…` |
| `payload` | Slack's `auth.test` answer |
| `team_name` | the workspace's name |
| `team_url` | its URL (`https://<name>.slack.com/`) |
| `self_user_id` | the account's own user id |

### `users`

One row per person or bot the download has seen. A row with a NULL
`payload` is an author a stored message named before any listing did;
the next sync asks `users.info` for it.

| column | what it holds |
|---|---|
| `id` | the user id, `U…` |
| `payload` | Slack's user object |
| `team_id` | the workspace it belongs to |
| `name` | the handle |
| `real_name` | the full name |
| `display_name` | the name Slack shows, when they set one |

### `bots`

One row per bot a stored message names: an app or an integration,
which posts with a `bot_id` and often no user, so its messages do not
carry its name. A row with a NULL `payload` has not been looked up yet;
the next sync asks `bots.info` for it.

| column | what it holds |
|---|---|
| `id` | the bot id, `B…` |
| `payload` | Slack's bot object, from `bots.info` |
| `name` | the bot's name |

A message's author, then, is `users` by `messages.user_id` for a
person, and for a bot the payload's `username` (an integration's name
for that message), else its `bot_profile.name`, else `bots.name` by its
`bot_id`.

### `channels`

One row per conversation: public or private channel, DM or group DM.

| column | what it holds |
|---|---|
| `id` | the conversation id |
| `payload` | Slack's conversation object |
| `name` | the channel's name, without `#`; NULL for most DMs |
| `is_member` | 1 if the account is in it |
| `is_archived` | 1 if it is archived |
| `is_dm` | 1 for a DM or a group DM, 0 for a channel |
| `dm_user_ids` | who is in a DM, comma-separated, the account included in a group DM; NULL for a channel |

### `messages`

One row per message, top-level or reply.

| column | what it holds |
|---|---|
| `id` | `<team id>#<channel id>#<ts>` |
| `payload` | Slack's message object |
| `team_id` | the workspace |
| `channel_id` | the conversation |
| `ts` | Slack's `ts`, as text |
| `thread_ts` | the root's `ts` for a reply or a root with replies; NULL for a message no one replied to |
| `thread_key` | the `id` of the top-level message it belongs under (its own `id` for a top-level message) |
| `is_top_level` | 1 for every top-level message, 0 for a reply |
| `user_id` | who posted it; NULL for some bot and system messages |

### `threads`

One row per thread whose replies the download has read. How far it
read is `held_version` on `threads_bookkeeping`: the root's
`latest_reply` and `reply_count` when it last read the thread whole,
written `<latest_reply>/<reply_count>`.

| column | what it holds |
|---|---|
| `id` | the root message's `id` |

### `slack_attachments`

Which files each message carries, and where their bytes are in
`blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<message id>#<file id>` |
| `owner_id` | the `messages.id` |
| `name` | Slack's file id, `F…` |
| `blake3` | the `cas_objects.blake3` holding the bytes; NULL until they are stored, or when `media` is off or the file is over the size limit and nobody asked for it |

### `custom_emoji`

One row per custom emoji the workspace has listed (`emoji.list`), kept
when the workspace later deletes it.

| column | what it holds |
|---|---|
| `id` | the emoji's name, without colons |
| `payload` | `{"name": …, "value": …}`: the name and what `emoji.list` gave for it |
| `url` | where Slack serves its image; NULL for an alias |
| `alias_for` | the name it is another name for, custom or standard; NULL for an image |

### `custom_emoji_images`

Each custom emoji's image, and where its bytes are in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<name>#<url>` |
| `owner_id` | the `custom_emoji.id` |
| `name` | the image's address, `custom_emoji.url` |
| `blake3` | the `cas_objects.blake3` holding the image; NULL until it is fetched |

### `channel_read_states`

The account's state in each mirrored conversation, from
`client.counts`. How far it has read is in `read_marks`; the rest is in
`channel_read_states_bookkeeping.volatile_payload`: `latest`,
`updated`, `history_invalid`, `has_unreads`, `mention_count`. Every one
of those moves whenever a message arrives, so all of them are volatile
and the row itself holds only the conversation id: what this table is
for is its sidecar.

| column | what it holds |
|---|---|
| `id` | the conversation id |
| `payload` | `{"id": …}` only |

### `read_marks`

How far the account has read: each mirrored conversation, and each
thread it follows.

| column | what it holds |
|---|---|
| `id` | the conversation id, or a thread's `{team}#{channel}#{ts}` |
| `read_through` | the `ts` of the last message read |
| `read` | NULL; Slack marks nothing message by message |
| `muted` | NULL; the download does not ask |

### `bookmarks`

The links and pinned items in a conversation's header bar.

| column | what it holds |
|---|---|
| `id` | Slack's bookmark id |
| `payload` | Slack's bookmark object |
| `channel_id` | the conversation it is in |

### `saved_items`

The account's "Saved for later" list: in progress, completed and
archived. A saved message is a pointer to it, not a copy.

| column | what it holds |
|---|---|
| `id` | `<item type>#<item id>#<ts>` |
| `payload` | Slack's saved-item object |
| `item_type` | what was saved (`message`, …) |
| `item_id` | the conversation (or file) it is in |
| `ts` | the saved message's `ts`, when it is a message |

### `involving`

With `scope = "involves_me"`: each message a search listed as
involving the account, one row per search that found it. A row is a
pointer to the message, not a copy; the message itself is in
`messages` once its channel is walked.

| column | what it holds |
|---|---|
| `id` | `<search>#<team id>#<channel id>#<ts>` |
| `payload` | `ts`, `channel.id` and `permalink` from the search match |
| `query` | which search found it: `mention`, `from_me`, `here` or `channel` |
| `channel_id` | the conversation it is in |
| `ts` | the message's `ts` |
| `thread_ts` | the root's `ts` when it is in a thread (its own for a root); NULL otherwise |

### `coverage`

The stretches of each conversation the download has walked (above).

| column | what it holds |
|---|---|
| `scope` | `history:<channel id>`, `replies:<channel id>` or `involving:<search>` |
| `lo` | the oldest `ts` in the stretch, zero-padded to 19 characters |
| `hi` | the newest `ts` in the stretch, the same way |

### `coverage_checked`

When each conversation's history was last known to hold everything
Slack listed (above). No row means it never has been.

| column | what it holds |
|---|---|
| `scope` | `history:<channel id>` |
| `checked_at_utc` | when, in UTC |
| `tz_offset` | the offset for that stamp |
