# Slack render

What the ingest stored ([`../slack/INGEST.md`](../slack/INGEST.md)), as
nodes. Each function in [`src/organize.rs`](src/organize.rs) makes one
kind of thing out of the rows that name it
([`organize/README.md`](../../organize/README.md)); what a page looks like
is [`chat-common/README.md`](../../chat-common/README.md)'s.

| function | builds | from |
|---|---|---|
| `person` | an `organize_people` row: the handle a user's card has | a `users` row |
| `message` | a message, its reactions and files | a `messages` row |
| `thread` | the document, and an `organize_chats` row: the channel it is in | the messages with one `thread_key` |
| `channel` | a channel or DM | the threads in one place |
| `workspace` | a workspace, or its `DMs` | the channels in one place, and each `workspaces` row |
| `people`, `card` | `People`, and everyone's card in it | the `users` rows |

## One thread, one document

A thread's root and all of its replies are one document; reactions,
files and edits fold into its items. A message that starts no thread is
a thread of one. A `Slack Thread` is named for the first line its root
shows, or, until the store holds that, the first message of it that is
held. Its id is its root's either way.

`document_uuid` is `ids::thread` over the root's
`(team_id, channel_id, ts)` under the configured source; a message's id
carries its `ts` in its leading bits (`docs/dev/entity_ids.md`). The raw
store keys messages and threads by `{team}#{channel}#{ts}`, the
upstream's own key, never an entity id. The document's `external_id`
is `{channel_id}#{thread_ts}` and its link is the thread's permalink.

## Where a thread sits

A thread is in its channel or DM. A channel is in its workspace; a DM
or group DM is in the workspace's `DMs` (kind `Slack DMs`, which Slack
has no record of), so the DMs do not bury the channels. A DM is named
after the people in it (`Jean-Luc Picard`), less the account itself. The
login's workspace has the name `auth.test` gave it; any other has its team
id, which is all the store holds of it.

A channel is a node only when a stored message is in it, and `DMs` only
when a DM is. The `channels` listing names every channel of the workspace,
archived and unjoined ones too, and the download walks only the ones its
config asks for. The login's workspace is always there.

## People

Everyone Slack listed in `users` has a card, a `Contact` under the
login workspace's `People` (kind `People`, which Slack has no record of):
every name the profile shows, their Slack user, their email where the
scope served it, their title and their avatar's address. A person from
another organization, such as a Slack Connect partner, is listed with
their own team's id; their card keeps it in its handle and its id, and
sits in the same `People`, since the render writes no workspace for
their team. The account's own card is marked as the account.
A changed profile builds that person's card again, and the threads and
direct messages whose name says theirs; a message holds the handle and no
name, so none of theirs is, except one that names them inside code. A user Slack stops listing loses their card.

## Links

A permalink is built the way Slack's `chat.getPermalink` answers, on
the workspace's own host from `auth.test`'s `url` (the `workspaces`
row): `https://<workspace>.slack.com/archives/<channel>/p<ts without
its dot>`, and for a reply `?thread_ts=<root ts>&cid=<channel>`. A
link on bare `slack.com` opens in whichever workspace the browser is
signed into, so that form, with `?team=<T…>`, is only for a store with
no workspace URL. `render::slack_link` is the one place either is built.

## Who wrote a message

A message by someone in `users` is theirs by the handle their card has,
and the page takes the name from the card. A bot has no handle. It is
named by what it posted under: `username`, which an integration sets per
message, then its app's `bot_profile.name`, then the name `bots.info` gave
its `bot_id` (a `bots` row), then the bare id; so is a person the store has
no row for. A message that names no one reads "Unknown".

A reaction is one node for each person Slack names of an emoji. Those it
only counts are one more: "3 people", or "3 others" beside someone named.

## Replies not mirrored yet

A thread's root says how many replies it has, `2 replies`, and while
the store holds fewer than that, how many it does not: `2 replies · 2
not mirrored yet`. A first sync reads the newest of the whole
workspace first, and a stopped run leaves threads owed, so a root can
sit in the store for hours before its replies do
([`../slack/INGEST.md`](../slack/INGEST.md) §"What a run still owes").

The count is the root payload's `reply_count`. What is held is counted when
the page is drawn, so a reply that arrives builds itself and its thread's
node, and not the root. A `reply_count` that is not a number is a problem
on the root, and the root shows no line.

## Blocks and attachments

Besides its `text` and `files`, a message can hold layout `blocks` and
legacy `attachments`; `src/cards.rs` reads both into blocks after
the text. Every piece of text in them goes through the same mrkdwn
conversion as a message's text, so a `<@U…>` in a bot's card is a person
too, and a `plain_text` object reads as typed.

- **Blocks.** A `rich_text` block repeats `text`, and a divider or a row
  of buttons says nothing, so those draw nothing. A `section` draws its
  text and then its `fields` as a list; a `header` is a bold line; a
  `context` joins its text elements with ` · `; an `image` or `video`
  block is a link to it, never an image the page loads.
- **Blocks replace `text`** when Slack would show them instead of it: a
  bot's `text` is the notification's one-line summary of its blocks
  ("This content can't be displayed." on some). They do so only when the
  message has no `rich_text` block and every block is drawn; otherwise
  `text` stays, as the one account of the block that is not drawn. A
  thread is named for the first line its root shows, so for these
  blocks, or for an attachment where there is nothing else.
- **Attachments** are each a blockquote, as Slack sets them off with a
  bar, any `pretext` above it. A forwarded or unfurled message
  (`is_share`, `is_msg_unfurl`) leads with its author, a person when
  Slack names their user id, and a link to the original, then its text
  and the names of its files. Anything else leads with what it has of
  its service, author and linked title, then its text, its `fields` as
  `title: value` and its own blocks. A link preview's description is
  left out past 300 characters, and its image is not fetched. The
  `fallback` stands in only for an attachment that draws nothing else.
- A link is made only of an `http`, `https` or `mailto` address.

What is still not drawn (a `call`, `table`, `input` or `file` block, an
attachment with nothing to show) is said under its message: *Not shown
here: call block, table block.* It is no problem of the sync, so it is
not one in `kind:Problem`.

## mrkdwn

chat-common's `src/mrkdwn.rs`, which reads Google Chat's formatted text
too, reads Slack's mrkdwn into blocks; `src/mrkdwn.rs`
says what Slack's own `<…>` name and draws its emoji:

- `*bold*`, `_italic_` and `~strike~` are read by Slack's word-boundary
  rules, and a line break someone typed is one on the page;
- inline code is a pair of backticks with no blank line between them,
  and keeps its shortcodes as typed;
- a ```` ``` ```` block is code from the first fence to the next: Slack
  lets the code begin on the opening line, end on the closing one and sit
  mid-line;
- `<@U…>` is `@` and a chip of the user's handle, so the page draws who
  that is; inside code it is plain `@Name` (a channel `#name`, a link its
  URL);
- `<#C…|name>`, `<!subteam^…>`, `<!here>` / `<!channel>` /
  `<!everyone>` are resolved against the workspace's users and channels;
- `<https://…|label>` is a link, and `<!date^…|label>` its label;
- `:shortcode:` → unicode by Slack's own names (`:thinking_face:`,
  `:flag-ca:`), from the table in `third-party/emoji-data`, and so is a
  reaction's name; a skin tone, `:+1::skin-tone-2:`, joins its emoji.
  A workspace's custom emoji
  (`custom_emoji`), an alias followed once, is its image,
  `<img class="emoji" src="<key address>" alt=":name:" title=":name:">`,
  where the source holds that image (`custom_emoji_images`), in a
  message's text, a card's text and on a reaction; a skin tone after one
  keeps its swatch. A name in neither table, or whose image is not held
  yet, stays `:name:` until it arrives. As words, a custom emoji is its `:name:`;
- everything else, markdown's own syntax and the three entities Slack
  escapes (`&amp;`, `&lt;`, `&gt;`) included, is text, and shows as typed.

A thread is named for the first line its first message shows, as plain
words: a ```` ``` ```` fence is no part of it, and neither are the marks
of bold or italic.

## Unread messages

A top-level message is unread past its conversation's `last_read`; a
reply, past its followed thread's own `last_read`. The account's own
messages are never unread.

Both marks are rows of the raw store's `read_marks` table
(`datalib_etl::read_marks`): a conversation's under its conversation id,
a thread's under its thread key. A message says only whose mark covers it,
its channel's or its thread's (`sections.read_with`), and the mark is on
that node (`node_renders.read_through`); the page compares the two. So a
mark that moves builds one node again, the channel's or the thread's, and
no message.

A change to this crate's output needs a
[`RENDER_VERSION`](src/render.rs) bump.

## Tests

[`tests/render_store.rs`](tests/render_store.rs) puts made-up rows into a
raw store in different orders and checks after each change that the nodes
are the ones a run from nothing makes. The `slack_render` module of
`slack/:slack_tests` snapshots `../slack/tests/fixtures/slack_api/`;
`:slack_tests.update` rewrites it.
