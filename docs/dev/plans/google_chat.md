# Google Chat as a source, synced through its API

**Status: built, not landed (2026-12-09).** The source is on branch
`claude/google-chat-incremental-sync-6a8f25`; what it does is in
`datalib/backend/etl/providers/google_chat/INGEST.md`, which this plan
yields to. Latchkey's `google-chat` service and Detent's `google-chat-*`
schemas are on branches `claude/google-chat` in those two repos, not yet
released, so `latchkey_pinned_test` fails until a latchkey release with
the service is pinned. The facts below were measured on 2026-12-09
against one Workspace account holding five direct messages, signed in
with read-only scopes.

## Signing in

`latchkey auth browser-prepare google-chat` makes a `Latchkey-chat` Cloud
project, enables `chat.googleapis.com`, configures a Chat app in it and
creates an OAuth client. The wizard signs in with these scopes, all
read-only, which go into `LOGIN_SCOPES`:

1. `chat.spaces.readonly`
2. `chat.messages.readonly`
3. `chat.memberships.readonly`
4. `chat.messages.reactions.readonly`

Only Workspace accounts can use the API; a consumer `@gmail.com` account
cannot.

## What Google offers

- **The spaces**: `GET /v1/spaces` lists every space the person is in,
  direct messages included, each with a `lastActiveTime`.
- **The messages**: `GET /v1/{space}/messages` lists a space's messages.
  It takes `filter=createTime > "<stamp>"`, which picks up new messages
  without listing old ones, and `showDeleted=true`.
- **The members**: `GET /v1/{space}/members`.
- **The changes**: `GET /v1/{space}/spaceEvents` lists what happened in a
  space: messages created, edited and deleted, reactions, membership
  changes. It reaches back 28 days and no further, and its `filter` must
  name the event types it wants.
- **A Chat app is required for the changes.** Without one configured in
  the OAuth client's project, `spaceEvents` answers 404 "Google Chat app
  not found", read-only scopes or not, although Google's page on
  configuring the API says reading needs none. Spaces, messages and
  members answer without one. `browser-prepare` configures it.

## A direct message with a deleted account

When the other person's Workspace account has been deleted, the direct
message is still listed and its messages still read:

- `GET /v1/spaces` lists it with an empty `membershipCount` (`{}`).
- `GET /v1/{space}/messages` answers 200. The deleted person's messages
  carry `sender.displayName: "Deleted User"`, `type: "HUMAN"` and a
  `users/<number>` name that nothing else resolves: the People API
  answers 404 for it.
- `GET /v1/{space}`, `GET /v1/{space}/members` and
  `GET /v1/{space}/spaceEvents` answer 403 "Permission denied … or the
  resource doesn't exist".
- Google Chat's own web page for it shows "Deleted User" and never loads
  the messages.
- **Takeout leaves it out.** A Takeout export of the same account, made
  more than two years after the message was sent, has no folder for this
  direct message, although it has one for each direct message that was
  active by then. Takeout and the API name a direct message by the same
  id (`Groups/DM <id>` and `spaces/<id>`), so the absence is not a
  renaming.

So the API is the only way left to read such a conversation, in Google's
own app or in an export.

So a 403 on `spaceEvents` for a listed space is not a failure: the source
keeps the space, lists its messages instead of reading its changes, and
writes no problem row for it.

## What the source must have

1. **Its `INGEST.md`** states every fact in the two sections above, the
   deleted-account case in full.
2. **Its TNG fixture** has a direct message with a deleted account:
   Tasha Yar's account is deleted, and her one message to Picard stays
   readable, sent by "Deleted User", while the space's details, members
   and events answer 403. The recorded HTTP replies cover all four
   answers.
3. **Incremental sync** reads each space's changes when its last run is
   less than 28 days old and the space answers `spaceEvents`, and lists
   its messages otherwise.

## Design

The source is a `google_chat` group whose `ingest` step runs `datalib-step
run ingest google_chat` and signs in through latchkey's `google-chat`
service. It is built like the Discord source (`providers/discord`): three
crates, the same store rules, the same walk.

**The store** (`<group>/ingest/entities.doltlite_db`), every table
`(id, payload)` with a `_bookkeeping` sidecar:

| table | key | holds |
|---|---|---|
| `spaces` | `spaces/<id>` | each space as listed |
| `members` | `spaces/<id>/members/<id>` | who is in a space, with their email |
| `users` | `users/<id>` | each sender as a message names them |
| `messages` | `spaces/<id>#<createTime key>#<message id>` | messages |
| `google_chat_attachments` | `<message key>#<attachment name>` | the edge from a message to an uploaded file's bytes |
| `coverage` | scope, `lo` | what has been read |

A message key holds its `createTime` as microseconds since 1970, padded
to 20 digits, so a space's messages are one range of the table in the
order they were sent, as Discord's snowflakes make them. The same number
is what the walk's spans are made of.

**A run:**

1. Lists the spaces (`GET /v1/spaces`, paged), chosen by `spaces` in the
   config (names, display names or links; every space when absent).
   Each listing names the space's `lastActiveTime`, its newest message.
2. Lists each chosen space's members when that is due
   (`list_every_hours`, 6), and whenever the change feed reports a
   membership change. A 403 is the deleted-account case: no problem.
3. Walks what each space owes of its history, newest first across every
   space, with `filter=createTime > lo AND createTime <= hi` and
   `orderBy=createTime desc`, 100 a page, following `pageToken`. A
   space whose `lastActiveTime` is held costs no request. The walk is
   Discord's `walk.rs`, over microseconds instead of snowflakes.
4. Reads each space's changes since the last time it read them
   (`spaceEvents`, scope `events:<space>` in `coverage`), when the
   space's `lastActiveTime` moved or `refresh_every_minutes` (360) has
   passed:
   - a message created or updated: its payload is in the event, and
     replaces the stored one;
   - a message deleted: the stored one goes, with its files' edges;
   - a reaction created or deleted: the message is read again
     (`GET /v1/{message}`), once however many reactions it got;
   - a membership change: the members are listed again.

   When the last read of the changes is more than 28 days old, or the
   space answers 403, the run re-reads the space's messages from where
   the changes were last read up to now instead: a message stored in
   that stretch and not returned was deleted. A space read for the
   first time has its changes covered up to the time its walk read its
   newest message.
5. Fetches the uploaded files of the messages it stored
   (`GET /v1/media/{resourceName}?alt=media`) into the blob CAS, when
   `media` is on (default). A Drive file a message links is kept as its
   Drive id and a link, not fetched: that needs Drive's scope.

**Render** uses chat-common, and draws a space as a Takeout's Google Chat
is drawn: one document per space, group chat or direct message, its
messages in time order. A reply in a thread (`threadReply`) points at the
thread's first message through `reply_to`, and says whose thread it is in.
chat-common has no layout that nests replies under their parent; a
document per thread, as Slack's channels have, is left for later.

A sender is named by their membership's `displayName` and linked by their
membership's `email` (an `email:` handle); a sender with no membership, the
deleted account among them, keeps the name Google gives it ("Deleted
User") and no handle. A space with no name is named after its members, or,
where it lists none, after who wrote in it. Reactions come as
`emojiReactionSummaries`, an emoji and a count with no reactor, drawn as
Slack draws a count-only reaction. Each member with an address gets a card
under the source's `People`.

How a run's events, re-reads and prunes are kept follows what the other
sources do:

- The span of events read is a `coverage` span (`events:<space>`), as
  Slack's reply search keeps the times it searched; nothing in
  `sync_scope_state`. Each page of events is applied, and its span
  covered, in one transaction.
- A deleted message goes with its files' edges
  (`prune::delete_owned_in_tx`), as Discord's `prune_messages` does.
- A re-read of a stretch covers `events:<space>` over it only once the
  stretch has been read to its end.

**Not in the first version:** custom emoji pictures, read state, pins,
space sections, an organization's directory (who a `users/<id>` is when
no membership says), and Drive files' bytes.
