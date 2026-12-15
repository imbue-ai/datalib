# Codex render

One document per thread in the raw store
([`../codex/INGEST.md`](../codex/INGEST.md)), through
[chat-common](../../chat-common/README.md); what it shares with Claude
Code's render is `etl/agent_sessions_render`. A thread sits under its
project, a node of kind `Codex Project` keyed by its `cwd`. A sub-agent's
thread is a document of its own inside its parent's, with the parent's
title in its name.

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
