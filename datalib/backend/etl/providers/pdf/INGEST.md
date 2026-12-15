# pdf — download

Lists a local directory tree for `*.pdf`, hashes each file as it reads it, classifies
it, and records what it is. The store holds no text and no copy of the
file. What becomes of a document is in
[`../pdf_render/TRANSLATE.md`](../pdf_render/TRANSLATE.md).

Row shapes and the identity argument are in
[`src/ingest/schema_raw.rs`](src/ingest/schema_raw.rs); the contracts
every provider honors are in
[`docs/dev/data_architecture_ingestion.md`](/docs/dev/data_architecture_ingestion.md).

## Relationship to `file_inventory` and `media`

The three providers that scan a local tree, how they share the walk and
why they are separate sources:
[`../media/INGEST.md`](../media/INGEST.md) §"Relationship to `file_inventory`
and `pdf`".

One difference matters here. A `read(2)` either succeeds for `file_inventory` or
is a real error, but a document can fail for reasons worth retrying (a
file caught mid-write, a half-synced Dropbox placeholder). So a file
that could not be identified is identified again on the next scan
rather than cached as permanently broken, even though the host
fingerprint cache spares re-hashing it. Pinned by
`rescan_reuses_hashes_and_is_idempotent` in `tests/pdf_e2e.rs`: a
rescan hashes nothing and still retries the corrupt fixture.

A scan truncates `pdf_paths` once the walk is done and rebuilds it, so
deletions fall out; content already in `pdf_documents` is not
identified again. A file over `max_bytes` is there and not read, so it
keeps the path row the last scan wrote, if one did, and is a
`files:<path>` warning until it is read. Once the paths are rebuilt
after a clean walk, a document no path names goes with its bookkeeping
(`documents_removed`); a file moved within the tree is named at its new
path by then and keeps its document.

A row's `_bookkeeping` sidecar is stamped the first time a scan writes
the row and left alone after; a path's survives the truncate and goes
when the path does (`RawDb::prune_unnamed`). So scanning an unchanged
tree again commits only the run's `sync_runs` row
(`a_second_scan_of_an_unchanged_tree_commits_only_its_run`), the corrupt
fixture's `problems` row included: a problem recorded again unchanged
keeps its stamps.

## When part of a scan fails

The scan goes on, and what it could not do is a `problems` row:

- **A walk error** (an entry the walk could not read) leaves a
  `listing:files` row, and **that scan does not truncate `pdf_paths`**:
  what it saw is upserted over what was there and nothing falls out.
  **A file that would not open** is `pdf_paths:<path>`; it keeps its
  path row and prevents no other deletion. These are the rules of
  [`file_changes_scan`](../../files/README.md#answering-did-it-change-for-a-file-backed-source).
  The next clean walk truncates as usual and clears the listing row
  (`a_walk_with_errors_drops_no_path`); a file's row goes the scan that
  opens it.
- **A document that would not identify** is
  `pdf_paths:<path>`, with what the parser said. It is retried
  every scan (above), and the scan that identifies it clears the row; a
  scan that cannot see it (under an entry its walk could not read) keeps
  it.
  The fixture's `holodeck/corrupt.pdf` is one, on purpose. A file refused
  for what it would cost to read is one too (§"A PDF can be made by anyone").
- **A document with no text that can be read** is identified and stored.
  Every such document in the tree shares one warning,
  `skipped:documents_without_text:<hash>`, which gives the count and names one
  of them, because a folder of scans is thousands of documents; the
  query under §"Inspecting a scan" lists them. It goes the scan that finds none
  left, and an unchanged tree rewrites nothing
  (`documents_that_never_render_are_one_warning_with_a_count`).
- **A file that changed after its hash was taken.** The scan's hash only
  decides whether to look; a document read is named by the hash of the
  bytes it was classified from
  (`a_document_the_scan_misjudged_is_named_by_what_was_read`). A reader of
  the file later must check the hash too.

## A PDF can be made by anyone

A person may be handed a PDF, and two kilobytes of one can make a parser
allocate gigabytes. `max_bytes` says nothing about that: it caps the file on
disk, and a stream inflates a thousand times, or a million behind two layers of
Flate.
`pdf-inspector` limits what it loads and a page's content, but it takes bytes
and no limit and inflates fonts, CMaps and forms without one. So
[`src/ingest/expansion.rs`](src/ingest/expansion.rs) measures a file before
either parser reads it, here and again wherever the file is read later.
Past a limit, the file is
refused and is a `pdf_paths:<path>` problem saying why; the rest of the
tree syncs. It is measured again each scan, like any file that did not identify.

| what is measured | limit | why that much |
|---|---|---|
| one stream, decoded | 1 GiB | A stream is held once or twice while it is read. Page content and fonts are far smaller. |
| every stream together | 64 GiB | Bounds the time measuring takes. |
| the objects in the object streams a loader expands | 64,000,000 | About 70 bytes each in memory, and two bytes of stream can be one. |
| an object stream's index | no entry overlaps the next | Otherwise a loader reads what they share again for each entry: 2 KiB of file, one 1 MiB array, gigabytes held. |

The most a file inside these limits made a step hold was 3.6 GiB, for 50 million
objects. The measuring itself costs little: one layer of Flate is counted as it
comes out and never held. Every other chain of filters is held once, up to the
limit.

**A Flate image past 1 GiB is refused too**, though neither parser would ever
inflate it. Its dictionary calling it an image proves nothing: a stream that says
`/Subtype /Image` and is named as a font's program gets inflated as one. Such an
image is a colour sheet about 80 cm square at 600 dpi, with no text unless the
document has another page; a JPEG of any size costs nothing, since nothing
inflates it.

**An object stream past 8 MiB is left out, not refused**, as `pdf-inspector`
leaves it out: a tagged PDF's structure tree can reach hundreds of MB. Its
`content_blake3` is then `None`, since a hash over part of a document could agree
with a different one. This bound is `pdf-inspector`'s and it does not export it;
`the_bound_on_object_streams_is_the_one_pdf_inspector_loads_with` fails if it moves.

An object the cross-reference table lists and the loader cannot parse is measured
from its raw bytes, because `pdf-inspector` may repair it and read it after all
(`an_object_the_loader_drops_is_measured_from_its_bytes`).

### What this does not stop

The check has to load the file, so what `lopdf` does while loading is out of its
reach, and `lopdf` has no setting for these:

- **A chain of cross-reference streams.** Each `/Prev` adds its entries to one
  table, and `max_decompressed_size` caps each stream, not the sum. Measured: a
  63 KiB file held 6.2 GiB, a 250 KiB one 24 GiB.
- **An encrypted document's object streams**, which `lopdf` expands before any
  filter runs. Read from its source, not staged.
- **A file that is simply large.** Objects in the open cost tens of times what
  they take on disk, up to `max_bytes`.

Stopping the first two takes a cap in `lopdf`, or reading each new PDF in a child
process that can be killed, which would also catch whatever nobody has thought of.
Until then, a step the system kills for memory writes no `problems` row: the step
shows as failed, the row does not say which file, and the next sync meets it again.

## No OCR

`PdfConfig::ocr = true` is **rejected at load time** rather than silently
ignored. A document skipped for want of it is counted in one warning
(§"When part of a scan fails"), and `SELECT … WHERE needs_ocr = 1` is the
list of them. Classification is reliable: a spike over 21 PDFs sorted
every one.

The same spike says what an engine would need. PP-OCRv6 Small was right
on the scripts it supports, and silently wrong on the others: Cyrillic
came back 0.2% similar while reporting a confidence of 0.88. So check a
supported-script allowlist before routing a page, and reject output with
few letters (good OCR ran 88–96% letters of its non-whitespace
characters, garbage under 27%).

### `needs_ocr` is a work list, not a verdict on the document

`needs_ocr = 1` means *some* page of a document is unreadable; every
`Mixed` document has one by definition. `ocr_page_count` counts those
pages, so `page_count > ocr_page_count` says at least one page carries
text that can be read.

`has_encoding_issues` says some page's fonts do not decode, which gives
mojibake that *looks* like text. It is populated from the detector's per-page reasons
(`suspected_garbled_text`: an Identity-H font with no `ToUnicode`, or a
Type3-only page), **not** from pdf-inspector's own
`has_encoding_issues`. That field is always `false` for us: it is
computed from extracted markdown, and the download step runs
detect-only. Undecodable *fonts* are what we can see without paying for
a conversion; genuinely garbled *text* from a decodable font is not
caught here.

## What the metadata is actually worth

In 20 real documents:

| Column | Populated | Notes |
|---|---|---|
| `title` | 15/20 | Usually good; a few are producer boilerplate. |
| `pdf_id_permanent` | 13/20 | Trailer `/ID[0]`. |
| `author` | 10/20 | See the caveat below. |
| `xmp_document_id` | 3/20 | The reason lineage is a hint, not a key. |
| `content_blake3` | every parseable file | Computed by us — see below. |

The last row is the one to reach for. `content_blake3` is a hash over
the document's *content* — every object reachable from the catalog,
with the Info dictionary, the XMP packet and the trailer `/ID` left
out — so retitling a PDF or letting a tool regenerate its `/ID` moves
`blake3` while `content_blake3` holds. Unlike the producer-supplied
columns above it is present for every file we can parse and cannot be
duplicated by `cp`, which makes it the column that actually answers
"every revision of this document".

It is still a hint. A writer that renumbers objects (Acrobat
"Save As", `qpdf --linearize`, Ghostscript) changes it even though
nothing visual moved, so it splits where it ideally would have merged.
That direction is deliberate — a false split costs a duplicate row,
where a false merge would hide a document — and it is why the primary
key stays `blake3`. `src/ingest/content_hash.rs` has the full account of
what survives and what does not.

**`author` is populated more often than it is meaningful**: some values
are a producer's username or a routing code. The store keeps what the
file says, a long list of authors whole.

## Orphaned documents

`pdf_paths` is truncated and rebuilt every scan whose walk read the
whole tree, so a deleted file disappears on its own. `pdf_documents` is **not** truncated — it is
keyed on content, which has no notion of "no longer present," and
dropping it would lose when the document was first seen
(`pdf_documents_bookkeeping.fetched_at_utc`) and identify again
every document whose path merely moved.

Instead, after a clean walk, a document no `pdf_paths` row names is
deleted with its bookkeeping (`RawDb::prune_unnamed`,
`a_document_no_path_names_goes`). The rows stay in earlier commits, but
HEAD stops recording that the document was once here.

## Inspecting a scan

```sh
bazelisk build //third-party/doltlite:doltlite
dl=bazel-bin/third-party/doltlite/doltlite
db=<root>/pdfs/ingest/entities.doltlite_db

# How much of the corpus is out of reach without OCR?
$dl -readonly $db "SELECT pdf_type, needs_ocr, COUNT(*) FROM pdf_documents
         GROUP BY pdf_type, needs_ocr;"

# Pages, not documents: what an OCR engine would actually have to read,
# and how much we are already getting out of the same files.
$dl -readonly $db "SELECT SUM(ocr_page_count) unreadable,
                SUM(page_count - ocr_page_count) readable
           FROM pdf_documents;"

# Documents with nothing to read in them, and why.
$dl -readonly $db "SELECT pdf_type, has_encoding_issues, COUNT(*) FROM pdf_documents
          WHERE has_encoding_issues = 1 OR page_count <= ocr_page_count
          GROUP BY pdf_type, has_encoding_issues;"

# Duplicates: one document, many locations.
$dl -readonly $db "SELECT blake3, COUNT(*) c, GROUP_CONCAT(id) FROM pdf_paths
         GROUP BY blake3 HAVING c > 1;"

# Every revision of one document, however its metadata changed.
$dl -readonly $db "SELECT blake3, title, doc_modified_at
           FROM pdf_documents
          WHERE content_blake3 = (SELECT content_blake3 FROM pdf_documents
                                   WHERE blake3 = '…')
          ORDER BY doc_modified_at;"

# Which documents in the corpus are metadata-only variants of each other?
$dl -readonly $db "SELECT content_blake3, COUNT(*) c, GROUP_CONCAT(title) FROM pdf_documents
         GROUP BY content_blake3 HAVING c > 1;"

# The producer-supplied lineage, when the file happens to carry it.
$dl -readonly $db "SELECT blake3, title, doc_modified_at, xmp_instance_id
           FROM pdf_documents
          WHERE xmp_document_id = 'uuid:…' ORDER BY doc_modified_at;"
```

## Fixtures

`holodeck/scanned_blueprint.pdf` and
`holodeck/scanned_blueprint_retitled.pdf` are the `content_blake3`
pair: identical page content, different `/Title` and different trailer
`/ID`.

`tests/fixtures/pdf_tng/` is generated by
[`//tests/fixtures/make_pdf_fixtures.py`](/tests/fixtures/make_pdf_fixtures.py)
— hand-built PDF bytes rather than library output, so the files stay
reviewable and byte-deterministic (their blake3s are the provider's
primary keys, so drift there would churn every golden). The generator
lives under `tests/fixtures/` rather than beside this provider because
that is a Python lint root and a provider directory is not — same
reason `make_lightroom_catalog.py` sits there. Regenerate with:

```sh
uv run python tests/fixtures/make_pdf_fixtures.py
```

`engineering/hull_survey.pdf` is the `Mixed` case: one text page and
one image-only page, pinned by `a_mixed_document_renders_its_readable_pages`.

The corpus deliberately includes a byte-identical duplicate pair, a
same-`DocumentID` revision, a metadata-free document, a mixed
text-and-scan document, an image-only page, a truncated file, and a
non-PDF — one per behavior the e2e test asserts.
