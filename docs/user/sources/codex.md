# Codex (`codex`)

## Codex (Local)

`type = "codex"` — reads the rollouts Codex CLI keeps on this machine
(`sessions`). Mirrors every thread run in the terminal or an IDE, one
document per thread and one per sub-agent thread, with tool calls and
outputs folded away.

No credentials and nothing to export: an empty `sessions` table reads
the standard home, `~/.codex`. Give it a `path` for a copy of that
folder from another machine. A thread Codex later deletes stays in the
mirror.

### Limitations

- **With an empty `sessions` table, the copy holds every rollout file
  under `~/.codex/sessions` and `~/.codex/archived_sessions` on this
  machine, from the oldest Codex still keeps.** A rollout is the file
  Codex writes for one thread, in the terminal, `codex exec` or an IDE;
  a sub-agent thread is a rollout of its own. This source takes no
  `since`: everything on disk is read. `path` points it at another
  Codex home, such as a copy from another machine.
- **A Codex home somewhere else is not read unless `path` names it.**
  The `CODEX_HOME` variable, which moves Codex's home, is not read.
  Tasks run on Codex cloud are not read. This is Datalib's
  implementation.
- **Nothing else in the Codex home is read**: not `history.jsonl` (the
  prompts typed), not `state_5.sqlite` (Codex's own list of threads,
  with their titles and whether each is archived). A thread's title in
  the copy is a sub-agent's nickname, else the first line of the first
  prompt; Codex's archived flag for a thread whose file stayed in
  `sessions/` does not reach the copy.
  This is Datalib's implementation.
- **A rollout Codex deletes stays in the copy, for good.** There is no
  `when_deleted_upstream` setting; only a reset (`datalib-pipeline
  reset`) removes it. A rollout Codex moves from `sessions/` to
  `archived_sessions/` keeps its document. This is Datalib's
  implementation, on purpose.
- **A line removed from a rollout stays in the copy, and a rollout
  rewritten other than by adding lines is mixed up with its old
  version.** Codex gives a line no id of its own, so a line is stored
  under its line number. Codex only adds lines to a rollout, so this
  matters only for a file edited by hand. This is Datalib's
  implementation.
- **If two rollout files carry the same thread id, they are stored as
  one thread, the lines of the file read last written over the other's
  line by line.** It is not known whether Codex ever writes one thread
  into two files. This is Datalib's implementation.
- **A line that is not JSON, or that has no `type`, is skipped.** One
  `problems` row per file says how many and where the first was. The
  last line of a file is never counted: a thread open right now has a
  half-written last line, and the next sync reads it once Codex
  finishes it. Bytes that are not UTF-8 are read as U+FFFD (the
  replacement character) and noted on the same row. A file with no
  `session_meta` line is not a thread and is not stored.
- **Nothing of a sync is visible until the whole sync is done.** Every
  file a run reads is written in one transaction, so a first sync of a
  large home shows nothing until it finishes. A file that has not
  changed costs only a `stat`. This is Datalib's implementation.
- **Reasoning from Codex 0.155 on cannot be read.** Its thinking is
  stored encrypted, with an empty summary, so the page shows nothing
  for it. The cause is the rollout format. Nothing can change it.
- **Secrets in a thread are copied as they are.** A tool output can
  hold the output of `env` or a `.env` file. Nothing is redacted, in the
  raw store or on the page.
- **On the page, a tool output, and anything Codex put under the user
  or developer role (its AGENTS.md, a permissions note), is cut at 16
  KiB.** The raw store keeps them whole. The render step's
  `max_tool_result_bytes` (16 KiB unless set) changes the cut, and a
  re-render backfills. A picture Codex wrote as base64 (one pasted into
  a prompt, or one `view_image` returned) is moved into the blob store
  and shown as an attachment; one named by an ordinary URL, or whose
  base64 does not decode, stays as written and is not shown (the page
  says how many).
- **Through Codex 0.115, telling what the person typed from what Codex
  injected under the user role is a guess when the two differ.** Those
  rollouts tag nothing. The page counts a message as typed when its text
  matches a `user_message` event, or does not start with `<` or
  `# AGENTS.md instructions`. The cause is the rollout format. From
  0.155 every part is tagged and nothing is guessed.
- **The UI events (`event_msg`), the restated context (`world_state`)
  and token counts are kept in the raw store but not shown.**

### Reading the copy

Each rollout is one document, grid `kind` `Codex Thread`. A sub-agent
thread is a document of its own that sits inside its parent thread's,
with the parent's title in its name. Threads sit in a `Codex Project`
named after the last part of their working directory, which `project:`
finds by that name. Rows, in line order: `User Input` (what the person
typed, by "Me"), `LLM Response` (by the turn's model), `LLM Thinking`, `Tool Call`, `Tool Result`,
`Harness Message` (what Codex put under the user or developer role) and
`System` (a compaction note). Nothing is rendered as a time series or
occurrences.

The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`.
`transcripts` has one row per rollout, `records` one row per line of it,
every kind of line kept.

Two things agents get wrong:

- **"Me"**: a `response_item` of type `message` and role `user` is not
  always the person; Codex puts its AGENTS.md and other notes there too.
  From 0.155, the person's parts are tagged `user.text` in
  `internal_chat_message_metadata_passthrough.content_item_kinds`; before
  that, an `event_msg` of type `user_message` is the one record of what
  was typed.
- **Order is `records.line_no`**, not `id`: `id` is text
  (`<thread id>#<line>`), so `#10` sorts before `#9`.

## The raw store

The store holds the rollout files Codex keeps on this machine.
`records.payload` is one line of a rollout, as Codex wrote it:
`{timestamp, type, payload}`, where `type` is `session_meta` (once,
first), `turn_context` (once per turn: the model, the working
directory, the policies), `response_item` (what the model saw and said:
`payload.type` is `message`, `reasoning`, `function_call`,
`custom_tool_call`, `function_call_output`, …), `event_msg` (what the
UI was told), `compacted`, and from 0.155 `world_state` and
`token_usage_record`. Every line is kept.

**Images are not in the line.** Where Codex wrote an image as a
`data:…;base64,` URL — the `image_url` of an `input_image` item, in a
prompt or in a tool's output, or an entry of a `user_message` event's
`images` — the mirror keeps `{"datalib_ref": …, "media_type": …}`
instead, and the bytes are in `blobs.sqlite`: look the ref up in
`record_blobs`, then `cas_objects` on its `blake3`. An image whose
base64 did not decode, or one Codex named by any other URL, is kept as
written.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a thread id (the end of `rollout-<time>-<thread id>.jsonl`) | `transcripts.id`, `records.transcript_id`; `payload.id` of the `session_meta` line |
| a sub-agent's parent thread | `transcripts.parent_thread_id` |
| the thread a fork was made from | `$.forked_from_id` in `transcripts.payload` |
| a line of a rollout | `records.id`, `<thread id>#<line number>`, and `records.line_no` |
| a tool call id | `payload.call_id` of a `function_call` or `custom_tool_call` line, and of the output line that answers it |
| a turn | `payload.turn_id` of a `turn_context` line |
| the file on disk | `transcripts.rel_path`, under the Codex home (`sessions/…` or `archived_sessions/…`) |

**Me.** What the person typed is, from Codex 0.155, a `message` whose
parts are tagged `user.text`; before that, an `event_msg` of type
`user_message`. There is no account: a rollout names none.

**What the person typed in one thread, Codex 0.155 and later:**

```sql
SELECT r.line_no, r.payload ->> '$.timestamp' AS at,
       r.payload -> '$.payload.content' AS said
  FROM records r
 WHERE r.transcript_id = :thread
   AND r.payload ->> '$.type' = 'response_item'
   AND r.payload ->> '$.payload.type' = 'message'
   AND EXISTS (SELECT 1 FROM json_each(r.payload,
                 '$.payload.internal_chat_message_metadata_passthrough.content_item_kinds') k
                WHERE k.value = 'user.text')
 ORDER BY r.line_no;
```

**The same, through Codex 0.115:**

```sql
SELECT r.line_no, r.payload ->> '$.timestamp' AS at,
       r.payload ->> '$.payload.message' AS said
  FROM records r
 WHERE r.transcript_id = :thread
   AND r.payload ->> '$.type' = 'event_msg'
   AND r.payload ->> '$.payload.type' = 'user_message'
 ORDER BY r.line_no;
```

**A thread's sub-agent threads:**

```sql
SELECT id, title, started_at, updated_at FROM transcripts WHERE parent_thread_id = :thread;
```

This store has no `<table>_bookkeeping` sidecars. `ingested_files`
(§ "What every raw store has") holds each rollout under the scope
`codex/sessions` or
`codex/archived_sessions`, with `rel_path` relative to that folder:
`transcripts.rel_path` without its first part.

### Is the copy complete?

How to tell whether the copy is complete, from the store alone. This
source keeps no record of what is owed: every run reads every file that
changed, and nothing is fetched over the network.

**1. What the last run could not read:**

```sql
SELECT severity, scope_key, sample FROM problems ORDER BY scope_key;
```

- `ingested_files:codex/sessions:<path>` (or `ingested_files:codex/archived_sessions:…`) —
  lines inside that rollout were skipped (not JSON, or no `type`); the
  rest of it is in the copy. It stays until the file changes.
- `codex/sessions:<path>` and `transcripts:sessions/<path>`
  — a rollout that could not be opened or read; nothing of its latest
  content is in the copy. Every sync tries it again.
- `listing:codex/sessions` — the folder could not be walked in full, or
  is gone; what was read before is kept. A missing `archived_sessions/`
  is no problem.

**2. Whether a rollout on disk has lines the copy lacks.**
`ingested_files` holds each file's size and hash as it was when last
read; a file on disk of another size has changed since:

```sql
SELECT t.id, t.rel_path, i.size_bytes, i.last_finished_at_utc
  FROM transcripts t
  JOIN ingested_files i
    ON i.scope = 'codex/' || substr(t.rel_path, 1, instr(t.rel_path, '/') - 1)
   AND i.rel_path = substr(t.rel_path, instr(t.rel_path, '/') + 1)
 ORDER BY i.last_finished_at_utc DESC;
```

Compare `size_bytes` with the file's size under the Codex home
(`~/.codex` unless `path` says otherwise). A thread with no
`ingested_files` row is one whose file is gone from disk; its rows are
kept. `max(last_finished_at_utc)` is when a changed file was last read,
not when the last sync ran.

### `transcripts`

One row per rollout file, which is one thread. The row says what the
file says about itself as a whole.

| column | what it holds |
|---|---|
| `id` | the thread id Codex minted |
| `payload` | the file's summary: the `session_meta` fields (`cwd`, `originator`, `cli_version`, `source`, `model_provider`, `forked_from_id`, `agent_nickname`, `agent_role`, `git_commit`, `git_origin_url`), every `models` a turn ran on, `title` and `title_source` (`agent` or `prompt`), `first_prompt`, the number of `turns`, and counts of lines by `type` (`record_counts`) and of `response_item` lines by their type (`item_counts`) |
| `parent_thread_id` | the thread that spawned this one, for a sub-agent thread; NULL otherwise |
| `cwd` | the working directory `session_meta` names, else the first turn's |
| `git_branch` | the git branch `session_meta` names |
| `title` | a sub-agent's nickname, else the first line of the first prompt the person typed, at most 100 characters |
| `started_at` | the earliest of the lines' `timestamp`s and the session's own start (RFC 3339, UTC) |
| `updated_at` | the latest line's `timestamp` |
| `rel_path` | the file's path under the Codex home |

### `records`

One row per line of a rollout, every kind of line.

| column | what it holds |
|---|---|
| `id` | `<thread id>#<line number>` |
| `payload` | the line as Codex wrote it; `payload ->> '$.type'` is its kind, `payload ->> '$.payload.type'` an item's |
| `transcript_id` | the thread it is in, a `transcripts.id` |
| `line_no` | its line number in the file, counting from 1; the order to read a thread in |

### `record_blobs`

One row per image a line carried, its bytes in `blobs.sqlite`.

| column | what it holds |
|---|---|
| `id` | `<transcript_id>#<ref_id>` |
| `owner_id` | the thread the line is in, a `transcripts.id` |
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
