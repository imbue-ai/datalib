# Claude Code: ingest

The `claude_code` source mirrors the transcripts Claude Code keeps on
this machine — every session run in the terminal, the desktop app or
an IDE extension — into a raw store. How a session reads is in
[`TRANSLATE.md`](../claude_code_render/TRANSLATE.md). It has one ingest
method:

| method table               | reads                                          | needs credentials |
|----------------------------|------------------------------------------------|-------------------|
| `[steps.params.sessions]`  | `~/.claude/projects`, or its `path`            | no                |

A `cloud` table for sessions run on claude.ai is the planned second
method; `docs/dev/plans/agent_sessions.md` has what is known about that
route.

## What is on disk

```
~/.claude/projects/
  <cwd with / and . replaced by ->/          one directory per working directory
    <sessionId>.jsonl                        the transcript, one JSON record per line
    <sessionId>/subagents/agent-<id>.jsonl   subagent transcripts (the Agent tool)
    <sessionId>/tool-results/<id>.txt        oversized tool results spilled to disk
    sessions-index.json                      sometimes present; not read
```

A transcript is append-only: Claude Code adds a line per event and
never rewrites one. Every content-bearing line — `user`, `assistant`,
`system` — carries a `uuid`, a `parentUuid`, a `sessionId`, a
`timestamp`, the `cwd` and `gitBranch` at the time, and the Claude Code
`version` that wrote it. A `user` record is either something the person
typed or a tool result (a `tool_result` block, with the structured
result beside it as `toolUseResult`), and either may be marked `isMeta`
when the harness injected it. An `assistant` record's `message.content`
is the API's block list: `text`, `thinking`, `tool_use`.

An image is base64 inside the record: a picture the person pasted is an
`image` block in `message.content`, and one a tool returned (`Read` of
an image file, a browser screenshot) is an `image` block in the
`tool_result`'s `content`. `Read` keeps the same bytes a second time in
`toolUseResult.file.base64`.

The other line types describe the session rather than carry content:
`custom-title` and `ai-title` (the name, rewritten as it changes),
`bridge-session` (the cloud session this one is linked to, and the
owning org and account), `pr-link`, `agent-name`, `last-prompt`,
`attachment` (the harness's own context injections: token reminders,
skill listings, file snapshots), `file-history-snapshot`, and a dozen
smaller ones.

A subagent's transcript carries the **parent's** `sessionId` on every
record plus its own `agentId`, and `isSidechain: true`.

## What the store holds

Two tables of content, neither with a bookkeeping sidecar (a live
session's file is re-read whole on every sync, and stamping thousands of
unchanged rows each time would churn the store for nothing), and two of
edges to the blob store (below):

- **`transcripts`** — one row per file. The id is the session id, or
  `<session_id>#<agent_id>` for a subagent. Promoted columns:
  `session_id`, `agent_id`, `cwd`, `git_branch`, `title`, `started_at`,
  `updated_at`, `rel_path`. The payload is what the file says about
  itself: the title and where it came from (`custom`, `ai`, `agent`, or
  the first `prompt` when nobody named it), the first prompt, the
  versions and models seen, the cloud session id and org, the PR
  links, and a count of every line type.
- **`records`** — one row per content record, keyed by `(transcript_id,
  id)`: `id` is the `uuid` Claude Code gave it, unique on its own
  (`records_by_id`), and `transcript_id` is the one promoted column.
  Leading the key with it puts a transcript's records next to each other
  in the file, so they are read as one range. The payload is the line as
  written, and everything else a reader wants — `sessionId`, `type`,
  `timestamp`, `parentUuid`, `isSidechain` — is read off it
  (`payload->>'$.type'`).

**An image's bytes are in the blob store**, `blobs.sqlite` beside the
entities store, not in its record (`datalib/backend/etl/README.md`
§"Blob CAS and per-provider edge tables"). The download decodes each
one, takes its base64 out of the record and writes `datalib_ref` in its
place: `<record uuid>/image<n>`, counting the record's images in order.
**`record_blobs`** maps each such ref (`name`) to its bytes' hash, filed
under the record's transcript (`owner_id`). The bytes commit to the blob
store before the records that name them commit, so a reader never finds
a ref without its bytes. An image whose base64 does not decode stays in
its record as written and is counted on the file's problem row.
`ingest/images.rs` is the one place that knows where images are.

`record_remote_media` is the images a message loads from other hosts
([`etl/README.md`](../../README.md#a-documents-remote-media)).

The bookkeeping lines fold into the transcript row and are not rows of
their own; `attachment` records are counted and dropped. A content
record with no `uuid` cannot be keyed and is counted as `unkeyed`. A
line that is not JSON is counted as `malformed` and stepped over.

## Incrementality

`file_changes_scan` over the root for `*.jsonl`, with `file_checkpoint`
holding each file's hash under the `claude_code/sessions` scope. A file
whose hash moved is re-read whole and every row upserted; a row whose
payload did not change is no change to doltlite ([doltlite.md §
Diffs](/docs/dev/doltlite.md#diffs)), so `dolt_diff_records` names only
the lines that are actually new. A file the host cache can vouch for
costs a `stat`.

**A transcript that vanishes keeps its rows.** Claude Code deletes old
sessions on its own schedule (`cleanupPeriodDays`), and outliving that
is half the point of a mirror. A reset (`datalib-pipeline reset`) is the
way to drop them.

## When part of a read fails

What a sync could not read is a `problems` row, and the rest of the
sync goes on (the shared walk in `datalib_etl_agent_sessions`, which
`codex` uses too):

- **Lines stepped over inside a file** — not JSON, no `type`, a
  content record with no `uuid` — are one row for the file, keyed
  `ingested_files:claude_code/sessions:<path>`, saying how many and which came
  first. The file is stamped, so the row stands until the file changes
  and is read again, or is gone from a walk that read the whole tree
  (its stamp goes then too; the rows read from it stay). **The last line is never counted**: a transcript is
  only ever appended to, so a torn last line is the ordinary case for a
  session that is open right now, and the read after it is finished
  keeps it. Bytes that are not UTF-8 are read as U+FFFD and said in the
  same row, so one stray byte does not cost the whole file.
- **A file that could not be opened** is
  `claude_code/sessions:<path>` when the walk could not open it
  to hash it, and `transcripts:<path>` when the walk could and the
  read after it failed.
  It is left unstamped, so every sync tries it again and the row goes
  when one reads it. A sync that cannot see the file at all — it is under
  an entry the walk could not read, or the root is missing — keeps the
  row, since nothing tried it.
- **An entry the walk could not read** (a folder it may not list, a
  dangling link) is `listing:claude_code/sessions`. The walk is
  repeated every sync, so the row goes with the first clean one.
- **The root is not a directory**: the sync fails if nothing was ever
  read from it; otherwise what is stored stands and the root is
  `listing:claude_code/sessions`.

## Secrets

Transcripts contain whatever the tools saw: the output of `env`, a
pasted token, the contents of a `.env` file. The raw store keeps the
record as Claude Code wrote it, and nothing here or after redacts. Treat
a mirror of this source as sensitive as the sessions themselves.

## Sample data

`tests/fixtures/claude_code_tng/` is a `~/.claude/projects` tree with
two TNG-themed sessions and one subagent transcript, generated by
`tests/fixtures/make_claude_code_fixtures.py` from record shapes copied
off Claude Code 2.1.270. The second session holds a pasted screenshot
and an image `Read` returned.
