# doc-common — one model every document renders into

A Google Doc, a Google Sheet and a Google Slides deck each convert their
own JSON into a list of [`Block`](src/lib.rs)s, and a Notion page its enhanced markdown; this
crate writes those blocks as the markdown a render store keeps and as
the plain text search reads. A new source of documents (a Word or Excel
file) converts into the same blocks and gets the same markdown without
writing a writer of its own.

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
`Div`), and markdown the source made itself (`Raw`, used for the JSON
of something it could not read, or a video's player). A list's item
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
HTML the source made itself (`Raw`, pandoc's `RawInline`).

## Headings as rows

`outline` reads a document's headings, and `HeadingNodes` makes each
one (a deck's slides too, as `Slide` rows) a node of the Library tree under the heading it sits in: the
nearest heading above it with a lower level, else the document. Each
heading's part is its blocks up to the next heading of any level, and
the source boxes that part under the heading's row, so search files its
text there and a link to the heading opens the document at it. A source
says only how a heading's uuid is minted: a Google Doc by the id Docs
gives the heading (`Block::Heading`'s `id`), which a rename keeps; a
Notion page by `Heading::natural_key`, the document's id and the
heading's text, with a count when two headings say the same thing; a
Markdown note by its text the same way, or by the `{#id}` or `^id` its
author gave it (`markdown_render/TRANSLATE.md` §"Ids"). A Google Doc and a Notion page read their headings
from their blocks; a Markdown note, which is not read into blocks, from
the pieces its own heading cut makes (`outline_of`), so all three nest
and are keyed one way.

## How it is written

- Neighbouring runs with the same marks are merged before writing, so a
  word a source split in two is not `**a****b**`.
- Marks nest in one order, innermost first: strikethrough, italic, bold,
  then superscript or subscript, the link, then suggested-adding or
  suggested-removal (`<ins>`, `<del>`). Whitespace at either end of a
  run stays outside the markers.
- A `\n` in a run's text is a line break, `<br>` and a new line.
- A code span keeps the marks around it: bold code is `` **`x`** ``.
- A list item's later lines hang under its first; a list nested right
  under its first line sits four spaces in, tight against it. Any other
  block in an item, a list after a table included, is a blank line
  below the one before it.
- A table's first row is its header; a table with none gets an empty
  one. A cell is written on one line: its blocks and its line breaks
  joined by `<br>`, a list's items each after `•`.
- A toggle's `<summary>` is a line of HTML, where markdown is not read,
  so its runs are written as HTML: a link only to a web or mail address
  or a `datalib:` name (nothing checks an `href` there after this), a
  person as `@` and their name.
- A block's text is what a reader would quote: no markup, whitespace
  squashed to single spaces.
