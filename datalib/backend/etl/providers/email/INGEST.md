# Email: download

The `email` source has four download modes writing one raw schema:
JMAP, the Gmail API, an mbox and Apple Mail.
[`docs/dev/email_download_modes.md`](/docs/dev/email_download_modes.md)
says what each mode is and how they meet in one store. This file is
the JMAP mode (RFC 8620 core + RFC 8621 mail, `[steps.params.jmap]`),
tested against Fastmail and meant for any conformant server (Stalwart,
etc.), and what every mode shares: listed, held and owed, whole
threads, the problems a sync records, and the raw store's shape.

Each phase upserts upstream payloads as JSONB into per-type tables;
the full RFC 5322 `.eml` source of every email lands in the per-source
blob CAS (see "The raw store's shape" below). See `src/ingest/schema_raw.rs`
for the schema and
[`docs/dev/data_architecture_ingestion.md`](/docs/dev/data_architecture_ingestion.md)
for the rationale behind the table shape.

## Auth

Requests go out as `latchkey curl` ([`docs/dev/latchkey.md`](/docs/dev/latchkey.md)),
which adds `Authorization: Bearer <token>` by the request's URL host.
For Fastmail, the steps are in
[`docs/user/getting_your_data.md`](/docs/user/getting_your_data.md)
§"Fastmail", and which Fastmail credential reaches what is in
[`docs/dev/fastmail.md`](/docs/dev/fastmail.md).

For another JMAP server (Stalwart, etc.), register a latchkey service
for its host and store its token (the service name is only a label;
the URL host drives routing):

```sh
latchkey services register mail-example --base-api-url="https://mail.example.com/"
latchkey auth set mail-example -H "Authorization: Bearer $(pbpaste)"
```

Blob bytes come from the session's `downloadUrl`, which may be on a
different host than the API (Fastmail's is `www.fastmailusercontent.com`);
that host needs a credential too. Then set `jmap.hostname =
"mail.example.com"`; session discovery does the rest. Every key the
mode takes is in `../email_config/examples/complete_jmap.toml`.

The state token from `Email/changes` is kept per account in
`sync_scope_state`, so a run touches only the emails created, updated
or destroyed since the last one (§"Incrementality"). To list and fetch
the account again from nothing, reset the step (`datalib-pipeline reset`).
To mirror only some mailboxes, name them by their full label path
(`Work/Projects`) in `only_extract_labels`.

## API surface used

| JMAP method        | Purpose                                                 |
|--------------------|---------------------------------------------------------|
| `.well-known/jmap` | Session discovery → `apiUrl`, `downloadUrl`, accounts   |
| `Mailbox/get`      | Full mailbox list (first run + fallback)                |
| `Mailbox/changes`  | Incremental: created / updated / destroyed mailbox ids  |
| `Email/changes`    | The delta: created / updated / destroyed email ids      |
| `Email/query`      | Enumeration of a mailbox, or the account, not yet listed whole |
| `Email/get`        | Envelope and `preview` of every email owed (no body: see below); with no ids, the account's state before an enumeration |
| `downloadUrl`      | Each email's `.eml` bytes                               |

`Thread/get` is not called. A `threads` row is the ids of the emails
held for that thread, oldest first, written in the transaction that
writes or deletes one of them.

## Incrementality: listed, held, owed

The store keeps what upstream **listed** apart from what it **holds**,
and works out what it **owes** from the two each time it is asked
([`data_architecture_ingestion.md`](/docs/dev/data_architecture_ingestion.md#what-is-left-to-fetch-listed-minus-held)).
The holding and the owing are the shared `datalib_etl_web::owed`; what is
email's is the listing and how a batch is fetched and written
(`src/ingest/listed.rs`). The Gmail API mode keeps the same tables.

- `listed_messages` has a row per email upstream named, keyed by
  upstream's id, at a **version**: the state token of the response that
  last named it as changed. It is stored because a delta's answer cannot
  be asked for again once the token has moved.
- What is held for an email is `held_version` on its
  `listed_messages_bookkeeping` row: the version its row was fetched for,
  written by the loop in the transaction that writes the email.
- An email is **owed** when it is listed and not held at its listed
  version (`owed::owed`). Nothing marks an email as done and nothing
  remembers which emails a run meant to fetch, so a run that is killed,
  stopped or refused part-way leaves exactly the unfetched emails owed.
- `messages_listings` has a row per scope (a mailbox id, or `*` for the
  account) that an enumeration has listed to its end.

A run does three things with emails, in this order:

1. **Replays the delta.** Each `Email/changes` response is one
   transaction: what it names as created or updated is listed under its
   `newState`, what it names as destroyed is deleted, and the state
   token (`jmap:<account_id>:state:Email` in `sync_scope_state`)
   advances. The token never waits on a fetch. With no token to replay
   from — a first run, or `cannotCalculateChanges` —
   the run asks for the account's state now, saves it, deletes every
   `messages_listings` row, and lists every email again so that all of them
   are owed. No other error does this: an `Email/changes` that
   fails is a `problems` row, and the run goes on with what is stored.
   Listing again costs an `Email/get` of every email's envelope, but no
   `.eml` the store already holds is downloaded again.

   **Fastmail keeps less than two weeks of changes.** On a
   277k-email account, a state token 14 days old was refused with
   `cannotCalculateChanges`, so an account not synced for two weeks is
   listed again on its next run. At 50 emails to an `Email/get`, that
   was an hour of requests, nearly all of it spent waiting on Fastmail's
   answers (about a second each, ~40 KB): hence the batch size in step 3.
2. **Enumerates what is not listed whole.** The scopes wanted are the
   mailboxes `only_extract_labels` admits, or `*`. `Email/query` walks
   the ones with no `messages_listings` row, listing each page's ids; an
   email already listed is left as it is. The walk starts again every
   run until one reaches its end. Its last transaction records the
   scopes as listed whole and, when the walk covered the whole account,
   deletes every listed email it did not name. Widening
   `only_extract_labels` is therefore an admitted mailbox with no row,
   and it is enumerated until an enumeration of it finishes. A label
   path that matches no mailbox is a `problems` row.
3. **Fetches what is owed** with `owed::drain`, one `Email/get` at a
   time, each naming as many emails as the session's `maxObjectsInGet`
   allows, up to 500 (50 for a server that states none, which RFC 8620
   requires it to); one transaction per batch: the email rows, their thread
   rows and the stamp they satisfy. An email the server answers
   `notFound` for, or that a label filter keeps out, is gone: its
   listing, its row and whatever was held for it go.

Then the `.eml` phase downloads the body of every email that has none:
the same `owed::drain`, keyed by the `email_blobs` edge, eight
downloads at once. A flush is 256 bodies or 32 MB of them, whichever
comes first: the bodies go into the CAS, then the edge rows that name
them are written.

Destroyed emails hard-delete the row, its mailbox and keyword joins, its
read mark, its `email_blobs` edge, its listing and the sidecar row that held it, and
its thread row is rewritten or goes. The bytes stay in the CAS — another
email may share the same `.eml` blob, and doltlite's history retains the
prior state either way.

A mailbox a full `Mailbox/get` does not list comes off every email and
its row goes, the same as one `Mailbox/changes` reports destroyed.

## Whole threads

Under a label filter, every mode keeps whole threads by default
(`whole_threads`, a sibling of `only_extract_labels`, on unless set to
false): a message the filter keeps brings every other message of its
thread, whatever its labels or mailboxes. Archiving takes `INBOX` off
the start of a conversation, so the filter alone would mirror only its
newest messages.

The two API modes share one mechanism (`listed.rs`):

- **Which thread each message is in** is `thread_members`: a row per
  message in the account, mirrored or not, with its thread. One walk
  of the whole account fills it, recorded as the scope `#threads` in
  `messages_listings` once it reaches its end, when it also deletes every
  member it did not name. Gmail walks `messages.list`, whose pages name
  each message's `threadId` (5 quota units a page of 500), and
  `history.list` keeps it current, naming each message with its
  thread. JMAP walks `Email/query` and asks `Email/get` for each page's
  `threadId`s, and every later `Email/get` says the thread of what it
  fetched; `Email/changes` takes destroyed emails out. Listing every
  email again (step 1 of §"Incrementality") deletes the `#threads` row
  with the others, so the walk runs again. Gmail's `threads.get` is
  never asked: it costs 40 units a thread.
- **The rest of a kept thread is listed**, at the current token: every
  member of a thread holding an email the filter keeps (Gmail: by
  `emails.label_ids`; JMAP: by its mailboxes) that is not listed
  already. It is then owed and fetched like any other message, and
  kept whatever its labels, and on Gmail whatever its age: the walk
  that fills `thread_members` is not narrowed to `since`, so a kept
  message's thread reaches back past it. This happens before the fetch
  and again after it, when that fetch kept new threads.
- **A thread the filter no longer keeps goes whole**: after the fetch,
  a thread none of whose emails the filter keeps loses every email,
  unless one of them is still owed, since its labels may be what keeps
  the thread.
- **The thread's count** is `threads.upstream_email_count`: its
  members, once the walk is whole, and NULL before (and with no label
  filter, when every thread is whole). With `whole_threads = false`,
  `email_count < upstream_email_count` is a thread held in part. A
  thread whose count the index changed is written again at the end of
  the run.

**mbox** reads every message of the input whenever it reads it, so it
needs no index. A message whose thread (`X-GM-THRID`) a kept message
was already met in is kept as it is read. One met before any kept
message of its thread is remembered by its email id, and once the
whole input is read, if any of those turned out to be in a kept thread,
the input is read once more for them alone: a Takeout's parts are
streamed, so there is no seeking back. A thread's count is how many
messages the input holds for it. `whole_threads` is one of the settings
the "unchanged since the last read" stamp covers, so changing it reads
the input again. An mbox with no `X-GM-THRID` has a thread per message,
so nothing changes.

Under `gmail.fetch`, `whole_threads` belongs to a section: only a message
carrying that section's labels brings its thread.

Turning `whole_threads` off keeps what it mirrored until those messages
change (JMAP, Gmail) or for good (mbox, which never deletes for the
filter), as narrowing `only_extract_labels` does.

A store written before these tables existed is carried over by two
rungs of the migration ladder (`listed::migrate_from_cursors`, then
`listed::migrate_held_into_the_sidecar`): what it holds is listed and
held under no stamp, so its tokens stay good and nothing is fetched
again. A store from the days of a `fetched_messages` table runs only
the second rung, which moves the stamp each email was fetched for
into the sidecar.

## When part of a sync fails

Whatever part of a sync fails becomes a row in `problems`, and the
sync goes on with the rest. A row clears only when a later run tries
the same thing again and it works. The step fails only when nothing
useful is left to do: the store will not take a write, the credential
is refused before anything was mirrored, or the first listing fails
with nothing listed to go on with.

**JMAP.**

- A `Mailbox/get` that fails is a `listing:Mailbox/get` row. The
  mailboxes an earlier run stored still file the mail.
- An `Email/changes` that fails is a `listing:Email/changes` row. The
  state token stays where it was, and the next run replays from it.
- An `Email/query` walk that stops on an error is a
  `listing:Email/query` row. What it listed stays listed, and is
  fetched. Nothing is deleted, and its scopes are not recorded as listed
  whole, so the next run walks again.
- An `Email/get` that fails leaves its emails owed, and each gets a
  `listed_messages:<email id>` row with the attempt counted on its
  `listed_messages_bookkeeping` row; the fetch that works clears the
  row. A refused credential, a retry loop that gave up, or three failed
  batches in a row end the phase with one `phase:Email/get` row.
- An `.eml` that does not download is an `email_blobs:<edge id>` row,
  and every run tries again any `.eml` it does not hold. One over
  `blob_size_limit_bytes` is a warning (`over_size_limit`), not a
  failure.
- Some download failures stop the `.eml` phase early: a refused
  credential (401/403), a retry loop that gave up, or twenty failures in
  a row. Any of these would fail every remaining `.eml` the same way.
  The run stops downloading, records one `phase:eml_download` row that says
  why, how many it downloaded and how many are left, and commits
  everything it downloaded. The step then ends `incomplete` rather than
  `succeeded`, and render reads what was committed. The next run
  downloads the rest, and the row clears once a run gets through the
  phase.
- A run that is killed keeps what it had sealed: each `.eml` flush
  (above) is a point where it may seal.

**Gmail API.**

- A message that would not fetch stays owed, and gets a
  `listed_messages:<Gmail id>` row with the attempt counted on its
  `listed_messages_bookkeeping` row. Every later run asks for it again,
  and the fetch that works clears the row. It does not hold the
  `historyId` cursor. A message that fetched but would not store is the
  same: owed, with its row, until a fetch stores it.
- A message whose `.eml` was over the limit is a warning on its `.eml`.
  It is owed again once it fits under the limit, because it is held with
  no bytes. If Gmail answers 404 for it then, the message was deleted,
  and it goes.
- A `messages.list` walk that fails is a
  `listing:messages.list <label>` row. The other labels are still
  walked. The label that failed is not recorded as listed whole, so the
  next run walks it again.
- A refused credential, a spent daily quota, or a retry loop that gave
  up ends the fetch with one `phase:messages.get` row. The run does
  not fail: what it fetched is committed, and the step ends
  `incomplete` rather than `succeeded`; the next run fetches what is
  still owed. With nothing mirrored at all, the run fails instead.
- The search for muted messages is a `listing:messages.list muted` row
  when it fails. No mark moves, and the next run asks again.
- The walk of the whole account that fills `thread_members` is a
  `listing:messages.list threads` row when it fails (JMAP's is a
  `listing:Email/query threads` row). The run goes on,
  and the next run walks it again; until a walk reaches its end, no
  thread's count changes.
- A Takeout the source starts from
  ([`email_download_modes.md`](/docs/dev/email_download_modes.md)
  §"Starting from a Takeout") reports a file it cannot read as a
  `listing:mbox <file>` row, as the mbox mode does, and messages with
  no Gmail id as one `skipped:takeout` row per file. Neither stops the
  API part: what the Takeout did not supply is fetched whole.

**mbox.** The input is a `.mbox` file or a folder holding some, or a
Takeout as Google sent it: one `.zip`/`.tgz`, or the folder holding
every part of one export (`datalib_etl_files::archive`). A folder of
parts is that Takeout, and anything else in it, an unpacked copy
included, is passed over, as the `google_takeout` source does. A part's
`.mbox` entries are read straight out of it, never unpacked to disk,
and each is named `<part>/<entry>` in a problem row. A folder of
`.mbox` files is an export, which anyone can make (`etl/files/README.md`
§ "An export can be made by anyone"), so a symbolic link in it is not
followed: it is a walk error, a `listing:files` row naming it.

A run reads every `.mbox` or none. It reads none when the input's
files (the `.mbox` files, or the parts) hash to what the last clean
read saw, through the host's fingerprint cache, and the settings it
reads them with (`path`, the account fields, `only_extract_labels`)
are the same: the `email/mbox_read` stamp in `ingested_files`
(`datalib_etl_files::read_stamp`). A run that read every file without a
problem and was not stopped writes that stamp; any other leaves the old
one, so the next run reads everything again.

The folder is the unit of completeness: two files can hold one message and rows are keyed by the message, so
only a clean read of every file says what left the input. A run that
gets one stores what it read and deletes every email no file holds,
every name-keyed label no message carries (when no label filter is
set), and everything filed under an account other than the configured
one: its emails, threads and name-keyed labels, then its row. That is
how a changed `account_id` (configured, or made from the input's name)
moves the mail. A changed `only_extract_labels` changes the stamp, so
the next run reads everything, and the prune counts every message it
met, filtered or not, so narrowing the filter deletes nothing.

A file that will not open, whose read fails part-way, or that holds no
message at all (0 bytes, or not one `From ` line) is a
`listing:mbox <file>` row. A part that will not read is a
`listing:files` row, since the files past the failure were never seen. An mbox has no envelope that could say "no
messages", so an empty file is never read as an emptied mailbox;
deleting the file is what drops the messages only it held. Messages
that will not parse are one `skipped:mbox:` row per file, naming it,
until a run reads that file without them. While either kind of
problem is present, or the walk of the folder missed an entry
(`listing:files`), the run deletes nothing, and if it would have, a
`listing:removed_records` row says how many emails wait. On a run that
reads every message, an `only_extract_labels` entry that no message
carries becomes a `config:` row.

A run that reads rewrites each email's `_bookkeeping` stamp, so it
commits even when nothing in the files moved (a widened label filter);
the `.eml` bytes and their edges are written only for an `.eml` the
store does not hold yet. A run that skips the read writes nothing.

## Rate limits

Fastmail doesn't 429 us in practice — JMAP's batch shape (one
methodCalls envelope = one HTTP request, regardless of how many
created/updated ids it carries) keeps the request count tame. A 429 or
502–504 is retried with backoff, honouring `Retry-After`, by the shared
HTTP layer (`datalib_etl_web::http::default_retryability`); a 500, or an
unassigned 5xx (509, or 512 and above), is sent up to two more times.

## Tests

**Nothing exercises the real JMAP wire format**: there is no recorded
JMAP fixture or live test (`playback_roundtrip.rs` is an empty
placeholder). The `jmap_*.rs` tests replay hand-written answers in the
shapes RFC 8621 gives, built by `jmap_tape.rs` from a small model of an
account. `jmap_interrupt.rs` and `gmail_interrupt.rs` are the
interruption test: a download cut off at each request in turn and run
again must leave the store an uninterrupted run leaves, from an empty
store and from the store an earlier run left. `tests/email_tests/jmap_render.rs` builds a parsed store in
memory with real `.eml` bytes and renders it; `jmap_mbox.rs` runs the
mbox mode end to end over `tests/fixtures/mbox/star_trek.mbox`.
`gmail_takeout_seed.rs` starts a Gmail mirror from a Takeout: no seeded
message is fetched whole, a message Gmail no longer has goes and stays
gone, and a relabel asks for labels alone.
`gmail_preview_and_muted.rs` holds the snippet through a relabel, fills a
missing preview from the bytes at no quota, and follows the muted search
both ways and through a failure.
`gmail_whole_threads.rs` and `jmap_whole_threads.rs` keep the start
of a thread whose newest message the filter keeps, drop a thread the
filter no longer keeps, and count a message the filter drops toward
its thread; `jmap_mbox.rs` and `mbox.rs`'s own tests do the same for an
mbox.
`jmap_start_over_prunes.rs` lists an account again: what upstream
destroyed meanwhile goes, and each `Email/get` names as many emails as
the session's `maxObjectsInGet` allows.

**Most tests call a download function directly**, with options they
build by hand, so they do not see how a config becomes those options
or how a run is sealed. `Mirror::sync` in `support.rs` closes that gap:
it runs the real `datalib-step` binary on a source's `[steps.params]`,
as the runner does, answered from the same playback fixtures, and
returns the summary the run recorded in `sync_runs`. The whole-thread
tests use it, and so do the live Gmail tests
(`bazel run :gmail_live`), which run the step with no playback against
whichever account latchkey holds. A new test that turns on a setting
should go through it.

## The raw store's shape

One schema regardless of where the data came from — mbox and JMAP both
populate it, and the mbox path synthesizes a JMAP-shaped envelope so the two
are identical downstream.

### The `.eml` is the canonical body

The RFC 5322 `.eml` is the **complete backup** of a message: body, headers and
every MIME part, attachments included. It is stored in the shared per-source
CAS, its edge in `email_blobs` named by the `blobId` in the email's
payload, and everything else is metadata around it.

Every download stores an `.eml` typed `message/rfc822`, the type the
blob store takes a message apart by to serve a part or hand a picture to
`embed_images` (`datalib_blob_store::part_of`). The JMAP download does not
keep the type the server answers with: Fastmail answers a `.eml`
`text/plain; charset=utf-8`. Rung 18 types as `message/rfc822` every
`.eml` an `email_blobs` edge names, in the blob store beside the raw
store, for the ones an older build stored as Fastmail typed them.

One header is kept out of it. A Takeout writes each message's Gmail labels
into its bytes, as `X-Gmail-Labels:`, so a relabel in Gmail would make the
next export of the same message a different file. The mbox download cuts
that header out before it hashes and stores the bytes, and keeps it in the
payload as `_source.xGmailLabels`: `header`, its lines exactly, and `at`,
the byte offset it came from. `envelope::with_labels_header` puts the
message back together as exported. The labels themselves are read from
the header into `mailboxIds` and `keywords`, as before. Rung 14 forgot
every mbox's read stamp, so a store from before is read again once and
its messages stored without the header. The copy with the header that an
older build stored is then deleted from the blob store, key and bytes,
once the run is sealed: the download hands it to the session only when
its hash is the hash of the message just read, so the stored `.eml` and
the kept header make exactly those bytes again. Any other replaced
`.eml` stays in the blob store.

Concretely, there is no `email_attachments` table. The parts inside an `.eml`
are reachable by mail-parsing the bytes at render time, so we don't download
them into separate CAS entries during ingest. Both mbox and JMAP store *only
the `.eml`*.

### A remote image a person let load is a copy in the CAS

An email's HTML can load images from its sender's host, and loading one
tells that host the email was read. The viewer loads none until a person
lets it, by a row in the app's allow store (`docs/dev/app_stores.md`
§"Remote media"). Every run, whatever the method, ends with one pass
(`ingest/remote_images.rs`):

1. **List.** Each email whose `.eml` is held and has not been read for
   them is read once: every `src`, `srcset` candidate, `poster`,
   `background` and style `url(…)` its HTML parts load from another
   host (`datalib_etl::remote_media`, the reader every source shares)
   becomes an edge in `email_remote_media`
   keyed by its URL, without bytes. `email_remote_scans` keeps which
   `.eml` each email was read from, so a replaced `.eml` is read again.
2. **Fetch what a person let load.** An edge without bytes whose URL an
   allow row covers (the URL, its host, the email's thread's document, or
   this source: `app_schema::remote_media::covering`) is owed, and is
   fetched through `datalib_remote_fetch`
   (`datalib_etl_web::remote_media::fetch_allowed`). That fetch reaches only public
   addresses, keeps only an image, video or audio answer, and holds it to
   `common.blob_size_limit_bytes` and 50 MiB. A URL the app server's
   retired proxy kept a copy of under `system/remote_media/` is taken
   from that copy instead, and its host is not asked
   (`datalib_core::asked_for::kept`). Its bytes go into this source's CAS
   like any other file, and the same URL under another email is not
   fetched again.

An answer that no later run would change (a 404 or 410, not media, a
private address, too many redirects) deletes the edge, and the email is
not read for it again. A failure that might pass is owed again next run.
An image nobody let load is listed and never fetched.

Render points every reference at its key,
`/data/<group>/<function>/ref/email_remote_media/<url>`
(`remote_media::rewrite`, beside the `cid:` rewrite), whether or not the
store holds it, so a thread's bytes do not change when an image lands
and nothing renders again. The edge's key resolves once the image is
held. Until then the viewer holds the image back, as it does any remote
reference, and a person's **Load** writes the allow row and starts a
sync of this source's ingest step, which fetches it. The edge's name
ends in `_remote_media`, which is how the viewer tells a third party's
image from a file of the source's own
(`datalib/backend/blob_store/README.md` §"Keys").

The tables came with ladder rung 11, which creates them so that a new
table does not clear the mailbox's cursors. The first run after it reads
every held `.eml` once.

### `emails` carries the envelope as `payload`

`EmailRow` is payload-shaped like every other entity table: the `id`/`payload`
pair plus promoted columns (time, subject, from/to/cc, message-id, threading
headers, the `.eml`'s blob ref). The payload is the JMAP `Email/get` envelope
— envelope only, since the body comes back from the `.eml`. The promoted
columns exist for indexing and cheap projection; the `mailboxIds` / `keywords`
join inputs are read back out of the payload.

### Whether an email was read is a read mark

Every email has one row in `read_marks` (`datalib_etl::read_marks`,
the table every source with read state shares): `read` is 1 or 0, keyed
by the email's id. Each mode decides it the way JMAP does, by `$seen`:
JMAP's own keyword; for Gmail, the absence of the `UNREAD` label; for
an mbox, the absence of an `Unread` entry in `X-Gmail-Labels` (an mbox
without that header reads as read: `Status:` and `X-Status:` are not
read). `$seen` is then kept nowhere else: not in `email_keywords`, not
in the payload's `keywords`, and `UNREAD` is not in `label_ids`. A mark
changes often and on its own, and kept on the row it would rewrite the
whole envelope each time; in its own narrow table it costs one small
row. It is content, so a read upstream moves the store's version and
the render redraws the thread holding that email (`read_marks::moved`).
Rung 8 of the ladder moves the `$seen` an older build kept into marks.

Whether its thread is muted sits beside `read`, in `muted`, for the same
reason. JMAP's is the keyword `$muted`, and an mbox's a `Muted` entry in
`X-Gmail-Labels`, each kept nowhere else. Fastmail lets a person mute a
conversation, but no account we have tried held one, so that it answers with
`$muted` is what the draft standard says rather than what we have seen.
Gmail's API has no such label: it is absent from `labels.list`, and
`labelIds=MUTED` is refused. So each Gmail run walks one search (`is:muted`,
5 quota units a page), sets `muted` from its result on each message it
fetches, and at the end writes the marks that differ. A search that fails is a
`listing:messages.list muted` row and moves no mark, since a list that
stopped short would read as messages being unmuted; a message fetched in
that run has `muted` NULL until a later run's search succeeds. A mute
moves the store's version but is not a moved mark (`read_marks::moved`),
since no document shows it. Rung 9 adds the column, moves a `$muted`
the store already holds, and clears the mbox's read stamp so its labels
are read again.

### `emails.preview` is a line of the body

A list of mail should not have to open every `.eml`, so the row keeps one
line of the body as plain text. It comes from the first of these that has
something to say:

1. **Upstream.** Gmail's `snippet`, on every `messages.get` format we use,
   with its HTML entities decoded (a real snippet says `it&#39;s`), or a
   JMAP server's `preview`.
2. **The row's own**, when a Gmail relabel comes from the label walks, which
   name no snippet.
3. **The bytes** (`envelope::preview`): for an mbox and a Takeout, which have
   no snippet, and at the end of a Gmail or JMAP run for any row whose
   `preview` is NULL with its `.eml` held
   (`preview::fill_from_held_bytes`). That covers what a store held before
   the column existed, at no quota.

An empty string means the message has no text, and it is not asked again. On
one Fastmail account a third of the mail had an empty `preview`, and each
message had no text in its body: the server's answer stands.

It is a column and not part of the payload, as the body is not, and RFC 8621
lets a server's change between two fetches of one email. A refile rebuilds
the row from its payload and keeps the column. An email whose `.eml` is
over the size limit has what upstream said or, with nothing said, NULL.

### Gmail's own ids and labels

For Gmail, `id` and `thread_id` are Gmail's message and thread ids,
spelled one way whether the API or a Takeout named them: lowercase hex
zero-padded to 16 digits (`envelope::GmailId::key`). Gmail's web URLs
and the API spell the same hex without the padding, which only an id
from Gmail's first months has. A row the Gmail API answered for also
carries `label_ids`, Gmail's label ids as a sorted JSON array
(`["INBOX","STARRED"]`). The labels are read back from the row's
mailboxes and keywords, so `STARRED` and `IMPORTANT` are among them;
`UNREAD` is the email's read mark and is not. A label filter naming
`UNREAD` keeps the emails whose mark says unread. It is NULL for JMAP and mbox rows, and for
a Takeout's until Gmail sends its labels. Rung 6 of the ladder fills it
on a store from before; rung 7 rewrites the decimal thread ids older
builds stored (the spelling of a Takeout's `X-GM-THRID`) in hex.

### The `.eml` hash lives on `email_blobs`, not on `emails`

That column has a second writer — the blob-download pass backfills it after
the envelope row already exists — so it lives on its own CAS edge table, like
every other provider's attachment edge. That keeps `emails` single-writer, so
re-upserting a changed envelope (flag or move churn) never clobbers a stored
hash.

An email has one edge, for the `blobId` its payload names. Its bytes can
still change under the same id: an mbox message whose body was edited,
an Apple Mail message whose file Mail rewrote, or every Gmail mbox
message once, when rung 14 has it read again without its labels header. The transaction
that writes the new edge deletes the email's other edges, with their
sidecar rows and their `email_blobs:` problems
(`db::drop_superseded_eml_edges_in_tx`). Rung 13 did the same to a store
from before, keeping the edge the dropped `emails.blob_id` named.

### Where a thread sits

A thread sits in its account, a place, and is filed under every mailbox
any of its emails is in. A JMAP mailbox nests by `parentId`; a Gmail
label, and an mbox's or Apple Mail's mailbox, by the `/` in its name,
with a level no mailbox is named for keyed by its path. Every account and
every mailbox the store holds is emitted once, an empty one too, as the
mail client lists it (`email_render/src/render/render.rs`, `containers`),
under one render unit that reads `accounts` and `mailboxes` whole. An mbox has no mailbox list of its
own, so its mailboxes are the labels its messages carry. The label
filter below chooses which threads render, not which mailboxes are
listed.

### The render's label filter

When the render step sets `only_render_labels`, a thread renders if any
of its emails is filed under one of those mailboxes, and the whole
thread renders. The filter is decided in SQL (`KEPT_THREADS` in
`email_render/src/render/parse.rs`): a run loads the rows of the
threads it keeps and nothing of the others. On a full walk the threads
it keeps out are listed by key alone, so that any documents they still
have go.

A run renders every thread the filter keeps, not just the changed ones,
only when the mailbox tree changes in a way that can move a thread
into or out of the filter: a mailbox added or removed, or its name or
parent changed (`MAILBOX_TREE_MOVED`). Any other change to a mailbox
row re-renders only the threads that looked that mailbox up. This
matters because only a mailbox's counts are kept out of `payload`
(they go in the sidecar's `volatile_payload`); every other key the
server returns is stored as it came. Fastmail adds keys of its own to a
mailbox (`autoLearn`, `hidden`, `splits`, `purgeOlderThanDays` and
others), and it has been seen to drop them from one mailbox between two
syncs; re-rendering on such a change would re-render every thread the
filter keeps for a change no document shows.

### Google Talk chats

Before Hangouts (May 2013), Gmail kept each Google Talk chat as one
email under the label `Chat`, and an import of that mail (Fastmail's
"Gmail Import", a Takeout mbox) keeps them as ordinary emails. Such an
email:

- has no `Subject`, no `Date`, and a `Message-ID` ending in
  `.chat@gmail.com`;
- is `From` the other person and `To` the account;
- is `multipart/alternative`: a `text/xml` part holding the chat, and a
  `text/html` copy of it as bold names and lines.

The XML is a `<conversation>` in the namespace
`google:archive:conversation`, holding one Jabber `<message>` per line
said, each with `from` and `to` (bare addresses, or with a `/resource`),
a plain `<body>`, sometimes an XHTML copy of it, and
`<time ms="…" xmlns="google:timestamp"/>`, Unix milliseconds.

The render (`email_render/src/render/google_talk.rs`) draws each line as
a `Google Talk Message` of the email's thread, after the email's own
row. That row keeps the email's ids and labels and says how many lines
follow, in place of the HTML copy. A line's uuid is
`ids::talk_message`, the email's id and the line's place in the chat. A
thread of chats alone, with no subject, is named after the person the
chats are from. An XML part the render cannot read leaves the email as
it was, with a problem on it.

### Tables

| table | shape |
|---|---|
| `accounts`, `mailboxes`, `threads`, `emails` | payload-shaped entity tables, each with a paired `<table>_bookkeeping` sidecar; a mailbox's counts live in the sidecar's `volatile_payload` |
| `listed_messages` | JMAP and Gmail API modes: a row per message upstream named, with the token that last named it as changed; its `_bookkeeping` sidecar counts the fetches and holds, in `held_version`, the token the email was fetched for |
| `messages_listings` | JMAP and Gmail API modes: the mailboxes or labels (or `*`) an enumeration has listed to its end, and `#threads` for a whole `thread_members` |
| `thread_members` | JMAP and Gmail API modes under a label filter: a row per message in the account, keyed by upstream's id, naming its `threads` row; see "Whole threads" |
| `email_mailboxes`, `email_keywords` | N:M join tables with a synthesized `id` PK, refreshed delete-then-insert per email upsert; no sidecars. Indexed on `email_id`, which that delete and render's load both look up by, and on the other side (`mailbox_id`, `keyword`). `email_keywords` never holds `$seen` |
| `read_marks` | one row per email: whether it was read (`read`) and whether its thread is muted (`muted`), keyed by the email's id; written with the email, gone with it |
| `email_blobs` | CAS edge carrying the `.eml` `blake3`, NULL until the bytes land; one per email (`owner_id`), named by its blob id (`name`) |
| `ingested_files` | the shared per-file stamps (`datalib_etl_files`): `email/mbox_read` (an mbox read through), `email/takeout_seed` (a Takeout seeded beside `gmail`) and `email/apple_mail` (Mail's message files); JMAP writes none |
