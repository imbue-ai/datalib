# ChatGPT: download

The `chatgpt` source mirrors a chatgpt.com account's conversations into
a raw doltlite store. It has two ingest methods; an ingest step names
one, or both (§"An export and the API together"):

| table                     | reads                                         | signs in |
|---------------------------|-----------------------------------------------|----------|
| `[steps.params.api]`      | chatgpt.com's web API, one request per conversation | yes |
| `[steps.params.export]`   | a data export's `.zip`, or the folder it was unzipped into (below) | no |

The API method:

```toml
[[groups]]
id = "chatgpt"
type = "chatgpt"

[[steps]]
id = "chatgpt/ingest"
command = "datalib-step run ingest chatgpt"
network = "any"
[steps.params.api]
since = "2025-01-01"              # only conversations updated at/after this; move it back to backfill
max_listing_pages = 20            # cap on listing pages (100 conversations each)
max_conversations_per_run = 100   # cap on conversation fetches per run
refetch_newest_conversations = 3  # fetch the 3 newest again every run
seconds_between_requests = 0.5    # wait between conversation fetches
# conv_uuids = ["https://chatgpt.com/c/<id>"]   # fetch exactly these, skip the listing
```

`[steps.params.latchkey_settings]` picks which latchkey identity to
authenticate as when more than one is stored for the service
(`datalib_source_common::LatchkeySettings`).

## What the store holds

```
<data_root>/<group>/ingest/
  entities.doltlite_db   # the tables below, plus a <table>_bookkeeping sidecar each
  blobs.sqlite      # attachment bytes, content-addressed by blake3
```

`entities.doltlite_db` — the schema is `ingest/schema_raw.rs`:

| table                 | one row per                | columns beside `id` + `payload`                     |
|-----------------------|----------------------------|-----------------------------------------------------|
| `account`             | account                    |                                                     |
| `conversations`       | conversation               | `title`, `update_time`                              |
| `chatgpt_attachments` | (conversation, attachment) | `owner_id`, `name`, `blake3`                        |
| `ingested_files`      | file of the export, as last read whole | `scope`, `rel_path`, `blake3` (`file_checkpoint`) |

`conversations_by_gizmo` indexes each conversation's
`json_extract(payload, '$.gizmo_id')`, the project or custom GPT it was
held in, so the render lists them without reading a payload. It is an
expression index, not a column: an open adds it over the rows a store
already holds, with no rung and no refetch.

`payload` is the endpoint's JSON response, stored as JSONB, with two
changes, both because an unchanged conversation has to serialize
identically to itself:

- The top-level arrays the API returns as a *set* (`safe_urls`,
  `blocked_urls`, `disabled_tool_ids`, `plugin_ids`) are sorted before
  the write, because the API returns them in a different order on every
  fetch (`canonicalize_conversation_payload`). Every other array keeps
  the order the API sent — `mapping.*.children` is branch order,
  `content.parts` reading order.
- Each message's `metadata.model_switcher_deny`, the models ChatGPT's
  switcher refuses there, is in the sidecar's `volatile_payload`
  (`CONVERSATION_VOLATILE_PATHS`): it grows whenever OpenAI ships a
  model, with the conversation's `update_time` unmoved. A row stored
  before it moved keeps the list in its payload until that conversation
  is fetched again, which changes the row once.
- The account's `first_name` in `/me` is in `account_bookkeeping`'s
  `volatile_payload` (`ACCOUNT_VOLATILE_PATHS`): `/me` answers it on some
  calls and null on others for the same account. Every conversation
  reads the `account` row, so in the payload the flip would re-render every
  conversation on most syncs. Render never reads it.

A message id is unique within its
conversation, not across them: a conversation branched into a new chat
repeats the original's (`../chatgpt_render/TRANSLATE.md` §"A message id
is not unique across conversations"). Stock `sqlite3` cannot open the store;
`docs/dev/doltlite.md` has the one-pipe export.

Per-fetch state (`held_version`, `last_error`, …) is in each table's
`_bookkeeping` sidecar; `datalib/backend/etl/README.md` explains the
split.

## What is owed

The download keeps two facts apart and computes the rest
([`data_architecture_ingestion.md`](/docs/dev/data_architecture_ingestion.md#what-is-left-to-fetch-listed-minus-held)):

- **Listed:** what the listing names, at its `update_time`.
- **Held:** a conversation's sidecar `held_version`, the `update_time`
  its stored copy was fetched at, written in the transaction that
  stores the row and the attachment edges for the files it names. An
  edge's sidecar holds the version its conversation was held at once
  its bytes land.
- **Owed** is the difference, asked of the store each run: a listed
  conversation not held at the version listed, and an edge not held at
  its conversation's version.

Nothing is marked done, so a run cut off anywhere, killed or stopped,
leaves a store the next run finishes:
`tests/chatgpt_tests/interrupt.rs` cuts a replayed run at every
request and requires the store an uninterrupted run leaves.

## One run

1. **`/backend-api/me`** — always fetched; it pins the account the run
   reports under and is cheap.
2. **List** `/backend-api/conversations?offset=&limit=100&order=updated`,
   newest-updated first, until the pages run out, `max_listing_pages` is hit,
   a page fails, or — with `since` set — a page ends past the cutoff.
   Then the same walk again with `&is_archived=true`: the plain listing
   leaves an archived conversation out, so without it archiving a chat
   would delete it from the mirror. (Measured: an archived chat left the
   plain listing, was the archived listing's one item, and still
   answered its detail; unarchived, it came back.) The two are one
   listing, and it is *complete* only when both walks ran out of pages.
   A complete listing can still be short: for about fifteen minutes
   after that unarchive, the plain listing named 104 of 582
   conversations, every one of which still answered. A sync then would
   have deleted the rest, and doltlite history is what brings them
   back; the next sync after the listing recovers fetches them again.
3. **Prune**, only after a complete walk: a conversation the store
   holds that neither listing named was deleted on chatgpt.com, so
   it is deleted here with its edges (its rows stay in doltlite
   history). An incomplete walk says nothing about the pages it never
   asked for, so it prunes nothing; with `since` configured, most runs
   stop early and prune nothing. With `when_deleted_upstream =
   "keep_local_copy"` it deletes nothing either: the conversation stays
   as last fetched, and the summary counts it as `kept_deleted_upstream`
   ([`docs/dev/deleted_upstream.md`](../../../../../docs/dev/deleted_upstream.md)
   says why someone wants that).
4. **Conversations owed**, the never-fetched first, then the stale, so
   a run cut short by a rate limit spent its budget on new work, then
   the `refetch_newest_conversations` most recently updated, held or
   not, as a check against the live copy; at most
   `max_conversations_per_run` of them. Conversations older than `since` are never
   detail-fetched (`out_of_scope` in the summary), but rows already
   stored stay — moving `since` further back later lists the newly in
   scope ones as owed. Each is `/backend-api/conversation/{id}`,
   stored with its edges, one to a transaction, sealed as they land.
5. **Attachments owed**, from the edges the store lists (below).

`conv_uuids` replaces steps 2–4 with exactly the named conversations
(bare ids or paste-able `https://chatgpt.com/c/<id>` URLs), each
fetched every run since nothing lists them; nothing is pruned. The
listing's settings (`since`, `max_listing_pages`,
`max_conversations_per_run`, `refetch_newest_conversations`) then do
nothing, and each one set is a warning row (`ignored`) on the Manage
screen. `seconds_between_requests` still applies.

### The version is the update time in whole seconds

The listing endpoint reports `update_time` as an ISO-8601 string; the
detail endpoint reports it as a Unix-epoch float, and that is what the
row stores (JSON-encoded, `1710959331.420159`). The two never match as
text, so the version a conversation is listed and held at is
`update_time` reduced to whole seconds (`version_of`). One that will
not parse is kept as written. `since` is compared at the same grain.

### The listing can trail the detail

For most conversations the two name the same instant. For some the
listing's is earlier: it is about the time of the newest message,
while the detail's moves on with a later write, such as the title
ChatGPT names a new chat with seconds after its first answer.
Measured on a real account of 582 conversations, 99 were listed
between one second and about two days before their detail's
`update_time`, and none after it.

So a conversation counts as up to date when it is held at the version
listed *or later*, the two compared as whole seconds
(`owed_missing_first`). A listing run holds a conversation at the
version listed; one held from its detail (`conv_uuids`, an export) is
held at the detail's, and an exact match would fetch every one of the
lagging ones again for nothing. A conversation that changes gets a new
message, which moves the listing's time past anything held before.

### Attachments

For every `metadata.attachments[]` entry and `asset_pointer` in a
conversation, the conversation's transaction writes a
`chatgpt_attachments` edge with no `blake3`; a refetch that no longer
names a file drops its edge. The attachment loop asks
`/backend-api/files/{id}/download` for a signed URL and fetches the
bytes behind it, both through `latchkey_curl`, and stores them in
`blobs.sqlite` keyed by blake3. Signed URLs rotate; bytes do not, so a
file whose bytes the CAS already holds under any conversation is not
fetched again (delete `blobs.sqlite` *and* reset the ingest step, and
the next sync re-pulls). The name and MIME type render needs stay in
the conversation payload.

A file that does not land is owed, with its edge's `problems` row
saying why, which render shows on the conversation's page; the next
run asks again. A file chatgpt.com answers `404` or `410` for is gone,
not failed: its edge is held with a `not_found` warning, and asked for
again only when its conversation changes.

### When part of a sync fails

Only two things fail the step: `/me` failing (the credential is not
working), and the first listing page failing with no conversation
stored to fall back on. Anything else is a `problems` row, and the sync
goes on with what it has:

- **A conversation that will not fetch** is owed, with its
  `conversations:<id>` row; render shows it on that conversation. The
  row clears when it lands. A `404` on the detail of a conversation
  the listing names is such a failure: what the mirror holds stays, and
  only a complete listing that leaves it out deletes it.
- **A listing page that fails** after the first keeps the pages before
  it. The walk is then incomplete, so nothing is pruned, and the run
  records `listing:conversations`. Every run lists again, so the next
  clean listing clears it. A `200` whose body has no `items` array is
  a failed page too, the first one included: only an `items` that is
  an empty array says the listing has ended.
- **A rate limit** — a `429` is retried with `Retry-After`, or
  exponential backoff when the header is absent, inside the shared
  `latchkey_curl`; when that gives up, the loop that hit it ends the
  run's requests, since every later request would be refused too, and
  records `phase:conversations` or `phase:attachments`
  (`listing:conversations` when the listing hit it). The step ends
  `incomplete`, not `succeeded`. What was left is still owed, so the
  next run fetches it, and that run's report clears the row.
  Twenty-five failures in a row end a loop the same way.
- **A named conversation** (`conv_uuids`) that answers `404` is
  `config:conv_uuids:<value>`; any other failure is its
  `conversations:<id>` row, as above. Every named conversation is
  fetched every run, so both clear when it answers.
- **An attachment** is its edge's row (see Attachments above).

The `listing:`/`phase:` and `config:` rows of a run that got to its end
replace the last run's. A run cut short by the rate limit adds its rows
and clears none, and does not rewrite the `config:` rows, since it did
not check every named conversation. A run that was asked to stop
clears none, and records nothing about a request the stop refused.

A reset (`datalib-pipeline reset`) empties all three tables and their
bookkeeping, so the next sync's diff against the pre-reset commit is
exactly what upstream changed. The CAS bytes survive, but with the
edge rows gone every attachment is fetched over the wire again and
lands on the hash it already had.

## The `export` method: ingesting a data export

ChatGPT's Settings → Data controls → Export data emails a link to a
`.zip` of the whole account. `[steps.params.export] path = …` names
that zip, read in place, or the folder it was unzipped into. Inside
(as of an October 2026 export):

```
export_manifest.json           # names every file; `logical_files` lists the parts below
conversations-000.json, -001…  # `conversations.json`, split into parts of 100
user.json                      # the account: id, email
file_<id>.dat                  # attached and generated files, no extension
conversation_asset_file_names.json, library_files.json, chat.html, …
```

An export can be made by anyone (`etl/files/README.md` § "An export can
be made by anyone"). A zip that expands too far, or a symbolic link
anywhere in the unzipped folder, fails the run before the store is
touched, and the message says which.

The root is the folder holding the shallowest `export_manifest.json`
(`sites/` has one of its own), or, in an export without one,
`conversations.json`; so a zip of the unzipped folder reads too
([`src/ingest/export_archive.rs`](src/ingest/export_archive.rs)). The
ingest ([`src/ingest/export.rs`](src/ingest/export.rs)) writes the rows
the API walk writes, and makes no request, so no rate limit applies:

- **Conversations.** Every part the manifest lists is read; a listed
  part the export lacks fails the run, since read as a smaller export
  it would prune what that part holds. Each conversation is stored as a
  detail fetch would be (`parse_conversation`, volatile fields and all)
  and held at its `update_time` in whole seconds: the detail's, which
  the listing can trail (above). One the store already holds at that
  version is not written again.
- **What an export leaves out.** Its conversations carry the user's and
  the assistant's messages and nothing else: no tool messages (code
  output, a file read, a generated image's step), no system prompt, and
  no node's `children`, with each `parent` pointing past what was left
  out. Render walks `parent`s and never reads `children`, so a page from
  an export is the page from the API less its tool steps
  (`an_export_renders_every_message_but_tool_and_system_ones`). The API
  fills them in when it next fetches the conversation, which it does only
  once the conversation changes.
- **The account.** `user.json` becomes the `account` row when the store has
  none. An export of an account other than the one the store holds is
  refused before anything is written, since its prune would empty the
  mirror.
- **Attachments.** The edges are the files each conversation names, as
  for the API. Their bytes come from the export's own copy, found by the
  file id that starts its name (`file_00ab….dat`; `file-AbC123-notes.pdf`
  in an older export) anywhere under the root; the name and MIME type
  render shows come from the message, as for the API. A file the export
  does not have stays owed, counted in one `phase:attachments` row: an
  `api` run fetches it (beside `api`, no row: the API run that follows
  does). A generated file (an image, a diff) is in the
  export with a `library_files.json` row, but the tool message that
  named it is not, so nothing names it and it is not stored.
- **Deletions.** The export is a complete snapshot, so a stored
  conversation it does not list is deleted with its edges, in the
  transaction that writes the rest, unless `when_deleted_upstream =
  "keep_local_copy"`, which keeps it. Entries none of which has an id are
  a shape this reader does not know, not an empty account: they delete
  nothing and are a `phase:conversations.json` row.

**An export unchanged since it was last read is not read again.**
`file_changes_scan` fingerprints the zip, or every file of the folder, and the
`ingested_files` table (`file_checkpoint`, scope `chatgpt:export`)
holds what they were when the last read finished; a run that finds them
the same is skipped (`export unchanged since it was last read`). The
stamp is written only after the whole export, attachments included, is
read, so a run cut off partway reads it all again. The same bytes
downloaded again are no change.

A source that only ever reads exports takes a newer one by pointing
`path` at it. Never turn an `api` step into an `export`-only one: the
export's prune deletes every conversation made after it was taken. Put
the export beside `api` instead (next).

### An export and the API together

The way past the API's rate limit on a large account: an ingest step
that names both tables seeds the store from the export, then runs the
API download over it (`plan_ingest`, in that order).

```toml
[steps.params.api]
[steps.params.export]
path = "~/Downloads/chatgpt-export.zip"
```

1. **The export fills gaps** (`Reading::FillGaps`). It writes the
   conversations the store has never held, and only those: one the
   store holds stays as it was stored, whichever is newer, because the
   API copy carries tool steps the export's lacks and the API decides
   what is current. It deletes nothing. Its files land as above. Like
   any export read, it is skipped while the export is unchanged, so on
   most syncs this phase costs a fingerprint check.
2. **The API runs as it does alone** (§"One run"), and finds every
   conversation the export wrote already held: it is held at the
   detail's time, which is at or after the listed one (§"The listing
   can trail the detail"). It fetches what moved since the export was
   taken, and takes an owed file's bytes from the export's
   `file_<id>.dat` before asking `/backend-api/files/{id}/download`
   (`blobs_from_export` in its summary): a conversation fetched live
   can name a file only its tool messages show. An export of another
   account than `/me` fails the run.

What follows from the order:

- **`since` scopes only the API.** The export seeds every conversation
  it holds; the API keeps those updated since `since` fresh.
- **Only a complete listing deletes**, in the API phase. A conversation
  deleted on chatgpt.com goes, and stays gone while the export is
  unchanged. A *changed* export that still holds it (an older one, or
  one taken before the deletion) writes it again, and the next
  complete listing deletes it again; with `since` set no listing is
  complete, and it stays until one is.
- **A conversation stored from the export lacks its tool steps** until
  it next changes and the API fetches it whole.

So the first sync fetches only the conversations that moved since the
export was taken, and no file the export holds, and later ones do not
read the export at all (`tests/chatgpt_tests/export_then_api.rs`).
Identity is the same either way: render mints a conversation's uuid
from its ChatGPT id under the group id. A store already filled by an
`export`-only step takes an `api` table beside it the same way, and
from then on only the listing prunes; swapping `export` for `api`
works too.

## Auth + Cloudflare

Requests go out as `latchkey curl` ([`docs/dev/latchkey.md`](/docs/dev/latchkey.md)),
which adds the `Authorization: Bearer <accessToken>` registered under
the `chatgpt` service.

### Refreshing the access token

The bearer token lasts about ten days. When a request comes back
`HTTP 401`, the download signs in again by itself: it runs

```sh
latchkey auth browser chatgpt
```

which opens chatgpt.com in the browser session latchkey keeps. While
that session is still signed in, the page hands over a fresh
`accessToken` and the window closes after about ten seconds, with
nobody touching it. The download then checks `/me`: the new token is
used only if it is for the account the store already holds, because
latchkey keeps one browser session for every account and the login
cannot tell which account it captured. Every request that saw the 401
waits on that one sign-in and is sent again.

The download signs in once per run, gives up after two minutes, and
does not sign in at all on a source's first run (no account is held
yet to check against), under a latchkey gateway, or in a replayed
test. When the browser's own session has expired too, the window sits
on the sign-in page; sign in there within the two minutes, or run the
command above yourself, and the next sync picks the token up.

`/me` answering as an account other than the one held fails the step
before anything is listed, since that account's listing would prune
every conversation this one holds.

It works because the `chatgpt` service is registered with latchkey's
`token-capture` login flow, which the wizard does on the first sign-in
(`credentialRegister` in `datalib/ui/src/config/catalog.ts`). `latchkey
services info chatgpt` says whether yours is: `authOptions` lists `browser` if it is, and only
`set` if it was registered any other way. latchkey refuses to
re-register a name that already exists, so switching an old
registration over means dropping it first:

```sh
latchkey services deregister chatgpt
latchkey services register chatgpt \
  --base-api-url=https://chatgpt.com/ \
  --login-url=https://chatgpt.com/auth/login \
  --login-flow=token-capture \
  --login-flow-params='{"tokenUrl": "https://chatgpt.com/api/auth/session", "tokenField": "accessToken"}'
latchkey auth browser chatgpt
```

Needs latchkey 3.11.0 or later; the tree pins `LATCHKEY_VERSION` in
`datalib/backend/runtime/src/node_runtime.rs`. chatgpt.com's page never
calls `/api/auth/session` itself, so an older latchkey's capture waits
for a request that never comes — and every failure mode of the flow is
a silent hang, with no timeout.

Smoke test after either path:

```sh
latchkey curl -s https://chatgpt.com/backend-api/me | head -c 200
```

Expect a JSON `{id, email, …}`.

#### Pasting the token by hand

Still the fallback where the browser flow can't run — a headless box,
or a machine whose `chatgpt` service you would rather not deregister.

1. Open <https://chatgpt.com> in a logged-in browser tab.
2. DevTools → **Console** → paste:

   ```js
   (async () => {
     const r = await fetch('/api/auth/session', { credentials: 'include' });
     const j = await r.json();
     if (!j.accessToken) { console.error('no accessToken:', j); return; }
     // navigator.clipboard.writeText only works when the page is focused,
     // and pressing Enter in DevTools leaves DevTools focused. Wait for
     // the next click anywhere on the page, then copy.
     console.log('click anywhere on the page to copy the token to clipboard...');
     addEventListener('click', async () => {
       await navigator.clipboard.writeText(j.accessToken);
       console.log('access token copied to clipboard. Run:');
       console.log('  latchkey auth set chatgpt -H "Authorization: Bearer $(pbpaste)"');
     }, { once: true });
   })();
   ```

   The clipboard holds *only the access token*; the printed command
   uses `$(pbpaste)` so the token never appears in console output or
   shell history.

3. Paste the printed `latchkey auth set …` line into your terminal
   and run it. zsh/bash record the literal `$(pbpaste)`, not the
   resolved token, so nothing sensitive lands in `~/.zsh_history`.

### Cloudflare

`chatgpt.com` is fronted by Cloudflare's managed challenge, which
fingerprints TLS handshakes, so every request goes out through the
bundled Chrome-impersonating curl. Leave `LATCHKEY_CURL` unset and the
downloader finds it (`curl_router`); setting it by hand is in
[`docs/dev/curl_impersonate.md`](/docs/dev/curl_impersonate.md).

Cloudflare issues a `cf_clearance` cookie only to a client whose
fingerprint looks suspect. A Chrome handshake never gets that far, so
the `Authorization: Bearer …` header is the whole credential. If you
ever do need the cookie (a tightening upstream, or a plain `curl` as
`LATCHKEY_CURL`), copy it from DevTools → Application → Cookies →
`chatgpt.com` → `cf_clearance` (HttpOnly, so the snippet above can't
read it) and add it through `$(pbpaste)`, so it stays out of shell
history:

```sh
latchkey auth set chatgpt -H "Cookie: cf_clearance=$(pbpaste)"
```

## API surface used

| Path                                                       | Purpose                               |
|------------------------------------------------------------|---------------------------------------|
| `/backend-api/me`                                          | Identify the calling user             |
| `/backend-api/conversations?offset=&limit=&order=updated`  | Paginated listing, newest first       |
| the same, `&is_archived=true`                              | The archived conversations, which the plain listing leaves out |
| `/backend-api/conversation/{id}`                           | Full message tree for one conversation |
| `/backend-api/files/{id}/download`                         | Signed URL for one attachment         |

## Tests and sample data

A TNG-themed fixture of the API's shapes lives at
`tests/fixtures/chatgpt_api/` (`me.json`, `conversations.json`, one
`conversations/<id>.json` per conversation, and `files/<file_id>.<ext>`
for the attachment bytes the synthesizer serves behind each file's
metadata call and signed URL), exposed as the Bazel `tng_fixture`
filegroup. Every hermetic test is a module of
`:chatgpt_tests`: `chatgpt_render` renders the fixture, and
`incremental_skip`, `playback_roundtrip`, `run_problems` (what a
partial failure records, and when it clears), `interrupt` (a run cut
off anywhere resumes to the same store), `token_renewal` (an expired
token is signed in again once, and kept only for the account held), `upgrade` (an older store
opens holding what it had) and `export_then_api` (below) replay small snapshots of the same shape
through a playback tape (`docs/dev/testing.md` § "Watching a sync stream" explains the
tapes). The shared `tests/fixtures` root ingests it too.

`tests/fixtures/chatgpt_export/` is the same TNG account laid out as a
data export in the real one's shape (`export_manifest.json`, two
`conversations-NNN.json` parts, `file_<id>.dat`, `library_files.json`,
tool and system messages left out), the Bazel `tng_export_fixture`.
`export_then_api` zips it and reads the zip: an API run over the
store it seeds, or one step naming both, fetches only what moved and no
file the export holds, and the next sync does not read the export; with
`since`, the export still seeds everything; a conversation the listing
drops stays gone though the export has it; and the export's pages hold
every message the API's do but the tool steps. The export reader's own
cases (a shrinking export, a file it lacks, another account's export,
an unchanged one not read again, gaps filled beside `api`) are unit
tests in `src/ingest/export.rs`, `plan_ingest`'s order is in
`src/processor.rs`, and
the zip and folder layouts are in `src/ingest/export_archive.rs`.

The `live` module downloads one real conversation and snapshots it.
`:chatgpt_tests` skips it (`--skip live::`); run it with
`bazelisk run //datalib/backend/etl/providers/chatgpt:chatgpt_live`, or
`:chatgpt_live.update` to rewrite its snapshot.
