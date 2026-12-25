# Google Drive render

The raw store keeps each file in Google's own JSON at every version a
sync saw ([`../google_drive/INGEST.md`](../google_drive/INGEST.md)).
This crate turns each **Google Doc**, **Google Sheet** and **Google
Slides** deck into one markdown document, from its newest capture.

Each file's native JSON is read into the blocks of the shared document
model ([`../../doc-common/README.md`](../../doc-common/README.md)),
which writes the markdown.

## What a Doc becomes

`src/doc.rs` reads the Docs API's `documents.get` answer, every tab,
suggestions inline:

- **Headings.** The `TITLE` and `HEADING_1` styles are `#`, and
  `HEADING_2` to `HEADING_6` are `##` to `######`. A `SUBTITLE` is an
  italic line. A Doc with more than one tab gets a `#` heading per tab,
  named for it; child tabs follow their parent. Each heading of a Doc
  is a `Heading` node under the heading above it with a lower level
  (doc-common's `outline`), its part of the Doc up to the next heading
  boxed under that node, and a comment thread made in that part sits
  under it. Its uuid is minted from the file's id, its tab's `tabId` and
  the paragraph's `headingId` (`ids::heading`), which Docs keeps through
  edits to the heading's text, so a renamed heading keeps its node and a
  link to it; a tab's own heading is keyed by the `tabId` alone. A
  heading with no `headingId` is drawn but is no node, and one problem on
  the Doc says how many there are. A Sheet's headings are not nodes.
- **Text.** Bold, italic, strikethrough, superscript, subscript and
  links stay. A run set in a monospace font (Courier New, Roboto Mono,
  Consolas and the like) is inline code, and a run of paragraphs set
  wholly in one is a fenced code block. Docs marks its own code block
  building block with the character U+E907, which is dropped. Fonts,
  sizes, colours and underline are left out: markdown has no place for
  them.
- **Lists.** Each bullet paragraph is a list item, nested under the item
  before it by its nesting level, four spaces a level. Its list's glyph
  says numbered (decimal, letters, roman) or not. Two lists one after
  the other (another list id, or a change from numbered to not) are two
  lists, a blank line apart.
- **Tables** are markdown tables, the first row as the header. A cell
  with several paragraphs joins them with `<br>`, a bullet in a cell is
  `•`, and a table inside a cell is its text on one line.
- **Images** are `![title](/data/<group>/<function>/blob/<hash>)`,
  linked where the download stored the image's bytes. The alt text is the
  image's title, else its description. An image whose bytes the store
  does not hold reads `(image not downloaded)`, and each is a
  `blob_missing` problem of its own on the document, told apart by the
  image's id within its tab.
- **Chips.** A person chip is a chip link to their address
  (`mailto:`). A rich link (a Doc,
  a Sheet, a video) is a link to it, named by its title. A date chip and
  a dropdown are the text they show.
- **Footnotes** are `<sup>n</sup>` where they are cited, and their text
  after the tab, each after its number.
- **Suggestions.** Text someone suggested adding is `<ins>`, text
  suggested for removal `<del>`, so the document reads as it does in
  Docs' suggesting mode.
- **Left out on purpose:** headers and footers, page and column breaks,
  page numbers and section breaks (page layout, in a document with no
  pages), and a table of contents (the headings again). An equation is
  `(equation)`: the API says where one is and nothing of what it says.

## What a Sheet becomes

`src/sheet.rs` reads the Sheets API's `spreadsheets.get` answer with
`includeGridData=true`:

- **Each tab is a table**, its first row the header. A Sheet with more
  than one tab gets a `#` heading per tab, named for it, as a Doc does.
- **A cell is what it shows** (`formattedValue`): a formula's result,
  not the formula; a number in its number format. A cell that links
  somewhere (`hyperlink`) is a link.
- **Empty rows and columns at the end are dropped**: a cell that only
  has formatting shows nothing. Rows and columns before the last one
  holding something stay, empty, so a cell stays under its header.
- **Left out on purpose:** formatting, formulas, notes on a cell,
  charts, images and data validation. A tab with no cell showing
  anything (a chart's own tab) is its heading alone.

## What a deck becomes

`src/slide.rs` reads the Slides API's `presentations.get` answer:

- **Each slide is a `#` heading**: the text of its title placeholder
  (`TITLE` or `CENTERED_TITLE`), else `Slide <n>`.
- **Each slide is a `Slide` node** directly in the deck, named as its
  heading is, with its part of the deck boxed under it and any comment
  thread made on its text inside it. Its uuid is minted from the file's
  id and the slide's `objectId` (`ids::slide`), so a slide keeps its node,
  and the links to it, when slides are added, moved or edited around it.
  A slide with no `objectId` is drawn but is no node, and one problem on
  the deck says how many there are.
- **What is on a slide follows, top to bottom, then left to right**, by
  where each element sits (its `transform`). The API lists a slide's
  elements back to front, which is not the order a person reads them
  in. A group's elements are read the same way, inside it.
- **Text** in a text box or a placeholder is read as a Doc's is: bold,
  italic, strikethrough, superscript, subscript, links and monospace
  fonts stay. Bulleted paragraphs are a list, nested by their level; a
  glyph that starts with a letter or a digit (`1.`, `a)`) makes it
  numbered.
- **Tables** are markdown tables, the first row as the header.
- **Images**, and charts drawn from a Sheet, are images as a Doc's
  are, named by the element's title or description, else `image` or
  `chart`. One that was not downloaded is a problem of its own on its
  slide, told apart by the element's `objectId`. A video is a link to it.
- **Speaker notes** follow the slide, in a collapsed `<details>`
  headed "Speaker notes".
- **Left out on purpose:** lines and the slide-number placeholder
  (decoration), shapes with no text, the presenter's camera frame,
  layouts, masters, themes, animations and where each element sits.
  Word art is its text.

## What it does not know

Anything the Doc or deck converter does not recognise (a structural
element, a paragraph element, an embedded object that is not an image,
a kind of slide element) is kept, not dropped. It shows where it was as a collapsed
`<details class="unsupported-json">` holding the JSON Google sent, and
the document gets one `unsupported_json` warning per kind of thing, at
the first place it was seen.

## Comment threads

`src/comments.rs`. Each thread is a collapsed
`<details class="comment-thread">`. Its summary says how many messages
it holds, whether it was resolved, and the start of the text it was made
on. Inside are the comment and every reply, each a `<div class="msg">`
section with the header every chat uses: author, then time. The text
the thread was made on is a quote in the first comment's box, above its
header, since the thread's node is that comment's. A reply that
resolved or reopened the thread says so, and a deleted one says it was
deleted.

**Where a thread goes.** Drive's `anchor` is an id only the Docs editor
can resolve, but a comment carries the text that was selected
(`quotedFileContent`, HTML-escaped). A thread follows the first block
holding that text's first line. When the text has been edited since, it
follows the block sharing the longest opening of it, at least 24
characters. A thread on a list item waits for the end of the list, so
the list stays one list. A thread with no quote, or whose text is gone,
goes under "Comments not tied to the text" at the end. On one real
account about four in five threads were placed. The text that goes on
after a thread, up to the next heading or thread, is a `Part` named for
its first line (`Text` when it has none), under the heading that holds
it, else in the file.

**Who wrote it.** Drive names a comment's author by display name only:
no address. The author's handle is `google:name/<the name>`. The
account's own comments use its
address, where the file names the account among its owners, last editor
or sharer.

**The account.** The account is one card under the source's `People`,
with its address and display name, marked as the account. Any file may
name the account, so the card reads every listing entry, and a file's
own node does not name it.

**A file whose text is lost.** When the store no longer holds a
capture's native JSON, or it will not unpack, the file still
renders its title and comment threads, says its text is not in the
mirror, and carries a `blob_missing` or `undeserializable` problem. A
file with no capture renders nothing, and any document it had goes.

A Sheet's and a deck's comments go where a Doc's do: Drive gives the
text of the cell or the text box a comment was made on as its quote,
so a thread follows the table or the block holding that text.

## Nodes

| node | kind | `created_at` | author |
|---|---|---|---|
| the Doc | `Google Doc` | the file's `createdTime` | its first owner, by address |
| the Sheet | `Google Sheet` | as above | as above |
| the deck | `Google Slides` | as above | as above |
| each comment and reply | `Google Doc Comment`, `Google Sheet Comment`, `Google Slides Comment` | its own `createdTime` | as above |

Every piece of a document is one node's body: the file's title line
and the text above its first heading are the file's own, a heading's
or a slide's part is its node's, and a comment is its own. For the
rest Datalib composes nodes keyed on the file id (`ids::part`): a
`Part` for each run of text after a comment thread, and a `Part`
"Comments not tied to the text", holding those threads, where there
are any.

Each node's `source_url` opens the file in Docs, Sheets or Slides; a comment's
opens that comment (`?disco=<comment id>`). The document's id is minted from the
file id alone, so a fetch problem keyed `files:<id>` lands on it.

**A render unit is a file.** It reads its `files` row, its newest `captures`
row, that capture's `capture_parts`, its `comments` and its
`file_parents`. Every key in those tables is the file id or starts with
it, which is how the forward scan maps a changed row to the file to
render again. It also declares a read of each `folders` and `drives`
row above it, including a lookup that found no row, so a rename, a move
or a folder that arrives later renders it again by the reverse lookup.

**What a run reads** (`src/store.rs`). Every run reads each file's id,
MIME type and `parents`, extracted in SQL, not the listing entry
itself; which files have a capture, from the `captures_by_file` index;
the users any listing entry marks `me`, for the account; and
`folders`, `drives` and `file_parents` whole. The files it renders it
reads a page of render units at a time (`store::load_page`): their
`files` rows, newest captures and parts and comments, each by its key,
so what a run holds follows the page size and not the size of the
Drive. A run narrowed to one file reads that one file's rows.

**Where a file sits** (`datalib_nodes.md` §"`parent_uuid`…"; `src/tree.rs`).
The file is in its folder, under the folders above that one, each a
place of kind `Folder`, named. The file is a place as well, and so is each
heading or slide in it, so the tree opens a Doc down to its last heading;
files sort by name, after the folders. A file's folders are its
`file_parents` row, from the newest listing, else its `files` row's
`parents`, as of its capture. The row's own `parents` come first, then
the folders of each shortcut that points at the file, each folder once
(`tree::places_of`). It sits in the first, and is filed (`node_filings`)
under each of the others. So a file shared with the account, in no
folder it can see, sits in the folder a person put a shortcut to it in.

"First" means nothing to Drive: a file has no primary folder, and the
raw store keeps `parents` sorted by folder id, so the choice is the same
from one sync to the next. It rarely matters, since Drive has put a new
file in only one folder since September 2020.
A folder's own chain follows its first parent up to the top:

- in My Drive, to the root folder, named `My Drive`;
- in a shared drive, to the drive, a place of kind `Shared Drive`, by
  its name;
- a folder shared with the account whose parent it cannot see is at the
  top itself; an id the store holds neither as a folder nor as a drive
  is a folder with no name, at the top.

Each folder and shared drive a rendered file is in, at any depth, is
emitted once on its own (`Places::containers`), under a `folders` render
unit that reads `folders`, `drives`, `file_parents`, `files` and
`captures` whole, so any change to which files sit where emits them again.
A folder no rendered file is
under is left out: the raw store keeps a folder Drive deleted, which
would stay in the tree for good. A file in no folder sits at
the top of the source. Each comment thread sits under the heading
whose part it was made in, else in the file, or in "Comments not tied
to the text";
the thread is its first comment's node, and its replies sit in it.
The thread's node is named for the first line of the text it was made
on; a thread with no quote is named for its first comment's first line,
or `(empty thread)` when that has no text.
