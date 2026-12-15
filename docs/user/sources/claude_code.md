# Claude Code (`claude_code`)

## Claude Code (Local)

`type = "claude_code"` — reads the transcripts Claude Code keeps on
this machine (`sessions`). Mirrors every session run in the terminal,
the desktop app or an IDE extension, one document per session and one
per subagent, with tool calls and results folded away.

No credentials and nothing to export: an empty `sessions` table reads
the standard store, `~/.claude/projects`. Give it a `path` for a copy
of that folder from another machine. A session Claude Code later
deletes stays in the mirror.

### Limitations

- **With an empty `sessions` table, the copy holds every session file
  under `~/.claude/projects` on this machine, from the oldest Claude
  Code still keeps.** Every session run in the terminal, the desktop
  app or an IDE extension writes there, and each subagent's transcript
  is a file of its own. This source takes no `since`: everything on
  disk is read. `path` points it at another folder, such as a copy from
  another machine.
- **Sessions Claude Code keeps somewhere else are not read.** The
  `CLAUDE_CONFIG_DIR` variable, which moves Claude Code's folder, is not
  read; set `path` to that folder's `projects` instead. Sessions run on
  claude.ai (Claude Code on the web) are not read either, unless one was
  brought to this machine (`claude --teleport` writes it into the same
  folder). This is Datalib's implementation.
- **A session Claude Code deletes stays in the copy, for good.** Claude
  Code deletes old sessions on its own schedule (`cleanupPeriodDays`);
  outliving that is the point. The cause is Datalib's implementation, on
  purpose. There is no `when_deleted_upstream` setting; only a reset
  (`datalib-pipeline reset`) removes them.
- **A line removed from a session file stays in the copy.** A file that
  changed is read again whole and every line in it written over its
  row, but a row whose line is gone is not removed. Claude Code only
  adds lines to a session file, so this matters only for a file edited
  by hand. This is Datalib's implementation.
- **Only what the person typed, Claude's replies, and the tool calls,
  tool results and system notes are kept: one row per `user`,
  `assistant` or `system` line.** The other lines of a session file are
  summed into counts on the session's row (`record_counts`), and their
  content is not kept, even in the raw store: the `attachment` lines
  (the context Claude Code injects: file snapshots, skill listings,
  reminders), `file-history-snapshot`, `last-prompt` and the rest. The
  title, the cloud-session link and the pull-request links are kept on
  the session's row. This is Datalib's implementation.
- **A tool result Claude Code spilled to a separate file is not read.**
  Claude Code writes an oversized tool result to
  `<session>/tool-results/<id>.txt`, and only `.jsonl` files are read.
  `sessions-index.json` is not read either. This is Datalib's
  implementation.
- **A line that is not JSON, or a content line with no `uuid`, is
  skipped.** One `problems` row per file says how many and where the
  first was. The last line of a file is never counted: a session open
  right now has a half-written last line, and the next sync reads it
  once Claude Code finishes it. Bytes that are not UTF-8 are read as
  U+FFFD (the replacement character) and noted on the same row.
- **If the same record (the same `uuid`) is in two session files, the
  copy keeps it once, under the file read last.** It is not known
  whether Claude Code ever writes one record into two files. This is
  Datalib's implementation: a record's id is unique in the store.
- **Nothing of a sync is visible until the whole sync is done.** Every
  file a run reads is written in one transaction, so a first sync of a
  large folder shows nothing until it finishes. A file that has not
  changed costs only a `stat`. This is Datalib's implementation.
- **Secrets in a session are copied as they are.** A tool result can
  hold the output of `env` or a `.env` file. Nothing is redacted, in the
  raw store or on the page.
- **On the page, every line of a session is in time order, not by
  branch.** When a person went back and edited an earlier prompt, both
  versions appear one after the other. The raw store keeps each line's
  `parentUuid`. This is Datalib's render.
- **On the page, a tool result and a tool call's input are cut at 16
  KiB.** The raw store keeps them whole. The render step's
  `max_tool_result_bytes` (16 KiB unless set) changes the cut, and a
  re-render backfills.
- **A picture whose base64 does not decode is not shown.** The download
  moves each picture (one pasted into a prompt, or one a tool returned)
  into the blob store, and the page shows it as an attachment of the
  prompt or tool result it was in. One that does not decode stays in
  its record as written, the page says it is not shown, and the file's
  `problems` row counts it.
- **A subagent's transcript is its own document**, titled after the
  session it ran in; the page does not link it to the `Agent` call that
  started it.

### Reading the copy

Each session file is one document, grid `kind` `Claude Code Session`: a
session, or one subagent's transcript, which sits inside its session
and is titled `<its title> — subagent of <session title>`. Sessions sit
in a `Claude Code Project` named after the last part of their working
directory, which `project:` finds by that name. Each line is a node:
`User Input` (what the person typed, by "Me"), `LLM Response` (by the
model), `LLM Thinking`, `Tool Call`, `Tool Result`, `Harness Message`
(what Claude Code wrote in the person's place), `Agent Prompt` (a subagent's brief) and `System`. Nothing is
rendered as a time series or occurrences.

The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`.
`transcripts` has one row per file, `records` one row per kept line.

Two things agents get wrong:

- **"Me"** is a `user` line whose content is text (not a `tool_result`)
  and which Claude Code did not write itself: not `isMeta`, not
  `isCompactSummary`, not `isSidechain`, and with `origin.kind` absent
  or `human`. A `user` line is just as often a tool result.
- **A subagent's lines carry the parent session's `sessionId`.** Group
  by `records.transcript_id`, which is `<session id>#<agent id>` for a
  subagent, never by `payload ->> '$.sessionId'`.

## The raw store

The store holds the session files Claude Code keeps on this machine.
`records.payload` is one line of a file, as Claude Code wrote it: the
`user`, `assistant` and `system` lines, each with its `uuid`,
`parentUuid`, `sessionId`, `timestamp`, `cwd`, `gitBranch` and the
`version` of Claude Code that wrote it. An `assistant` line's
`message.content` is the Messages API's list of blocks (`text`,
`thinking`, `tool_use`); a `user` line's is either what the person typed
(a string, or `text` and `image` blocks) or a `tool_result` block, with
the structured result beside it as `toolUseResult`. The other kinds of
line are not stored; `transcripts.payload` sums them up.

**Images are not in the line.** Where Claude Code wrote an image's
base64 — an `image` block's `source.data`, or `toolUseResult.file.base64`
when a tool read an image file — the mirror keeps `datalib_ref` instead,
and the bytes are in `blobs.sqlite`: look the ref up in `record_blobs`,
then `cas_objects` on its `blake3`. An image whose base64 did not decode
is kept in the line as written.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a session id (the file name `<session id>.jsonl`) | `transcripts.id` and `transcripts.session_id`; `records.transcript_id` of its lines |
| a subagent's agent id (`subagents/agent-<id>.jsonl`) | `transcripts.agent_id`; the subagent's `transcripts.id` is `<session id>#<agent id>` |
| a line's `uuid` | `records.id`; `parentUuid` in another line's payload |
| a tool call id `toolu_…` | `id` of a `tool_use` block, and `tool_use_id` of the `tool_result` block that answers it |
| a claude.ai cloud session id `cse_…` | `$.cloud_session_id` in `transcripts.payload` |
| the file on disk | `transcripts.rel_path`, under the folder the source reads |

**Me.** A `user` line is the person's when its content is text and
Claude Code did not write it: see the query below. There is no account
row; the account a session was bridged to claude.ai under is
`$.account_uuid` in `transcripts.payload`.

**What the person typed in one session** (close to what the page calls
`User Input`; the page also moves `<system-reminder>` spans and a few
tagged notices to `Harness Message`):

```sql
SELECT payload ->> '$.timestamp' AS at, payload -> '$.message.content' AS said
  FROM records
 WHERE transcript_id = :session
   AND payload ->> '$.type' = 'user'
   AND coalesce(payload ->> '$.isMeta', 0) = 0
   AND coalesce(payload ->> '$.isCompactSummary', 0) = 0
   AND coalesce(payload ->> '$.isSidechain', 0) = 0
   AND coalesce(payload ->> '$.origin.kind', 'human') = 'human'
   AND CASE json_type(payload, '$.message.content')
         WHEN 'text' THEN 1
         WHEN 'array' THEN NOT EXISTS (
           SELECT 1 FROM json_each(payload, '$.message.content') b
            WHERE b.value ->> '$.type' = 'tool_result')
         ELSE 0 END
 ORDER BY at;
```

**A session's subagents:**

```sql
SELECT id, agent_id, title, started_at, updated_at
  FROM transcripts WHERE session_id = :session AND agent_id IS NOT NULL;
```

**Sessions by working directory:**

```sql
SELECT cwd, count(*) AS sessions, max(updated_at) AS last
  FROM transcripts WHERE agent_id IS NULL GROUP BY cwd ORDER BY last DESC;
```

This store has no `<table>_bookkeeping` sidecars. `ingested_files`
(§ "What every raw store has") holds each file under the scope
`claude_code/sessions`, its `rel_path` equal
to `transcripts.rel_path`.

### Is the copy complete?

How to tell whether the copy is complete, from the store alone. This
source keeps no record of what is owed: every run reads every file that
changed, and nothing is fetched over the network.

**1. What the last run could not read:**

```sql
SELECT severity, scope_key, sample FROM problems ORDER BY scope_key;
```

- `ingested_files:claude_code/sessions:<path>` — lines inside that file were
  skipped (not JSON, no `type`, or a content line with no `uuid`); the
  rest of the file is in the copy. It stays until the file changes.
- `claude_code/sessions:<path>` and `transcripts:<path>`
  — a file that could not be opened or read; nothing of its latest
  content is in the copy. Every sync tries it again.
- `listing:claude_code/sessions` — the folder could not be walked in
  full (a folder it may not list, a dangling link), or is gone; what
  was read before is kept.

**2. Whether a file on disk has lines the copy lacks.**
`ingested_files` holds each file's size and hash as it was when last
read; a file on disk of another size has changed since:

```sql
SELECT t.id, t.rel_path, i.size_bytes, i.last_finished_at_utc
  FROM transcripts t
  JOIN ingested_files i ON i.scope = 'claude_code/sessions' AND i.rel_path = t.rel_path
 ORDER BY i.last_finished_at_utc DESC;
```

Compare `size_bytes` with the file's size under the source's folder
(`~/.claude/projects` unless `path` says otherwise). A transcript with
no `ingested_files` row is one whose file is gone from disk; its rows
are kept. `max(last_finished_at_utc)` is when a changed file was last
read, not when the last sync ran: an unchanged file's stamp does not
move.

### `transcripts`

One row per session file: a session, or one of its subagents. The row
says what the file says about itself as a whole.

| column | what it holds |
|---|---|
| `id` | the session id, or `<session id>#<agent id>` for a subagent |
| `payload` | the file's summary: `title` and where it came from (`title_source`: `custom`, `ai`, `agent` or `prompt`), `first_prompt`, `cwd`, `git_branch` and every `git_branches`, `entrypoints`, the Claude Code `versions` and `models` seen, `cloud_session_id`, `org_uuid` and `account_uuid` of a session bridged to claude.ai, `pr_links`, and `record_counts`, a count of every kind of line |
| `session_id` | the session id; for a subagent, the session it ran in |
| `agent_id` | the subagent's id; NULL for a session |
| `cwd` | the working directory of the file's first line that names one |
| `git_branch` | the git branch of the file's first line that names one |
| `title` | the person's name for it, else Claude Code's, else the subagent's name, else the first line of the first prompt |
| `started_at` | the earliest line's `timestamp` (RFC 3339, UTC) |
| `updated_at` | the latest line's `timestamp` |
| `rel_path` | the file's path under the folder the source reads |

### `records`

One row per `user`, `assistant` or `system` line of a session file.

| column | what it holds |
|---|---|
| `id` | the line's `uuid` |
| `payload` | the line as Claude Code wrote it; `payload ->> '$.type'` is its kind |
| `transcript_id` | the `transcripts.id` of the file it is in |

### `record_blobs`

One row per image a line carried, its bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<transcript_id>#<ref_id>` |
| `owner_id` | the `transcripts.id` of the file the line is in |
| `name` | the `datalib_ref` the line names the image by: `<records.id>/image<n>`, the line's images counted in order from 0 |
| `blake3` | the `cas_objects.blake3` holding the bytes |

### `record_remote_media`

Each image a transcript's lines load from another host, read from every
string in them, and its copy in `blobs.sqlite` once a person let it
load. An image nobody let load stays here
without bytes and is never fetched.

| column | what it holds |
|---|---|
| `id` | `<transcript_id>#<url>` |
| `owner_id` | the `transcripts.id` whose lines load it |
| `name` | the URL as it is fetched: absolute, its `&amp;`-style references decoded, its `#fragment` gone |
| `blake3` | the `cas_objects.blake3` holding the copy; NULL until a person lets it load and a run fetches it |
