# Google Chat (`google_chat`)

## Google Chat

`type = "google_chat"` — Google Chat's API through latchkey (`api`),
signed in as you with read-only access. Copies the spaces, group chats
and direct messages you are in, with the files people uploaded to them.
Each space, group chat and direct message becomes one document. A
[Takeout](google_takeout.md#google-chat-takeout) holds the same messages once, as a
snapshot; this source keeps up with them.

Sign in once in the browser. In the Add source form, **Sign in with
browser** does it; from a terminal, prepare the Google Cloud project
latchkey signs in through, then sign in:

```sh
latchkey auth browser-prepare google-chat
latchkey auth browser google-chat --scopes https://www.googleapis.com/auth/chat.spaces.readonly,https://www.googleapis.com/auth/chat.messages.readonly,https://www.googleapis.com/auth/chat.memberships.readonly,https://www.googleapis.com/auth/chat.messages.reactions.readonly
```

The prepare step also sets up the Chat app Google requires before it
answers the requests for a space's changes (its *events*). Without it a
sync still works, more slowly; see the limitations below.

An empty `api` table copies every space you are in. `spaces` narrows it
to the ones it names, each by name, by `spaces/<id>` or by a pasted
link (`/room/`, `/dm/` or `/space/`). `since` (a day, an RFC 3339
instant, or an offset from the sync such as `"-90d"`) sets how far back
a space is read; unset, the whole of it. `media` (default on) downloads
the files people uploaded. After the first sync, each sync reads only
what changed: a space whose last activity is newer than what the copy
holds has its new messages read, and then its edits, reactions,
deletions and member changes since the last sync, from the space's
events. A quiet space has its events read every 6 hours
(`refresh_every_minutes`, 360 unless set, `0` every sync), and its
members listed every 6 hours (`list_every_hours`, 6 unless set, `0`
every sync).

### Limitations

- **Only a Google Workspace account can be copied.** Cause: the API,
  which a consumer `@gmail.com` account cannot use. Nothing in the
  config changes it.
- **Nothing from before May 2013 is copied.** Cause: the service. The
  oldest message the API gives is from Hangouts' launch. Chats from
  before it, in Google Talk, were kept by Gmail as one message per
  conversation under the label `Chat`; an `email` source reading a
  Takeout of Mail draws each as the chat it holds.
- **A direct message with a deleted account keeps its messages, from
  "Deleted User", and nothing else about it.** Cause: the API. Google
  still lists the space and its messages, each from `users/<id>` named
  "Deleted User", but answers 403 for the space's members and its
  events, and Google Chat's own app shows the space as a spinner. The
  copy keeps the messages, names the sender as Google does, links them
  to no contact, and reads the space's newest messages again in place
  of its events. No problem is recorded: there is nothing to mend. A
  Takeout of the account leaves such a conversation out, so this source
  is the only way left to read it.
- **Edits, reactions and deletions come from a space's events, which
  Google keeps for 28 days.** Cause: the API. A space whose events were
  last read more than 27 days ago, or whose events Google refuses, has
  its messages from a week before that point read again instead; a
  stored message in that stretch that Google no longer returns is
  deleted from the copy (the store's history keeps it). An edit or a
  deletion of a message older than that stretch is not seen.
  `when_deleted_upstream` is not offered.
- **Without the Chat app, every space's changes are found by reading
  its newest messages again.** Cause: the API. Google answers "Google
  Chat app not found" for events unless the OAuth client's project has
  a Chat app configured; `latchkey auth browser-prepare google-chat`
  configures one. Until then each sync records one warning saying so,
  and reads each space's messages again from a week before its changes
  were last read.
- **A quiet space's edits and deletions can arrive up to 6 hours
  late.** Cause: Datalib's implementation. A space with no new message
  has its events read at most every `refresh_every_minutes`; lower it
  to see them sooner.
- **A space you leave, or that is deleted, stays in the copy as it
  was.** Cause: the API stops listing it and says nothing more.
- **Nothing older than `since` is read.** Cause: Datalib's
  implementation. Unset, a space's whole history is read, 100 messages
  a request, one request at a time, so set `since` on a big one.
  Moving `since` earlier, or naming another space, has the next sync
  read only what the copy lacks; turning `media` on has it fetch the
  files left out without reading any space again.
- **Some content is not captured.** Who reacted (only how many: Google's
  message carries a count per emoji, and naming them is a request per
  message); custom emoji pictures; what you have and have not read;
  pins; space sections; cards and widgets an app posted (their text is
  kept); a Drive
  file a message links, which stays a link (reading it needs Drive's
  own sign-in; the [Google Drive](google_drive.md#google-drive) source copies Drive).
  File bytes are not fetched with `media = false`, or for a file over
  `common.blob_size_limit_bytes` (no limit unless set). A file held
  back by the size limit shows as "not downloaded"; right-click it and
  choose **Fetch this file**, and the next sync fetches that one file.
- **A file over the size limit is downloaded again on every sync.**
  Cause: the API, which names no size before it sends the bytes, so
  each sync downloads the file to judge it, then does not store it.
  Raise `common.blob_size_limit_bytes`, or fetch the file by hand as
  above.
- **A sender who left a space, or whose account is deleted, keeps the
  name Google gave their message.** Cause: the API: no membership names
  them, and Google's directory needs another scope.

### Reading the copy

One rendered document is one space, group chat or direct message, its
messages in time order. A reply in a thread says whose thread it is in
and points at the thread's first message. Its nodes are one
`Google Chat Space` per named space, which `channel:` finds by
its name, one `Google Chat` per group chat or direct message, one
`Google Chat Message` per message
and one `Google Chat Reaction` per emoji on a message, for
everyone who chose it together. A space with no name is named after its
members, or where it lists none, after who wrote or is named in it. Every member
with an address has a `Contact` card, with the name and address their
memberships give, under the source's one `People` place (kind
`People`). No time series.

## The raw store

Google Chat's objects are kept as its API returned them, less what
changes from one answer to the next (below): `payload` is the space,
membership, person or message JSON from `/v1/spaces`,
`/v1/spaces/{id}/members`, `/v1/spaces/{id}/messages` and
`/v1/spaces/{id}/messages/{id}`, or from a message event in
`/v1/spaces/{id}/spaceEvents`. The account is the name latchkey gives
the account the sync signs in as.

Every record is named by Google's *resource name*: `spaces/<id>`,
`spaces/<id>/members/<id>`, `users/<id>`,
`spaces/<id>/messages/<id>`. A time is RFC 3339 in UTC, to the
microsecond; a message's key and `coverage` write one as microseconds
since 1970, padded to 20 digits, so they sort as times do.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a space, group chat or direct message | `spaces.id`, `members.space`, `messages.space` |
| the account | `account.id`, `members.member.email` |
| a person | `users.id`, `members.user`, a message's `$.sender.name` |
| a membership | `members.id` |
| a message's name | `messages.name`; the row's `id` is `<space>#<createTime in microseconds, padded to 20 digits>#<message id>` |
| a file a person uploaded | `google_chat_attachments.name`, a message's `$.attachment[*].attachmentDataRef.resourceName` |

**Me** is `account.id`: the name latchkey gives the account you signed
in as, which for a browser sign-in is your address; the Chat API itself
says nothing of who is signed in. Your memberships are the `members`
rows whose `$.member.email` it is, and your messages are the ones whose
sender is that membership's `user`.

**Who wrote a message.** The payload keeps only the sender's `name` and
`type`. Their name and address are on the space's `members` row; the
name Google gave the sender when the message was read is on `users`,
which is all there is for a deleted account ("Deleted User").

```sql
SELECT m.id,
       coalesce(json_extract(b.payload, '$.member.displayName'),
                json_extract(u.payload, '$.displayName')) AS sender,
       json_extract(b.payload, '$.member.email') AS address,
       json_extract(m.payload, '$.text') AS text
  FROM messages m
  LEFT JOIN members b ON b.space = m.space
                     AND b.user = json_extract(m.payload, '$.sender.name')
  LEFT JOIN users u ON u.id = json_extract(m.payload, '$.sender.name')
 WHERE m.space = :space
 ORDER BY m.id;
```

**Threads.** A message's `$.thread.name` names its thread, and a reply
has `$.threadReply` true. The thread's first message is the earliest
with that `thread.name` and no `threadReply`.

**Set aside from the payload** (in `volatile_payload` on the table's
`_bookkeeping` row): a space's `lastActiveTime` and `membershipCount`;
a membership's `member.avatarUrl`; a person's
fields beyond `name`,
`displayName`, `type`, `domainId` and `isAnonymous`; a message's
sender beyond `name` and `type`, and its files' `thumbnailUri` and
`downloadUri`.

### Is the copy complete?

Run each against `<data_root>/<id>/ingest/entities.doltlite_db` with
`datalib-doltlite -readonly`. The download keeps no `held_version` for
messages; what is owed is the part of each space from `since` up to its
newest message that `coverage` does not hold, and its events since they
were last read.

1. **The last sync's outcome.** `ok` means it ran to its end (what
   failed along the way is in `problems`); `partial` that it stopped
   early; `error` that it failed (a refused sign-in ends the run).

   ```sql
   SELECT run_id, started_at_utc, status, summary FROM sync_runs
    ORDER BY run_id DESC LIMIT 1;
   ```

2. **What failed.** Keys that mean part of the copy is missing:
   `listing:messages of <space>` (that space was not read through),
   `listing:changes of <space>` (its events were not read; the next
   sync reads them, or its newest messages again),
   `listing:members of <space>`, `listing:spaces`, `listing:account`
   (`latchkey services info` failed, so this sync could not learn who
   is signed in; the account stored before stays),
   `google_chat_attachments:<id>` with reason `fetch_failed` (a file's
   bytes are missing) or `over_size_limit` (skipped on purpose), and
   `config:spaces:<entry>` (a name in the config matches nothing). One
   `changes` warning saying "Google Chat app not found" means no space's
   events can be read until `latchkey auth browser-prepare google-chat`
   is run again. A space that refuses its members and its events (a
   direct message with a deleted account) records nothing.

   ```sql
   SELECT severity, reason, scope_key, sample FROM problems
    WHERE severity IN ('error', 'warning')
    ORDER BY severity, scope_key;
   ```

3. **Spaces whose newest messages are not read.** A space's last
   activity, as last listed, is `lastActiveTime` in its sidecar; a
   walked space is held up to the top of its `history:` coverage.

   ```sql
   SELECT s.id, json_extract(s.payload, '$.displayName') AS name,
          json_extract(b.volatile_payload, '$.lastActiveTime') AS active,
          (SELECT max(hi) FROM coverage v WHERE v.scope = 'history:' || s.id) AS held_to
     FROM spaces s JOIN spaces_bookkeeping b ON b.id = s.id
    ORDER BY active DESC;
   ```

   Compare `active` with `held_to` read as microseconds since 1970. An
   edit or a reaction moves `lastActiveTime` too, so a space can look
   behind when only its events are owed; the next sync reads them.

4. **Files without bytes.** With `media` on, a row with no `blake3` is
   owed, unless a `problems` row says it is over the size limit. A file
   over the limit that a person asked for in the app (**Fetch this
   file** on its placeholder in a document) is downloaded by the next
   run whatever its size.

   ```sql
   SELECT count(*) AS files_owed FROM google_chat_attachments WHERE blake3 IS NULL;
   ```

### `account`

`id` is the name latchkey gives the account the sync signs in as: the
source's `latchkey_settings.account`, else the one credential `latchkey
services info google-chat --offline` lists, which for a browser sign-in
is the address that signed in. `payload` is `{"latchkey_account":
<that name>}`. With no name to take, there is no row.

### `spaces`

One row per space, group chat and direct message the account is in and
the config copies.

| column | what it holds |
|---|---|
| `id` | `spaces/<id>` |
| `payload` | Google's space object: `displayName` (none for a direct message or a group chat), `spaceType`, `spaceThreadingState`, `spaceHistoryState` |

### `members`

One row per membership of a copied space, as last listed; one the space
no longer lists is deleted. A space that refuses its members (a direct
message with a deleted account) has none.

| column | what it holds |
|---|---|
| `id` | `spaces/<id>/members/<id>` |
| `payload` | Google's membership object: `state`, `role`, `createTime`, and `member`, the person with `displayName` and `email` |
| `space` | the space |
| `user` | the person, `users/<id>`; NULL for a membership of a group rather than a person |

### `users`

One row per person a stored message names as its sender.

| column | what it holds |
|---|---|
| `id` | `users/<id>` |
| `payload` | who they are, as Google named them on a message: `name`, `displayName`, `type`, `domainId`, `isAnonymous` |

### `messages`

One row per message; a message deleted upstream is deleted.

| column | what it holds |
|---|---|
| `id` | `<space>#<createTime in microseconds, padded to 20 digits>#<message id>` |
| `payload` | Google's message object: `text`, `formattedText` in the syntax `markupSyntax` names, `createTime`, `lastUpdateTime`, `thread`, `threadReply`, `attachment`, `annotations`, `emojiReactionSummaries` |
| `space` | the space it is in |
| `name` | `spaces/<id>/messages/<id>`, which an event names it by |

### `google_chat_attachments`

Which files a person uploaded to each message, and where their bytes
are in `blobs.sqlite`. A Drive file a message links has no row.

| column | what it holds |
|---|---|
| `id` | `<message key>#<resource name>` |
| `owner_id` | the `messages.id` |
| `name` | the file's `attachmentDataRef.resourceName`, which `/v1/media/{resourceName}` serves |
| `blake3` | the `cas_objects.blake3` holding the bytes; NULL until they are stored, or when `media` is off or the file is over the size limit and nobody asked for it |

### `coverage`

The stretches the download has read. Scope `history:<space>` is a
stretch of one space's messages: everything Google listed there is
stored. Scope `events:<space>` is a stretch of one space's events:
every change Google reported in it is applied. Both ends are included,
as microseconds since 1970, padded to 20 digits.

| column | what it holds |
|---|---|
| `scope` | `history:<space>` or `events:<space>` |
| `lo` | the start of the stretch |
| `hi` | the end of the stretch |
