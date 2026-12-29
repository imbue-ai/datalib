# Notion: what becomes what

The raw store is [`../notion/INGEST.md`](../notion/INGEST.md)'s. A page is
one document and a comment thread another; a database is a place with no
document of its own.

## Incrementality

[`organize.rs`](src/organize.rs) is these functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `person` | row of `users`, and of `account` | whether they have a card and what it is found by: a row of `organize_people` |
| `page` | row of `pages` | the page, a node for each heading in it, and an `organize_above` row for each database and unmirrored page it is under |
| `container` | database or unmirrored page in `organize_above` | its node |
| `comment` | row of `comments` | the comment |
| `thread` | discussion in `comments` | the thread's own node |
| `people` | source | the People place, when anyone has a card |
| `card` | handle in `organize_people` | the card |

A page looks up its body, the rows of `tree` above it one at a time, and
the pages and people its body mentions. So a rename builds again what
names the thing renamed: a page, whatever is under it or mentions it; a
person, their card and the pages that mention them. What someone *wrote*
holds only their handle, and is not built again.

An edited page builds no thread, as a thread asks `tree` where its page
is, and `tree` says nothing of edits.

## A page

It opens with the path above it (`Bridge › Crew manifest` for a row of
the crew database). Each page or database on the path links its node; a
titled block is named and links nothing; an untitled block, such as a
column, is left out. A database row's path names its database, not the
data source.

The body is Notion's *enhanced* markdown, which `render/enhanced.rs`
reads into doc-common's blocks: a callout is a quote led by its icon, a
toggle a `<details>`, a table a table, a mention a person, a page link or
a time. A layout tag such as `<columns>` shows its children, and HTML
Notion wrote inside a line passes through. Each heading is a node of the
page (doc-common's `outline`), and its part of the page is that node's
body. The title, the path and the text above the first heading are the
page's own body, its first piece.

- **An empty body is not an empty page.** Most real pages have none: a
  database row's content is its properties, and the properties table is
  then the document.
- **A page in the trash** has a note under its title, read from the
  payload's `in_trash`, so a page later deleted for good keeps it.
- **An attachment** links to its key,
  `/data/<group>/<function>/ref/notion_attachments/<slot>`, held or not,
  so bytes that land later change no document.

## Where a page sits

A page, a database row or a comment thread is under its parent; `tree`
keeps no position among siblings. A page roots mode places and does not
mirror (an `unmirrored_page`) is a document too, whose text says its
content is not here. A database or an unmirrored page is a node only
while some mirrored page is under it, at any depth.

## Comment threads

A thread opens with the text its block holds (`comment_anchors`) as a
quote, and says so when the text was deleted (`original_content_deleted`);
that head is the thread's own body, and a thread with neither starts at
its first comment. Its comments follow by when they were written. A
comment on a page the store does not hold is no node.

## People

Everyone in `users` that Notion says something of has a card under
`People`, found by the address Notion gives for them, else by their user
id. The token's owner (`account`'s `bot.owner.user`) has one too, marked
as the account's; an integration's token is the workspace's and marks no
one. A page's author is whoever edited it last. Someone with no card is
shown by the name a comment gives them (`display_name`), else by their
user id.
