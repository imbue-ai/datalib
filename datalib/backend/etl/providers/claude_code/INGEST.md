# Claude Code: ingest

The `claude_code` source mirrors the transcripts Claude Code keeps on
this machine into a raw store, through one ingest method, the
`[steps.params.sessions]` table. Where it reads, what is left out and
each table's columns are on the source's page,
[`docs/user/sources/claude_code.md`](../../../../../docs/user/sources/claude_code.md)
(`datalib-step help claude_code`); this file is how the read works. How
a session reads is in
[`TRANSLATE.md`](../claude_code_render/TRANSLATE.md).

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
never rewrites one. The content-bearing lines are `user`, `assistant`
and `system` (the page says what each holds); a `user` line may be
marked `isMeta` when the harness injected it.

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

Neither content table has a bookkeeping sidecar: a live session's file
is re-read whole on every sync, and stamping thousands of unchanged
rows each time would churn the store for nothing. `records` is keyed
by `(transcript_id, id)`: `id` is unique on its own (`records_by_id`),
and leading the key with `transcript_id` puts a transcript's records
next to each other in the file, so they are read as one range.
Everything a reader wants beyond `transcript_id` is read off the
payload.

**An image's bytes are in the blob store**, not in its record
(`datalib/backend/etl/README.md` §"Blob CAS and per-provider edge
tables"). The download decodes each one, takes its base64 out of the
record and writes a `datalib_ref` in its place, which `record_blobs`
maps to the bytes. The bytes commit to the blob store before the
records that name them commit, so a reader never finds a ref without
its bytes. `ingest/images.rs` is the one place that knows where images
are. `record_remote_media` is the shared remote-media table
([`etl/README.md`](../../README.md#a-documents-remote-media)).

The bookkeeping lines fold into the transcript row. A content record
with no `uuid` is counted as `unkeyed`, and a line that is not JSON as
`malformed`.

## Incrementality

`file_changes_scan` over the root for `*.jsonl`, with `file_checkpoint`
holding each file's hash under the `claude_code/sessions` scope. A file
whose hash moved is re-read whole and every row upserted; a row whose
payload did not change is no change to doltlite ([doltlite.md §
Diffs](/docs/dev/doltlite.md#diffs)), so `dolt_diff_records` names only
the lines that are actually new. A file the host cache can vouch for
costs a `stat`.

## When part of a read fails

What a sync could not read is a `problems` row, and the rest of the
sync goes on (the shared walk in `datalib_etl_agent_sessions`, which
`codex` uses too):

- **Lines stepped over inside a file** are one row for the file. The
  file is stamped, so the row stands until the file changes and is
  read again, or is gone from a walk that read the whole tree (its
  stamp goes then too; the rows read from it stay). The last line is
  never counted: a transcript is only ever appended to, so a torn last
  line is the ordinary case for an open session. Bytes that are not
  UTF-8 are replaced rather than failing the file, so one stray byte
  does not cost the whole file.
- **A file that could not be opened** is left unstamped, so every sync
  tries it again and the row goes when one reads it. A sync that cannot
  see the file at all — it is under an entry the walk could not read,
  or the root is missing — keeps the row, since nothing tried it.
- **An entry the walk could not read**: the walk is repeated every
  sync, so the row goes with the first clean one.

## Sample data

`tests/fixtures/claude_code_tng/` is a `~/.claude/projects` tree with
two TNG-themed sessions and one subagent transcript, generated by
`tests/fixtures/make_claude_code_fixtures.py` from record shapes copied
off Claude Code 2.1.270. The second session holds a pasted screenshot
and an image `Read` returned.
