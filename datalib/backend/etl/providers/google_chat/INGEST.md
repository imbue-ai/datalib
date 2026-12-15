# Google Chat ingest

The ingest step of a `google_chat` group copies what one Google
Workspace account can read in Google Chat into
`<data_root>/<group>/ingest/entities.doltlite_db`, with the blob CAS
beside it: its spaces, group chats and direct messages, who is in each,
their messages, and the files people uploaded to them. How to sign in,
what is left out (Google Talk chats from before 2013 among it), and
each table's columns are on the source's page,
[`docs/user/sources/google_chat.md`](../../../../../docs/user/sources/google_chat.md)
(`datalib-step help google_chat`); this file is how the download works.
What becomes of the rows is in
[`../google_chat_render/TRANSLATE.md`](../google_chat_render/TRANSLATE.md).
Google Talk chats kept by Gmail are the `email` source's
(`email/INGEST.md` §"Google Talk chats").

## Signing in

Every request goes out as `latchkey curl` through latchkey's
`google-chat` service ([`latchkey.md`](/docs/dev/latchkey.md)), which
puts the account's OAuth token on it.

`latchkey auth browser-prepare google-chat` makes a Cloud project,
turns on `chat.googleapis.com`, configures a Chat app in it (below) and
creates an OAuth client. `latchkey auth browser google-chat` then signs
in with four scopes, all read-only:

1. `chat.spaces.readonly`
2. `chat.messages.readonly`
3. `chat.memberships.readonly`
4. `chat.messages.reactions.readonly`

The account's name (the page's `account` table) comes from latchkey:
`latchkey services info google-chat --offline` reads only latchkey's
own store, and a browser sign-in's address is what latchkey read from
Google's OpenID userinfo.

**The change feed needs a Chat app.** Without one configured in the
OAuth client's project, `spaceEvents` answers 404 "Google Chat app not
found", read-only scopes or not. Spaces, members and messages answer
without one. `browser-prepare` configures it: a name, a description, interactive
features off. Without it, see [Edits, reactions and
deletions](#edits-reactions-and-deletions).

## API surface used

`https://chat.googleapis.com/v1`, every one a `GET` (`src/ingest/api.rs`):

| Endpoint | Purpose |
|---|---|
| `/spaces` | every space, group chat and direct message the account is in |
| `/spaces/{id}/members` | who is in a space, with their name and address, and who is invited and has not joined (`showInvited=true`: Google leaves them out unless asked) |
| `/spaces/{id}/messages` | a page of a space's messages, newest first, `filter=createTime < "…"` |
| `/spaces/{id}/messages/{id}` | one message, read again after its reactions changed |
| `/spaces/{id}/spaceEvents` | what changed in a space between two times |
| `/media/{resourceName}?alt=media` | the bytes of a file a person uploaded |

## The store

Every table is `(id, payload)` plus a `<table>_bookkeeping` sidecar.
A message's key holds its `createTime` as microseconds since 1970,
padded to 20 digits, so a space's messages are one range of the table in
the order they were sent. The walk's spans are made of the same number.

**The account** is read every run and replaces the one before
(`datalib_etl::account`). With no name to take (latchkey holds no
credential for `google-chat`, or several and the source names none)
no row is written, and the run goes on without it.

**What is kept out of the content.** Google fills in a person's name of
the moment wherever it names them, and may sign a file's links anew, so
those fields go to the sidecar's `volatile_payload`; the lists are in
`src/ingest/schema_raw.rs`, and the page names them.

## A direct message with a deleted account

When the other person's Workspace account has been deleted, the direct
message is still listed, and its messages are still read, but nothing
else about it is:

- `/spaces` lists it with an empty `membershipCount` (`{}`).
- `/spaces/{id}/messages` answers 200. The deleted person's messages
  carry `sender.displayName: "Deleted User"`, `type: "HUMAN"` and a
  `users/<number>` name that nothing resolves: the People API answers
  404 for it.
- `/spaces/{id}`, `/spaces/{id}/members` and `/spaces/{id}/spaceEvents`
  answer 403 "Permission denied to perform the requested action on the
  specified resource or the resource doesn't exist."
- Google Chat's own web page for it shows "Deleted User" and never loads
  the messages.
- **Takeout leaves it out**: an export of the same account has no folder
  for it. Takeout and the API name a direct message by the same id
  (`Groups/DM <id>` and `spaces/<id>`), so the absence is not a
  renaming.

The download treats the 403s as the answer they are: no `members` rows
and no problem, and the space's recent messages read again in place of
its changes.

## What a run still owes

Nothing in the store is a cursor, and nothing is marked done
([listed minus held](/docs/dev/data_architecture_ingestion.md#what-is-left-to-fetch-listed-minus-held)).

| Kind | Wanted | Held | Owed |
|---|---|---|---|
| a space's messages | everything from `since` up to its `lastActiveTime`, as listed | `coverage` spans of scope `history:<space>` | the gaps |
| a space's changes | every change since its messages were read | `coverage` spans of scope `events:<space>` | from the top of those spans to five minutes before the run started |
| a space's members | the members as listed | the time they were last listed (`sync_scope_state`) | a new listing every `list_every_hours` (6), or after the change feed reports a membership change |
| a file | an edge, written with its message | the edge's `blake3` | an edge with none, when `media` is on |

A run, in order:

1. Reads which latchkey account it signs in as, then lists the spaces,
   and each space's members when they are due.
2. Walks what each space owes of its messages, newest first across
   every space, 100 a page: a run cut off part way has the newest of
   the account. A space whose `lastActiveTime` is covered costs no
   request. A page is stored with the people it names, the edges of its
   files and the stretch of time it shows read whole, in one
   transaction, and its files are fetched right after it, three at a
   time.
3. Reads each space's changes since the last time they were read
   ([Edits, reactions and deletions](#edits-reactions-and-deletions)).
4. Fetches the files an earlier run left owed.

A space read for the first time has its changes covered up to the time
its walk read its newest page, so its feed is first asked for on the
next run.

`tests/google_chat_tests/interrupt.rs` cuts a run off at every request,
from an empty store and from an earlier one, and requires the next run
to end where an uninterrupted one does.

**Files.** A file is downloaded and then judged against
`common.blob_size_limit_bytes` (the page says why and what it costs).
A file whose download breaks five times in a row fails alone, is a
problem on it, and is owed again next run.

## Edits, reactions and deletions

Google lists a space's changes for 28 days (`spaceEvents`), and the
download reads them: a space's changes are read when its
`lastActiveTime` moved past where they were last read, or
`refresh_every_minutes` (360) has passed. Each page of changes is
applied, and its span covered, in one transaction:

- a message created or edited: the event holds it whole, and it
  replaces the stored one;
- a message deleted: the stored one goes, with its files' edges;
- a reaction added or removed: the message is read again, once however
  many reactions it got;
- a membership change: the members are listed again.

**When the changes cannot be read**, the space's messages are read
again instead, from a week (`REREAD_BEFORE`) before where its changes
were last read, up to now, and a stored message in that stretch that
the read does not return was deleted. That happens:

- when the changes were last read more than 27 days ago, past what
  Google keeps (a run is given a day's margin);
- for a space that refuses its feed, as a direct message with a deleted
  account does;
- for every space, when the project has no Chat app.

History keeps what a deletion took
([`doltlite.md`](/docs/dev/doltlite.md)).

## When part of a sync fails

A listing that fails is a `listing:` row (the page lists them) and the
sync goes on; what it did not read is owed next run. One that asking
again would be answered the same (403, 404) is a warning. A refused
credential ends the run, and so does the shared HTTP layer giving up on
Google after waiting out 429s and retrying 5xx answers.

## A message's syntax is not chosen

Google writes `formattedText` in markdown or in Chat's own markup,
whichever the project's Chat app is set to, and a message's
`markupSyntax` says which. `messages` takes a `markupSyntax` parameter
and `spaceEvents` does not, so a store can hold both whatever was asked
for.

## Checked against the live API

Against one Workspace account holding a few direct messages, signed in
with the four read-only scopes:

- Asked for no `markupSyntax`, `messages` answers in markdown, wrapped
  at 80 columns, a link's label included, with `!` escaped and a mention
  as `<chat-user data-user="users/…"></chat-user>`. Chat's own markup
  has no escapes and no wrapping.
- An app's membership gives a `name` and a `type` of `BOT`, and no name
  to show.

Not yet seen live: an event of any kind, and so whether an event's
message carries its `markupSyntax`; bold text, a list or a line break
someone typed, in either syntax; a named space and its threads, a
reaction, a 429. Their shapes are from Google's reference.

## Sample data

`tests/fixtures/google_chat_tng/` is Picard's account in the
[TNG corpus](/tests/fixtures/README.md): `world.json`, which says who
is signed in and what the account can see, and so every response a
request about it can get, and the file a message carries. It has a direct message with Tasha
Yar, whose account is deleted: her messages come from "Deleted User",
and the space refuses its members and its changes. Guinan, a guest in
the group chat, has a membership that gives no address. The ship's
computer, an app Picard has a direct message with, has one that gives no
name either.
`tests/fixtures/make_google_chat_fixtures.py` writes it, and its header
lists the cases it covers. A replayed download runs no latchkey, so the
TNG source names Picard's address as its `latchkey_settings.account`. `src/synthesize.rs` turns it into playback
tapes. `tests/google_chat_tests/world.rs` builds smaller accounts for
the walk's own tests, the change feed's among them.
