# PDFs (`pdf`)

## PDFs (Local)

`type = "pdf"` — a directory tree on disk (`fswalk.path`). Mirrors
every PDF under it, converted to markdown and keyed on content hash, so
PDFs show up in the grid and in search.

`fswalk.path` is the folder to scan, and the only setting a source
needs. The other options:

- `ignore`: gitignore-style patterns left out of the scan. Default:
  none.
- `max_bytes`: files larger than this are not read, in bytes or as a
  string such as `"1 GB"`. Default 512 MiB; `0` is refused.
- `when_deleted_upstream`: what becomes of a PDF you delete from the
  folder. `"delete_local_copy"`, the default, removes it from Datalib at the
  next sync. `"keep_local_copy"` keeps it, marked as deleted, and to be able
  to, copies every PDF in the folder into the library
  ([`deleted_upstream.md`](../../dev/deleted_upstream.md)).
- `ocr`: `true` is refused when the config loads; there is no OCR.

### Limitations

- **A scanned PDF has no text in the copy.** There is no OCR. A page that is only an image is counted (`pdf_documents.ocr_page_count`) and shown in the rendered document as a one-line note; a document none of whose pages has text renders nothing and is not searchable. Cause: Datalib's own implementation (OCR is not built). Nothing changes it.
- **One page whose font cannot be decoded hides the whole document.** If any page uses a font with no mapping to Unicode (an Identity-H font without `ToUnicode`, or only Type3 fonts), the document is stored with `has_encoding_issues = 1` and renders nothing, so its readable pages are not searchable either. Cause: Datalib's own implementation, deliberate (garbled text would be indexed as if it meant something). Nothing changes it.
- **Text from a decodable font that still comes out garbled is not caught.** Only undecodable fonts are detected; wrong text from a font that decodes is indexed as it comes out. Cause: Datalib's own implementation.
- **Some layouts convert poorly.** Running heads and footers from a browser's "Print to PDF" mostly stay in the text, a floated box or caption (a Wikipedia infobox) can be mixed into the paragraph beside it, and a dense form (a tax form) comes out as a jumble of field labels. Cause: the PDF format (text is placed by position, with no reading order) and the converter Datalib uses. Nothing changes it.
- **Only files whose name ends in `.pdf` are read.** A PDF saved without the extension is not seen; the match ignores case (`.PDF` is read). Cause: Datalib's own implementation.
- **Files over 512 MiB are not read.** Such a file is a warning in `problems` and has no document; if an earlier scan read it before it grew, it keeps the row that scan wrote. Cause: Datalib's own implementation. `max_bytes` changes it.
- **A PDF that would expand past fixed limits when parsed is refused.** A file is measured before it is parsed, and one with a single stream over 1 GiB decoded, over 64 GiB of streams in total, or over 64 million compressed objects is not read; it is an error row in `problems`, measured again every scan. Cause: Datalib's own implementation, to keep a crafted PDF from exhausting memory. Nothing changes the limits. Some crafted PDFs still get past the check (a chain of cross-reference streams, an encrypted document's object streams); one that makes the step run out of memory fails the whole step, no `problems` row says which file, and the next sync meets it again.
- **A damaged or unreadable PDF is left out, not half-stored.** A file the classifier cannot read is an error row in `problems` with what the parser said, has no `pdf_paths` row and no document, and is tried again on every scan. Cause: Datalib's own implementation.
- **What a document is said to be is decided once.** A document is classified (scanned or text, page counts, title, author, dates) the first time a scan meets its bytes, and never again, even after a Datalib upgrade that classifies better. Cause: Datalib's own implementation. Only a change to the file's bytes, or a reset of the step, classifies it again. The rendered text is not affected: a new render version re-converts every document.
- **Copies of one PDF are one document.** Files with identical bytes share one `pdf_documents` row and one rendered document, whose shown location is the first of its paths in sort order. A PDF whose metadata alone was changed (retitled, or its `/ID` regenerated) is a different document; `content_blake3` links the two. Cause: Datalib's own implementation (a document is named by the hash of its bytes).
- **The author and title are what the file says, which is often wrong.** `author` is frequently a producer's username or an internal code rather than a person; `title` falls back to a title the converter guessed from the first page, and the grid shows the file name when the title looks like a path. A multi-author list shows as `First Author et al.` in the grid. Cause: the PDF format (producers fill these fields as they like). Nothing changes it.
- **A document's date is the date written inside the PDF, never the file's date.** The node's time is the PDF's `CreationDate`, else its `ModDate`; a PDF with neither has no date. A date given only as a year reads as 1 January of that year at midnight; one with no time zone is stored with none. Cause: the PDF format and Datalib's own implementation. Nothing changes it.
- **The PDF's bytes are not kept in Datalib**, unless `when_deleted_upstream = "keep_local_copy"`. The raw store records what each document is; the render step reads the file from disk to convert it. If a file changes between the sync and the render, its document shows a note saying its pages are not shown until the next sync, with a warning in `problems`. Cause: Datalib's own implementation.
- **A deletion is noticed on the next complete scan and the document leaves the current copy.** A file gone from the tree loses its `pdf_paths` row, and a document no path names is deleted with its rendered page, or kept and marked with `when_deleted_upstream = "keep_local_copy"`. The rows stay readable in earlier commits of the store. A scan that could not read part of the tree deletes nothing that run. Cause: Datalib's own implementation.
- **Hidden files and folders are scanned.** Names starting with a dot are walked (a `.Trash` folder included), `.ignore` files are obeyed everywhere and `.gitignore` files only inside a git repository. Links to files are read as those files; links to folders are not followed. Cause: Datalib's own implementation. `ignore` leaves out what it matches.
- **A PDF stored only in iCloud Drive is downloaded when it is read.** On a Mac with "Optimize Mac Storage", reading an evicted file makes macOS fetch it, so a first scan of such a folder downloads every PDF in it. Cause: the operating system; Datalib's PDF scan does not check for evicted files. An `ignore` pattern is the only way to leave a folder out.
- **A first scan reads every PDF in full; later scans read only new or changed files.** A file whose size, modified time, change time, inode and device match the last scan is not opened again. Cause: Datalib's own implementation.
- **A scan cannot be stopped part way, and a scan that is killed keeps nothing.** Nothing is committed until the whole tree is done, so a killed scan leaves the copy as the previous scan left it. Cause: Datalib's own implementation.
- **`since` has no effect.** Every scan covers the whole tree. Cause: Datalib's own implementation.
- **Rendered rows hold this computer's absolute path when `fswalk.path` is absolute.** A node's `source_url` is then a `file://` URL, so moving the folder changes every row, and two computers indexing the same files produce different rows. A folder inside the library, named relative to it, gives `datalib:file/<path>` links instead, which do not change when the library moves. Cause: Datalib's own implementation, deliberate (it is what lets the app reveal the file).

### Reading the copy

One rendered document per distinct PDF (by its bytes), titled with the PDF's own title, else its file name. It is a node of kind `PDF Document`, with one of kind `PDF Page` under it for each page; a page without text is a note in the document, and its node has no words to search. A document all of whose pages lack text, or with an undecodable font (`has_encoding_issues = 1`), is not rendered at all. No time series, no occurrences.

## The raw store

The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`. `pdf` keeps no upstream payload, and no copy of any PDF unless `when_deleted_upstream` says to: the copies are then in `blobs.sqlite` beside it. Each scan walks the folder `fswalk.path` names, reads each `.pdf` file it has not seen before, and records what the file is: a classification of its pages, the metadata in its Info dictionary and XMP packet, and two hashes. Converting it to text is the render step's job, which reads the file from disk.

A document is named by the blake3 hash of its bytes, so identical copies share one `pdf_documents` row, and a moved file keeps its document. Each scan writes the paths it found, deletes the `pdf_paths` rows it did not, and then the `pdf_documents` rows no path names, so both tables hold the tree as of the last complete scan; earlier states are earlier commits. A scan whose walk could not read part of the tree deletes nothing.

`pdf_documents` and `pdf_paths` join on `blake3`. A file's path is `pdf_scan_meta.root || '/' || pdf_paths.id`. A PDF that would not classify is in neither table; it is a row in `problems`. A document renders when `has_encoding_issues = 0 AND page_count > ocr_page_count`.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a file's path under the scan root | `pdf_paths.id` |
| the blake3 of a file's bytes, lowercase hex | `pdf_paths.blake3`, `pdf_documents.blake3` |
| a hash of the document's content without its metadata | `pdf_documents.content_blake3` |
| the trailer `/ID` (its first half) | `pdf_documents.pdf_id_permanent` |
| the XMP `xmpMM:DocumentID` | `pdf_documents.xmp_document_id` |
| the scan root, as the config names it | `pdf_scan_meta.root` |
| the source's id (its group) | `pdf_scan_meta.id` |

**Every file, with what it is:**

```sql
SELECT p.id AS path, d.title, d.pdf_type, d.page_count, d.ocr_page_count,
       d.has_encoding_issues = 0 AND d.page_count > d.ocr_page_count AS renders
  FROM pdf_paths p JOIN pdf_documents d ON d.blake3 = p.blake3
 ORDER BY p.id;
```

**The documents that are not searchable**, because no page has text or a font does not decode:

```sql
SELECT d.blake3, MIN(p.id) AS path, d.pdf_type, d.page_count,
       d.ocr_page_count, d.has_encoding_issues
  FROM pdf_documents d JOIN pdf_paths p ON p.blake3 = d.blake3
 WHERE d.has_encoding_issues = 1 OR d.page_count <= d.ocr_page_count
 GROUP BY d.blake3
 ORDER BY path;
```

**One PDF in several places:**

```sql
SELECT blake3, count(*) AS copies, group_concat(id, ' | ') AS paths
  FROM pdf_paths
 GROUP BY blake3
HAVING count(*) > 1;
```

**Versions of one document whose metadata alone differs** (retitled, or a regenerated `/ID`). A tool that rewrites the file's objects (Acrobat "Save As", `qpdf --linearize`) changes `content_blake3` too, so this finds some versions, not all:

```sql
SELECT content_blake3, count(*) AS versions, group_concat(title, ' | ') AS titles
  FROM pdf_documents
 WHERE content_blake3 IS NOT NULL
 GROUP BY content_blake3
HAVING count(*) > 1;
```

### Is the copy complete?

`pdf` keeps no record of anything owed: every scan walks the whole tree. What a scan could not do is in `problems`, and each row is replaced by the next scan's verdict:

```sql
SELECT scope_key, severity, sample
  FROM problems
 WHERE scope_key LIKE 'record:%' OR scope_key LIKE 'listing:%'
    OR scope_key LIKE 'skipped:%'
 ORDER BY scope_key;
```

- `listing:files`: the walk could not read part of the tree. That scan deleted nothing, so files deleted since may still be in the copy; the sample names the first entry that failed and how many did.
- `pdf_paths:<path>`: a PDF that could not be read or classified, or was refused by the expansion limits. It is not in the copy (or keeps the row an earlier scan wrote, if it could not be opened).
- `files:<path>`, severity `warning`: a file over `max_bytes`, not read.
- `skipped:documents_without_text:<hash>`, severity `warning`: one row for all the documents that are stored but not searchable; the sample gives the count and names one. The query under "The documents that are not searchable" lists them.

The render step keeps its own `problems` in the render store (a document whose file changed since the sync, a document missing parts of itself); those are not in this file.

The newest `sync_runs` row says when the last scan ran and how it ended. A scan commits once, at its end; the newest commit (`SELECT date, message FROM dolt_log() LIMIT 1`) has the message `download <source id>: pdfs=… docs=… errors=…`.

### `pdf_documents`

One row per distinct PDF (by its bytes) that some path in the tree holds and that classified.

| column | what it holds |
|---|---|
| `blake3` | the blake3 hash of the file's bytes, lowercase hex; the document's id |
| `size_bytes` | the file's size in bytes |
| `page_count` | how many pages it has |
| `pdf_type` | how the classifier read it: `text_based`, `scanned`, `image_based` or `mixed` (some pages with text, some without) |
| `confidence` | the classifier's confidence in `pdf_type`, from 0 to 1 |
| `needs_ocr` | 1 if at least one page has no extractable text; the document may still render its other pages |
| `ocr_page_count` | how many pages have no extractable text |
| `has_encoding_issues` | 1 if any page uses a font that cannot be decoded to text; such a document is not rendered at all |
| `title` | the Info dictionary's `/Title`, else a title the converter guessed from the page; NULL if neither |
| `author` | the Info dictionary's `/Author`, else XMP `dc:creator`; often a producer's username, often NULL |
| `doc_created_at` | the Info dictionary's `CreationDate`, as `YYYY-MM-DDTHH:MM:SS` with its offset when the PDF gave one; missing parts filled with the earliest value |
| `doc_modified_at` | the Info dictionary's `ModDate`, the same way |
| `content_blake3` | a hash over the document's objects with the Info dictionary, XMP packet and trailer `/ID` left out, so it survives a retitle; NULL when the file is encrypted, could not be parsed whole, or had an object stream too large to read |
| `pdf_id_permanent` | the first half of the trailer `/ID`, lowercase hex; many producers regenerate it on every save |
| `xmp_document_id` | the XMP `xmpMM:DocumentID`, meant to stay the same across saves; rarely present |
| `xmp_instance_id` | the XMP `xmpMM:InstanceID`, new on every save |
| `xmp_original_document_id` | the XMP `xmpMM:OriginalDocumentID`, the document this one was derived from |

### `pdf_paths`

One row per `.pdf` file in the tree whose document is in `pdf_documents`, as of the last scan.

| column | what it holds |
|---|---|
| `id` | its path relative to the scan root, `/`-separated |
| `blake3` | the hash of its bytes when the scan read it, joining to `pdf_documents.blake3` |

### `pdf_deleted_files`

One row per PDF that is gone from the tree and kept, which only `when_deleted_upstream = "keep_local_copy"` makes.

| column | what it holds |
|---|---|
| `id` | the path it had |
| `blake3` | the hash of its bytes, joining to `pdf_documents.blake3` |
| `deleted_at_utc` | when a scan first found it gone |
| `tz_offset` | the offset of the computer's clock then |

### `pdf_copies`

One row per PDF whose bytes are in `blobs.sqlite`, which only
`when_deleted_upstream = "keep_local_copy"` makes.

| column | what it holds |
|---|---|
| `id` | the row's key, made of the next two |
| `owner_id` | the hash of the file's bytes |
| `name` | the same |
| `blake3` | the same, which names the bytes in `blobs.sqlite` |

### `pdf_scan_meta`

One row: where this source scans.

| column | what it holds |
|---|---|
| `id` | the source's id |
| `root` | the scan root, as the config names it with `~` expanded: relative to the library when the config names it so; symbolic links in it are not resolved |

`pdf_documents_bookkeeping.fetched_at_utc` is when the document was first seen (its `id` is the document's `blake3`), and `pdf_paths_bookkeeping.fetched_at_utc` when the path was first seen holding a document; later scans do not change either.
