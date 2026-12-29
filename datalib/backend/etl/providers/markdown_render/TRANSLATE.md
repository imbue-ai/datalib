# markdown — render

Each row of `markdown_files` becomes a document (`Note`), and each of its
headings a node in it. Nothing is read from disk: the text is in the raw
store ([`../markdown/INGEST.md`](../markdown/INGEST.md)).

## Functions

[`organize.rs`](src/organize.rs) is five functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md). A `file` is a row of
`markdown_files` or `markdown_attachments`, a `note` one of the first:

| function | once for each | reads besides | makes |
|---|---|---|---|
| `file` | file | its row of `markdown_deleted_files` | its row of `organize_files`: what a link calls it, the `id:` a note gives, an image's hash, when it was deleted |
| `heading_ids` | note | | rows of `organize_heading_ids`: each heading with an id, by the id and by its text |
| `path` | note | | a row of `organize_in_folders` for each folder above it |
| `folder` | folder there | | its node |
| `note` | note | what its links name, the notes that give its `id:`, the scan's root | the document and its headings |

`note` asks `organize_files` for every file that goes by the name a link
ends in, and picks one (§"Links"); then for the notes that give the `id:`
of one it picked, and for the headings those links name. So a file that
comes, goes or changes its id builds again just the notes with a link of
that name, and an edit that changes none of these builds the note alone.
Pinned by [`tests/render_store.rs`](tests/render_store.rs).

## The document

- **Its id** is minted from the path (`IdNamespace::Markdown`, entity
  kind `note`, no stamp), so an edit keeps it and a rename makes a new
  note, as the store does; or from the `id:` its properties give it
  (entity kind `note_id`), which a rename keeps (§"Ids").
- **Its title** is the file name without `.md` or `.markdown`, the way
  Obsidian names a note. A `#` heading the note opens with that says
  the title again (by its key, below) is not drawn, so the page shows
  the title once; it is still a heading's node and section, but no level
  of the tree: the headings under it sit directly in the note.
- **Its front matter** carries `source_path`, the path under the folder,
  `created_at` when its properties date it (below), and `modified_at`,
  the file's mtime. The link to the note's
  file, built from the scan's root, is on its node only: in the
  page's text it would change every page when the folder moved. It is
  `file:///…` for a root the config names by its absolute path, and
  `datalib:file/<path>` for one it names relative to the library
  (`datalib_uri::file_link`).
- **Its place in the Library tree** is the folder it is in. Each
  folder a note is in, at any depth, is a node (`Folder`, entity kind
  `folder`, minted from its path under the root), a place under the
  folder above it, as the PDF source's folders are
  (`datalib_etl_render::folders`). A folder with no note under it is
  none of the source's; a note at the root sits at the top. The note is
  a place too, and so is each heading in it, so the tree opens down to
  the last one. Notes sort by name, after the folders beside them.
- **Properties**: a note that opens with a YAML block (`---` on its
  first line, closed by `---` or `...`) has the block split off and
  shown as a fenced `yaml` code block, so markdown does not read it as
  a rule and a heading. It is not parsed as YAML: render reads only a
  few top-level keys from it, each a line `key: value` with no indent,
  its value unquoted, and an empty value as none (`property` in
  `src/note.rs`). A block that never closes is part of the body,
  as an editor reads it.
- **Its dates**: `created_at` is the date its properties give under
  `created:`, else `date:`, else `published:`, the first of those keys
  with a value counting, whatever the others say. `created` is what
  Obsidian's templates write for when a note was written; `date` is what
  Jekyll and Hugo write for a post, usually when it was written; and
  `published` is when it was made public, which is no earlier. The date
  is kept as written, made RFC 3339 as a heading's `date::` is (below):
  a day alone is its first moment, and a time with no offset is on an
  unknown clock, `Z`. It is kept whatever the file's mtime says, even
  when that is earlier: an mtime is the copy's (a vault unzipped, synced
  or copied keeps the author's date, not the file's), so a note's
  `created_at` may be after its `modified_at`. A value that is no date
  is a problem on the note's node naming the key and the value
  (`Reason::CoercionFailed`, a warning), and the note has no
  `created_at`; a later key is not read in its place. `modified_at` is
  the file's mtime, whatever the properties say. `touched_at`, what a
  search shows and sorts by, is the properties' date where there is
  one, else the mtime: a note is filed by when it was written, as a
  heading by its `date::` (below). Neither date is in the note's id.
- **The body** goes in as its author wrote it, HTML included, its links
  pointed at what they name (below), cut into sections: the text before
  the first heading, then one section from each heading to the next
  (`src/headings.rs`). The title, the properties block and the
  text before the first heading are one section, the note's own body,
  its first piece. A heading is an ATX
  heading, `#` to `######` at the start of a line outside a fenced
  code block; a setext heading (text underlined with `===`) starts no
  section. Each
  heading's section is in a box of class `msg--page`, the class a
  PDF's page has, under its uuid. Each
  section has any fence or HTML block it leaves open closed at its end
  (`close_open_blocks`), and is rendered alone, so nothing in a note
  reaches its title or the next heading.
- **A heading's section uuid** is minted from what its note is known by
  and the heading's key (`IdNamespace::Markdown`, no stamp): its letters
  and digits, lowercased, so `Captain's log, stardate 41153.7` and the
  slug `captains-log-stardate-411537` are one key. A heading repeated in
  a note gets the occurrence after the key, from the second on. The
  entity kind is `heading`, or `heading_in_note_id` in a note known by
  its `id:`. A heading whose line gives it an id is keyed by the id
  instead (`heading_id`, `heading_id_in_note_id`), so renaming it
  keeps its uuid; renaming one with no id changes it, and a link to the
  old name then opens nothing (§"Ids").
- **Each heading is a node** of the note's document, kind `Heading`
  (`src/kinds.rs`), under that section uuid, named by the heading's
  text, its parent the nearest heading above it with fewer `#`s, or the
  note when there is none. Its document is the note whatever its parent.
  It has no `modified_at`, since a note keeps no edit time for a
  heading, and no `item_count`; the note counts 1 whatever it holds.
- **A date and a place** come from the lines directly under a heading,
  before its first line that is neither blank nor one of them
  (`src/markers.rs`): `date:: <when>`, Dataview's inline field,
  and a link that is only a `geo:` URI, `[Name](geo:<lat>,<lon>)`, the
  way Obsidian's Map View marks a place in a note (RFC 5870; an altitude
  and `;` parameters are ignored). The first of each counts. The date
  is made RFC 3339: a day alone is its first moment, and a time with no
  offset is on an unknown clock, `Z`. It is the heading's
  `created_at`; the place is its `h3`. The note itself takes
  neither, even from lines above its first heading: they say what the
  note is about (a stardate, a trip next month), not when it was
  written, which its properties say (above). The `date::` line is drawn as the date chip
  every page writes (`stamp_text_html`), a day as a day; the place's
  link stays as written, already the `geo:` link a place is
  (`docs/user/rendered_documents.md` § "A place"). A date the node cannot
  store is a `created_at` problem; a `geo:` link that is not a latitude
  and a longitude on the globe is a `location` problem, and the node has
  no place. Every problem a note's render finds is the note's, keyed by
  its uuid, about the node it names (the heading here), so the document
  view shows it and the note's next clean render clears it.

## Ids

An author may give a note or a heading an id (`src/ids.rs`), so
that a rename or a move keeps its uuid:

- **A note's** is `id:`, a top-level key of its properties block, its
  value unquoted.
- **A heading's** ends its line: Pandoc's attribute block,
  `{#id .class key=value}` after a space, whose `#id` is the id (a block
  of only attributes gives none, and is taken off the name too, as
  Pandoc does), or Obsidian's block id, `^id` after a space, of letters,
  digits and dashes. An id is matched as written, as Pandoc and
  Obsidian match it, so `scene-1-22` and `scene-12-2` are two. The id is not
  in the heading's name, in its key for the title rule above, or on
  the drawn page: the line is drawn again without it.

**One id, one thing.** The first heading of a note with an id has it; a
later one with that id is keyed by its text, and a problem on its node
says which heading has it (`Reason::Ignored`, `Outcome::Nulled`, field
`id`). The first note by path that gives an `id:` has it; a later one is
keyed by its path, with a problem on its node naming the first. A
problem the download keeps on a file names the path's uuid, then the
folders it is in (`nodes_of_record`), so on a note known by its `id:` it
is under the note's folder.

## Links

A note's links name files by their place in the folder. Render points
each one that names a note or an image
the store holds at that thing in the library (`src/links.rs` finds the
links, `src/vault.rs` what they name):

- `[[Name]]`, `[[Name#Heading|shown]]` and `[text](Name.md)` to a note
  become a markdown link to `datalib:node/<uuid>`, the note's page.
- A heading in the link, `[[Name#Heading]]`, `[text](Name.md#heading)`,
  or `[[#Heading]]` and `[text](#heading)` in the same note, names the
  heading's own node instead: `datalib:node/<section>`, the uuid of the
  section the heading starts. The heading is the one whose id is the
  text after `#`, as written, else the first whose text has its key; a heading the note does not have
  still gets the name its text would, which then opens nothing. Of
  Obsidian's `[[Name#Heading#Subheading]]` the last heading is the one
  named. A link to a block (`[[Name#^id]]`) names the heading with that
  id, and the note when no heading has it. A wiki link with
  no `|shown` text reads as Obsidian shows it, `Name > Heading`.
- `![[picture.png]]` and `![alt](picture.png)` to an image become an
  image at its key, `/data/<group>/ingest/ref/markdown_attachments/<path>`
  ([`../markdown/INGEST.md`](../markdown/INGEST.md)). `![[picture.png|300]]`
  sizes the picture in Obsidian, so the `300` is not taken for its alt
  text. `![[Note]]` (a note shown inside another) becomes a link to it.
  The note's document lists each image its links name, by the BLAKE3
  its bytes are kept under, in `row_images`
  (`docs/dev/datalib_nodes.md`); an image whose bytes are not stored is
  not listed.

Both are made from paths under the folder, so a page does not change
when the folder or the library is moved.

A link is looked for among the files in the folder, and only if none has
the name, among the deleted ones the store was told to keep. Each is
looked for, letters in either case, with and without `.md`:

1. under the note's own folder (`../Attachments/spot.png`), a `%20` in
   a markdown link read as a space;
2. under the top folder (`Bridge/Warp core`, or `/Bridge/Warp core`);
3. as a file of that name, or whose path ends in it (`Data/Spot`),
   anywhere: the one in the note's own folder, else the one with the
   fewest folders above it, else the first by path.

A link that finds nothing, a link with a scheme (`https:`, `datalib:`)
or only a query (`?…`), a bare `#`, and anything in a fenced code block
or a code span are left as written. A code span is read within
its line.

The node's text is the title and the whole note. Its dates are in
§"The document".

`RENDER_VERSION` is in `src/lib.rs`.
