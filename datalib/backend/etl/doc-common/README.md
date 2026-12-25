# doc-common — one model every document renders into

A Google Doc, a Google Sheet and a Google Slides deck each convert their
own JSON into a list of [`Block`](src/lib.rs)s, and a Notion page its enhanced markdown; this
crate turns those blocks into the blocks a page keeps
(`drawn`, `datalib_etl_render::blocks`), which write the markdown and
the words for every source. A new source of documents (a Word or Excel
file) converts into the same blocks and looks the same.

What each source still does itself:

- reads its own format into blocks (`google_drive_render/src/doc.rs`,
  `src/sheet.rs`, `src/slide.rs`, `notion_render/src/render/enhanced.rs`),
  deciding what
  of it markdown can show;
- makes its `RenderedDocument`: its title, rows, comments and where it
  sits in the Library tree.

## The model

The blocks follow pandoc's document model (`pandoc-types`, BSD-3-Clause,
Copyright (C) 2006-2023 John MacFarlane), cut to what markdown and the
viewer show: a heading, a paragraph, a list, a code block, a quote, a
table, a rule, a toggle (`Details`, which pandoc would write as a
`Div`), and a page's own block (`Page`, used for the JSON of something
the source could not read). A list's item
and a table's cell are blocks, as in pandoc, so a list nests in an
item.

Text is not pandoc's tree of `Strong` and `Emph`. It is a run of text
with its marks (bold, italic, strikethrough, code, superscript,
subscript, a link, suggested for adding or for removal), because that is
how each source gives it: a Doc's `textRun` and its `textStyle`, Notion's
`rich_text` and its `annotations`, a Word file's `w:r` and its `w:rPr`.
Notion gives its text as its own markdown instead, which its converter
reads into runs with `pulldown-cmark`. Besides text, a run is a person
(a chip), an image, a footnote's number, a day or an instant (`Time`,
the one `<time>` every page writes), a task item's box (`Check`), or
a page's own run (`Page`, a video's player).

## A page of records

`record_page` makes the `RenderedDocument` of a page that lists records:
the page is a node, and each record on it a node under it, drawn as its
name over what it says, in a box of its own (`Page`, `Node`,
`rendered`). The source says what each record is called, when it was made
and what blocks it says. Facebook's pages of export files are drawn this
way (`facebook_render/src/pages.rs`).

## Headings as nodes

`outline` reads a document's headings, and `HeadingNodes` makes each
one (a deck's slides too, as `Slide`s) a node under the heading it sits
in: the nearest heading above it with a lower level, else the document. Each
heading's part is its blocks up to the next heading of any level, and
the source boxes that part under the heading's uuid, so a link to the
heading opens the document at it. A source
says only how a heading's uuid is minted: a Google Doc by the id Docs
gives the heading (`Block::Heading`'s `id`), which a rename keeps; a
Notion page by `Heading::natural_key`, the document's id and the
heading's text, with a count when two headings say the same thing; a
Markdown note by its text the same way, or by the `{#id}` or `^id` its
author gave it (`markdown_render/TRANSLATE.md` §"Ids"). A Google Doc and a Notion page read their headings
from their blocks; a Markdown note, which is not read into blocks, from
the pieces its own heading cut makes (`outline_of`), so all three nest
and are keyed one way.

`outline::Document` makes the document's own node. It and each heading in
it are places (`docs/dev/datalib_nodes.md`), which is what the Library
tree lists, so a person opens a document there and goes down its
headings. Two choices are made here for every source:

- **A document sorts by its name**, after the folders beside it.
- **The title written again is no level.** Where a document's first
  heading says its title, the heading is still a node a link opens, but
  it is not in the tree, and what is under it sits directly in the
  document.

## How it is drawn

- Neighbouring runs with the same marks are merged first, so a
  word a source split in two is not `**a****b**`.
- Marks nest in one order, innermost first: strikethrough, italic, bold,
  then superscript or subscript, the link, then suggested-adding or
  suggested-removal (`<ins>`, `<del>`). Whitespace at either end of a
  run stays outside the markers.
- A code span keeps the marks around it: bold code is `` **`x`** ``.
- A task's box is ☐ or ☑.
- A table's first row is its header; a table with none gets an empty
  one. A cell is one line: its blocks and its line breaks
  joined by `<br>`, a list's items each after `•`.
- A toggle's `<summary>` is a line of HTML, where markdown is not read,
  so a person in it is their name, and a link goes only to a web or mail
  address or a `datalib:` name.
- A block's text (`Block::text`) is what a reader would quote: no markup,
  whitespace squashed to single spaces.
