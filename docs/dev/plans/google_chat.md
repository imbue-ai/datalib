# Google Chat as a source, synced through its API

**Status: proposal (2026-12-09). Nothing in Datalib is built yet.**
Latchkey's `google-chat` service and Detent's `google-chat-*` schemas are
on branches `claude/google-chat` in those two repos, not yet released.
Google Chat reaches Datalib today only through a Takeout export
(`providers/google_takeout/INGEST.md`); this source reads it from the API
instead, and keeps up with it run by run. The facts below were measured
on 2026-12-09 against one Workspace account holding five direct messages,
signed in with read-only scopes.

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
2. **Its TNG fixture** has a direct message with a deleted account. For
   example: Tasha Yar's account is deleted, and her one message to Picard
   stays readable, sent by "Deleted User", while the space's details,
   members and events answer 403. The recorded HTTP replies cover all
   four answers.
3. **Incremental sync** reads each space's changes when its last run is
   less than 28 days old and the space answers `spaceEvents`, and lists
   its messages otherwise.
