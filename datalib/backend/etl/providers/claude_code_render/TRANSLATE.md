# Claude Code render

One document per transcript in the raw store
([`../claude_code/INGEST.md`](../claude_code/INGEST.md)), through
[chat-common](../../chat-common/README.md); what it shares with Codex's
render is `etl/agent_sessions_render`.

A session sits under its project, a node of kind `Claude Code Project`
keyed by the session's `cwd` and named by its last component. A
subagent's transcript is a document of its own inside its session, named
`<its title> — subagent of <parent title>`; no edge links it to the
parent's `Agent` call. A session bridged to a cloud session has
`https://claude.ai/code/<cse_id>` as its link.

| what | `kind` | aside |
|---|---|---|
| what the person typed | `User Input` | no |
| an assistant's text, by the model's name | `LLM Response` | no |
| a `thinking` block with something in it | `LLM Thinking` | yes |
| a `tool_use` block | `Tool Call` | yes |
| a `tool_result` block | `Tool Result` | yes |
| what the harness wrote in the person's place: an `isMeta` or compaction-summary record, one whose `origin` is not a person, a `<system-reminder>` span inside a prompt | `Harness Message`, by `Claude Code` | yes |
| a subagent's brief | `Agent Prompt` | no |
| a `system` record with hook output or errors (the usual empty stop-hook summary adds nothing) | `System` | yes |

A harness message is a collapsed block titled by the tag it opens with,
the skill it loaded (`Skill: <name>`), or its first line.

A tool result names only the `tool_use_id` it answers; the tool's name
comes from the matching call in the same transcript. Its text, and a
call's input, are cut at the render step's `max_tool_result_bytes`
(default 16 KiB) with a marker saying how much was cut; the raw store
keeps all of it.

An image is an attachment of the item it was in, the prompt or the tool
result.

## Ids

Every key is one Claude Code minted and mints unique across machines,
so ids take no account (`claude_code/src/ids.rs`): a session by its id, a
subagent's transcript by `<session_id>#<agent_id>`, a record by its
uuid, and a block by `<record_uuid>#<tool_use_id or block index>`.
