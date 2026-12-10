# The `email` source's download modes

`type: email` has four download modes, all writing one raw schema. The
code is `datalib/backend/etl/providers/email/` (download; paths below are
relative to it), `email_render/` and `email_config/`.

| mode | selected by | for |
|------|-------------|-----|
| JMAP | `[steps.params.jmap]` | Fastmail, Stalwart, any RFC 8620+8621 server |
| Gmail API | `[steps.params.gmail]` | a Gmail / Google Workspace account |
| mbox | `[steps.params.mbox] path = …` | a Google Takeout export |
| Apple Mail | `[steps.params.apple_mail]` | the accounts of the Mail app on a Mac (§6) |
| Gmail API from a Takeout | both tables, in one step | a Gmail account with a Takeout of it to start from (§3, "Starting from a Takeout") |

Render reads only the raw store, so it is mode-agnostic and needs no
changes when a mode is added. See
[`data_architecture_ingestion.md`](data_architecture_ingestion.md) for
the surrounding ingestion architecture.

Which Fastmail credential reaches what — and the read-only API token
the JMAP mode can use — is in [`fastmail.md`](fastmail.md).

Three of the four have a wizard form: **Gmail**, **Fastmail** and
**Apple Mail** are separate entries in `datalib/ui/src/config/catalog.ts`,
each writing the table that selects its mode; the Gmail form also asks whether to start
from a Takeout, and writes `mbox.path` beside `gmail` when it does. They are not one form with a mode dropdown
— they authenticate against different latchkey services and want
different words on screen — and `variantKey` is what tells two entries
of one step type apart. The mbox mode, and a JMAP server other than
Fastmail, have no form: the catch-all "Email (mbox or JMAP)"
entry sends you to the config editor.

The Gmail and Fastmail forms fill their label pickers from `datalib-step probe email`
(`src/probe.rs`), which reads the
account's real labels — one `users.labels.list` or one `Mailbox/get` —
and returns them spelled exactly the way `only_extract_labels` matches.
That spelling is the whole point of the probe — Gmail hands us the same
label under three different names depending on how we ask, and the
table in `src/ingest/labels.rs` is where they are reconciled.

## 1. Why modes of one source, not separate source types

- `src/ingest/schema_raw.rs` is one schema for every mode: `accounts`,
  `mailboxes`, `threads`, `emails`, `email_blobs`, the two join tables
  `email_mailboxes` and `email_keywords`, `read_marks` (whether each
  email was read), and the two tables the two
  API modes keep their progress in: `listed_messages` (what upstream
  named, with what is held for it on the table's sidecar) and
  `messages_listings`.
- `src/mailbox_labels.rs` resolves `Parent/Child` label paths the same
  way for a JMAP `parentId` tree and a flat Gmail label list, so
  `only_extract_labels` / `only_render_labels` mean the same thing in
  every mode.
- `whole_threads` (on by default) keeps every message of a thread a
  message the filter keeps is in, in every mode, and each thread counts
  what upstream has for it (INGEST.md §"Whole threads").
- The `↗` outlink for Gmail is built from `Message-ID` (`gmail_outlink`
  in the `email_render` crate), which every mode supplies.

Mode selection is **explicit**: `EmailConfig::live_mode()` returns the
selected live transport and errors when both `jmap` and `gmail` are
set — silently preferring one would mirror a mailbox the user didn't
ask for. The file-backed mbox mode is deliberately *not* a `live_mode`
variant — choosing it means probing the filesystem for an `.mbox`,
which a schema-only config crate must not do; `src/processor.rs` falls
back to `mbox` when no live block is set.

## 2. The thing that makes multiple modes worth having

Several transports writing one schema are only worth the trouble if the same
mailbox ingested two ways **dedupes rather than doubles**. That is a
property of three specific pieces of shared code, not of two
implementations happening to agree:

**`src/ingest/envelope.rs`** — envelope synthesis. Every non-JMAP mode
holds the same two things (the RFC 5322 bytes, plus per-message facts the
transport supplied) and has to produce a JMAP-shaped `Email/get`
envelope. One implementation, so `EmailRow::from_jmap_envelope` — and
therefore every promoted column and the `mailboxIds` / `keywords` join
inputs — is written by exactly one code path.

**Message identity.** `email_id` (`envelope::email_id`) is Gmail's own
message id wherever the transport has one. The API spells it in hex; a
Takeout mbox spells it in decimal, as the sender on each message's
`From ` line (`From 1853466712473707184@xxx Mon Jan 05 …`), with no
header carrying it. Both become the same 16-digit zero-padded hex, so a
Takeout export followed by a live sync lands on the same rows. An mbox
from anywhere else falls back to the `Message-ID` header, then to the
content hash (blake3 of the `.eml`). JMAP keeps its own `Email.id`.

Gmail's id is preferred over `Message-ID` for two reasons. Its top bits
are the time Gmail received the message, so the rows one sync writes sit
together in the store, and a sync rewrites a few pages rather than one
per message ([`etl/README.md` § "What a write costs"](../../datalib/backend/etl/README.md#what-a-write-costs-the-transaction-is-the-unit-and-the-key-decides-the-size)).
And a `Message-ID` is not unique: two Gmail messages can carry the same
one, and keyed by it they collapse into a single row.

**`src/ingest/labels.rs`** — the label vocabulary. Gmail spells one
label differently depending on how you ask:

| concept | Takeout `X-Gmail-Labels` | Gmail API `labels.list` |
|---------|--------------------------|--------------------------|
| inbox   | `Inbox`                  | `INBOX`                  |
| promos  | `Category Promotions`    | `CATEGORY_PROMOTIONS`    |

`canonical_name` collapses a system label onto **Takeout's** spelling
and passes a user label through untouched; that is the `name` every
mode stores, so the user's Inbox reads as one label whichever way it
arrived.

**A label's row is keyed by the best id the mode has.**

| mode | `mailboxes.id` |
|------|----------------|
| JMAP | the server's `Mailbox.id` |
| Gmail API | `gmail:<account>:<label id>` (`gmail_mailbox_id`), Google's own id, so a rename renames the row rather than making a new one |
| mbox | `mbox-<hash of account and name>` (`mailbox_id`), since a Takeout export carries only the name; or, when the store already has a Gmail API row of that name, that row's id |

The two Gmail modes meet in one store when a Takeout import is followed
by a live sync, or the other way round. Each Gmail API run moves every
email under a name-keyed row onto the real id of the label of that
name, and drops the name-keyed row; an mbox run files a message under
the real id when the store has one. A name-keyed row for a label Gmail
no longer lists stays as it was — nothing says what became of it.

Google lets you create a *user* label named literally `INBOX`; only
the API's `type: system` flag tells it from the system inbox, which is
why `LabelIndex` canonicalizes only the labels Google marked system.

**A label that goes away comes off its mail.** `refile_mailboxes`
(`src/ingest/mod.rs`) moves every email under a gone mailbox off it —
its payload's `mailboxIds` and its `email_mailboxes` rows together, so
the two diffs agree — and deletes the row. It runs for a JMAP
`Mailbox/changes` destroy, for a row a full `Mailbox/get` did not list,
for a Gmail label `labels.list` no longer lists, and for a name-keyed
row no message carries after an mbox run read every file (with no
label filter). A listing that names nothing moves nothing, in both
JMAP and Gmail: every account has its system mailboxes, so an empty
list is a server that answered oddly. A Gmail reply with no `labels`
list at all fails the run.

**A mailbox's counts are volatile.** JMAP's `totalEmails`,
`unreadEmails`, `totalThreads` and `unreadThreads` go to the sidecar's
`volatile_payload` (`MAILBOX_VOLATILE_PATHS`), so a message arriving
does not change the Inbox's row. The email raw store's ladder rung 1
took them out of stores written before.

**Thread ids.** A Gmail thread id is keyed the way a message id is:
the API's `threadId` is hex, Takeout's `X-GM-THRID` header is the same
64-bit number in decimal, and both become the same 16-digit
zero-padded hex (`GmailId::key`), so one conversation stays one thread
and every Gmail id in the store is spelled one way. The API drops the
leading zero, which only an id from Gmail's first months in 2004 has.
An mbox message with no `X-GM-THRID` is a thread of its own, keyed by
its email id; JMAP keeps its own `threadId`. The email raw store's
ladder rung 7 rewrote the decimal thread ids of stores written before.

## 3. The Gmail API mode

### Auth is free

latchkey ships a built-in `google-gmail` service and routes by URL host,
so `datalib_etl_web::http::latchkey_curl` — the same path every other HTTP
provider uses — injects and refreshes the token. Setup is one command:

```sh
latchkey auth browser google-gmail --scopes https://www.googleapis.com/auth/gmail.readonly
```

Datalib asks for `gmail.readonly` only ([`latchkey.md`](latchkey.md#read-only-sign-ins)).
(If it says the service requires preparation, it has no OAuth client
yet: [`latchkey.md`](latchkey.md#an-oauth-client-of-your-own).)

The config is an empty table:

```toml
[steps.params.gmail]
```

Which Google account this source mirrors is **not** a Gmail knob — it is
a latchkey one, and it lives in the source-level block every
latchkey-backed provider shares:

```toml
[steps.params.latchkey_settings]
account = "you@gmail.com"
```

Name it once `google-gmail` holds more than one credential, which is
the normal case for work + personal: with two stored and none named,
latchkey refuses the request rather than mirroring the wrong mailbox
([`latchkey.md`](latchkey.md#accounts-who-names-them)).

The setting reaches the wire as `HttpRequest::latchkey`. It is
deliberately **not** part of `fixture_key` (`datalib_etl_web::http`): which
identity fetched a response doesn't change the response's shape, and
folding it in would make one user's playback fixtures unusable by
another. It is a source-level block rather than a Gmail knob because
the JMAP mode needs it too; a config that still sets `gmail.account`
fails at load with the new spelling in the error.

### Sync

The Gmail mode keeps the same tables as the JMAP mode, and the same
rule: what Gmail **listed** (`listed_messages`, a row per message id
with the `historyId` that last named it as changed) is stored apart
from what is **held** (the `historyId` each message was fetched for, in
`held_version` on the listing's sidecar), and what is **owed** is
queried from the store each time. The email row a Gmail id produced is keyed by
that id, so no mapping is stored. The provider's
[`INGEST.md`](/datalib/backend/etl/providers/email/INGEST.md)
§"Incrementality" has the rule in full.

The cursor is the mailbox `historyId`, stored per account in the shared
`sync_scope_state` table under a `gmail:<account>:historyId` key — the
same namespacing discipline as the JMAP path's `jmap:` keys. A run:

1. **Replays `history.list`** from the cursor. Its pages are collected,
   then one transaction lists every `messagesAdded` and relabeled id
   under the new `historyId`, deletes every `messagesDeleted` id (the
   email, what was listed and held for it, and its place in its thread;
   doltlite history retains the prior state), and stores the new
   `historyId`. The cursor moves with the listing and never waits on a
   fetch. A relabel names a message again, so it is fetched again
   although it is held.
   A `history.list` 404 means the cursor aged out of Google's retention
   window (documented as "typically at least one week"). That is not an
   error: with no cursor to replay from — that, or a first run — the
   run stores the `historyId` the profile reported
   before any walk, and deletes every `messages_listings` row, so every
   label is walked again (`listed::start_over`). What is
   already held is not fetched again, at 60 units a message; so a label
   change made while no cursor was replaying is not seen.
2. **Walks `messages.list`** over each configured label (or the whole
   account) that has no `messages_listings` row, listing each page's ids. A
   message already listed is left as it is. A walk starts again every
   run until it reaches its end; then its label is recorded as listed
   whole, and a walk over the whole account also deletes every listed
   message it did not name — the deletions `history.list` never
   reported. `history.list` only names what *changed*, and mail that
   already sat under a newly configured label did not, so a widened
   `only_extract_labels` is a label with no row, and is walked.
   With `since`, a walk asks only for mail after it (`q=after:<epoch
   seconds>`, which Gmail reads as that instant; a date there would be
   midnight Pacific). Such a walk says nothing of older mail, so it
   deletes nothing it did not name, and the mirror keeps what a sliding
   `since` leaves behind. Where each scope's last whole walk began is
   `gmail:<account>:listed_since:<scope>` in `sync_scope_state` (no row:
   from the first message), written
   before the scope is recorded as listed whole. A `since` earlier than
   that walks the scope again, which lists the older mail and makes it
   owed. A later one walks nothing, and so does not cancel what an
   earlier, wider walk already listed: the fetch goes newest first, so
   the window's mail comes first. The delta follows the whole mailbox,
   so an old message that is relabeled is fetched again whatever its
   age, and Gmail takes no `until`.
   Under a label filter, one more walk, of the whole account whatever
   `since` says, records the thread of every message
   (`thread_members`) without listing any. With `whole_threads` (the
   default), every member of a thread a kept message is in is then
   listed too, older than `since` or not, so the start of a
   conversation that was archived out of the inbox is fetched with the
   rest (INGEST.md §"Whole threads").
3. **Fetches what is owed** with `messages.get?format=RAW`, newest id
   first: a listed message not held at its listed `historyId`, and one
   held with no `.eml` stored that now fits under
   `blob_size_limit_bytes`. A message whose `.eml` the store already
   holds — a relabel, or a Takeout's — is owed only its labels, and
   costs a third as much: below. The loop is the shared `owed::drain`: one
   `messages.get` per request, and a flush of 200 messages, or 32 MB of
   their raw bytes if that comes first, written as the `.eml` bytes
   into the CAS and then the email rows, thread rows, `.eml` edges and
   held versions in one transaction. A message Gmail answers 404 for, or that carries none of the configured
   labels, is gone: its listing, its row and whatever was held go. A
   message that will not fetch or will not store stays owed, with a
   `listed_messages:<id>` row in `problems` and its attempts counted.

Before that fetch, a run asks which messages are muted (`messages.list`
with `q=is:muted`, 5 units a page), since muting is no label: `labels.list`
leaves it out, and `labelIds=MUTED` is refused. The answer goes on what the
fetch writes, and at the end of the run onto every `read_marks` row that
differs (INGEST.md §"Whether an email was read is a read mark").

**`gmail.fetch` makes the walks' windows per label**
([`config_model.md`](config_model.md) §"Time windows"). A walk was already
one label at a time and `listed_since` already per scope, so a run reduces
its sections to a `Plan` (`src/ingest/gmail_api/mod.rs`): each scope's
widest window, the labels that keep a message, and the labels that bring
their thread. The keys that say the same of one section read as one
section, so nothing about a store changes when a source moves to `fetch`,
and only a window that has widened is walked again. `since` still bounds
only a walk: `history.list` names the whole account, so a message of a
narrow section that changes later is fetched whatever its age. A message
kept for one section keeps its thread only if a section it matches says so.

Labels are reconciled every run, walk or not: `labels.list` is always
the whole set. Ingest stamps `_source: { via }` into the envelope
payload as provenance, and the row keeps the message's labels as Gmail
spells them in `label_ids`. Its `id` and `thread_id` are Gmail's own
ids already (§2), so the row needs no other column for them.

A thread row is the ids of the emails held for that thread, written in
the transaction that writes or deletes one of them — so relabeling one
message of a ten-message thread does not shrink the thread to one, and
no email is ever without its thread row.

### Throughput and the budget

Quota-limited rather than byte-limited:

- 6000 quota units per user per minute. `messages.get` costs 60 with
  `format=RAW`, which carries the message, ⇒ **~100 messages/minute**,
  regardless of message size; 20 with `format=MINIMAL`, which carries
  the labels and thread and nothing else ([Google's table](https://developers.google.com/workspace/gmail/api/reference/quota)).
- The daily project ceiling (80M units) is not the binding constraint —
  the per-minute cap holds one account to ~8.6M units/day. Google bills
  for usage past the daily threshold from 2026-05-01.

`QuotaThrottle` is a leaky bucket priced in **units**, not requests, so a
mixed workload meters accurately. It holds ten seconds of its rate, so
no minute spends more than the ceiling and a sixth: at the default
5000, under Google's 6000. (A bucket holding a whole minute let a
run's first minute spend nearly twice the ceiling; measured, the rate
limit that followed cut the ceiling to half for the rest of the run.)
It is the first line, not the last:
Google is the authority on the limit, and the code is built to bump
into it and keep going, the way the Slack provider does.

- **A rate-limit response is retried with backoff** through the shared
  HTTP layer (`latchkey_curl_classified` with `gmail_retryability`).
  Google spells the per-user limit two ways — 429 `rateLimitExceeded`
  and **403 `userRateLimitExceeded`** — and a 403 read as an auth error
  is the trap: the run would walk on and "succeed" with every
  remaining message marked failed. 500 `backendError` is
  retried too, per Google's own guidance; an unassigned 5xx (509, or 512 and above), and a 2xx
  that is not JSON, is sent up to two more times
  (`json_api_retryability`); a 403 about scopes, or
  `dailyLimitExceeded`, is not — nothing shorter than a person, or a
  day, fixes those.
- **Rate-limit responses lower the throttle's ceiling** by a fifth for
  the rest of the run (once per batch of responses seen since the last
  request), to a floor of a quarter of the configured value, and empty
  the bucket so the retry is not another burst. A long
  backfill therefore runs under whatever Google actually enforces
  instead of hitting it once a minute.
- **When the retry loop gives up** — the run's `download` bounds
  (`DownloadParams`: by default thirty minutes without a successful
  request, or fifty failures in a row) — the fetch stops rather than
  walking on to fail every remaining id one attempt at a time. So does
  a refused credential (401, or a 403 that is not a rate limit) or
  `dailyLimitExceeded`. What was fetched is committed, the run records
  one `phase:messages.get` row, the step ends `incomplete`, and the next
  run fetches what is still owed. Only with nothing mirrored at all does
  the run fail outright.

A 100k-message mailbox is ~17 hours of backfill; the run is expected
to take that long, or to start from a Takeout (below), which takes the
time down to that of the mail newer than the Takeout. `message_budget` stops a run early with a
partial result and is kept for experiments and the live test, which uses
it to prove a partial run walks forward; the wizard does not offer it.

**Batching was considered and skipped.** Gmail's batch endpoint saves
round trips, not quota units, and quota is what binds — so it would add
multipart encoding for no throughput.

**A message whose bytes are held is asked for its labels alone.** A
Gmail message's bytes never change; only its labels do. So a listed
message the store holds an `.eml` for is written again from those
bytes and its labels, which come from one of two places
(`MessagesGet::relabel`):

- **A walk of every label**, when that is cheaper: one `messages.list`
  per label, 5 units a page of 500 ids, and a message no walk names
  carries no label. `label_walk_pays` prices the walk at one page per
  label plus the account's size times ten labels a message over 500,
  against 20 units a message. A walk that fails part-way is not used,
  since a label it missed would read as one the message lacks.
- **`messages.get?format=MINIMAL`** otherwise: a relabel or two in an
  ordinary sync.

Measured on a 27.5k-message account with 32 labels: walking every
label took 197 pages (985 units, under a minute), and for 150 messages
sampled at random the walks' labels matched `labelIds` from
`messages.get` exactly, system labels (`UNREAD`, `CATEGORY_*`, `SPAM`,
`TRASH`) included.

**Threads are grouped, not fetched.** `threads.get` costs 40 units,
even with `format=MINIMAL`, against `messages.get`'s 20, and grouping
by `threadId` gives the same membership for free: `messages.list` and
`history.list` name each message's thread, which is all whole threads
and a thread's count need.

### Starting from a Takeout

A Gmail source may name a Takeout of the same account beside its
`gmail` table — the `.zip` or `.tgz` as Google sent it, the folder
holding every part of one export, or, unpacked, the `.mbox` or the
Takeout's `Mail` folder — the way a
Lightroom source names its backups beside its catalog
([`config_model.md`](config_model.md) §"Where the data comes from"):

```toml
[steps.params.gmail]

[steps.params.mbox]
path = "~/Takeout/Mail"
```

The Takeout supplies the messages; Gmail says which exist and how
they are labelled. Each run, after `labels.list` and before anything
is listed, `mbox::seed` reads the Takeout and adds a message only when
the store holds no row for it and, once a walk has listed everything
the source admits, Gmail still lists it. It updates and deletes
nothing. The API part then runs as above: the first walk of the
account lists every message, deletes the seeded rows it did not name
(a whole-account walk deletes every email row of the account it did
not name, listed or not), and each seeded message is owed only its
labels.

What makes it work is that the two meet on the same rows (§2): a
Takeout message's id is Gmail's, from its `From ` line, and its
`X-GM-THRID` is the API's `threadId` in decimal, keyed the same way. Checked against the
live API on one account: Takeout's bytes are what `format=RAW` returns,
plus the two headers Takeout adds (`X-GM-THRID`, `X-Gmail-Labels`) and
the mbox's blank separator line; the mbox reader also turns CRLF line
ends into LF. So a seeded `.eml` hashes differently from the API's, and
the store keeps the Takeout's.

Measured on that account (27.5k messages, a Takeout of 25,020 four
months old): the first sync read the Takeout in 42 seconds, gave 24,983
messages their labels from the walks, deleted the 37 Gmail no longer
has, and downloaded only the 2,570 newer ones, for 155k units in all;
downloading every message would have cost 1.65M. The next sync read
the Takeout again, added nothing, and took 7 seconds.

Beside `gmail`, the mbox's account fields (`account_id`, …) are
refused: the mail is filed under the account Gmail signs in as, since
an mbox run under another account would retire the API's rows. A
message with no Gmail id on its `From ` line is not this account's
Takeout and is left out, with a `skipped:takeout` row naming the file.
JMAP beside an mbox is refused: its ids are its own, so a Takeout
would double the mailbox rather than seed it.

A Takeout that was read through cleanly, by a run that was not
stopped, is not read again while its files hash the same and the
account and `only_extract_labels` are unchanged: the `email/takeout_seed`
stamp in `ingested_files`, as the mbox mode keeps its own (the
provider's `INGEST.md`, "mbox"). Skipping it loses nothing, since a
second read of the same Takeout could only add what the store does not
hold and Gmail still lists, and a message the store stopped holding
since was deleted because Gmail no longer lists it. A new Takeout put
in its place, or a changed label filter, is read again whole. Deleting
the Takeout or dropping `mbox` from the step deletes nothing.

## 4. Traps in the Gmail API

Each of these fails silently: a single run passes.

- **Filter server-side.** `only_extract_labels` narrows
  `messages.list?labelIds=`; checking it after `messages.get` would pay
  60 units for every message in the account to keep a handful. A
  configured name that matches no label is a download problem; when
  *none* match, the run fails, because an empty `labelIds` means
  "everything".
- **Check a fetched message against label ids, not names.** The
  configured labels are resolved to Gmail's ids once
  (`LabelIndex::ids_for_names`, which takes a path or an id), and the
  check after `messages.get` compares those ids with the message's
  `labelIds`. Compared with the labels' paths, a filter written as ids
  (`INBOX` against `Inbox`) drops every message, and a dropped message
  loses its listing, so it is never asked for again. Raw-store rung 5
  has every Gmail store walk its labels once more for what such a
  filter dropped.
- **Repeated `labelIds` intersect.** `only_extract_labels` means
  "carrying **any** of these", and `messages.list` cannot express a
  union: asking for three labels at once returns the messages carrying
  all three, usually none — and a run that lists nothing reports
  success, so every later run finds nothing new. The enumeration is one
  walk per label, each listing into the same `listed_messages` table
  (`walk_unlisted_scopes` in `src/ingest/gmail_api/mod.rs`), and
  `api::list_messages` takes one `Option<&str>` label so the combined
  request cannot be built. A one-label test cannot tell union from
  intersection; `gmail_label_union` (hermetic) and
  `gmail_live_two_labels_mirror_their_union` use two.

## 5. Why there is no IMAP mode

An IMAP mode was prototyped and removed (#175). The reason generalizes
to any non-HTTP provider.

The client side was not the problem: `async-imap` 0.11 with
`default-features = false, features = ["runtime-tokio"]` pulls in no
async-std, no `async-native-tls` and no OpenSSL, takes a `tokio-rustls`
stream with no compat shim, and `imap-proto` parses `X-GM-MSGID`,
`X-GM-THRID`, `X-GM-LABELS` and MODSEQ natively.

The credentials were. **latchkey is HTTP-only, deliberately and all the
way down.** Verified against latchkey 3.6.0:

- `extractUrlFromCurlArguments` returns `null` unless the URL starts with
  `http://` or `https://` — before any service lookup.
- Every credential class exposes exactly one consumption method,
  `injectIntoCurlCall(curlArguments)`. There is no `getSecret()`.
  Credential values are write-only by construction.
- `auth set-nocurl`, the documented escape hatch for credentials that
  "cannot be expressed as static curl arguments" (AWS sigv4), still
  terminates in `injectIntoCurlCall`.
- All built-in services resolve to https base URLs. The gateway is an
  HTTP proxy. The README documents no non-HTTP scope.

Two things that are *not* the obstacle, contrary to the obvious guess:
curl does speak `imaps`, and IMAP credentials **are** expressible as curl
arguments (`-u`, or `--oauth2-bearer` + `--login-options AUTH=XOAUTH2`),
which `RawCurlCredentials` could hold unchanged. Service matching
(`matchesUrl`) is a scheme-agnostic string prefix, and
`services register` already accepts an `imaps://` base URL.

So one-shot IMAP through latchkey is close. But **curl's IMAP is a
fetcher, not a session client**, and a mailbox mirror needs a session:
`SELECT` context, CONDSTORE MODSEQ, unsolicited untagged responses, and
an adaptive fetch loop. A real client has to be its own client — and then
it needs the credential as *values*, which is precisely what latchkey
exists to prevent. Capturing them (a shim at `$LATCHKEY_CURL` that
reads the arguments latchkey hands curl, or latchkey's library API
`ApiCredentialStore.get`) defeats latchkey's security property either way.

The fix would be upstream: a **`latchkey imap-gateway`**, the analogue
of `latchkey gateway`, that terminates the client connection on
localhost, does SASL upstream and keeps latchkey in the data path.
Until something like that exists, Datalib does not extract secrets from
latchkey, and a non-HTTP provider needs a different plan.

## 6. The Apple Mail mode

`[steps.params.apple_mail]` copies the accounts of the Mail app on a Mac
out of `~/Library/Mail` (`src/ingest/apple_mail/`). Nothing is fetched:
Mail has already downloaded the mail, and this mode reads what Mail
keeps. The facts below were measured on macOS 26, whose folder is `V10`.

### What is in Mail's folder

- **`V10/MailData/Envelope Index`** is SQLite in WAL mode, held open by
  Mail. The download reads a `VACUUM INTO` snapshot of it (the SQLite
  mirror engine's `snapshot`) so Mail can keep writing. It reads four
  tables: `messages` (one row per message: `mailbox`, `read`,
  `flagged`, `deleted`, `flags`, `conversation_id`, and `date_received`
  in Unix seconds), `mailboxes` (`url` is
  `imap://<account>/<percent-encoded path>`, or `local://…` for On My
  Mac), `labels` (the other mailboxes a message is in, which for a Gmail
  account are its labels) and `message_global_data.message_id_header`.
- **`V10/<account>/<path>.mbox/<store>/Data/[<n>/…]/Messages/<ROWID>.emlx`**
  is one file per `messages` row, named by its `ROWID`. An `.emlx` is a
  line holding the message's length in bytes, the RFC 5322 message,
  then a property list of Mail's flags. The download ignores the
  property list: the index says the same, and is current.
- **`<ROWID>.partial.emlx`** is a message whose attachments Mail keeps
  beside the file. Each such part has its headers, an
  `X-Apple-Content-Length` header and an empty body; its decoded bytes
  are the one file in `Data/[…]/Attachments/<ROWID>/<part>/`, with
  `<part>` numbered the way IMAP numbers a message's parts (`1`, `1.3`,
  `2`). The download puts each part back in its transfer encoding, so
  the stored `.eml` is whole (`emlx::rebuild`). On one Gmail account, 70%
  of the files were partial, yet only 1,788 of them had a part left out:
  every one of the 1,928 files Mail kept went back in, and 1,677 parts of
  847 emails had no file, nine in ten of them calendar invitations Mail
  never downloads. Partial is not the same as missing.
- **A Gmail account's files are all under `[Gmail]/All Mail`**; its other
  labels are rows of `labels`, not folders of files.

### Identity

- An email's id is its account's id, a colon, and its `Message-ID`
  (`apple_mail_1f0b8a52:<id>`), read from the index; a message with none
  gets its content hash in place of the `Message-ID`. The store keys
  emails across every account, and one message sent to two accounts is a
  copy in each. Mail keeps no Gmail id (no `X-GM-MSGID`, and no thread
  id), so a Gmail account copied through Mail and through the Gmail API
  are two sets of rows: give each its own source.
- Two index rows of one account with one `Message-ID` are one email, in
  every mailbox either row is in. A Gmail label is such a row; so is a
  message a folder-based account (Fastmail) files in two folders, which
  Mail keeps as a file in each.
- A thread is keyed by the `Message-ID` of its first message by date,
  not by Mail's `conversation_id`, which a rebuilt index renumbers.
- A mailbox is named by its path, with IMAP's `INBOX` shown as Mail
  shows it, `Inbox`. Its id is the name-keyed `mailbox_id`, and its role
  comes from its last path component (`Sent Mail` is `sent`, `All Mail`
  is `all`).
- Read is `messages.read` and `$flagged` is `messages.flagged`;
  `$answered`, `$draft` and `$forwarded` are bits 2, 6 and 8 of
  `messages.flags`. On one store, `read`, `flagged` and `answered` agreed
  row for row with the `server_messages` table's columns.

### Which account

A source copies every account in the index that holds mail, each under
its own account id (`apple_mail_` and the start of Mail's id for it):
Mail's folder names an account only by a UUID, and its address is kept
outside the folder, in `~/Library/Accounts`. `apple_mail.account` copies
just the one it names, and only then may `account_id`, `display_name`,
`email_address` and `is_personal` name its row. Deletions are per
account: a sync removes what an account it copies no longer has, and
leaves the rows of an account it does not copy alone.

### What a sync reads

Each sync reads the snapshot whole: it says which messages the account
has and where each is filed. The message files go through
`file_changes_scan` under the scope `email/apple_mail`, and an email is
read again only when one of its files changed or its filing (mailboxes,
keywords, read, thread) is not what the store holds. A sync of an
account where nothing moved reads no message file and commits nothing.

- A message the index has and no file holds yet (Mail has not
  downloaded it) is counted in one `phase:apple_mail_files` problem. A
  stored copy of it stays.
- A part Mail left out and holds no file for is left empty, and is a
  warning on its email (`emails:<id>`) naming the parts.
- A message file that will not read or parse is one
  `skipped:apple_mail` row naming it.
- A message the index no longer has, or marks `deleted`, leaves the
  store, unless a file failed to read in that sync. As in the mbox mode,
  narrowing `only_extract_labels` deletes nothing.

### macOS permissions

`~/Library/Mail` is guarded the way `~/Library/Messages` is: without
access, a plain `ls` gets `Operation not permitted`. A terminal running
`datalib-pipeline` needs Full Disk Access. The wizard's folder picker is
there to grant it from the app, as it does for `~/Library/Messages`;
that it does so for `~/Library/Mail` has not been measured yet.

## 7. Testing

Unit tests cover the pure parts (label vocabulary, envelope synthesis,
history parsing, base64url, the quota throttle, the `.emlx` reader and
the partial rebuild, the Apple Mail plan). Hermetic tests in
`tests/email_tests/` replay synthesized Gmail conversations through
HTTP playback: `gmail_label_union`,
`gmail_widened_labels_backfill`, `gmail_failed_fetch_is_owed`,
`gmail_history_replay` and `gmail_interrupt` (the provider's
`INGEST.md` §"Tests" says what the interrupt tests require). `apple_mail` syncs a made-up Mail folder three times: once
whole, once with nothing moved (nothing written), and once after a
message is read and another deleted in the index. `apple_mail_tng`
syncs and renders the TNG Mail folder
(`:tng_apple_mail`, written by `tests/fixtures/make_apple_mail_folder.py`
with Python's own SQLite): a Gmail and a Fastmail account, partial files,
a message in both accounts and one only in the index's WAL. It is the
Apple Mail mode's own fixture, not part of the joint TNG demo.
Incremental correctness against the real service needs the **live
test** — the `live` module of `tests/email_tests/`, which the
`email_tests` target skips with `--skip live::`:

```sh
bazelisk run //datalib/backend/etl/providers/email:gmail_live
```

It mirrors one label (`$DATALIB_GMAIL_TEST_LABEL`, default `datalib`;
the two-label test adds `$DATALIB_GMAIL_TEST_LABEL_2`, default
`Starred`) out of a real account into a tempdir and asserts against
**the doltlite store the run wrote**, not against log lines. It asserts
nothing about specific subjects or senders, only invariants that hold
for any label. Two of them need more than one run to fail:

- **A second run must be a no-op** spending less than one
  `messages.get` of quota. It spends 9 units (profile + labels +
  history + the muted search).
- **A budget-limited backfill must walk forward.** Observed with
  `message_budget = 2` over an 8-message label: `+2, +2, +2, +2`, then
  incremental.

### Known gaps

- **No recorded JMAP traffic.** The `jmap_*` tests replay answers
  written by hand in RFC 8621's shapes (`tests/email_tests/jmap_tape.rs`),
  `tests/email_tests/playback_roundtrip.rs` is a placeholder, and there
  is no JMAP live test. A synth + playback pair matching the slack/notion
  pattern would let a live test's invariants run in CI.
