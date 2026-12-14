# Slack render

Slack threads from the raw store the ingest writes
([`../slack/INGEST.md`](../slack/INGEST.md)) render through chat-common,
one document per thread, kept by its id in the render store like every document
([`datalib_nodes.md`](../../../../../docs/dev/datalib_nodes.md) §"`source_id`"). See
[`chat-common/README.md`](../../chat-common/README.md) for the page layout, the unread marker and `LAYOUT_VERSION`,
and [`data_architecture_parse_and_render.md` §5](../../../../../docs/dev/data_architecture_parse_and_render.md#5-incrementality-and-deletion) for the diff scan this file extends.

## One thread, one document

A thread's root and all of its replies are one document; reactions,
files and edits fold into its items. A message that starts no thread is
a thread of one. The grid rows are one `Slack Thread` row per document
and one `Slack Message` row per message. The document is titled
`#channel: <root snippet>`; a DM is named after the people in it
(`@Jean-Luc Picard`), less the account itself.

`document_uuid` is `render::ids::thread` over the root's
`(team_id, channel_id, ts)` under the configured source; a message's id
carries its `ts` in its leading bits (`docs/dev/entity_ids.md`). The raw
store keys messages and threads by `{team}#{channel}#{ts}`, the
upstream's own key, never an entity id. The document's `external_id`
is `{channel_id}#{thread_ts}` and its link is the thread's permalink.

## Where a thread sits

A thread is in its channel or DM. A channel is in its workspace; a DM
or group DM is in the workspace's `DMs` (kind `Slack DMs`, which Slack
has no record of), so the DMs do not bury the channels in the Library
tree. `DMs` is emitted only for a workspace with a DM that holds a
stored message. The login's workspace has the name `auth.test` gave
it; any other has its team id, which is all the store holds of it.
Each workspace, `DMs` and channel is emitted once,
owning itself
(`RenderCtx::emit_containers`, [`datalib_nodes.md`](../../../../../docs/dev/datalib_nodes.md)
§"`parent_uuid`, …"), under the render unit `workspaces and channels`,
which reads `workspaces`, `channels`, `users` (a DM is named after its
people) and `messages` whole. The login's workspace is always emitted;
a channel only when a stored message is in it, found by a seek per
channel on `messages_by_channel_ts`. The `channels` listing names every
channel of the workspace, archived and unjoined ones too (850 on one
real workspace), and the download walks only the ones its config asks
for. A thread's own row names its channel as its parent.

## People

Everyone Slack listed in `users` has a card, a `Contact` under the
login workspace's `People` (kind `People`, which Slack has no record of):
every name the profile shows, their Slack user, their email where the
scope served it, their title and their avatar's address. A person from
another organization, such as a Slack Connect partner, is listed with
their own team's id; their card keeps it in its handle and its id, and
sits in the same `People`, since the render writes no workspace for
their team. The account's own card is marked as the account, so `me`
finds its Slack user and email.
`People` and every card are one render unit, `people`, which reads
`users` and `workspaces` whole (`contact_common::emit_directory`): a
changed profile renders every card again, and a user Slack stops
listing loses theirs. A thread carries no record of anyone.

A permalink is built the way Slack's `chat.getPermalink` answers, on
the workspace's own host from `auth.test`'s `url` (the `workspaces`
row): `https://<workspace>.slack.com/archives/<channel>/p<ts without
its dot>`, and for a reply `?thread_ts=<root ts>&cid=<channel>`. A
link on bare `slack.com` opens in whichever workspace the browser is
signed into, so that form, with `?team=<T…>`, is only for a store with
no workspace URL. `render::slack_link` is the one place either is built.

## Who wrote a message

A message by a person is theirs: the user's label from the workspace's
users (`users` rows), and their handle, so the page draws them as a
person. A bot has no handle. It is named by what it posted under:
`username`, which an integration sets per message, then its app's
`bot_profile.name`, then the name `bots.info` gave its `bot_id` (`bots`
rows, which a thread declares it read, so a renamed bot renders its
threads again), then the bare id. A message that names no one reads
"Unknown".

## Replies not mirrored yet

A thread's root says how many replies it has, `2 replies`, and while
the store holds fewer than that, how many it does not: `2 replies · 2
not mirrored yet`. A first sync reads the newest of the whole
workspace first, and a stopped run leaves threads owed, so a root can
sit in the store for hours before its replies do
([`../slack/INGEST.md`](../slack/INGEST.md) §"What a run still owes").
Without the line it reads like a message nobody answered.

The count is the root payload's `reply_count`. What is held is the
replies stored under the thread, counted, a broadcast reply among
them: what the page shows. The thread's `held_version` would say only
whether the last read of it was whole, not how many replies are
missing, and lives in a sidecar every attempt rewrites. A
`reply_count` that is not a number is a problem on the root, and the
root shows no line.

The line needs nothing extra to stay true. A reply's row carries its
root's key, which is the thread's render unit key, so a reply that arrives
renders its thread again, and the root's own row changes when Slack's
count does. `slack_tests`'s `reply_count` module holds a thread whose
read failed, then reads it, and checks the incremental render.

## Blocks and attachments

Besides its `text` and `files`, a message can hold layout `blocks` and
legacy `attachments`; `src/render/cards.rs` draws both as markdown after
the text. Every piece of text in them goes through the same mrkdwn
conversion as a message's text, so a `<@U…>` in a bot's card is a person
too, and a `plain_text` object is escaped to read as typed.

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
  thread whose root's blocks replace its text is titled by the first
  text they show.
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
attachment with nothing to show) gets one `info` row on the document,
on the first message holding it, naming the kinds:
`2 messages here hold what is not shown: call block, table block`. Not a
warning: it is no fault of the sync, and it shows on the document's
banner.

## mrkdwn

chat-common's `src/mrkdwn.rs`, which Google Chat's formatted text
shares, converts Slack's mrkdwn to CommonMark; `src/render/mrkdwn.rs`
says what Slack's own `<…>` name and draws its emoji:

- `*bold*` → `**bold**` and `~strike~` → `~~strike~~`, with Slack's
  word-boundary rules; a `>` quote is ended with a blank line. `_italic_`
  is already CommonMark;
- inline code is found a paragraph at a time, as markdown finds it: a
  pair of backticks never spans a blank line. It is written on one
  line, as markdown shows it, so no line inside it can start a heading
  or an HTML block. Each piece of code is held aside as finished
  markdown until the end, so no later step reads into it, and every
  backtick outside code is escaped, so the only ones markdown reads are
  the code's own;
- a ```` ``` ```` block becomes a fence on lines of its own: Slack lets
  the code begin on the opening line, end on the closing one and sit
  mid-line, which markdown would read as a language name and an
  unclosed fence. A thread's title ends at a ```` ``` ````;
- `<@U…>` is a chip link to the user, `[@Name](slack://user?team=T&id=U
  "@Name (slack:T/U)")`, through `chip_link`, so Datalib draws who that
  is; inside code it is plain `@Name` (a channel `#name`, a link its
  URL), which code shows literally, and a thread's title, plain text,
  keeps `@Name` too;
- `<#C…|name>`, `<!subteam^…>`, `<!here>` / `<!channel>` /
  `<!everyone>`, resolved against the workspace's users and channels;
- a `!` typed straight before any of these, or before a labelled link,
  is escaped, so markdown does not read the link after it as an image;
- `<https://…|label>` → `[label](url)`;
- `:shortcode:` → unicode by Slack's own names (`:thinking_face:`,
  `:flag-ca:`), from the table in `third-party/emoji-data`, and so is a
  reaction's name; a skin tone, `:+1::skin-tone-2:`, joins its emoji.
  Code keeps its shortcodes as typed. A workspace's custom emoji
  (`custom_emoji`), an alias followed once, is its image,
  `<img class="emoji" src="<key address>" alt=":name:" title=":name:">`,
  where the source holds that image (`custom_emoji_images`), in a
  message's text, a card's text and on a reaction; a skin tone after one
  keeps its swatch. A name in neither table, or whose image is not held
  yet, stays `:name:`, and the thread renders again when it arrives. A
  thread's title and a person's name keep `:name:`, being plain text;
- the three entities Slack escapes (`&amp;`, `&lt;`, `&gt;`) stay
  entities in running text, so a `<b>` someone typed shows as typed;
  they are decoded inside code, which markdown shows literally, and in
  the `&gt;` that opens a Slack quote. A thread's title decodes them all:
  it is plain text, and `Title` escapes it;
- markdown's own syntax, which Slack shows as typed, is escaped outside
  code and outside the `<…>` constructs: `[`, `]`, `|`, a backtick, a
  backslash before punctuation, and a line's opening `#`, `- `, `1. `,
  `---` or four-space indent. A name from the users or channels table, or a
  mention's own label, is escaped as text on a markdown line.

## Unread messages

A top-level message is unread past its conversation's `last_read`; a
reply, past its followed thread's own `last_read`. The account's own
messages are never unread.

Both marks are rows of the raw store's `read_marks` table
(`datalib_etl::read_marks`): a conversation's under its conversation id,
a thread's under its thread key. A mark is content, so a moved one
moves the store's version and the render step runs again, but no
thread declares one as an input: that would re-render every thread of
a conversation whose mark moved. The scan in `src/render/parse.rs` asks
`read_marks::moved` instead, and re-renders the threads whose root lies
between a conversation's old and new mark, or whose own mark moved. A
thread that is unread on both sides of a move is left alone.

A change to this crate's output needs a
[`RENDER_VERSION`](src/render/render.rs) bump.

## Tests

The `slack_render` and `slack_translate` modules of
`slack/:slack_tests` snapshot `../slack/tests/fixtures/slack_api/`;
`:slack_tests.update` rewrites them.
