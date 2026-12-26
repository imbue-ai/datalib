# Codex render

One document per thread in the raw store
([`../codex/INGEST.md`](../codex/INGEST.md)), through
[chat-common](../../chat-common/README.md); what it shares with Claude
Code's render is `etl/agent_sessions_render`. A thread sits under its
project, a node of kind `Codex Project` keyed by its `cwd`. A sub-agent's
thread is a document of its own inside its parent's, with the parent's
title in its name.

## Incrementality

[`organize.rs`](src/organize.rs) is these functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `placed` | row of `transcripts` | its row of `organize_chats`: its project |
| `session` | row of `transcripts` | its row of `organize_sessions`: its title, and the thread it was spawned from |
| `around` | thread that has `records` | a row of `organize_lines` for each line that can be shown |
| `line` | row of `records` | the line |
| `thread` | row of `transcripts` | the document's own node |
| `project` | project in `organize_chats` | the project |
| `lost_thread` | thread in `organize_sessions` that others were spawned from | that thread, where the raw store holds no transcript of it |

A line of a rollout says less than its node does: its model is in the
`turn_context` before it, a tool's name is in the call, and whether the
person typed a prompt may be in an event after it. `around` reads the
whole thread and writes what each line needs, so `line` reads a few rows. A
line added to a thread of ten thousand reads the thread once and builds
the one line, and any other whose row of `organize_lines` it changed.

## What a line becomes

In line order:

- a `message` from the assistant is an **LLM Response**, by the model
  the turn's `turn_context` named; from the user, a **User Input** if
  it is what the person typed: its own `user.text` tag says so, else
  its text matches a `user_message` event, else it does not look
  injected (a leading tag, or the `# AGENTS.md instructions` heading).
  Otherwise, as anything under the `developer` role, it is a
  **Harness Message** aside, folded into a collapsed block titled by the
  tag it opens with or its first line;
- `reasoning` with a summary is an **LLM Thinking** aside; an
  encrypted one with no summary adds nothing, which on 0.155 is every
  one of them;
- `function_call`, `local_shell_call`, `custom_tool_call` and
  `web_search_call` are **Tool Call** asides, and the outputs **Tool
  Result** asides named after the call they answer (`(error)` when an
  older Codex's wrapped shell output carries a non-zero exit code);
- an image the download moved to the blob store is an attachment of
  its prompt or tool output; any other is counted as "image(s) not
  shown";
- `compacted` is a System note;
- `event_msg`, `world_state` and `token_usage_record` lines add nothing.

Harness messages, tool calls and tool outputs are cut at the render
step's `max_tool_result_bytes` (default 16 KiB); the raw store keeps all
of each. Stamps come from each line's `timestamp` and never run
backwards, though many lines share one millisecond.

Ids take no account, since a rollout names none, and each item's own
stamp is in its id's leading bits. A thread's document carries no stamp:
its own is derived from its items, and an older line arriving would
re-key its `datalib:node/…` name ([`entity_ids.md`](/docs/dev/entity_ids.md)).
