# chat-common — one markdown layout for every chat provider

Fifteen providers' render crates hand this crate a `NormalizedChat`
and get back a rendered document plus the `datalib_nodes` that go with it
(`claude_code` and `codex` through `agent_sessions_render`). This file covers
the parts of that markdown you have to know about before changing it.

Each message is handed over as an `Item` (`etl/render/src/item.rs`): its
body and every fact its box shows. The render store keeps in `sections`
the facts its node does not hold; who wrote it, when, and who
reacted are read from its row and its reactions' rows.
Whatever reads the document draws the message again from those facts
with `Item::draw`, the function render drew it with, so the header, the
recipients, reactions and replies lines below are drawn in that one
place and stored nowhere as markup.

A document's front matter names it (`name`, which is its row's name),
its source, its own ids and its count of messages. Where the chat sits,
its account, workspace, channel or folder, is the tree's to say
(`NormalizedChat::containers`), and is not repeated there.

## The message header

Every message starts with a line like:

```markdown
## <span class="msg-author">Picard</span> <time class="msg-ts" datetime="2364-04-11T00:00:00Z" title="2364-04-11 00:00:00 UTC">Sat Apr 11th, 2364 at 00:00</time>
```

**Keep the `##`.** It is not there to be a heading on screen — the UI
styles it down to a one-line "name, then a small grey time". It is
there because the UI's styles find a message's header by it
(`.msg h2` in `documentBody.css`, the sticky header of a long message
among them), and because it is where a message starts for anyone
reading the file. The search index does not read it: it draws each
message from its body and its row, under a line naming who and when
(`search_index/src/text.rs`).

The visible time is short; the full instant is in the `title`
attribute, one hover away. It is deliberately absolute rather than
Slack's "Today at 11:02": this file is written once and read for years,
so a word meaning "the day this was rendered" would be wrong by the
next morning. Every other stamp a render writes takes the same form
([`data_architecture_parse_and_render.md`](../../../../docs/dev/data_architecture_parse_and_render.md)
§"A stamp on a page").

**An author with a handle is a chip link**, where the provider has
one (`NormalizedChatItem::author_handle`, `datalib_handle`):

```markdown
## [Will Riker](mailto:riker@enterprise.org "Will Riker <riker@enterprise.org>") <time class="msg-ts" …>…</time>
```

The text stays what the source showed; the href is the handle as a URI
(`Handle::to_uri`: `mailto:`, `tel:`, Slack's `slack://user?team=…&id=…`,
and `datalib:handle/<kind>/<value>` for a kind with no scheme of its
own, a Signal account id);
the title is the hover any other markdown viewer shows. The app draws
the link as the person's chip. The href is load-bearing, like
`data-section-uuid`: it is how a contact linked after this file was
written still finds the author. An author with no handle is a plain
`<span class="msg-author">`. How a handle becomes a person is
`docs/dev/contacts.md`; how a chip is drawn, and why one may appear
anywhere in a body, is `docs/dev/chips.md`.

**An item's labels go in its header**, after the time: where it is
filed upstream (an email's labels and mailboxes), one
`<span class="msg-label">` each inside a `<span class="msg-labels">`.
The app draws each as a label chip (`docs/dev/chips.md` §"A label"). The
`↗` stays last on the line; the app gathers it, with the controls it
adds, into the header's actions, shown while the pointer is over the
message (`addHeaderControl` in `ui/src/cards/chatSections.js`).

An item with `recipients` (an email's To, Cc and Bcc) gets one more line
straight under the header, a paragraph rather than an HTML block
because markdown is not parsed inside a block:
`<span class="msg-recipients">To [Will Riker](mailto:… "…"), <span
class="msg-recipient">Deanna Troi</span>; Cc …</span>`. A recipient
the conversation already names (`Recipient::drawn` false: the number a
text went to) is left off the line, so every message does not repeat
it, and is searched and counted all the same. The line is always
written whole; a list longer than two lines on screen folds to two,
beside a "Show all N" button (`foldRecipients` in
`ui/src/cards/chatSections.js`). The `crew_wide_email` sample is one,
and `ui/tests/e2e/chat-header-layout.spec.ts` checks it there: the
fold, a linked chip readable on the line, and a long message's pinned
header hiding the line as it scrolls beneath.

A chat carries no record of a person. Each row names who wrote it, and
its `people` who it went to, who it mentions and who reacted, each with
the name shown beside them; a document's own row adds who the
conversation is with and the handles of the account that holds it
(`NormalizedChat::account_handles`; `src/people.rs` has the stand-in
"Me" and address). The index weighs those names
(`docs/dev/contacts.md` §"How much someone wrote"). A source that lists
its people writes them as cards under `People` instead, one per person
(`datalib_etl_contact_common::emit_directory`).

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

The `<details>` goes *outside* the per-message `<div>`s, so every
anchor, copy button and selected-row highlight inside it still works. The
frontend opens every enclosing `<details>` before it scrolls to a
selected section (`applySelection` in `ChatBody.ce.vue`) — without
that, clicking a tool-call row in the grid would scroll to something
invisible.

An aside keeps its own node, but its document's row leaves it out:
that row's Contents is what was said, not the plumbing, and its
`participant` terms are who said it, so a tool named as an aside's
author is nobody `with:` finds.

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

Decide `is_aside` from what the item *is* upstream, not from its
`kind_label`. ChatGPT files `system` messages under the same "Tool
Call" label as real tool traffic, and a system prompt is content
someone may want to read.

## Unread messages

A provider that knows the account has not read a message upstream sets
`unread` on its item. The wrapper then carries an `unread` class, and
the first unread item in the document also carries `first-unread`, which
the UI draws a "New" rule above (`ChatBody.ce.vue`). Nothing reaches the
text: the rule is CSS, so the file and the search's chunks are the same
either way. `false` means read *or* unknown; a provider that cannot tell
leaves it there.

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

A read mark is state that moves while the message does not, so a
provider that renders it must re-render when it moves, and only the
documents it moved across. Email's marks are rows of `read_marks`, and
its diff scan adds the thread of each email whose mark
`read_marks::moved` names. Slack keeps its marks in `read_marks` too,
and its diff scan asks `read_marks::moved` for the threads a moved mark
crossed (`slack_render`'s `parse.rs`). SMS and Signal keep theirs in
their store's `read_marks` table as well, and their diff scans add the
conversation of each mark `read_marks::moved` names.

## Replies not mirrored yet

Where upstream keeps a count of a thread's replies apart from the
replies themselves, a provider sets `replies` on the thread's first
item: what upstream counts and how many the mirror holds. The item
then ends with one line, `<span class="msg-replies">12 replies · 9 not
mirrored yet</span>`, the second half only while some are missing, so a
reader can tell a thread nobody answered from one whose answers are
still to be fetched. It is text, so an agent reading the file sees it
too; it is not in the item's grid text, which is what was said.
Slack is the one provider that sets it
(`slack_render/TRANSLATE.md`).

## A chat's name

A chat's name, on its document's row, its node and its page's heading
when it has no title, is the provider's `NormalizedChat::display` kept to
its first line and cut on a word near 90 characters, with an ellipsis
(`title::first_line_name`, the rule a Slack thread is named by). Upstream
sometimes names a chat with a whole message (ChatGPT does, for a chat
nobody titled), and a name of a thousand characters is no name.

When the cut drops words, the front matter keeps the whole first line as
`title` beside the cut `name`, and the search index takes `title` as the
document's title. An email's subject is in none of its messages, so
without it the words past the cut could not be searched for.

## A chat's layout

`RenderProfile::layout` says how a provider's documents are read. A
messaging app's chats (Signal, WhatsApp, Messages, SMS, Beeper, Slack, Discord,
Messenger, Google Chat and Voice, LinkedIn's messages) are `Chat`; an
email thread or a post with its comments is `Conversation`, and an
assistant's transcript `Transcript`, both drawn with each message as a
card.

In a `Chat`, every message's box also carries `msg--chat`, which the UI
draws as a row rather than a card, and its reactions are one pill per
emoji with a count, the reactors inside the pill, each anchored by its
reaction's uuid (`Item::draw`). A message from the same person as the
message just before it, at most five minutes later, continues that
run: its box carries `msg--cont` and it has no `##` header, only its
time and `↗`, which the UI shows on hover. The same person means the
same handle; with no handle, the same name, and never two stand-ins
(`AuthorKind::Unknown`), which may be two people, and never two
headings (`NoAuthor`). A system event, a
fold or the first unread message starts a new run. None of this is
kept: the render store's reader works it out each time the chat is read
(`etl/render/src/layout.rs`), as it does the chat's heading, its folds
and the first-unread mark, so a new message changes no other message's
piece. A divider for each
day is the UI's (`decorateChatDays` in `ui/src/cards/dates.ts`), since
where a day ends depends on the reader's clock.

## Long messages are the frontend's problem, not this crate's

A hundred-line message is one the reader has to scroll past, and none of
the handling for that touches the markdown: `src/samples.rs` has a
sample that is one, and `datalib/ui/src/cards/chatSections.js` clamps it
to a screenful with a "Show more" pill, pins its `##` header to the top
of the pane while you are inside it, and puts ▲ / ▼ in that pinned
header for "start of this message" and "start of the next one".

Three constraints, each easy to undo by accident:

- **A clamped card cannot have a sticky header.** The clamp is
  `overflow: hidden`, and an `overflow: hidden` ancestor disables
  `position: sticky` inside it. That is why the header only pins once
  the message is expanded — which is fine, because a clamped card is
  short.
- **Selecting into a clamped or collapsed section has to open it
  first.** `applySelection` removes the clamp and opens every enclosing
  `<details>` before it scrolls, or clicking a search result highlights
  something nobody can see. `ui/tests/e2e/row-click-scroll.spec.ts`
  asserts the selected message is actually on screen.
- **A height measured before the pane has a width is nonsense.** In a
  column that has not been laid out — a hidden tab, the frame before
  first paint — every line wraps into a zero-width box, so a one-line
  message measures taller than the clamp and every message gets a "Show
  more" that does nothing. `decorateLongMessages` bails when
  `root.clientWidth` is 0 and waits on a `ResizeObserver` instead.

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
  the mirror does not have: the target was never downloaded. Only beeper produces these, and the TNG fixture
  has none; the one test that renders one is
  `every_timestamp_carries_the_full_instant` in `src/render.rs`.

A chat is one document whose id is the chat's own. A document that is
part of a chat rather than all of it, as a sub-agent's transcript is of
a session, is a document of its own inside the chat;
`render.rs`'s `tree_of` places it, and every row, in the chat's tree.

## `LAYOUT_VERSION`

**Bump `LAYOUT_VERSION` whenever you change what `render_markdown`
writes.** Every chat provider declares it through
`RenderProcessor::render_params` (`layout_params()`, or
`layout_params_with(…)` beside its own knobs), so one edit changes every
provider's render params and the driver re-renders all of them. Bumping
fifteen render versions by hand is the alternative, and the one you
forget is the one that keeps serving the old layout forever.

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

The page is not an imitation of the app: the CSS is read out of the
`.vue` files, the markdown goes through markdown-it with the same
options `ChatBody` uses, and `chatSections.js` — the module the
component itself imports — is inlined verbatim, so the clamp, the jump
controls and the copy buttons you are clicking are the app's own code.
That is also why that file is plain JavaScript: the preview can inline
it without a bundler.

`//datalib/ui:render_preview_test` regenerates the page and diffs it, so
the checked-in copy cannot drift from the sources it was built from.

## Plain text is escaped; the UI sanitizes the rest

The app renders the markdown with HTML enabled, because the section
wrappers are HTML, so anything upstream wrote has to be escaped where it
becomes markup (`docs/dev/data_architecture_parse_and_render.md`
§"Upstream text is escaped where it becomes markup"). This crate
escapes every field it writes — the author, a label, a reactor, a file
name, a system note — and an item's `text` is a list of blocks
(`datalib_etl_render::blocks`): `blocks::typed` for what a person typed
(a text message, a LinkedIn message), which is escaped where it is
drawn; blocks the provider built from a record's fields (a Facebook
post, Slack's mrkdwn); or `blocks::markdown` for markdown someone else
wrote, which goes in as written,
HTML included (an assistant's reply and the prompt before it, an
email's `text/html` part after htmd). The chat's title and names, and
each item's author, recipients, reactors, attachment filenames and
labels, lose their bidi controls first (`without_bidi_controls`). Each
item is a section of its own, so
the page renders it alone. The grid's Contents and search
read the words of the same blocks. Front-matter values go through
`yaml_scalar`. `datalib/ui/tests/hostile_text.test.ts` renders a
document whose every plain field holds HTML and markdown through the
app's own markdown-it and sanitizer, and checks each reads as typed.

A `blocks::markdown` body is pasted into a page of many messages, so a block it
leaves open would run on through every message after it: an assistant's
reply cut off inside a code block, a prompt that opens ```` ``` ```` or
`<pre>` and never closes it. `close_open_blocks` closes any fence, or
any HTML block that only a closing tag or marker ends, at the end of
the body.

What markdown does reach the page, `ui/src/cards/sanitize.ts` runs
through DOMPurify with an allowlist: only the tags in its `TAGS`, the
attributes in its `ATTRS` and, inside a `style`, the CSS properties in
its `STYLE` survive. Those are what the renderers and markdown-it write,
and a few text-level tags of markdown someone else wrote. Everything
else is dropped: scripts, event handlers, forms and their controls,
SVG, a `style` that would move a block (`position`, `margin`,
`transform`), and links in schemes the app does not open. **A renderer
that starts emitting a new tag, attribute or style property has to add
it there**, or the page will silently strip it;
`ui/tests/sanitize.test.ts` is where the vocabulary is pinned.

A reference the browser would load from the app's own origin is a
request with the person's cookie, so only a document's attachments may
load: the sanitizer resolves each one as the browser would and keeps it
only when it is exactly an attachment's blob-store address,
`/data/<group>/<function>/blob/<hash>`, or a part of an email stored
there, `…/blob/<hash>/part/<hash>`. Anything else on this origin,
relative references included, is dropped.

Nor can one message reach the next: the UI renders and sanitizes each
message as a fragment of its own, from the sections this crate hands
over (`docs/dev/data_architecture_parse_and_render.md` §"One section
cannot reach the next"). Keep the pieces honest: a message is one
`Section::in_box`, and a fold around a run of them opens with
`Section::fold_open` and closes with `Section::fold_close`, so the UI
draws the `<details>` itself.

The sanitizer is not the boundary, though. The page draws the body in a
frame whose policy is `script-src 'none'` (`ui/src/cards/docFrame.ts`),
so markup that gets past the sanitizer still cannot run.
`ui/tests/e2e/document-sandbox.spec.ts` checks this by writing script
straight into a document's frame. The UI's own code still reaches into
the frame, so the `data-section-uuid` wrappers still work.

An attachment with a `key` (`NormalizedAttachment::key`, the CAS edge
its download records it in) is linked at its key address,
`datalib_blob_store::ref_address(<step>, <edge table>, <ref>)`, whether
or not its bytes are held, so the document does not change when they
land. `<step>` is the step whose raw store the render read, which every
caller passes to `ChatRenderer::new` (`blob_cas::step_of_tree`). The
page asks `POST /api/data/held` which keys a body names hold bytes and
draws the rest as `<span class="file-missing" data-key="…">name — not
downloaded</span>`; its right-click menu offers **Fetch this file**
(`ui/src/cards/fetchFile.ts`). That writes a `record` allow row naming
the key's group and ref, which the source's next ingest run reads
(`datalib_core::asked_for`), and opens a sync from the key's step.

An attachment with no key (Beeper's, WhatsApp's, Takeout's Chat and
Gemini files) is linked at its bytes' hash address when the bundle
holds them, and otherwise drawn as `<span class="file-missing">name —
size, not downloaded</span>` by `datalib_etl_render::html::missing_file`,
which Notion's render also uses for an upload it does not hold.

No `<iframe>` survives the sanitizer, and the frame's policy frames
nothing. Every attachment at its `/data/…` address, whatever type it
names, is served under a policy that runs no script at all
(`set_data_headers` in `http/src/embed.rs`). A chart in a document is
a `<div data-time-series="…">`, which the UI's own code draws into the
frame (`docs/dev/time_series.md` §"Charts in documents").
