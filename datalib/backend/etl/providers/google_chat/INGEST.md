# Google Chat ingest

The ingest step of a `google_chat` group copies what one Google
Workspace account can read in Google Chat into
`<data_root>/<group>/ingest/entities.doltlite_db`, with the blob CAS
beside it: its spaces, group chats and direct messages, who is in each,
their messages, and the files people uploaded to them. The tables and
how to query them are in
[`raw_stores.md`](/docs/user/raw_stores.md#google-chat-google_chat).

Google Chat is also read from a Takeout export
(`providers/google_takeout/INGEST.md`). This source reads the API
instead, and keeps up with it run by run.

Neither reaches back past Hangouts, which Google launched in May 2013:
the oldest message the API or Takeout's Google Chat gives is from
then. Chats from before it, in Google Talk, were kept by Gmail, as one
message per conversation under the label `Chat`. A Takeout of Mail
has them in its mbox (`X-Gmail-Labels: Chat`, each with a
`Message-ID`), and an `email` source draws each as the chat it holds,
one message per line (`email/INGEST.md` §"Google Talk chats").

## Signing in

Every request goes out as `latchkey curl` through latchkey's
`google-chat` service ([`latchkey.md`](/docs/dev/latchkey.md)), which
puts the account's OAuth token on it. Only a Workspace account can use
the API; a consumer `@gmail.com` account cannot.

`latchkey auth browser-prepare google-chat` makes a Cloud project,
turns on `chat.googleapis.com`, configures a Chat app in it (below) and
creates an OAuth client. `latchkey auth browser google-chat` then signs
in with four scopes, all read-only:

1. `chat.spaces.readonly`
2. `chat.messages.readonly`
3. `chat.memberships.readonly`
4. `chat.messages.reactions.readonly`

The Chat API never says who is signed in, so a run takes the name
latchkey gives the account it signs in as: the source's
`latchkey_settings.account` if it names one, else the one credential
`latchkey services info google-chat --offline` lists, which reads only
latchkey's own store. A browser sign-in names its account by the
address that signed in, which latchkey reads from Google's OpenID
userinfo itself.

**The change feed needs a Chat app.** Without one configured in the
OAuth client's project, `spaceEvents` answers 404 "Google Chat app not
found", read-only scopes or not, though Google's page on configuring the
API says reading needs none. Spaces, members and messages answer without
one. `browser-prepare` configures it: a name, a description, interactive
features off. A project prepared before it did answers the run one
`changes` warning saying so, and every space's recent messages are read
again instead of its changes ([Edits, reactions and
deletions](#edits-reactions-and-deletions)) until `browser-prepare` is
run again.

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

Every table is `(id, payload)` plus a `<table>_bookkeeping` sidecar,
keyed by Google's resource names (`spaces/<id>`, `users/<id>`, …).

| table | key | holds |
|---|---|---|
| `account` | the latchkey account's name | who is signed in, as latchkey names them |
| `spaces` | `spaces/<id>` | each space as listed |
| `members` | `spaces/<id>/members/<id>` | who is in a space, with their address |
| `users` | `users/<id>` | each sender, as a message names them |
| `messages` | `spaces/<id>#<createTime>#<message id>` | messages |
| `google_chat_attachments` | `<message key>#<resourceName>` | the edge from a message to an uploaded file's bytes |
| `coverage` | scope, `lo` | what has been read (below) |

A message's key holds its `createTime` as microseconds since 1970,
padded to 20 digits, so a space's messages are one range of the table in
the order they were sent. The walk's spans are made of the same number.

**The account** is keyed by the name latchkey gives it, the address
that signed in for a browser sign-in, and its payload is that name
alone. It is read every run and replaces the one before
(`datalib_etl::account`). With no name to take (latchkey holds no
credential for `google-chat`, or several and the source names none)
no row is written; a `latchkey services info` that fails is a
`listing:account` problem. Either way the run goes on without it.

**What is kept out of the content.** Google fills in a person's name of
the moment wherever it names them, and may sign a file's links anew. So
the sidecar's `volatile_payload` takes (`schema_raw.rs`): a space's
`lastActiveTime` and `membershipCount`; a membership's picture
link; a
message's sender beyond its `name` and `type` (who they are is in
`members` and `users`); a file's `thumbnailUri` and `downloadUri`.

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
- **Takeout leaves it out.** A Takeout export of the same account, made
  more than two years after the last message, has no folder for this
  direct message, though it has one for each direct message active by
  then. Takeout and the API name a direct message by the same id
  (`Groups/DM <id>` and `spaces/<id>`), so the absence is not a
  renaming.

So this source is the only way left to read such a conversation, in
Google's app or in an export. The download keeps the space and its
messages, and treats the 403s as the answer they are: no `members` rows
and no problem for the members, and the space's recent messages read
again in place of its changes, with no problem either. Render names the
sender "Deleted User", and knows them by their account's id
(`google:id/<number>`), since no membership gives an address.

## Which spaces a run reads

`api.spaces` names spaces by display name, by `spaces/<id>`, or by a
link pasted from Google Chat (`/room/`, `/dm/`, `/space/`); unset, every
space is read. A name that matches none is a `config:spaces:<entry>`
problem, and costs only itself. `api.since` sets how far back a space is
read; unset, the whole of it.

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

**Files.** Google names no size before it sends the bytes, so a file is
downloaded and then judged against `common.blob_size_limit_bytes`: one
over it is a warning and is not stored, and is judged again each run. A
file a person asked for (**Fetch this file** on its placeholder) is held
to no limit. A file whose download breaks five times in a row fails
alone, is a problem on it, and is owed again next run. A Drive file a
message links has no edge and is not fetched: that needs Drive's scope.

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

An edit or a deletion more than a week older than where the changes
were last read is missed then, and the message stays as it was last
read. History keeps what a deletion took
([`doltlite.md`](/docs/dev/doltlite.md)).

## When part of a sync fails

A listing that fails is a `listing:` row (`spaces`, `members of
<space>`, `messages of <space>`, `changes of <space>`) and the sync goes
on; what it did not read is owed next run. One that asking again would
be answered the same (403, 404) is a warning. A refused credential ends
the run, and so does the shared HTTP layer giving up on Google after
waiting out 429s and retrying 5xx answers.

## What it does not do

- **Who reacted.** A message counts each emoji's reactions; who reacted
  is a request per message.
- **Who a sender is when no membership says.** A person who left a
  space, or whose account is deleted, keeps the name Google gave the
  message. Google's directory would need another scope.
- **Read state, pins, space sections, custom emoji pictures.**
- **Drive files' bytes**, as above.
- **Choosing a message's syntax.** Google writes `formattedText` in
  markdown or in Chat's own markup, whichever the project's Chat app is
  set to, and a message's `markupSyntax` says which. `messages` takes a
  `markupSyntax` parameter and `spaceEvents` does not, so a store could
  hold both whatever was asked for, and render reads both.
- **A space the account leaves** stays as it was: it is no longer
  listed, and nothing says why.
- **Threads as documents of their own.** Render draws one document per
  space; a reply points at its thread's first message.

## Checked against the live API

On 2026-12-09, against one Workspace account holding five direct
messages and no named space, signed in with the four read-only scopes,
with requests whose keys, types and counts were looked at and nothing
else:

- spaces, members and messages answer with only the OAuth client;
  `spaceEvents` answered 404 "Google Chat app not found" until a Chat
  app was configured, then 200;
- one direct message, with a deleted account, answered as
  [above](#a-direct-message-with-a-deleted-account);
- a Takeout export of the account names its direct messages by the
  same ids the API does.

On 2026-12-14, after a browser sign-in to the same account,
`latchkey services info google-chat --offline` (latchkey 3.33.0) listed
one credential, keyed by the address that signed in, the address on
the account's memberships.

On 2026-12-15, all 19 messages of that account were asked for three
times: in Chat's markup, in markdown and naming neither. Each answer's
`markupSyntax` named the syntax its `formattedText` was in, and naming
neither answered in markdown. Markdown came wrapped at 80 columns, a
link's label included, with `!` escaped and a mention as
`<chat-user data-user="users/…"></chat-user>`; Chat's markup had no
escapes and no wrapping. Two of the direct messages were with apps,
whose memberships give a `name` and a `type` of `BOT` and no name to
show.

Not yet seen live: an event of any kind (the account had nothing in the
28 days the feed reaches), and so whether an event's message carries its
`markupSyntax`; bold text, a list or a line break someone typed, in
either syntax; a named space and its threads, a reaction, a 429. Their shapes are from Google's reference.

## Looking at it

```sh
datalib-doltlite -readonly <root>/google_chat/ingest/entities.doltlite_db \
  "SELECT space, COUNT(*) FROM messages GROUP BY 1 ORDER BY 2 DESC LIMIT 10"
datalib-doltlite -readonly <root>/google_chat/ingest/entities.doltlite_db \
  "SELECT scope, lo, hi FROM coverage ORDER BY scope"
```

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
