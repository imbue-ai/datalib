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

A record is in the document of the transcript it names. A few name a
session the raw store holds no transcript of; those are in the document of
the transcript whose file they are in.

## Incrementality

[`organize.rs`](src/organize.rs) is these functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `placed` | row of `transcripts` | its row of `organize_chats`: its project |
| `session` | row of `transcripts` | its row of `organize_sessions`: its title, and the session it ran in |
| `record` | row of `records` | each thing the record says |
| `transcript` | row of `transcripts` | the document's own node |
| `project` | project in `organize_chats` | the project |
| `lost_session` | session in `organize_sessions` that subagents ran in | that session, where the raw store holds no transcript of it |

A `transcripts` row is another after every turn, so what a record needs of
one is read from `organize_chats`, which is not: a new message builds the
message and its document's own node, and again any record with no time of
its own, which takes its session's. A renamed session builds its own node
and its subagents'.

## What a record becomes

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

A tool result names the `tool_use_id` it answers and the record that made
the call (`sourceToolAssistantUUID`), which is where the tool's name comes
from; one that names no record is titled `tool`. Its text, and a call's
input, are cut at the render step's `max_tool_result_bytes`
(default 16 KiB) with a marker saying how much was cut; the raw store
keeps all of it.

An image is an attachment of the item it was in, the prompt or the tool
result.

## Ids

Every key is one Claude Code minted and mints unique across machines,
so ids take no account (`claude_code/src/ids.rs`): a session by its id, a
subagent's transcript by `<session_id>#<agent_id>`, a record by its
uuid, and a block by `<record_uuid>#<tool_use_id or block index>`.
