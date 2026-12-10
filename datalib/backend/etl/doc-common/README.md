# doc-common — one model every document renders into

A Google Doc and a Google Sheet each convert their own JSON into a list
of [`Block`](src/lib.rs)s, and this crate writes those blocks as the
markdown a render store keeps and as the plain text search reads. A new
source of documents (Notion, a Word or Excel file) converts into the
same blocks and gets the same markdown without writing a writer of its
own.

What each source still does itself:

- reads its own format into blocks (`google_drive_render/src/doc.rs`,
  `src/sheet.rs`), deciding what of it markdown can show;
- makes its `RenderedDocument`: its title, rows, comments and where it
  sits in the Library tree.

## The model

The blocks follow pandoc's document model (`pandoc-types`, BSD-3-Clause,
Copyright (C) 2006-2023 John MacFarlane), cut to what markdown and the
viewer show: a heading, a paragraph, a list, a code block, a quote, a
table, a rule, and markdown the source made itself (`Raw`, used for the
JSON of something it could not read). A list's item and a table's cell
are blocks, as in pandoc, so a list nests in an item.

Text is not pandoc's tree of `Strong` and `Emph`. It is a run of text
with its marks (bold, italic, strikethrough, code, superscript,
subscript, a link, suggested for adding or for removal), because that is
how each source gives it: a Doc's `textRun` and its `textStyle`, Notion's
`rich_text` and its `annotations`, a Word file's `w:r` and its `w:rPr`.
Besides text, a run is a person (a chip), an image, or a footnote's
number.

## How it is written

- Neighbouring runs with the same marks are merged before writing, so a
  word a source split in two is not `**a****b**`.
- Marks nest in one order, innermost first: strikethrough, italic, bold,
  then superscript or subscript, the link, then suggested-adding or
  suggested-removal (`<ins>`, `<del>`). Whitespace at either end of a
  run stays outside the markers.
- A `\n` in a run's text is a line break, `<br>` and a new line.
- A list item's later lines hang under its first; a nested list sits
  four spaces in, tight against the item above it.
- A table's first row is its header; a table with none gets an empty
  one. A cell is written on one line: its blocks joined by `<br>`, a
  list's items each after `•`.
- A block's text is what a reader would quote: no markup, whitespace
  squashed to single spaces.
