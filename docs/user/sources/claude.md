# Claude (`claude`)

## Claude

`type = "claude"` — web API through latchkey (`api`), **or** an
unpacked Claude data export on disk (`export`). Mirrors conversations
across every org, and projects. The `api` route also mirrors the Cowork
tasks run in the cloud, each as a conversation.

`claude.ai` has no official API for your conversations, so the `api`
route uses the session cookie your browser already has. Register the
service once, then stage the cookie command:

```sh
latchkey services register claude-ai --base-api-url="https://claude.ai/"
latchkey auth set claude-ai -H "Cookie: sessionKey=$(pbpaste)"
```

Open [claude.ai](https://claude.ai) in a logged-in tab and copy your
`sessionKey` cookie — it's `HttpOnly`, so read it from DevTools →
**Application** → **Storage** → **Cookies** → `https://claude.ai`, find
the `sessionKey` row, and copy its **Value**. With it on the clipboard,
run the staged `auth set` command. The first-time guide has the same
steps with more hand-holding.

The bundled Chrome-impersonating curl clears Cloudflare's challenge, so
no `cf_clearance` cookie is needed: the `sessionKey` cookie is all it
takes.

If you would rather not store a live session at all, request a data
export from Claude's settings and give the `claude` source an `export`
table whose `path` is the unpacked folder (the one holding
`conversations.json`) instead. Each sync reads the whole folder.

The `api` table's options, each unset by default unless it says
otherwise:

- `since`: only conversations and Cowork tasks updated at or after
  this: a day (`YYYY-MM-DD`), an RFC 3339 instant, or an offset from the
  sync such as `"-30d"`.
- `max_conversations_per_run`: fetch at most this many conversations a
  run, the ones never fetched first.
- `refetch_newest_conversations`: fetch this many of each
  organization's most recently updated conversations again every run.
- `seconds_between_requests`: wait this long between requests, 0 to
  3600.
- `conv_uuids`: fetch exactly these conversations every run, by UUID or
  `https://claude.ai/chat/<uuid>` URL, with no listing. `since`,
  `max_conversations_per_run` and `refetch_newest_conversations` are
  then ignored, each with a warning in `problems`; Projects are still
  mirrored.
- `projects = false` leaves Projects out (true by default).
- `project_uuids`: mirror only these Projects, by UUID or
  `https://claude.ai/project/<uuid>` URL.
- `cowork = false` leaves Cowork tasks out (true by default).
- `cowork_session_ids`: fetch exactly these Cowork tasks every run, by
  id (`cse_…` or `session_…`) or `https://claude.ai/cowork/<id>` link,
  with no listing.

`latchkey_settings` picks which stored latchkey account to sign in as
when there is more than one. `when_deleted_upstream` is
`"delete_local_copy"` unless set; `"keep_local_copy"` keeps what is
deleted on claude.ai, or left out of a newer export, as last fetched.
The render step's `max_project_doc_bytes` (128 KiB unless set) is where
a knowledge document is cut on its Project's page.

### Limitations

- **With the `api` method and no other setting, the copy holds every
  conversation in every organization the signed-in account can chat in,
  every Project with its knowledge documents, and every Cowork task run
  in the cloud.** An organization with no chat (an API-console
  organization) is skipped without a problem row, and nothing of it is
  deleted from the copy; one that refuses
  the credential is skipped with a `listing:org:<org uuid>` warning.
  This scope is how Datalib's implementation walks claude.ai.
  `conv_uuids`, `project_uuids`, `projects = false`, `cowork = false`
  and `cowork_session_ids` narrow it.
- **Claude Code sessions run on claude.ai ("Claude Code on the web") are
  not mirrored, and neither are Cowork tasks run on your computer.** The
  task listing asks the sessions API only for sessions tagged
  `cowork-remote`. This is Datalib's implementation. Nothing in the
  config changes it. The `claude_code` source reads Claude Code sessions
  run on this machine.
- **Account settings, memory, styles and connected tools are not
  mirrored.** The download asks claude.ai for the account, its
  organizations, their conversations, Projects, Project documents,
  Cowork tasks and attachment bytes, and nothing else. This is Datalib's
  implementation. Nothing in the config changes it.
- **The account's own record (`users`) is read once and never again.**
  A change of name or email on claude.ai does not reach the copy. This
  is Datalib's implementation: `/account` is asked only while the store
  holds no user. Only a reset (`datalib-pipeline reset`) reads it again.
- **A conversation is fetched again only when claude.ai's listing shows
  a newer `updated_at` for it.** Any change the listing's `updated_at`
  does not reflect is not seen. The cause is the API: the listing's
  `updated_at` is the only change signal there is.
  `refetch_newest_conversations` fetches that many of each
  organization's most recently updated conversations on every run
  anyway, at one request each per organization per run.
- **A conversation deleted on claude.ai is deleted from the copy at the
  next run that lists its organization.** The listing of one
  organization is one request that returns the whole list, so a
  conversation it leaves out is taken as deleted. If an organization's
  listing fails or is refused, nothing of it is deleted that run. A
  Cowork task goes the same way when a complete task listing of its
  organization leaves it out, or its log answers 404.
  `when_deleted_upstream = "keep_local_copy"` keeps the deleted copy.
  With `conv_uuids` set, no listing is read, so no deletion is ever
  noticed.
- **Datalib assumes claude.ai's conversation listing is never cut
  short.** The listing is one request with no paging. If claude.ai ever
  returned part of the list, the conversations missing from it would be
  deleted from the copy (they stay in the store's history). This is
  Datalib's implementation, resting on the API's current behavior.
- **A Project or a knowledge document deleted on claude.ai stays in the
  copy, and keeps rendering.** The project walk only adds and updates
  what the listings return. This is Datalib's implementation. Only a
  reset removes them.
- **An edit to a Project's knowledge document can take up to a day to
  reach the copy.** A Project's documents are listed again when the
  Project's `updated_at` moves, and otherwise once every 24 hours; it is
  not known whether editing a document moves the Project's
  `updated_at`. This is Datalib's implementation. Nothing in the config
  changes the 24 hours.
- **A new organization (a new Team workspace, say) can take up to six
  hours to appear.** The organization list is read at most every six
  hours. This is Datalib's implementation. Nothing in the config
  changes it.
- **`since` limits only which conversations and Cowork tasks are
  fetched; Projects are always fetched whole.** A conversation whose
  listed `updated_at` is before `since` is never fetched. One already in
  the copy stays, and moving `since` earlier fetches the older ones on
  the next run. There is no further cap on history from the API.
- **The uploaded original of a file whose text Claude extracted is not
  in the copy, only the text.** A message's `attachments[]` carry the
  text Claude extracted, and claude.ai keeps no download for them. The
  cause is the API. Nothing can change it. The same is true of a
  Project's knowledge documents: only Claude's text is kept.
- **A picture or file claude.ai answers "not found" (404 or 410) for is
  not asked for again until its conversation changes.** It is kept as
  missing, with a `not_found` warning. On one real account, every
  picture uploaded before a certain month answered 404 for a month and
  then downloaded fine. Some older files Claude's sandbox made answer
  404 every time. This is Datalib's implementation (it trusts the 404).
  Making the conversation be fetched again (`conv_uuids`,
  `refetch_newest_conversations`, or a reset) retries it.
- **`blob_size_limit_bytes` has no effect on this source.** Every file
  is downloaded whatever its size. This is Datalib's implementation.
- **A large account's first sync is slow.** Conversations are fetched
  one request at a time, one after another, and each run stops when
  claude.ai's rate limit is not lifted within the source's retry
  bounds; the next run carries on with what is left. This is the API's
  rate limit, together with Datalib's choice of one request at a time.
  `max_conversations_per_run` and `seconds_between_requests` bound or
  slow a run.
- **A run that stops at `max_conversations_per_run` still reports
  `ok`.** Its `sync_runs.status` does not say that conversations were
  left for the next run. This is Datalib's implementation.
- **The page of a conversation shows the branch you last looked at on
  claude.ai; the other versions are folded in where they forked.** The
  raw store holds every branch.
- **A Cowork task's page leaves out the app's own events and a
  subagent's inner turns.** They are in the raw store (`cowork_events`).
  This is Datalib's render. Nothing in the config changes it.
- **A knowledge document is cut on its Project's page at 128 KiB.** The
  raw store keeps all of it. The render step's `max_project_doc_bytes`
  changes the cut, and a re-render backfills.
- **With the `export` method, the copy has no attachment bytes, no
  organization names and no Cowork tasks.** The
  export holds JSON only, and names no organization. The cause is the
  export format. Switching to `api` fills them in for each conversation
  the API fetches again; until then an exported conversation keeps them
  missing. To have one fetched sooner, raise
  `refetch_newest_conversations`, name it in `conv_uuids`, or reset the
  ingest step (`datalib-pipeline reset`).
- **With the `export` method, a conversation, Project or document that
  a newer export no longer holds is deleted from the copy.** An export
  is treated as a complete snapshot. A part of the export that is
  missing (no `projects/` folder, say) deletes nothing of its kind.
  `when_deleted_upstream = "keep_local_copy"` keeps them. Pointing an
  `export` source at an export older than what the `api` method fetched
  into the same store deletes what the export predates.
- **One source cannot use both the `api` and `export` methods.** The
  config is refused. This is Datalib's implementation: the export's
  deletions would remove what the API fetched. To start from an export
  and go on with the API, sync the `export` table once, then replace it
  with an `api` table; the first API sync fetches only what changed
  since the export was taken.

### Reading the copy

Each conversation is one document, grid `kind` `Chat`; each Cowork task
stored as a task is one `Chat` document too; each Project is one
document of kind `Project`, with a `Project Knowledge` section per
knowledge document. Inside a conversation, each message and each
thinking or tool step is a node: `User Input` (what the account typed),
`LLM Response` (by the conversation's model), `LLM Thinking`, `Tool
Call` and `Tool Result`. A conversation in a Project sits inside that Project, which
`project:` finds by name. A conversation or a Project the API
downloaded sits under its organization, a node of kind `Claude
Organization` that `org:` finds by name; one from an export names no
organization and sits under none. Nothing is rendered as a time series
or occurrences.

## The raw store

The store is `<data_root>/<group id>/ingest/entities.doltlite_db`, with
attachment bytes in `blobs.sqlite` beside it.

`payload` is claude.ai's own JSON. A conversation is the answer of
`/api/organizations/{org}/chat_conversations/{id}?tree=True&rendering_mode=messages&render_all_tools=true`
with every key whose value is `null` left out. A project is its entry in
`/api/organizations/{org}/projects`, a knowledge document its entry in
`…/projects/{id}/docs`. A Cowork task is its entry in claude.ai's
sessions listing (`/v1/code/sessions?tags=cowork-remote`), and each
event of its log is one entry of `…/sessions/{id}/events`. A store
filled by the `export` method holds the export's JSON as the export
wrote it instead: `conversations.json`, `users.json` and
`projects/*.json`, a project's nested `docs` split out into
`project_docs`.

A conversation from the API differs from an exported one in three ways:
it has no `account`, a message's `text` is empty
(the words are in `content[]`), and its org columns are set. An exported
conversation has `org_uuid` and `org_name` NULL, since an export names
no organization.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a conversation UUID (`https://claude.ai/chat/<uuid>`) | `conversations.id` |
| a message UUID | `uuid` of an entry in `conversations.payload -> '$.chat_messages'` |
| a project UUID (`https://claude.ai/project/<uuid>`) | `projects.id`, `project_docs.project_uuid`, `project_docs_listings.id`, and `$.project.uuid` in a conversation's payload |
| a knowledge document UUID | `project_docs.id` |
| an organization UUID | `orgs.id`, `conversations.org_uuid`, `projects.org_uuid`, `cowork_sessions.org_uuid` |
| the account UUID | `users.id` |
| a Cowork task id `cse_…` (`https://claude.ai/cowork/<id>`) | `cowork_sessions.id`, `cowork_events.session_id` |
| a file UUID | `claude_attachments.name`, and `file_uuid` in a message's `files[]` |

**Me.** `users` holds the account, and a message whose `sender` is
`human` is the account's; `assistant` is Claude.

**A conversation's messages, on the branch the page shows.**
`chat_messages` holds every version of every message. This walks back
from `current_leaf_message_uuid`:

```sql
WITH RECURSIVE msg(uuid, parent, sender, at, j) AS (
  SELECT m.value ->> '$.uuid', m.value ->> '$.parent_message_uuid',
         m.value ->> '$.sender', m.value ->> '$.created_at', m.value
    FROM conversations c, json_each(c.payload, '$.chat_messages') m
   WHERE c.id = :conversation),
branch(uuid, parent, sender, at, j, depth) AS (
  SELECT msg.*, 0 FROM msg, conversations c
   WHERE c.id = :conversation
     AND msg.uuid = c.payload ->> '$.current_leaf_message_uuid'
  UNION ALL
  SELECT msg.*, branch.depth + 1 FROM msg JOIN branch ON msg.uuid = branch.parent)
SELECT at, sender, uuid FROM branch ORDER BY depth DESC;
```

**The words of each message.** In a conversation from the API a
message's `text` is empty; read its `text` blocks:

```sql
SELECT m.value ->> '$.created_at' AS at, m.value ->> '$.sender' AS sender,
       b.value ->> '$.text' AS text
  FROM conversations c, json_each(c.payload, '$.chat_messages') m,
       json_each(m.value, '$.content') b
 WHERE c.id = :conversation AND b.value ->> '$.type' = 'text'
 ORDER BY at, CAST(b.key AS INTEGER);
```

**Conversations by Project:**

```sql
SELECT c.id, c.name, p.name AS project
  FROM conversations c
  LEFT JOIN projects p ON p.id = c.payload ->> '$.project.uuid'
 ORDER BY c.updated_at DESC;
```

**A message's two kinds of attachment.** `files[]` are downloadable
files; their bytes are in `blobs.sqlite`, through `claude_attachments`.
`attachments[]` are text Claude extracted from an upload, inline in the
payload as `extracted_content`; claude.ai keeps no file for them.

```sql
ATTACH 'file:claude/ingest/blobs.sqlite?mode=ro' AS cas;
SELECT a.owner_id, a.name, o.content_type, o.size_bytes
  FROM claude_attachments a JOIN cas.cas_objects o ON o.blake3 = a.blake3;
```

**A conversation whose every fetch failed** is a row with only its
`id`: `payload`, `org_uuid` and the rest are NULL.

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
- `claude_attachments:<owner>#<file>` — a file without its bytes.
  `reason = 'not_found'` is a file claude.ai answered 404 or 410 for.
- `cowork_sessions:<id>` — a Cowork task whose log would not fetch.
- `project_docs_listings:<project>` — a Project's documents that would
  not list (a `forbidden` warning when claude.ai refused).
- `listing:conversations org:<org>`, `listing:projects org:<org>`,
  `listing:cowork org:<org>` — one organization's listing failed:
  nothing new of it was fetched and none of its deletions followed.
- `listing:org:<org>` — the organization refuses the credential: nothing
  of it is mirrored.
- `phase:conversations`, `phase:projects`, `phase:cowork`,
  `phase:attachments` — the run stopped there (the rate limit, or 25
  failures in a row); the rest is left for the next run.
- `phase:account` — the account could not be read.
- `config:conv_uuids:<value>`, `config:project_uuids:<value>`,
  `config:cowork_session_ids:<value>` — a configured id claude.ai does
  not have.
- `phase:export`, `phase:users.json`, `phase:projects`,
  `phase:conversations.json` — with the `export` method: entries with
  no `uuid`, which were not stored.

**2. What is still owed.** The download keeps a `held_version` in each
sidecar: a conversation, project or Cowork task is held at the version
the listing named, a project's documents at the project's `updated_at`,
a file at its owner's version. What claude.ai lists now is not in the
store, so a conversation changed upstream since the last run cannot be
seen from here. What the store does show:

```sql
SELECT 'conversations never fetched' AS what, count(*) AS n
  FROM conversations WHERE payload IS NULL
UNION ALL
SELECT 'conversations whose last fetch failed', count(*)
  FROM conversations_bookkeeping WHERE last_error IS NOT NULL
UNION ALL
SELECT 'Cowork tasks never fetched', count(*)
  FROM cowork_sessions WHERE payload IS NULL
UNION ALL
SELECT 'files not held', count(*)
  FROM claude_attachments a
  LEFT JOIN claude_attachments_bookkeeping b ON b.id = a.id
  LEFT JOIN conversations_bookkeeping c ON c.id = a.owner_id
  LEFT JOIN cowork_sessions_bookkeeping s ON s.id = a.owner_id
 WHERE b.fetched_at_utc IS NULL
    OR b.held_version IS NOT coalesce(c.held_version, s.held_version)
UNION ALL
SELECT 'projects whose documents are not listed at its version', count(*)
  FROM projects p
  LEFT JOIN project_docs_listings_bookkeeping b ON b.id = p.id
 WHERE b.fetched_at_utc IS NULL OR b.held_version IS NOT p.updated_at;
```

"Files not held" counts files still to download; a file claude.ai
answered 404 for is held (with its `not_found` problem) and is not
counted. A store filled by the `export` method has no `claude_attachments`
rows at all, so its files are not counted, though none were downloaded.

**3. How the last run ended** (the `api` method; a run of the `export`
method has a row too, with none of these counts in its `summary`):

```sql
SELECT run_id, started_at_utc, finished_at_utc, status,
       json_extract(summary, '$.fetched') AS fetched,
       json_extract(summary, '$.errors') AS errors,
       json_extract(summary, '$.failed_blobs') AS failed_files
  FROM sync_runs ORDER BY run_id DESC LIMIT 1;
```

`partial` means the run stopped early (asked to, or at the rate limit)
and the next run carries on. When `max_conversations_per_run` is set
and `fetched + errors` equals it, more may be owed, though the run says
`ok`.

### `users`

The account the store mirrors: one row, read once from `/account` (or
the export's `users.json`, which may list more).

| column | what it holds |
|---|---|
| `id` | the account UUID |
| `payload` | `uuid`, `email_address` and `full_name`, from `/account` or `users.json` |
| `email` | the account's email address |
| `full_name` | the account's name |

### `orgs`

One row per organization the account belongs to, as `/organizations`
listed it (the API method only).

| column | what it holds |
|---|---|
| `id` | the organization UUID |
| `payload` | the organization's entry in `/organizations`, its `capabilities` sorted |
| `name` | its name |

### `conversations`

One row per conversation.

| column | what it holds |
|---|---|
| `id` | the conversation UUID |
| `payload` | the whole conversation (above); NULL for a conversation whose every fetch failed |
| `org_uuid` | the organization it was fetched from; NULL for one from an export, and for a failed one |
| `org_name` | that organization's name |
| `name` | the conversation's title |
| `updated_at` | its `updated_at`, as claude.ai wrote it |

### `claude_attachments`

One row per downloadable file a conversation or Cowork task names: the
link from its owner to the bytes in `blobs.sqlite`. Empty for a store
filled by the `export` method.

| column | what it holds |
|---|---|
| `id` | `<owner id>#<file UUID>` |
| `owner_id` | the owner: a `conversations.id`, or a `cowork_sessions.id` |
| `name` | the file's UUID, as the message names it |
| `blake3` | the hash of its bytes in `blobs.sqlite`; NULL until they land, and for a file claude.ai no longer has |

### `projects`

One row per Claude Project: its entry in the project listing, which is
the whole of its metadata.

| column | what it holds |
|---|---|
| `id` | the project UUID |
| `payload` | the listing entry (name, description, custom instructions as `prompt_template`, creator, …), its `permissions` sorted |
| `org_uuid` | the organization it is in |
| `org_name` | that organization's name |
| `name` | the project's name |
| `updated_at` | its `updated_at`, as claude.ai wrote it |

### `project_docs`

One row per knowledge document of a project, with its full text.

| column | what it holds |
|---|---|
| `id` | the document UUID |
| `payload` | the document's entry, its text in `content` |
| `project_uuid` | the project it belongs to |
| `file_name` | its file name |
| `created_at` | when it was added, as claude.ai wrote it |

### `project_docs_listings`

One row per project whose knowledge documents have been listed. The
row is only the id; what it was listed at is
`project_docs_listings_bookkeeping.held_version`, the project's
`updated_at` then.

| column | what it holds |
|---|---|
| `id` | the project UUID |

### `cowork_sessions`

One row per Cowork task run in the cloud that claude.ai keeps as a task
rather than a chat. A task claude.ai has turned into a chat is a
`conversations` row instead.

| column | what it holds |
|---|---|
| `id` | the task id, `cse_…` |
| `payload` | the task's entry in the sessions listing, its `tags` sorted |
| `org_uuid` | the organization it is in |
| `org_name` | that organization's name |
| `title` | the task's title |
| `last_event_at` | when its log last grew |

### `cowork_events`

One row per event of a Cowork task's log, read whole each time the task
changes.

| column | what it holds |
|---|---|
| `id` | the event's `event_id`, or `<task id>#<sequence_num>` for an event with none |
| `payload` | the event as the log sent it; what was said is under `payload`, with its `type` (`user`, `assistant`, `system`, `result`, …) |
| `session_id` | the task it belongs to, a `cowork_sessions.id` |
| `sequence_num` | its place in the log |

**Set aside from the payload:** nothing; `volatile_payload` is empty in
every sidecar. Instead, keys whose value is `null` are left out of an
API conversation's payload, because claude.ai sends them both ways for
an unchanged conversation.

### `claude_remote_media`

Each image a conversation or a Cowork task loads from another host,
read from every string it holds, and its copy in `blobs.sqlite` once a
person let it load. An image nobody let load stays here
without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<conversation or session id>#<url>` |
| `owner_id` | the conversation, or the Cowork task's session id, that loads it |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded, its `#fragment` gone |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |
