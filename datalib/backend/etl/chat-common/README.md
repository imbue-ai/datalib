# chat-common — one markdown layout for every chat provider

A render crate hands this crate a `NormalizedChat` and gets back a rendered
document plus the nodes that go with it (`claude_code` and `codex` through
`agent_sessions_render`). This file covers the parts of that markdown you
have to know about before changing it.

Each message is handed over as an `Item` (`etl/render/src/item.rs`), which
the render store keeps as facts and `Item::draw` draws each time the
document is read
([`data_architecture_parse_and_render.md`](../../../../docs/dev/data_architecture_parse_and_render.md)
§"The render store").

A document's front matter names it (`name`, which is its row's name),
its source, its own ids and its count of messages. Where the chat sits,
its account, workspace, channel or folder, is the tree's to say
(`NormalizedChat::containers`), and is not repeated there.

## The message header

Every message starts with a line like:

```markdown
## <span class="msg-author">Picard</span> <time class="msg-ts" datetime="2364-04-11T00:00:00Z" title="2364-04-11 00:00:00 UTC">Sat Apr 11th, 2364 at 00:00</time>
```

**Keep the `##`.** A viewer that knows the header styles it down to one
line, and finds a message's header by it (`.msg h2` in
`documentBody.css`); for anyone else reading the markdown, it is where a
message starts.

The visible time is short, and the full instant is in the `title`. It is
absolute, never "Today at 11:02". Every other stamp a render writes takes
the same form (§"A stamp on a page" of the same doc).

**An author with a handle is a chip link**, where the provider has
one (`NormalizedChatItem::author_handle`, `datalib_handle`):

```markdown
## [Will Riker](mailto:riker@enterprise.org "Will Riker <riker@enterprise.org>") <time class="msg-ts" …>…</time>
```

The text stays what the source showed, and the href is the handle as a URI.
The href is load-bearing, like `data-section-uuid`: it is how a contact
linked after this document was rendered still finds the author. An author
with no handle is a plain `<span class="msg-author">`. The form is
[the document contract](../../../../docs/user/rendered_documents.md#a-person).

**An item's labels go in its header**, after the time: where it is
filed upstream (an email's labels and mailboxes), one
`<span class="msg-label">` each inside a `<span class="msg-labels">`.
The `↗` to the message upstream stays last on the line.

An item with `recipients` (an email's To, Cc and Bcc) gets one more line
straight under the header, a paragraph rather than an HTML block
because markdown is not parsed inside a block:
`<span class="msg-recipients">To [Will Riker](mailto:… "…"), <span
class="msg-recipient">Deanna Troi</span>; Cc …</span>`. A recipient
the conversation already names (`Recipient::drawn` false: the number a
text went to) is left off the line, so every message does not repeat
it, and is searched and counted all the same. The line is always written
whole, however long; `src/samples.rs`'s `crew_wide_email` is a long one.

A chat carries no record of a person. Each row names who wrote it, and its
`people` who it went to, who it mentions and who reacted
([`datalib_nodes.md`](../../../../docs/dev/datalib_nodes.md) §"`people`"). A
source that lists its people writes them as cards under `People` instead,
one per person (`datalib_etl_contact_common::emit_directory`).

## Branches: the versions a conversation left fold in where they forked

An edited prompt or a regenerated answer makes a conversation a tree.
The page reads the branch the account last saw, and keeps every other
version: `branches::reading_order` takes the messages (id, parent, in
time order) and the leaf last seen, and returns them in reading order,
each other version just before the version shown where it forked, and
a version left inside another nested in it. A provider sets each item's
`branch` from it; chat-common knows nothing of trees, and wraps each run
of items on another branch in a collapsed `<details class="branch">`
("Another version · N messages"), nested as the branches nest. Like an
aside, such an item keeps its anchor and its node, and its
document's row leaves it out. ChatGPT and Claude use it.

## Asides: runs of tool steps fold into one `<details>`

An item with `is_aside` set is machinery rather than conversation — an
assistant's tool call or its result. The renderer wraps each *run* of
adjacent asides in one `<details class="tool-group">`, collapsed by
default, so a turn with five tool steps costs the reader one line.

The `<details>` goes *outside* the per-message `<div>`s, so each message
inside it keeps its anchor.

An aside keeps its own node, but its document's row leaves it out: that
row's preview is what was said, not the plumbing, and its `participant`
terms are who said it, so a tool named as an aside's author is nobody
`with:` finds.

Decide `is_aside` from what the item *is* upstream, not from its
`kind_label`. ChatGPT files `system` messages under the same "Tool Call"
label as real tool traffic, and a system prompt is content someone may want
to read.

## Stand-in authors

Where a provider has no person to show, it shows a stand-in: "Me" for
the account's own messages, "Unknown" for a sender the source does not
name. Say so with the item's `author_kind` (a reaction's
`reactor_kind`): `Account` or `Unknown` rather than `Named`. Where no
one wrote the item at all, the label says what it is instead: a heading
("Description", a file's name) on a page whose sections have no author,
or how many reacted ("3 people") where the source names no one. That is
`NoAuthor`, and its row's `author` stays empty; the label is kept in
`sections` (an item's `heading`, a reaction's `shown`), since no row
holds it, and a count's row keeps the count in `item_count`. Every one
of these labels is still drawn, but
none is a participant; only a handle behind it is. Whatever stand-in the source
uses for the account, chat-common writes "Me", by the `me:self` handle
where the source gave none, which is not a participant either
(`the_account_as_me`). A phone's backup names the account as the
recipient of each message someone else sent (`Recipient::the_account`,
not drawn), so `to:me` finds it; that is no participant either.

## Unread messages

A provider that knows the account has not read a message upstream sets
`unread` on its item. The message's box then carries an `unread` class, and
the first unread one in the document also `first-unread`. The text is the
same either way. `false` means read *or* unknown; a provider that cannot
tell leaves it there.

Read state has one shape, `ReadMark` (`datalib_etl::read_marks`):
`Through(item)` on a conversation or thread, everything up to that item
read; `Read(bool)` on one item. A source whose raw store is a straight
mirror of an app's database keeps the app's columns as they are, and its
render builds the marks from them. `unread::is_unread` turns marks into
`unread`: never for the account's own message, else by the item's own
mark, else past its conversation's `Through` in the source's order of
keys.

Who sets it, always only on a message someone else sent:

- Slack: past the conversation's `last_read` for a top-level message,
  past a followed thread's own `last_read` for a reply.
- Email: a `Read(false)` mark on the email, from its own
  `read_marks` row (no `$seen` upstream). Mail the account sent is not
  exempted: it is unread only when upstream says so.
- Apple Messages: `message.is_read = 0`, built into `Read` per message.
- Signal: `IncomingMessageDetails.read` false, kept as a `Read` mark
  per incoming message.
- SMS Backup & Restore: `read="0"`, kept as a `Read` mark per message;
  where several backup files hold the message, the one read last has
  the last word. A file that says nothing leaves no mark.
- WhatsApp: a `_id` past its chat's `last_read_message_row_id`, built
  into `Through` per chat.

Beeper's mirror holds read columns on each message (`seenByMeAt`,
`countsAsUnread`, `countsAsUnreadInThread` in `mx_room_messages`), but
its render leaves `unread` false: the TNG fixture fills none of them,
and what they say on a real `index.db` has not been checked. LinkedIn,
Facebook and Google Takeout carry no read state we store; the assistant
transcripts have none to carry.

A read mark moves while the message does not, so a provider that renders it
must render again the documents a moved mark crossed, and only those. A
source that keeps its marks in a `read_marks` table (Slack, Email, SMS,
Signal) asks `read_marks::moved` for them in its diff scan.

## Replies not mirrored yet

Where upstream keeps a count of a thread's replies apart from the
replies themselves, a provider sets `replies` on the thread's first
item: what upstream counts and how many the mirror holds. The item
then ends with one line, `<span class="msg-replies">12 replies · 9 not
mirrored yet</span>`, the second half only while some are missing, so a
reader can tell a thread nobody answered from one whose answers are
still to be fetched. It is not in the item's body, which is what was said.
Slack is the one provider that sets it (`slack_render/TRANSLATE.md`).

## A chat's name

A chat's name, on its document's row, its node and its page's heading
when it has no title, is the provider's `NormalizedChat::display` kept to
its first line and cut on a word near 90 characters, with an ellipsis
(`title::first_line_name`, the rule a Slack thread is named by). Upstream
sometimes names a chat with a whole message (ChatGPT does, for a chat
nobody titled), and a name of a thousand characters is no name.

When the cut drops words, the front matter keeps the whole first line as
`title` beside the cut `name`. An email's subject is in none of its
messages, so the words past the cut are kept nowhere else.

## A chat's layout

`RenderProfile::layout` says how a provider's documents are read. A
messaging app's chats (Signal, WhatsApp, Messages, SMS, Beeper, Slack, Discord,
Messenger, Google Chat and Voice, LinkedIn's messages) are `Chat`; an
email thread or a post with its comments is `Conversation`, and an
assistant's transcript `Transcript`, both drawn with each message as a
card.

In a `Chat`, every message's box also carries `msg--chat`, and its reactions
are one pill per emoji with a count, the reactors inside the pill, each
anchored by its reaction's uuid (`Item::draw`). A message from the same
person as the message just before it, at most five minutes later, continues
that run: its box carries `msg--cont` and it has no `##` header, only its
time and `↗`. The same person means the same handle; with no handle, the
same name, and never two stand-ins (`AuthorKind::Unknown`), which may be two
people, and never two headings (`NoAuthor`). A system event, a fold or the
first unread message starts a new run. None of this is kept: it is worked
out each time the chat is read (`etl/render/src/layout.rs`), so a new
message changes no other message's piece. No line marks where a day ends,
since that depends on the reader's clock.

## What a provider parameterizes

Most of a provider's shape reaches the renderer through
`RenderProfile` — its `datalib_nodes` taxonomy, its `source_label`, its
`created_at` precision, its layout (§"A chat's layout"). Two knobs exist for one source each, and are
worth knowing about before you invent a third:

- **`RenderProfile` is per *call*, not per source.** Beeper bridges
  many upstreams and its taxonomy is per-network ("Signal Chat",
  "Google Chat Message"), so it groups its chats by network and calls
  `render_all` once per group.
- **`NormalizedDoc::orphan_reactions`** carries reactions to a message
  the mirror does not have: the target was never downloaded. Each
  target is drawn at the end as one piece, the body of a `Part` named
  "A message not in this mirror" whose uuid the provider mints
  (`target_uuid`), and its reactions sit under that node. Only beeper
  produces these, and the TNG fixture has none; the tests that render
  one are `every_timestamp_carries_the_full_instant` and
  `reactions_to_an_absent_message_sit_under_its_node` in
  `src/render.rs`.

A chat is one document whose id is the chat's own. A document that is
part of a chat rather than all of it, as a sub-agent's transcript is of
a session, is a document of its own inside the chat;
`render.rs`'s `tree_of` places it, and every row, in the chat's tree.

## `LAYOUT_VERSION`

**Bump `LAYOUT_VERSION` whenever you change what `render_markdown`
writes.** Every chat provider declares it through
`RenderProcessor::render_params` (`layout_params()`, or
`layout_params_with(…)` beside its own knobs), so one edit changes every
provider's render params and the driver re-renders all of them. Were
it each provider's own version instead, the one you forgot would keep the old
layout forever.

It stays out of the *stored* `render_version`, which is the provider's
alone: `datalib_step`'s render step checks that every version on disk
is one its processors declare.

## Looking at the output

```sh
bazelisk run //datalib/ui:render_preview     # rewrite the golden
open datalib/ui/tests/goldens/render_preview.html
```

`src/samples.rs` holds a corpus that hits every layout this crate can
produce — a tool run, a group chat with reactions and an attachment, a
system event, a hundred-line message, an undated item, an author whose
name is markup.

The page uses the app's own CSS, markdown-it options and
`chatSections.js`, which is plain JavaScript so that the preview can inline
it without a bundler.

`//datalib/ui:render_preview_test` regenerates the page and diffs it, so
the checked-in copy cannot drift from the sources it was built from.

## Plain text is escaped; the UI sanitizes the rest

The rule, the helpers and the traps are in
[`data_architecture_parse_and_render.md`](../../../../docs/dev/data_architecture_parse_and_render.md)
§"Upstream text is escaped where it becomes markup". This crate escapes
every field it writes (the author, a label, a reactor, a file name, a system
note), and takes their bidi controls out first. An item's `text` is a list
of blocks (`datalib_etl_render::blocks`), which search and the Contents
cell read the words of:

- `blocks::typed` for what a person typed (a text message, a LinkedIn
  message), escaped where it is drawn.
- Blocks the provider built from a record's fields: a Facebook post,
  Slack's mrkdwn.
- `blocks::markdown` for markdown someone else wrote, which goes in as
  written, HTML included (an assistant's reply and the prompt before it,
  an email's `text/html` part after htmd).

A `blocks::markdown` body is pasted into a page of many messages, so a block it
leaves open would run on through every message after it: an assistant's
reply cut off inside a code block, a prompt that opens ```` ``` ```` or
`<pre>` and never closes it. `close_open_blocks` closes any fence, or
any HTML block that only a closing tag or marker ends, at the end of
the body.

**A renderer that starts emitting a new tag, attribute or style property has
to add it to the allowlist in `ui/src/cards/sanitize.ts`**, or the page
silently strips it; `ui/tests/sanitize.test.ts` pins the vocabulary. That
file's header says what it drops and why.

## Attachments

An attachment with a `key` (`NormalizedAttachment::key`, the CAS edge
its download records it in) is linked at its key address,
`datalib_blob_store::ref_address(<step>, <edge table>, <ref>)`, whether
or not its bytes are held, so the document does not change when they land.
`<step>` is the step whose raw store the render read, which every caller
passes to `ChatRenderer::new` (`blob_cas::step_of_tree`).

An attachment with no key is linked at its bytes' hash address when the
bundle holds them, and otherwise drawn as `<span class="file-missing">name —
size, not downloaded</span>` by `datalib_etl_render::html::missing_file`,
which Notion's render also uses for an upload it does not hold.
