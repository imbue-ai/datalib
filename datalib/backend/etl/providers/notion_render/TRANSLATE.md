# Notion: what becomes what

The raw store is [`../notion/INGEST.md`](../notion/INGEST.md)'s. A page is
one document and a comment thread another; a database is a node with no
document of its own.

## A page

It opens with the path above it (`Bridge › Crew manifest` for a row of
the crew database), read from `tree`. Each page or database on the path
links its node, `datalib:node/<uuid>`; a titled block is named and links
nothing; an untitled block, such as a column, is left out. A database
row's path names its database, not the data source.

The body is Notion's *enhanced* markdown, which `render/enhanced.rs`
reads into doc-common's blocks: a callout is a quote led by its icon, a
toggle a `<details>`, a table a table, a mention a person, a page link or
a time. A layout tag such as `<columns>` shows its children, and HTML
Notion wrote inside a line passes through. Each heading is a node of the
page (doc-common's `outline`), and its part of the page is that node's
body. The title, the path and the text above the first heading are the
body of the page's `Opening`, a node under the page's own.

- **An empty body is not an empty page.** Most real pages have none: a
  database row's content is its properties, and the properties table is
  then the document.
- **A page in the trash** has a note under its title, read from the
  payload's `in_trash`, so a page later deleted for good keeps it.
- **An attachment** links to its key,
  `/data/<group>/<function>/ref/notion_attachments/<slot>`, held or not,
  so bytes that land later change no document.

## Where a page sits

A page, a database row or a comment thread names its parent. A page roots
mode places and does not mirror (an `unmirrored_page`) is a document too,
whose text says its content is not here (`render/render.rs`,
`unmirrored_pages`). Each database and unmirrored page a mirrored page is
under, at any depth, is emitted once (`render/tree.rs`, `containers`),
under one render unit that reads `tree` whole; one with no mirrored page
under it is left out. `tree` keeps no position among siblings.

## Comment threads and people

A thread opens with the text its block holds (`comment_anchors`) as a
quote, or says the text was deleted (`original_content_deleted`); that
head is the body of the thread's `Opening`, and a thread with neither
has no opening. An
author Notion will not name is shown as an id prefix. The token's owner
(`account`'s `bot.owner.user`) is the account's card under `People`, by
the address Notion gives for them, else by their user id; an
integration's token is the workspace's, so its source has no account
card.

## Incrementality

A page is one render unit and a comment thread another, each keyed by its
Notion id. A page reads its `pages` row, its `page_markdown` row, its
author's `users` row and every `tree` row on its path, found or not; a
thread its `comments`, its page (for the title) and its
`comment_anchors` block; the databases and unmirrored pages all of
`tree`. The scan adds what a new row names through the rows still there:
a new comment its thread, a new attachment its page, an edited page its
threads.

Before reading any payload, render reads the lookups every page needs
(users, anchors, `tree`) and the columns that say which thread each
comment is in, decides which render units it renders, and then reads
those a page of render units at a time (`NotionPass` in
`render/parse.rs`).

**A deletion has to be named**, since absence from a run means nothing:

- a page the diff named whose `pages` row is gone takes its document and
  every thread the store still remembers on it;
- a discussion the diff named with no `comments` rows left takes its own.

Both ask the store rather than inferring from what the parse returned: a
page missing from a parse may be one whose body has not arrived yet.
