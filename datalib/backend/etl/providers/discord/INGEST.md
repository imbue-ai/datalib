# Discord ingest

The ingest step of a `discord` group mirrors what one Discord account
can read into `<data_root>/<group>/ingest/entities.doltlite_db`, with
the blob CAS beside it: the channels, threads and forum posts of the
servers its config names, and the account's direct messages. How to
sign in, the options, what is left out, and each table's columns are on
the source's page,
[`docs/user/sources/discord.md`](../../../../../docs/user/sources/discord.md)
(`datalib-step help discord`); this file is how the download works.

Discord's API calls a server a *guild*; the tables keep Discord's
words, and everything a person sees says "server".

## Auth, and what Discord says about it

The download signs in as a person, not as a bot: latchkey's browser
sign-in keeps the session token Discord's own login gave the app, and
every request goes out as `latchkey curl`, which puts that token on it
([`latchkey.md`](/docs/dev/latchkey.md)).

**Discord forbids this**, in its support article "Automated user
accounts (self-bots)"; the page says what that risks. A bot token
cannot do what this source is for, and besides what the page says, the
endpoint that lists a channel's threads for a user answers a bot 403.
So the wizard says the risk before the sign-in, and the download stays
as small as it can: it only ever sends `GET`s, its API requests go one
at a time, and a conversation with nothing new costs none, but for its
refresh-window re-read ([Edits, reactions and
deletions](#edits-reactions-and-deletions)). It sends curl's own user
agent and no header pretending to be the app.

## API surface used

`https://discord.com/api/v9`, every one a `GET` (`src/ingest/api.rs`):

| Endpoint | Purpose |
|---|---|
| `/users/@me` | who the account is |
| `/users/@me/channels` | its direct messages |
| `/users/@me/guilds` | the servers it is in |
| `/guilds/{id}/channels` | a server's channels, the ones it cannot read included |
| `/guilds/{id}/roles`, `/users/@me/guilds/{id}/member` | what it may read |
| `/channels/{id}/threads/search` | a channel's threads, a forum's posts |
| `/channels/{id}/messages` | a page of a conversation |

Files come from `https://cdn.discordapp.com/`, by links Discord signs
itself, so those go out as plain `curl` with no credential and to no
other host.

## The store

Every table is `(id, payload)` plus a `<table>_bookkeeping` sidecar,
keyed by Discord's own ids; the page has the tables and why a message's
key pads its id.

### What is kept out of the content

Discord fills in people's current profiles wherever it names them, and
signs a file's links anew each day. Left in the payload, a person
changing their banner would be an edit to every message they ever wrote.
So the sidecar's `volatile_payload` takes those, and `referenced_message`
and `thread`, which are records of their own; the lists are in
`schema_raw.rs`, and the page names them. A server's `features` is
sorted because it came in another order on every request.

## Which conversations a run reads

The page has the options that choose them. A name in them Discord
does not have is a `config:` problem, and stops nothing else.

Of a server's channels, text, announcement, voice and stage channels
hold messages; text and announcement channels, forums and media channels
hold threads. A type not among those is not read (the live API answered
a type 20, which the published reference does not list).

**What the account may read is worked out, not tried.** Discord lists
every channel of a server to every member. Its permission rules are
applied to the roles and each channel's overwrites (`visible.rs`), and a
channel the account cannot read is never asked for.

**Threads.** `threads/search` answers a channel's threads, archived or
not, by newest message, 25 at a time. It is asked for each channel and
forum at most every `list_every_hours`, down to where an earlier
listing reached.

## What a run still owes

Nothing in the store is a cursor, and nothing is marked done
([listed minus held](/docs/dev/data_architecture_ingestion.md#what-is-left-to-fetch-listed-minus-held)).

| Kind | Wanted | Held | Owed |
|---|---|---|---|
| a conversation | everything from `since` up to its newest message, as listed | `coverage` spans of scope `history:<channel>` | the gaps |
| a channel's threads | every thread, by newest message | `coverage` spans of scope `threads:<channel>` | the listing down to the first stretch held, when one is due |
| a file | an edge, written with its message | the edge's `blake3` | an edge with none, when `media` is on |

Every listing names a conversation's newest message
(`last_message_id`), so one whose newest message is covered costs no
request. That id may name a message since deleted (seen on 6 of 14
channels), so a walk covers up to it even when the page lacks it, and
the next run does not ask again.

Pages come newest first, 100 at a time, and are asked for newest first
across every conversation: a run cut off part way has the newest of the
account. A page is stored with the people it names, the edges of its
files and the stretch of ids it shows read whole, in the run's open
transaction. A page
shorter than 100 is not read as the end; an empty one is, for everything
older. An answer that is not a list at all (an object, say) is not an
empty page: it is a failed listing, and deletes and covers nothing.

`tests/discord_tests/interrupt.rs` cuts a run off at every request, from
an empty store and from an earlier one, and requires the next run to end
where an uninterrupted one does.

**Files.** A page's files are fetched right after it, three at a time.
A link works for about a day (`ex` in its query says until when). A file
owed from an earlier run whose link has run out has its message read
again, with `around`, for a new one: a single message has an endpoint of
its own, which only a bot may call. A file over
`common.blob_size_limit_bytes` is a warning on it and is judged against
the limit again each run; a file a person asked for (a `record` allow
row naming its attachment id, `datalib_core::asked_for`) is held to no
limit. A file whose download breaks five times in a
row (no answer, or a 5xx) fails alone: a problem on it, owed again next
run, and the files after it go on.

## Edits, reactions and deletions

Discord lists none of them; the page has the refresh window that
re-reads them. A run that reads the whole window for the first time has
refreshed it too. What the re-read returns replaces what is stored; a
stored message inside the stretch that it does not return was deleted,
and goes, with its files' edges, in that page's transaction. History
keeps what a prune took ([`doltlite.md`](/docs/dev/doltlite.md)).

## When part of a sync fails

A listing or a conversation that fails is a `listing:` row and the sync
goes on; so is a 2xx answer that is not JSON (sent up to two more times
first, as is a 500, or an unassigned 5xx (509, or 512 and above); 502 to 504 are retried like a 429), or is not the list (or,
for threads, the object holding one) it should be. One the account may not read (403, "Missing Access") or that is
gone (404) is a warning: asking again would be answered the same. A
refused credential ends the run. A 429 is waited out, by its
`Retry-After` or the `retry_after` in its body, whichever is longer.

## Checked against the live API

Against one account in two servers:

- plain curl is answered, with no browser impersonation;
- `messages` answers newest first, `before` is exclusive, `after`
  answers the messages next to it, and `around` includes the one named;
- `threads/search` with no `archived` answers both, in order of newest
  message; `/guilds/{id}/threads/active` and a single message answer
  403, code 20002, "Only bots can use this endpoint";
- 413 messages read again ten minutes later had not changed at all, and
  neither had 18 channels; a server's `features` came in another order;
- a deleted or unknown channel answers 404, code 10003.

Not yet seen live: a 429, a webhook's or an app's message, a forward, a
poll, a private thread, a group direct message, a channel hidden from
the account. Their shapes are from Discord's reference.

## Sample data

`tests/fixtures/discord_tng/` is Picard's account in the [TNG
corpus](/tests/fixtures/README.md): `world.json`, which says what the
account can see and so every response a request about it can get, and
the files its messages carry. `tests/fixtures/make_discord_fixtures.py`
writes it, and its header lists the cases it covers. A snowflake cannot
say a date after 2154, so the crew chat in 2024.
