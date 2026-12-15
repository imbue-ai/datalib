# Perseus Digital Library (`perseus`)

## Perseus Digital Library

`type = "perseus"` — a public download (`github`). Mirrors TEI
editions of Greek and Latin texts from the Perseus Digital Library.

No credentials. An empty `github` table pulls 13 editions and
translations of Thucydides' *Histories* from PerseusDL's
`canonical-greekLit`; `files` picks others, though only Thucydides is
rendered. Since
it needs nothing of yours, it is a good first sync to check an install
with.

Aligning two editions sentence by sentence uses a pinned
Ancient-Greek-BERT model, about 450 MB, fetched once on first use into
`~/.cache/datalib/models` (or `$XDG_CACHE_HOME/datalib/models`) and
checked against its pinned sha256 on every load.

### Limitations

- **Only Thucydides' *Histories* is rendered.** By default the download
  fetches 13 editions and translations of it (Greek, English, French,
  German, Italian, Latin) and its `__cts__.xml` catalog file. A file
  named in `files` that is not an edition of that work (any name not
  starting `tlg0003.tlg001.`) is downloaded but never becomes a
  document, and nothing says so. Cause: Datalib's implementation (the
  work is fixed in the code). Nothing in the config changes it.
- **Only text inside book / chapter / section divisions is read.** Text
  outside a `<div subtype="section">` (or a chapter with no sections)
  is dropped, as are divisions whose numbers are not whole numbers,
  such as front and back matter. Notes and other markup inside a
  section are read as part of its text, with no structure. Cause:
  Datalib's implementation.
- **Every sync downloads every file again, in full.** The download
  makes no conditional request, so an unchanged file costs the same as
  a new one. Cause: Datalib's implementation.
- **The files come from the `master` branch as it is at sync time, and
  only the newest copy is kept.** There is no store and no history: a
  sync overwrites each file, so an upstream correction replaces the
  earlier text with no record of what changed. Cause: Datalib's
  implementation (Perseus keeps a plain file tree, not a store).
- **A file taken out of `files` is not removed.** It stays in the
  source's folder and is still rendered. Cause: Datalib's
  implementation. Delete the file from `<data_root>/<group>/ingest/` by
  hand.
- **Two files with the same name from different folders overwrite each
  other**, since every file lands in one folder under its base name.
  Cause: Datalib's implementation.
- **A file that fails to download fails the whole step.** The other
  files are still fetched, and the earlier copy of the failed one is
  kept, but the step ends as failed rather than with a problem row.
  Cause: Datalib's implementation (there is no store to hold a problem
  row).
- **The dates on Perseus rows are not real dates.** Each book and
  chapter is given a made-up time in 2026, counting up in reading
  order, so that sorting the grid by date reads the work from the
  start. Cause: Datalib's implementation.
- **Editions are not linked to each other unless asked for.** With
  `alignment_pairs` unset, a chapter in one edition has no edge to the
  same chapter in another; the shared locator (book.chapter.section) in
  each row's title is the only connection. Setting it downloads a pinned Ancient-Greek-BERT model, about
  450 MB, on first use, and makes rendering much slower. Cause:
  Datalib's implementation. `alignment_pairs` (empty unless set) on the
  render step turns it on.
- **The download needs `curl` on the `PATH`.** Cause: Datalib's
  implementation.

### Reading the copy

- **Documents**: one per book (`kind` `Book`, a page with no text that
  the chapters sit under in the source's tree) and one per chapter per edition (`kind`
  `Chapter (<edition id>)`, such as `Chapter (perseus-grc2)`). Each
  section of a chapter is a node of its own, `kind`
  `Section (<edition id>)`. Every node has `source_label` `Perseus`, and
  every document sits under the work, a node of kind `Work` named
  `Thucydides, Histories`; a chapter sits in its edition (kind
  `Edition`) inside the work. No time series, no occurrences.
- **A chapter or section links to the same passage on
  scaife.perseus.org** (`source_url`).
- **Editions are linked to one another only for the pairs in
  `alignment_pairs`**: one edge from a chapter to the same chapter in
  each edition it is paired with, and one per aligned pair of
  sentences. With it unset there are no edges.
- **There is no raw store.** The source's folder,
  `<data_root>/<group>/ingest/`, holds the TEI XML files as downloaded
  (`tlg0003.tlg001.<edition id>.xml`, `__cts__.xml`), and the render
  reads them directly. Read the documents and nodes, or the XML.
- The edition id's last part names the language: `perseus-grc2` is
  Greek (`grc`), `1st1K-eng1` English. Edition titles come from
  `__cts__.xml`.
- `created_at` on these rows is a made-up reading-order stamp, not a
  date.

## The raw store

**Perseus has no raw store and no tables of its own.** Its download
writes plain files, not an `entities.doltlite_db`, which is why it has
no entry in `raw_shapes/current.json`. The source's
`<data_root>/<group>/ingest/` folder holds the TEI XML files fetched
from `https://raw.githubusercontent.com/PerseusDL/canonical-greekLit/refs/heads/master/data/<path>`,
each under its base name. The render step reads that folder, or the
folder its `common.input_path` names, if set.

This heading deliberately has no `(`perseus`)` code span: the check on
`raw_stores.md` fails a source heading whose type has no raw store.

### Is the copy complete?

Perseus keeps no store, so there are no `sync_runs` or owed-record
rows to read. The signals are:

1. **The ingest step's last run.** A run that did not download every
   file fails, naming each file that failed (`N of M perseus files did
   not download`). The app's Manage row and the step's logs show it.
2. **Its `problems.sqlite`.** A file larger than 64 MiB is not
   downloaded and does not fail the run: it is a warning row
   (`over_size_limit`, scope `file:<path>`) in
   `<data_root>/<group>/ingest/problems.sqlite`, a plain SQLite file,
   and any earlier copy of it is kept. The row goes once the file
   downloads.
3. **The files on disk.** Every name in `files` (or in the default
   list) should be in `<data_root>/<group>/ingest/` under its base name.
   A file's modification time is when it was last downloaded.

The render step fails, naming the folder, if the folder holds no
`tlg0003.tlg001.*.xml` file at all.
