# Markdown (`markdown`)

## Markdown (Local)

`type = "markdown"` — a folder on disk (`fswalk.path`), such as an
Obsidian vault. Mirrors every `.md` and `.markdown` file under it, one
document per note, so notes show up in the grid and in search, and every
image beside them, so a note shows the pictures it embeds.

Nothing but a path. `when_deleted_upstream` says what becomes of a note
you delete from the folder: `"delete_local_copy"`, the default, removes it
here too, and `"keep_local_copy"` keeps it, marked as deleted. `ignore` adds gitignore-shaped patterns of files
to skip (none unless set), and `max_bytes` (16 MiB unless set) is the
largest file read. Search knows where a note is filed, the same way it
does for a PDF.

### When and where a heading is about

Each heading in a note is a node of its own, and a link to it opens the
note there. A heading can say when and where it is about, in lines
written directly under it, before any other text:

```markdown
#### The Netherfield ball
date:: 1811-11-26T20:00+00:00
[Netherfield Park](geo:51.8199,-0.1717)

The ball was a great success…
```

- `date::` is Dataview's inline field. It takes a day (`1811-11-26`), a
  day and a time (`1811-11-26T20:00`, or with a space for the `T`), and
  an offset (`+00:00`, `Z`). A day alone is read as its first moment; a
  time with no offset as one on an unknown clock. The space after `::`
  may be left out. Obsidian shows the line as plain text unless the
  Dataview plugin is installed; Datalib reads it either way.
- The place is a link to a `geo:` address, latitude then longitude, the
  way Obsidian's Map View plugin marks a place inside a note. Map View
  reads such links only in a note whose properties have a `locations:`
  key.

The heading then sorts by that date in a search, beside messages
and photos from the same moment, and a search for its place
(`near:`, `h3:` or `bbox:`, see [searching](../searching.md)) finds it as it
finds a photo. A heading with no `date::` has no date of its own, not
even the file's: when the file was last written says nothing about when
the heading is about. The note itself takes no date from these lines,
even above its first heading: its own date is in its properties
(below). The page shows the date as a date, which you can hover
for the exact time or drag into the search bar, and the place as a
place you can right-click to open on the map or to search what is near
it. A `date::` that is no date, or a
`geo:` link that is not a latitude and a longitude, leaves the heading
undated or unplaced and is reported as a problem on the note.

### When a note was written

A note is dated by its properties, the YAML block at its top, under
`created:`, `date:` or `published:`, the keys Obsidian's templates,
Jekyll and Hugo write:

```markdown
---
created: 1811-11-27
---
```

That is the note's creation date, and the one a search shows and sorts
the note by, as a heading's `date::` is for the heading; when the file
was last changed stays its modification date, which a note with none of
these keys is shown and sorted by. The value is a day or a day and a time, as
`date::` takes one above; a day alone is read as its first moment, and
a time with no offset as one on an unknown clock. Quotes around it are
allowed. When a note has more than one of the keys, `created:` counts,
else `date:`, else `published:`, whatever the others say. The date is
kept even when the file says it was last changed earlier, as a vault
unzipped or copied from another machine often does: the file's time is
the copy's. A value that is no date leaves the note with no creation
date and is reported as a problem on the note, naming the key. A note with none of the keys has
no creation date.

### Ids that keep a link working

A link to a note or to a heading (the 🔗 on a heading, a link filed in
Home, an annotation) names it by its path and its text, so renaming the
heading or moving the note breaks it. Give either an id and a link names
it by the id instead, which a rename or a move keeps:

```markdown
---
id: 20241105-netherfield
---
#### The Netherfield ball {#ball}
#### Mr. Darcy's letter ^letter
```

- `id:` in a note's properties is its id. Dendron and several
  Zettelkasten plugins write one.
- `{#ball}` at the end of a heading's line is Pandoc's, also read by
  kramdown (Jekyll), Hugo, MkDocs and Docusaurus. Other attributes in
  the braces (`.class`, `key=value`) are allowed and ignored.
- `^letter` at the end of a heading's line is Obsidian's block id.
  Obsidian hides it; GitHub and most other viewers show it.

Neither id is shown on the page or in the heading's name. A link in
another note finds the heading by its id (`[[Note#^letter]]`,
`[text](Note.md#ball)`) or by its text (`[[Note#The Netherfield
ball]]`), and the note by its name, as before. When a note's ids
change, every note that may link to it is rendered again.

An id is the id of one thing. Two headings of a note with the same id,
or two notes with the same `id:` (the first by path keeps it), leave
the later one known by its text or its path, and a problem on its note
says which already has it.

Adding an id to a note or a heading changes its uuid once, so a
link made before then stops working; one made after keeps working.

### Limitations

- **Every `.md` and `.markdown` file under the folder is mirrored, at
  any depth, except in folders whose names start with a dot.**
  `.obsidian`, `.trash`, `.git` and every other dot-folder are never
  opened. A dot-*file* such as `.draft.md` outside them is read. Files
  matched by `ignore`, by a `.gitignore` inside a git repository, or by
  an `.ignore` file are skipped too. Cause: Datalib's implementation.
  `ignore` adds patterns; nothing un-skips a dot-folder.
- **A link to a folder is not followed; a link to a file is read as
  that file.** Notes reached only through a symlinked folder are not in
  the copy. Cause: Datalib's implementation.
- **There is no `since`: every note is mirrored whatever its date.**
  Cause: Datalib's implementation.
- **A file over 16 MiB is not read, and keeps the text an earlier sync
  stored for it.** A note that grows past the limit stops updating,
  with a warning, and its document shows the old text. Cause: Datalib's
  implementation. `max_bytes` changes the limit.
- **An edit is seen at the next sync; a deleted file's note leaves the
  copy at the next sync.** The previous text stays in the store's
  history, but the current tables and the documents no longer show it.
  `when_deleted_upstream = "keep_local_copy"` keeps the note, marked as
  deleted ([`deleted_upstream.md`](../../dev/deleted_upstream.md)). A link
  goes to a kept note only where no note in the folder has its name.
- **A rename or move is a new note.** The note is its path: moving a
  file gives it a new document id and drops the old one, so links to
  the old document break, unless the note gives itself an `id:` (see
  "Ids that keep a link working"). Cause: Datalib's implementation.
- **Nothing is deleted after a scan that could not list a folder**, or
  while a changed file could not be read. A note deleted at the same
  time stays until a scan completes. Cause: Datalib's implementation
  (a vanished note may be where the unreadable one went).
- **Text that is not UTF-8 is stored with each bad byte replaced by
  U+FFFD**, and the note carries a problem saying from which byte.
  Cause: Datalib's implementation.
- **A link opens the note or shows the image it names only when the
  copy holds it.** `[[Note]]`, `[text](Note.md)`, `![[image.png]]` and
  `![alt](image.png)` are found under the note's folder, then under the
  top folder, then by name anywhere; one that finds nothing, or points
  outside the folder or to the web, stays as written. Two files of one
  name: the one in the note's own folder wins, then the one nearest the
  top. A link
  to a heading (`[[Note#Heading]]`, `[text](Note.md#heading)`) opens the
  note at that heading; one to a heading the note does not have, or to
  a block (`[[Note#^id]]`), opens it at its top. An embed's size
  (`![[image.png|300]]`) is not applied. Cause: Datalib's
  implementation.
- **Tags and properties are not structured.** `#tag` stays as text in
  the note, and the YAML properties block at the top is shown as a code
  block, not parsed into fields; only its `id:` and its date are read.
  Cause: Datalib's implementation.
- **Images are kept; PDFs, audio and other files beside the notes are
  not.** An image is a `.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`,
  `.avif`, `.bmp` or `.svg` file, in any case. Cause: Datalib's
  implementation. Point a `pdf` source at the same folder for PDFs; a
  `media` source there keeps a second copy of the images.
- **The modification date is the file's modification time, at whole
  seconds, in no named time zone**, and a sync tool that rewrites files
  moves it. A file keeps no creation date that says when the note was
  written, so a note has one only from its properties. Cause: the file
  system.

### Reading the copy

- **One node per note**, a document of kind `Note` and
  `source_label` `Markdown`. Its title is the file name without `.md`
  or `.markdown`, and a `#` heading the note opens with that says the
  same is not shown again; its front matter carries `source_path` (the path
  under the folder), `created_at` when its properties date it, and
  `modified_at`. The node's `source_url` is a
  `file://` link to the note on disk, or a `datalib:file/<path>` link
  when `fswalk.path` names the folder relative to the library, and its
  `created_at` is its properties' date, or none, and its `modified_at`
  the file's mtime. No time series, no occurrences.
- **Each heading starts a section of the page and is a node of its
  own**, kind `Heading`, named by its text, with a 🔗 that copies a
  link to it. Only `#` headings do; text underlined with `===` or `---`
  starts none. A heading sits under the nearest heading above it
  with fewer `#`s, or under the note when there is none, so `under:` on a
  `##` heading finds it and every `###` heading under it. A heading's
  node holds its text up to the next heading, whatever that heading's
  level.
- **In the Library** a note sits in its folder, after the folders
  beside it, by name, and opens there to its headings and the headings
  under those. Picking one opens the note at it. A `#` heading that says
  the note's title again is left out, and what is under it is directly
  in the note.
- **A link in a note** to another note is `datalib:node/<uuid>`, that
  note's page, or for a heading the heading's own node; to an image,
  its key in the blob store,
  `/data/<group>/ingest/ref/markdown_attachments/<path>`. Both name
  paths under the folder, so moving the folder or the library changes
  no page.
- **A note's uuid** is minted from the note's `id:` where it gives one,
  otherwise from its path, so an edit keeps it and a move keeps it only
  with an `id:`. A problem the scan reports on a file that gives an
  `id:` is on no note's row: the scan names the file only by its path.

## The raw store

The download stores each note's text as it read it, not a service's
JSON, so its tables have no `payload` column, and each image's bytes in
`blobs.sqlite` beside the store.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a note's path under the folder (`Bridge/Warp core.md`) | `markdown_files.id`; `ingested_files.rel_path` under scope `markdown/files`; the node's `upstream_id` |
| an image's path under the folder (`Attachments/spot.png`) | `markdown_attachments.name`; `ingested_files.rel_path` under scope `markdown/files`; the ref of its key, `/data/<group>/ingest/ref/markdown_attachments/<path>` |
| the folder that was scanned, as the config names it | `markdown_scan_meta.root` |
| the source's id | `markdown_scan_meta.id` |

The newest notes:

```sql
SELECT id, size_bytes, modified_at FROM markdown_files
 ORDER BY modified_at DESC LIMIT 20;
```

A note's absolute path on disk:

```sql
SELECT s.root || '/' || f.id AS path
  FROM markdown_files f, markdown_scan_meta s
 WHERE f.id = :path;
```

The notes in one folder:

```sql
SELECT id FROM markdown_files WHERE id LIKE 'Bridge/%' ORDER BY id;
```

### Is the copy complete?

Markdown keeps no record of what is owed. Every sync compares the folder with what the store holds, so after a
sync with no problems the store matches the folder. Read `problems`:

```sql
SELECT scope_key, severity, sample
  FROM problems
 WHERE scope_key = 'listing:files'
    OR scope_key LIKE 'files:%'
    OR scope_key LIKE 'ingested_files:markdown/files:%';
```

- `listing:files`: a folder would not list. That scan deleted nothing,
  so notes deleted from the folder may still be in the copy.
- `files:<path>`: a file that would not open (severity `error`;
  its note is missing or out of date, and every sync tries it again), or
  a file over `max_bytes` (severity `warning`, reason
  `over_size_limit`; it keeps whatever text an earlier sync stored).
- `ingested_files:markdown/files:<path>`: a file that is not UTF-8, stored with
  replaced bytes (reason `coercion_failed`). It stays until the file changes.

Every stored note and image has a stamp in `ingested_files`, but one kept
after its file was deleted. Any other note
with no stamp would mean a write that did not finish:

```sql
SELECT f.id FROM markdown_files f
  LEFT JOIN ingested_files i ON i.scope = 'markdown/files' AND i.rel_path = f.id
 WHERE i.rel_path IS NULL
   AND f.id NOT IN (SELECT id FROM markdown_deleted_files);
```

### `markdown_files`

One row per note: a markdown file under the folder, keyed by its path.
Editing the file rewrites the row; moving it adds a row at the new path
and deletes the old one.

| column | what it holds |
|---|---|
| `id` | the file's path under the folder, slash-separated |
| `blake3` | the hash of the bytes read, lowercase hex |
| `size_bytes` | how many bytes were read |
| `modified_at` | the file's modification time, to the second, ending `Z` (a file system names no time zone) |
| `text` | the whole file, properties block included, as UTF-8; a byte that was not UTF-8 is U+FFFD |

### `markdown_attachments`

One row per image under the folder (the file types are under
"Limitations"), keyed like every blob edge table. Its bytes are in
`blobs.sqlite`, in `cas_objects`, under `blake3`; they stay there after
the file is gone.

| column | what it holds |
|---|---|
| `id` | `<folder>#<path>` |
| `owner_id` | the folder the image is in, empty at the top |
| `name` | the image's path under the folder, slash-separated |
| `blake3` | the hash its bytes are stored under |

### `markdown_deleted_files`

One row per note or image whose file is gone and which is kept, which only
`when_deleted_upstream = "keep_local_copy"` makes. Its own row stays in the
tables above.

| column | what it holds |
|---|---|
| `id` | the path it had |
| `blake3` | the hash of its bytes |
| `deleted_at_utc` | when a scan first found it gone |
| `tz_offset` | the offset of the computer's clock then |

### `markdown_scan_meta`

One row, keyed by the source's id: where the scan ran. A note's path is
relative to it.

| column | what it holds |
|---|---|
| `id` | the source's id |
| `root` | the folder as the config names it, `~` expanded: relative to the library when the config names it so |
