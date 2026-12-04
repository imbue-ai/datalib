# Claude render

Every conversation and every Project in a `claude` group's raw store,
whichever ingest method filled it
([`../claude/INGEST.md`](../claude/INGEST.md)), is rendered as a page
through chat-common. Shared machinery is documented once: the page
layout and `LAYOUT_VERSION` in [`chat-common/README.md`](../../chat-common/README.md), and change detection in
[`data_architecture_parse_and_render.md` §5](../../../../../docs/dev/data_architecture_parse_and_render.md#5-incrementality-and-deletion).

## Conversations

An API-fetched payload goes through
`normalize::normalize_to_export_shape` in the download crate on its way
out of the store; an export-ingested one is already that shape. Either
way one parser reads it (`src/render/parse.rs`).

A conversation's messages are a tree of branches: each names its
`parent_message_uuid`. The page reads the branch ending at
`current_leaf_message_uuid` and folds the other versions in where they
forked ([chat-common §"Branches"](../../chat-common/README.md#branches-the-versions-a-conversation-left-fold-in-where-they-forked)).
A conversation with no usable leaf (a bulk export may carry none) reads
every message in `(created_at, message_uuid)` order.

Each message becomes one item whose `kind` comes from its sender: `User
Input` for `human`, `LLM Response` for `assistant` (authored by the
conversation's `model`), `Tool Call` for anything else. Its body is the
`text` blocks after its last `thinking`, `tool_use` or `tool_result`
block, so search prose is not polluted by thinking or tool traffic;
then a numbered **Sources** list of every page any of its `text`
blocks' `citations` name, once each by url; then each `attachments[]`
entry's extracted text as a quoted block, headed by its file name, or
"Pasted text" when the name is empty (a paste is an attachment with
none). Downloadable `files[]` are materialized by chat-common from the
ingest's `claude_attachments` edges.

Every `thinking`, `tool_use` and `tool_result` block is an item of its
own, and so is each `text` block written before the last of them ("I'll
read the file first."), with the message's author and kind. They keep
their block order, just before the message's answer:

| block | `kind` | aside | body |
|---|---|---|---|
| `thinking` | `LLM Thinking` | no | a `<details>` "Thinking" with the thought quoted |
| `tool_use` | `Tool Call` | yes | the tool's name, and its `input`: readable for `artifacts` (its title, then the code fenced in its language, or an update's old and new text), `create_file` (the path, then the file fenced) and `bash_tool` (the command fenced as bash); JSON with sorted keys for any other tool, or one missing what that needs |
| `tool_result` | `Tool Result` | yes | the tool's name, `(error)` when `is_error`, and its content: a `knowledge` item (a page a search or fetch returned) as a link with its site name unless it carries text of its own, text in a fence, anything else as JSON |

A block's id is keyed on the upstream `tool_use` id where it has one,
else on `(message_uuid, block_index)` (`src/render/ids.rs`).

## Cowork tasks

A Cowork task stored as a session (`cowork_sessions` and its
`cowork_events`) is turned into a conversation by
`cowork::to_export_shape` in the download crate, and from there renders
exactly as a conversation does. Each prompt the person typed is a
`human` message, without the `<system-reminder>` blocks the app attaches
to it, and with the files attached to it (`file_attachments`) as its
`files`, which render draws from their bytes as it does a chat's. What Claude did until the next prompt is one `assistant`
message: its `thinking` (a block sent as its signature alone is left
out), `text` and `tool_use` blocks, each `tool_result` beside its call
and named after it. Every block of a reply is dated when the reply
ended, as claude.ai dates a task it has made a chat, so the steps read
before the answer. The harness's own events (`system`,
`control_request`, `result` and the like) and a subagent's inner turns
(those with a `parent_tool_use_id`) are not drawn; the raw store keeps
them. A task claude.ai has made a chat is a conversation already.

## Projects

A Project renders as a page of its own through the same renderer, with
the grid `kind` `Project`: its description, its custom instructions,
and one `Project Knowledge` section per knowledge document. A document
is cut at the render step's `max_project_doc_bytes` (default 128 KiB)
with a visible marker; the raw store keeps all of it. A conversation in
a project sits in the project's page, which owns the project's node (kind
`Project`, which `project:` finds by name). A project the store holds no
row of has no page: it is emitted once, with no name, under the render
unit `organizations and projects with no page`, listed by seeks over the
raw store's `conversations_by_project` index on the payload's
`project.uuid`, which reads no payload.

## Organizations

A conversation and a project page sit under the organization they are
in (the raw store's `org_uuid`), a node of kind `Claude Organization`
that `org:` finds by name. Each organization is emitted once, under the
same render unit as the projects with no page, listed by seeks over the
raw store's `conversations_org` index and from the stored projects, and
named by the `org_name` of
one conversation or project in it, or by its uuid where none names it. A
project with no page sits in the organization one of its conversations
is in. A conversation ingested from an export carries no organization
and sits under none.

## Ids and links

Ids are minted in `src/render/ids.rs` under `IdNamespace::Claude`,
scoped to the group, never Anthropic's UUIDs passed through
(`docs/dev/entity_ids.md`). The document keeps the upstream UUID as
`external_id` and links back to `https://claude.ai/chat/<uuid>`,
`https://claude.ai/cowork/<id>` or `https://claude.ai/project/<uuid>`.
The account is the account's email.

[`RENDER_VERSION`](src/render/render.rs) is bumped whenever this
crate's output changes.

## Tests

`claude/:claude_tests` (its `claude_render` module) snapshots the
render of `../claude/tests/fixtures/claude_export/`, and its `cowork`
module the page of the fixture's Cowork task;
`:claude_tests.update` rewrites the snapshots.
