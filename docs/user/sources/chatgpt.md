# ChatGPT (`chatgpt`)

## ChatGPT

`type = "chatgpt"` — web API through latchkey (`api`), a data export
(`export`), or both. Mirrors your conversations.

A one-time registration, then a browser login. ChatGPT uses a bearer
access token rather than a cookie, and latchkey can go and fetch it
for you. The app's Add Data Source wizard does both from its
**Sign in with browser** button (and **Load conversations** then lists
the account's conversations to pick from); by hand it is:

```sh
latchkey services register chatgpt \
  --base-api-url="https://chatgpt.com/" \
  --login-url="https://chatgpt.com/auth/login" \
  --login-flow=token-capture \
  --login-flow-params='{"tokenUrl": "https://chatgpt.com/api/auth/session", "tokenField": "accessToken"}'
latchkey auth browser chatgpt
```

The second command opens chatgpt.com, waits for you to log in, and
stores the token itself — nothing to copy or paste. It needs latchkey
3.11.0 or later; with an older one the sign-in waits forever. The token
lasts about ten days. When it runs out, a sync runs that same `auth
browser` line for you: while the browser is still signed in to
chatgpt.com, a window opens and closes by itself within seconds. If the
browser has been signed out too, the window waits on the sign-in page
for two minutes; sign in there, or run the line yourself later. A sync
does this only once it knows the account (from the copy, or from this
sync's first request), so an expired token on a source's first sync
fails it. **Test connection** does not do it either, and says `HTTP 401
token_expired`. The new token is used only if it signs in to that
account; a sync signed in to any other account fails before it lists
anything. `latchkey_settings` picks which stored latchkey account to
sign in as when there is more than one.

If it still says `token_expired` right after a fresh login, look for
a *second* service on the same address: `latchkey curl` picks the
first registered service whose base URL matches, so an older
registration for `https://chatgpt.com/` carries its credential on every
request. `latchkey services list` shows them; `latchkey services
deregister <name>` removes the stale one. If `latchkey services info
chatgpt` shows `authOptions` without `browser`, it was registered
without the login flow: deregister it, then run the two commands above.

To supply the token by hand instead (a machine with no browser, say),
grab it from a logged-in tab via DevTools → **Console**:

```js
(async () => {
  const r = await fetch('/api/auth/session', { credentials: 'include' });
  const j = await r.json();
  if (!j.accessToken) { console.error('no accessToken:', j); return; }
  console.log('click anywhere on the page to copy the token to clipboard...');
  addEventListener('click', async () => {
    await navigator.clipboard.writeText(j.accessToken);
    console.log('access token copied. Now run the staged latchkey auth set command.');
  }, { once: true });
})();
```

Click anywhere on the page to copy the token, then run:

```sh
latchkey auth set chatgpt -H "Authorization: Bearer $(pbpaste)"
```

As with Claude, the impersonating curl clears Cloudflare, so no
`cf_clearance` cookie is needed.

Or ask for a data export in ChatGPT's Settings → Data controls →
Export data and give the source an `export` table whose `path` is the
downloaded `.zip` (no need to unzip it) or the folder it was unzipped
into. On its own it needs no sign-in, and it
brings the attached files too.

Better, give one source both an `api` table and the `export` table:
in the wizard, the ChatGPT form's **Start from an export?** question.
The first sync fills in every conversation from the export, with its
files, then the API downloads only what changed after the export was
taken; later syncs skip the export until you point it at a new one.
`since` then limits only what the API keeps fresh. A source that has
read only exports takes an `api` table beside them the same way.

The `api` table's options, each unset by default:

- `since`: only conversations updated at or after this: a day
  (`YYYY-MM-DD`), an RFC 3339 instant, or an offset from the sync such
  as `"-30d"`.
- `max_listing_pages`: stop listing after this many pages of 100
  conversations.
- `max_conversations_per_run`: fetch at most this many conversations a
  run, the ones never fetched first.
- `refetch_newest_conversations`: fetch this many of the most recently
  updated conversations again every run.
- `seconds_between_requests`: wait this long between requests, 0 to
  3600.
- `conv_uuids`: fetch exactly these conversations every run, by id or
  `https://chatgpt.com/c/<id>` URL, with no listing. `since`,
  `max_listing_pages`, `max_conversations_per_run` and
  `refetch_newest_conversations` are then ignored, each with a warning
  in `problems`.

`when_deleted_upstream` is `"delete_local_copy"` unless set;
`"keep_local_copy"` keeps a conversation deleted on chatgpt.com, or
left out of a newer export, as last fetched.

### Limitations

- **With the `api` method and no other setting, the copy holds every
  conversation of the signed-in account, archived ones included, with
  the files they name.** This is how Datalib's implementation walks
  chatgpt.com: both the plain and the archived conversation listings.
  `since`, `max_listing_pages` and `conv_uuids` narrow it.
- **Only conversations are mirrored.** ChatGPT Projects (their files and
  instructions), custom GPTs, memory, custom instructions and shared
  links are not. A conversation held in a Project or a custom GPT knows
  only its id there, so the page names no Project. This is Datalib's
  implementation: it asks chatgpt.com only for the account, the
  conversation listings, each conversation and each file. Nothing in
  the config changes it.
- **With `since` or `max_listing_pages` set, a conversation deleted on
  chatgpt.com is never deleted from the copy.** A deletion is noticed
  only when a run has walked every page of both listings, and with
  either setting the walk stops early. This is Datalib's
  implementation, so that the pages it never asked for are not taken as
  deleted. Unset both (the default) to have deletions followed; then
  each run lists every page, one request per 100 conversations.
- **Without them, a deletion is followed at the next run.**
  `when_deleted_upstream = "keep_local_copy"` keeps the deleted copy.
  With `conv_uuids` set, no listing is read and no deletion is noticed.
- **The listing can briefly leave out conversations that still exist,
  and a sync then deletes them from the copy.** Measured once: for about
  fifteen minutes after a conversation was unarchived, the listing named
  104 of 582 conversations. The cause is the API. The deleted rows stay
  in the store's history, and the next sync after the listing recovers
  fetches them again. Nothing in the config prevents it, short of
  `keep_local_copy`.
- **Archiving a conversation does not remove it.** It moves to the
  archived listing, which the download reads too.
- **A conversation is fetched again only when the listing shows it
  updated later than the copy.** A change that does not move the
  listing's `update_time` is not seen. The listing's time follows the
  newest message, and for some conversations trails the conversation's
  own time by up to about two days (measured on one account), which is
  why a copy at or after the listed time counts as current. The cause
  is the API. `refetch_newest_conversations` fetches that many of the
  most recently updated conversations on every run anyway.
- **`since` limits which conversations are fetched, and stops the
  listing walk once it pages past the cutoff.** A conversation already
  in the copy stays, and moving `since` earlier fetches the older ones
  on the next run. There is no further cap on history from the API.
- **Only the files a message attaches, and the pictures it shows, are
  downloaded.** A file is downloaded when a message names it in
  `metadata.attachments` or shows it as an image (`image_asset_pointer`),
  generated images included. This is Datalib's implementation.
- **A file chatgpt.com answers "not found" (404 or 410) for is not asked
  for again until its conversation changes.** It is kept as missing,
  with a `not_found` warning. This is Datalib's implementation.
- **`blob_size_limit_bytes` has no effect on this source.** Every file
  is downloaded whatever its size. This is Datalib's implementation.
- **A large account's first sync over the API takes several runs.**
  chatgpt.com rate-limits it; each run gets as far as the limit lets it
  and the next carries on. Conversations are fetched one request at a
  time. The cause is the API's rate limit. Starting from a data export
  (the `export` table beside `api`) skips most of the wait;
  `max_conversations_per_run` and `seconds_between_requests` bound or
  slow a run.
- **A run that stops at `max_conversations_per_run` still reports
  `ok`.** This is Datalib's implementation.
- **On the page, ChatGPT's file and web citations are dropped, and a
  kind of content the renderer does not know shows nothing.** An inline
  link is kept as a link. A content kind it does not know is an
  `uncovered_type` problem on its message. This is Datalib's render;
  the raw store keeps everything.
- **The page shows the branch you last looked at on chatgpt.com; the
  other versions are folded in where they forked.** The raw store holds
  every branch.
- **A conversation stored from a data export has no tool steps** (code
  and its output, file reads, image generation steps) and no system
  messages, until it changes and the API fetches it whole. The cause is
  the export format: it holds only the user's and the assistant's
  messages. With only an `export` table, they never arrive.
- **An export brings no generated file that only a tool step named.**
  The export holds the file, but the tool message that named it is
  left out, so nothing in the conversation names it. The cause is the
  export format. The API brings it when it next fetches that
  conversation.
- **With only an `export` table, a conversation the export no longer
  holds is deleted from the copy.** An export is treated as the whole
  account. Pointing an `export`-only source at an older export deletes
  every conversation made after it. `when_deleted_upstream =
  "keep_local_copy"` keeps them. Beside an `api` table the export
  deletes nothing; only the API's listing does, so an export getting
  older never costs you a conversation while the `api` table stays.
- **Beside an `api` table, a changed export brings back a conversation
  deleted on chatgpt.com** if it still holds it. It stays until the
  next complete listing deletes it again, and no listing is complete
  while `since` or `max_listing_pages` is set. Cause: the export fills
  in every conversation the copy does not hold. Unchanged, the export
  is not read, so this happens only when it changes.
- **An export of another account is refused**, before anything is
  written, and so is an export folder holding a symbolic link or a zip
  that expands too far. The message says which. This is Datalib's
  implementation: an export can be made by anyone, and reading another
  account's would delete every conversation of this one.
- **An export that has not changed is not read again.** Its files'
  fingerprints are kept, and a run that finds them the same skips it.
  To have it read again, change the file (or point `path` at a new
  export).

### Reading the copy

Each conversation is one document, grid `kind` `Chat`. Each message is a
node: `User Input` (what the account typed), `LLM Response` (by the
message's model), `LLM Thinking` (reasoning shown as a summary) and
`Tool Result` (what a tool gave back) and `System` (a system message,
such as the custom instructions). A conversation held in a ChatGPT
Project or custom GPT sits in a place of kind `ChatGPT Project`
or `Custom GPT`, which has no name. Nothing is rendered as a time
series or occurrences.

## The raw store

The store is `<data_root>/<group id>/ingest/entities.doltlite_db`, with
file bytes in `blobs.sqlite` beside it.

`payload` is chatgpt.com's own JSON. A conversation is the answer of
`/backend-api/conversation/{id}`, with two changes so that an unchanged
conversation stores the same bytes: the top-level lists chatgpt.com
returns in no fixed order (`safe_urls`, `blocked_urls`,
`disabled_tool_ids`, `plugin_ids`) are sorted, and each message's
`metadata.model_switcher_deny` is set aside (below). A conversation
from a data export is the export's entry stored the same way; it lacks
tool and system messages and every node's `children`. `account` is the
answer of `/backend-api/me`, or the export's `user.json`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a conversation id (`https://chatgpt.com/c/<id>`) | `conversations.id`, `chatgpt_attachments.owner_id` |
| a message id | a key of `conversations.payload -> '$.mapping'`, and that node's `message.id`; unique only within one conversation |
| the account id `user-…` | `account.id` |
| a file id `file-…` | `chatgpt_attachments.name`; `id` of an entry in a message's `metadata.attachments`, or the end of an image part's `asset_pointer` |
| a Project or custom GPT id `g-…` | `$.gizmo_id` in a conversation's payload (a Project's starts `g-p-`) |

**Me.** `account` holds the account. A message whose `author.role` is `user`
is the account's; `assistant` is ChatGPT, and `tool` and `system` are
the machinery's.

**A conversation is a tree, not a list.** `payload -> '$.mapping'` is
an object of nodes keyed by id. Follow each node's `parent` back from
`current_node` to read the branch the page shows; a conversation stored
from an export has no `children`, so walk `parent`, never `children`. A
chat branched into a new one repeats the original's message ids.

**Times.** `conversations.update_time` is the conversation's own
`update_time`, a Unix time in seconds with a fraction, stored as text
(`1710959331.420159`). `datetime(CAST(update_time AS REAL), 'unixepoch')`
reads it as a time. Each message's `create_time` is the same kind of
number.

**A conversation's messages, on the branch the page shows:**

```sql
WITH RECURSIVE node(id, parent, role, at, msg) AS (
  SELECT n.key, n.value ->> '$.parent', n.value ->> '$.message.author.role',
         n.value ->> '$.message.create_time', json_extract(n.value, '$.message')
    FROM conversations c, json_each(c.payload, '$.mapping') n
   WHERE c.id = :conversation),
branch(id, parent, role, at, msg, depth) AS (
  SELECT node.*, 0 FROM node, conversations c
   WHERE c.id = :conversation AND node.id = c.payload ->> '$.current_node'
  UNION ALL
  SELECT node.*, branch.depth + 1 FROM node JOIN branch ON node.id = branch.parent)
SELECT datetime(at, 'unixepoch') AS at, role,
       msg ->> '$.content.content_type' AS content_type,
       msg -> '$.content.parts' AS parts
  FROM branch WHERE msg IS NOT NULL ORDER BY depth DESC;
```

**Files and their bytes:**

```sql
ATTACH 'file:chatgpt/ingest/blobs.sqlite?mode=ro' AS cas;
SELECT a.owner_id, a.name, o.content_type, o.size_bytes
  FROM chatgpt_attachments a JOIN cas.cas_objects o ON o.blake3 = a.blake3;
```

A file's name and type are in the message that names it, not here.

**A conversation whose every fetch failed** is a row with only its
`id`: `payload`, `title` and `update_time` are NULL.

**Set aside from the payload** (in `volatile_payload`): each message's
`metadata.model_switcher_deny`, which grows whenever OpenAI ships a
model with the conversation unchanged; and the account's `first_name`,
which `/me` answers on some calls and not others. A row stored before
these were set aside keeps them in its payload until it is fetched
again.

### Is the copy complete?

How to tell whether the copy is complete, from the store alone.

**1. What the last runs could not do.** Every row here is something
missing or stale:

```sql
SELECT severity, scope_key, reason, sample FROM problems ORDER BY severity, scope_key;
```

The `scope_key` says what is missing:

- `conversations:<id>` — a conversation that would not fetch. `error`
  means the copy has never held it; `warning` means it holds an older
  copy.
- `chatgpt_attachments:<conversation>#<file>` — a file without its
  bytes. `reason = 'not_found'` is a file chatgpt.com answered 404 or
  410 for.
- `listing:conversations` — a listing page failed. Conversations past
  that page were not seen this run, and no deletion was followed.
- `phase:conversations`, `phase:attachments` — the run stopped there
  (the rate limit, or 25 failures in a row); the rest is left for the
  next run.
- `config:conv_uuids:<value>` — a named conversation chatgpt.com does
  not have.
- `phase:attachments` from an `export`-only source — files the export
  has no copy of; they stay owed.
- `phase:export`, `phase:conversations.json` — entries of the export
  with no id, which were not stored.

**2. What is still owed.** Each sidecar's `held_version` is the version
held: a conversation's `update_time` in whole seconds, a file the
version its conversation was held at. What chatgpt.com lists now is not
in the store, so a conversation changed upstream since the last run
cannot be seen from here. What the store does show:

```sql
SELECT 'conversations never fetched' AS what, count(*) AS n
  FROM conversations WHERE payload IS NULL
UNION ALL
SELECT 'conversations whose last fetch failed', count(*)
  FROM conversations_bookkeeping WHERE last_error IS NOT NULL
UNION ALL
SELECT 'files not held', count(*)
  FROM chatgpt_attachments a
  LEFT JOIN chatgpt_attachments_bookkeeping b ON b.id = a.id
  LEFT JOIN conversations_bookkeeping c ON c.id = a.owner_id
 WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT c.held_version;
```

A file chatgpt.com answered 404 for is held (with its `not_found`
problem) and is not counted.

**3. How the last API run ended:**

```sql
SELECT run_id, started_at_utc, finished_at_utc, status,
       json_extract(summary, '$.listing') AS listed,
       json_extract(summary, '$.fetched') AS fetched,
       json_extract(summary, '$.errors') AS errors,
       json_extract(summary, '$.pruned') AS deleted,
       json_extract(summary, '$.failed_blobs') AS failed_files
  FROM sync_runs ORDER BY run_id DESC LIMIT 1;
```

`partial` means the run stopped early and the next carries on. When
`max_conversations_per_run` is set and `fetched + errors` equals it,
more may be owed, though the run says `ok`. A source with
only an `export` table has a row per read of the export, with no
`listing` or `fetched` in its `summary`; a row in `ingested_files` with
scope `chatgpt:export` means the last read of the export finished
whole.

### `account`

`id` is the account id, `user-…`; `payload` is `/backend-api/me`'s
answer, or the export's `user.json`, without `first_name`.

### `conversations`

One row per conversation.

| column | what it holds |
|---|---|
| `id` | the conversation id |
| `payload` | the whole conversation (above); NULL for one whose every fetch failed |
| `title` | its title |
| `update_time` | its `update_time` as the conversation itself gives it: Unix seconds with a fraction, as text |

### `chatgpt_attachments`

One row per file a conversation names: the link from the conversation
to the bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<conversation id>#<file id>` |
| `owner_id` | the conversation that names it |
| `name` | the file's id, its `sediment://` or `file-service://` prefix removed |
| `blake3` | the hash of its bytes in `blobs.sqlite`; NULL until they land, and for a file chatgpt.com no longer has |

`ingested_files` (§ "What every raw store has") holds, under the scope
`chatgpt:export`, the fingerprint of each file of the data export as it
was when last read whole.

### `chatgpt_remote_media`

Each image a conversation's messages load from another host, read from
every string the conversation holds, and its copy in `blobs.sqlite`
once a person let it load. An image nobody let load stays here
without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<conversation id>#<url>` |
| `owner_id` | the conversation that loads it |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded, its `#fragment` gone |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |
