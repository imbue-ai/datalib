# PDF: what becomes what

The raw store names each PDF, says where it is and how much of it can be
read ([`../pdf/INGEST.md`](../pdf/INGEST.md)); the bytes stay in the
person's folder, with a copy in the blob store where they asked to keep
what they delete.

## Functions

[`organize.rs`](src/organize.rs) is three functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | reads besides | makes |
|---|---|---|---|
| `path` | row of `pdf_paths` or `pdf_deleted_files` | | a row of `organize_in_folders` for each folder above it |
| `folder` | folder there | | its node |
| `document` | row of `pdf_documents` | the paths that hold its bytes, the scan's root, the file | the document and its pages |

`document` reads the file again, and converts it with `pdf-inspector`
(`src/convert.rs`) only when what it holds still hashes to the document.
A file that cannot be read or converted is a problem on the document,
whose page stays as it was; it is tried again when one of its rows
changes, or a new version makes every document again.

## Nodes

A `PDF Document`'s own body is its title, and it holds one `PDF Page`
for each page the conversion returns. It sits in
the folder of its first path (the least, as text) and is filed under the
folder of each other path that holds its bytes; one at the root sits at
the top. The folders are those a PDF is in, at any depth. A folder is
keyed by its path, so a rename on disk is a new folder.

A list of authors collapses to `First Author et al.` in the node's
`author`; the whole list is in the page's front matter. The column is
often noise: two of ten real values were routing codes. Nothing filters
it, since a heuristic that drops a code will one day drop a name.

**`source_url` names the file** (`datalib_uri::file_link`): an absolute
`file://` URL for a folder the config names by its absolute path, and
`datalib:file/<path>` for one it names relative to the library
([`config_model.md`](/docs/dev/config_model.md) §"Paths: relative to the
library"). So with an absolute folder the nodes are particular to one
machine, and moving the folder rewrites every one of them.

## What renders

A document renders when no font in it fails to decode and at least one
page carries text:

```sql
WHERE has_encoding_issues = 0 AND page_count > ocr_page_count
```

- **A page with no text** (a scan) is a `*Page N — no extractable text
  …*` note in its place, the body of its `PDF Page` node, which has no
  search words: the note is the same on every such page.
- **A garbled page suppresses the whole document.** Undecodable fonts
  give mojibake, which looks like text; an absent page is an honest gap.
  The flag is for the document, so one such page in a long report costs
  all of it.
- **A file that changed since the download** renders as a stand-in: its
  document node, a page saying its pages are missing, and a problem,
  until the next sync reads it
  (`a_document_whose_file_changed_since_the_download_is_a_stand_in`).
- **A document missing part of itself** (an object stream left out, an
  object no parser can read) carries one warning saying how many parts
  could not be read (`a_document_missing_part_of_itself_says_so`).

- **A PDF deleted from the folder and kept** is converted from its copy. Its
  nodes carry `deleted_upstream_at_utc`, its page says so first, and it has
  no `source_url`, since there is no file to open.

## Known limitations

- **Browser print chrome is only partly removed.** Running heads and feet
  that repeat on their own line are stripped, but the extractor fuses
  most of them into a body line. Those stay: removing them means editing
  inside a line on a timestamp-shaped pattern, which would eventually
  delete a real date from real prose.
- **Floated layout scrambles reading order.** An infobox or a
  right-floated caption can interleave into the adjacent paragraph,
  because the extractor groups by Y-coordinate.
- **Dense forms convert poorly.** A tax form has no prose reading order
  to recover; the output is a scramble of field labels.

`RENDER_VERSION` is in `src/convert.rs`.
