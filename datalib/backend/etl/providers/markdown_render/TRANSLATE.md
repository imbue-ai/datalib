# markdown — render

Each row of `markdown_files` becomes one document with one grid row
(`markdown.Note`, `is_document`). Nothing is read from disk: the text is
in the raw store ([`../markdown/INGEST.md`](../markdown/INGEST.md)).

## The document

- **Its id** is minted from the path alone (`IdNamespace::Markdown`,
  entity kind `note`, no stamp), so an edit keeps it and a rename makes
  a new note, as the store does.
- **Its title** is the file name without `.md` or `.markdown`, the way
  Obsidian names a note.
- **Its front matter** carries `source_path`, the path under the folder.
  That is the fact search's page head reads as `Path:`, so a note is
  found by the folders it is filed in, as a PDF is
  (`datalib/backend/search_index/src/text.rs`, `PAGE_FACTS`). It also
  carries `modified_at`, the file's mtime. The note's `file://` link,
  built from the scan's root, is on its grid row only: in the page's
  text it would change every page when the folder moved, and every
  page's embedding with it.
- **Properties**: a note that opens with a YAML block (`---` on its
  first line, closed by `---` or `...`) has the block split off and
  shown as a fenced `yaml` code block, so markdown does not read it as
  a rule and a heading. It is not parsed; its words are searchable as
  text. A block that never closes is part of the body, as an editor
  reads it.
- **The body** goes in as its author wrote it, HTML included, its links
  pointed at what they name (below), in a section of its own, with any
  fence or HTML block it leaves open closed at its end
  (`close_open_blocks`). Each section is rendered alone, so
  nothing in a note reaches its title.

## Links

A note's links name files by their place in the folder, which means
nothing in the app. Render points each one that names a note or an image
the store holds at that thing in the library (`src/render/links.rs`):

- `[[Name]]`, `[[Name#Heading|shown]]` and `[text](Name.md)` to a note
  become a markdown link to `datalib:doc/<uuid>`, the note's page. The
  uuid is minted from the source's id and the path, so render needs no
  lookup, and the heading is dropped.
- `![[picture.png]]` and `![alt](picture.png)` to an image become an
  image at its key, `/data/<group>/ingest/ref/markdown_attachments/<path>`
  ([`../markdown/INGEST.md`](../markdown/INGEST.md)). `![[picture.png|300]]`
  sizes the picture in Obsidian, so the `300` is not taken for its alt
  text. `![[Note]]` (a note shown inside another) becomes a link to it.

Both are made from paths under the folder, so a page does not change
when the folder or the library is moved.

A link is looked for, letters in either case, with and without `.md`:

1. under the note's own folder (`../Attachments/spot.png`), a `%20` in
   a markdown link read as a space;
2. under the top folder (`Bridge/Warp core`, or `/Bridge/Warp core`);
3. as a file of that name, or whose path ends in it (`Data/Spot`),
   anywhere: the one in the note's own folder, else the one with the
   fewest folders above it, else the first by path.

A link that finds nothing, a link with a scheme (`https:`, `datalib:`),
a link to a heading of the same note, and anything in a fenced code
block or a code span are left as written. A code span is read within
its line.

The grid row's text is the title and the whole note, which is what the
keyword search reads. Its date is `modified_at`; there is no
`created_at`, since a file's mtime is not when the note was written.

## Incrementality

A note's render unit is its path, and it reads two rows: its own
`markdown_files` row and the `markdown_scan_meta` row. A run renders the
paths whose rows the diff since the cursor names, and the ones the
render driver found stale (a new scan root makes every note stale).

Which file a link finds by name depends on which files there are, so a
note or an image that was added or removed renders again every note
whose text holds its name without its extension, letters in either
case, with its spaces written as spaces or as `%20`
(`markdown.list_notes_mentioning`, a scan of every note's text that runs
only when a file came or went). A note or an image whose bytes changed
renders none but itself: a link's address is a path, whatever the file
holds. Pinned by `a_file_that_comes_or_goes_renders_the_notes_that_name_it`. A
path it was asked for that has no row any more is passed to
`declare_empty`, so its document is deleted. Pinned by
`an_edit_a_move_and_a_delete_render_only_those_notes` in
`../markdown/tests/markdown_e2e.rs`.

`RENDER_VERSION` is in `src/render/mod.rs`; bump it for a change to what
a note renders to.
