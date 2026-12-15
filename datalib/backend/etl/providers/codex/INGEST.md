# Codex: ingest

The `codex` source mirrors the rollouts Codex CLI keeps on this machine
— every thread run in the terminal, `codex exec`, or an IDE extension
— into a raw store. How a thread reads is in
[`TRANSLATE.md`](../codex_render/TRANSLATE.md). It has one ingest method:

| method table               | reads                                      | needs credentials |
|----------------------------|--------------------------------------------|-------------------|
| `[steps.params.sessions]`  | `~/.codex`, or its `path`                  | no                |

A `cloud` table for tasks run on Codex cloud is the planned second
method; `docs/dev/plans/agent_sessions.md` has what is known about that
route. A cloud task is a different record from a local rollout: a task
with turns and a diff, not a line-per-event log.

## What is on disk

The Codex home (what Codex calls `CODEX_HOME`) holds the files below.
The source reads `~/.codex` unless `sessions.path` names another; it
does not read the `CODEX_HOME` variable itself.

```
sessions/YYYY/MM/DD/rollout-<timestamp>-<thread id>.jsonl   one file per thread
archived_sessions/…                                        where an older Codex moved an archived thread
history.jsonl        {session_id, ts, text} per prompt typed; an index, not read
state_5.sqlite       threads(id, title, cwd, archived, …); plain SQLite, not read
```

The ingest walks `sessions/` and `archived_sessions/`, each under its
own file cursor (`codex/sessions`, `codex/archived_sessions`), and
nothing else under the home.

A rollout is append-only JSONL: Codex adds a line per event and never
rewrites one. Every line is `{timestamp, type, payload}`; from 0.155
there is also an `ordinal`, and a tool output carries a `metadata`
key. **A line has no id of its own** — unlike a Claude Code record,
which carries a `uuid` — so a row is keyed `<thread id>#<line number>`,
and the file being append-only is what makes that key stable. The
`type` vocabulary:

| type | what it is |
|---|---|
| `session_meta` | once, first: the thread `id`, `cwd`, `cli_version`, `originator`, `source` (`cli`, `exec`, `vscode`, or an object for a sub-agent), `git`, `base_instructions`, and on a sub-agent thread its `parent_thread_id`, `agent_nickname` and `agent_role` |
| `turn_context` | once per turn: `turn_id`, `model`, `cwd`, `effort`, the sandbox and approval policy, the `user_instructions` (the project's AGENTS.md) |
| `response_item` | the model-visible history. `payload.type` is `message` (`role` user / assistant / developer, `content[]` of `input_text` / `output_text` / `input_image`), `reasoning` (a `summary[]`, and `encrypted_content`), `function_call` (`name`, `arguments` as a JSON string, `call_id`), `local_shell_call`, `custom_tool_call` (`apply_patch`, with `input` the patch), `function_call_output` / `custom_tool_call_output` (`call_id`, `output` a string or content items), `web_search_call`, and a few housekeeping kinds (`ghost_snapshot`, `context_compaction`) |
| `event_msg` | what the UI was told: `user_message`, `agent_message`, `agent_reasoning`, `task_started` / `task_complete` / `turn_aborted`, `token_count`, `exec_command_begin` / `_end`. Every one repeats a `response_item` or describes progress — except `user_message`, which is the one record of what the person **typed** as against what Codex injected under the user role |
| `compacted` | Codex folded the history into a summary `message`; what the model saw from then on |
| `world_state` (0.155) | the whole context restated: the project's AGENTS.md, the environments, the collaboration mode |
| `token_usage_record` (0.155) | per-turn and per-thread token counts |

## Two generations, and the one thing they disagree about

**Which words the person actually typed** is the fact this provider has
to get right, and the two Codex generations record it differently:

- **Through 0.115**: a `user_message` **event** carries the text. A
  message under the `user` role says nothing about itself, so what
  Codex injected there (the project's AGENTS.md, an environment note)
  and what the person typed look alike.
- **From 0.155**: there are **no `user_message` events at all** — they
  became `item_completed`, which carries the same text inside
  `item.type: "UserMessage"` — and instead every message part is
  tagged in
  `internal_chat_message_metadata_passthrough.content_item_kinds`:
  `user.text` for a prompt, `agents_md.instructions`,
  `environments.environment_context`,
  `permissions.instructions`, `host_skills.instructions` and friends
  for what Codex put there.

So the provider reads the tags where they exist and the events where
they do not, and the title — the first typed prompt — comes from
whichever answered. The fixture holds a thread of each generation, so a
build that reads only one signal fails.

A 0.155 `exec` is a `custom_tool_call` whose `input` is **JavaScript**
(`await tools.exec_command({cmd: …})`), and its output is a list of
content items rather than the JSON string with an `exit_code` that 0.115
wrapped a shell result in. `local_shell_call`, `web_search_call` and
`compacted` have not been seen in a real rollout; their shapes come from
`codex-rs/protocol/src/models.rs`.

A sub-agent thread — one Codex spawned from another — is its own
rollout file with its own thread id, naming its parent in
`session_meta`.

## What the store holds

Two tables of content, with no bookkeeping sidecar (a live thread's file
is re-read whole on every sync, and an unchanged row is no change;
[doltlite.md § Diffs](/docs/dev/doltlite.md#diffs)), and the two edge
tables `claude_code` has:

- `transcripts` — one row per rollout. `id` is the thread id. The
  payload is what the file says about the thread as a whole: the
  fields off `session_meta`, the models the turns ran on, the title,
  the first and last timestamps, the counts by line type and by item
  type. Promoted columns: `parent_thread_id`, `cwd`, `git_branch`,
  `title`, `started_at`, `updated_at`, `rel_path`.
- `records` — one row per line, every type. `id` is `<thread id>#<line
  number>`; the payload is the line as written. Promoted:
  `transcript_id` and `line_no` (its order). Everything else is
  `payload->>'$.type'` and `payload->>'$.payload.type'`.

**An image's bytes are in the blob store**, `blobs.sqlite` beside the
entities store, not in its line. Codex writes an image as a
`data:<type>;base64,…` URL: the `image_url` of an `input_image` item, in
a prompt or in a tool's output (`view_image`), and again in the `images`
list of the prompt's `user_message` event. The download decodes each one
and writes `{"datalib_ref": …, "media_type": …}` in the URL's place, the
ref being `<line id>/image<n>`; `record_blobs` maps each ref to its
bytes' hash, as
[`claude_code`](../claude_code/INGEST.md#what-the-store-holds)'s does;
`ingest/images.rs` is the one place that knows where Codex puts an
image. A URL that is not base64 data, or whose base64 does not decode,
stays as written.

The **title** is a sub-agent's nickname, else the first typed prompt
(from the tags or the events, above), cut to a line of at most 100
characters. Codex's own `threads.title` in `state_5.sqlite` was the same
first prompt on every thread looked at, so that database is not read.

A sync that cannot read part of the home goes on and leaves a `problems`
row, the same way `claude_code` does (its INGEST.md §"When part of a
read fails"; the walk is shared): lines stepped over inside a rollout
are one `ingested_files:codex/<dir>:<path>` row per file, a torn last
line excepted; a rollout that would not open is `codex/<dir>:<path>` (or
`transcripts:<dir>/<path>` when the walk opened it and the read after
failed); an entry the walk could not read is `listing:codex/<dir>`. A
missing `sessions/` fails a first sync and is a `listing:codex/sessions`
row after that; a missing `archived_sessions/` is nothing to report,
since only an older Codex made it.

**Transcripts are full of secrets.** A tool output can hold the
output of `env` or the contents of `.env`. The store keeps the line as
Codex wrote it, and nothing here or after redacts.

