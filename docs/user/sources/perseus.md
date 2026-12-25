# Perseus Digital Library (`perseus`)

## Perseus Digital Library

`type = "perseus"` — a public download (`github`), or a folder of files
you have (`fswalk`). Mirrors TEI editions of Greek and Latin texts from
the Perseus Digital Library.

No credentials. An empty `github` table pulls 13 editions and
translations of Thucydides' *Histories* (Greek, English, French,
German, Italian, Latin) and its `__cts__.xml` catalog file from
PerseusDL's `canonical-greekLit`; `files` picks others. Since
it needs nothing of yours, it is a good first sync to check an install
with.

`fswalk.path` names a folder instead: every `.xml` file right in it is
read, under the name PerseusDL gives it
(`tlg0003.tlg001.perseus-grc2.xml`), and none in a folder inside it.

`alignment_pairs` on the render step (empty unless set) names pairs of
editions to align sentence by sentence. Aligning uses a pinned
Ancient-Greek-BERT model, about 450 MB, fetched once on first use into
`~/.cache/datalib/models` (or `$XDG_CACHE_HOME/datalib/models`) and
checked against its pinned sha256 on every load.

### Limitations

- **Only Thucydides' *Histories* is rendered.** A file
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
- **The files come from the `master` branch as it is at sync time.** An
  upstream correction replaces the earlier text; what it was is in the raw
  store's history. Cause: Datalib's implementation.
- **A file taken out of `files` is not removed.** The raw store keeps it
  and it is still rendered. Cause: Datalib's implementation. (One taken
  out of an `fswalk` folder is removed.)
- **Two files with the same name from different folders overwrite each
  other**, since a file is kept under its base name alone.
  Cause: Datalib's implementation.
- **The dates on Perseus rows are not real dates.** Each book and
  chapter is given a made-up `created_at` in 2026, counting up in reading
  order, so that sorting the grid by date reads the work from the
  start. Cause: Datalib's implementation.
- **Editions are not linked to each other unless asked for.** With
  `alignment_pairs` unset, a chapter in one edition has no edge to the
  same chapter in another; the shared locator (book.chapter.section) in
  each row's title is the only connection. Setting it makes rendering
  much slower. Cause: Datalib's implementation.
- **The download needs `curl` on the `PATH`.** Cause: Datalib's
  implementation.

### Reading the copy

- **Documents**: one per book (`kind` `Book`, a page with no text that
  the chapters sit under in the source's tree) and one per chapter per edition (`kind`
  `Chapter`). Each section of a chapter is a node of its own, `kind`
  `Section`.
  Every node has `source_label` `Perseus`, and
  every document sits under the work, a node of kind `Work` named
  `Thucydides, Histories`; a chapter sits in its edition (kind
  `Edition`) inside the work. No time series, no occurrences.
- **A chapter or section links to the same passage on
  scaife.perseus.org** (`source_url`).
- **Editions are linked to one another only for the pairs in
  `alignment_pairs`**: one edge from a chapter to the same chapter in
  each edition it is paired with, and one per aligned pair of
  sentences.
- The edition id's last part names the language: `perseus-grc2` is
  Greek (`grc`), `1st1K-eng1` English. Edition titles come from
  `__cts__.xml`.

## The raw store

Each file is kept whole, as Perseus published it, its bytes in
`blobs.sqlite` beside the store.

A build before this one kept the XML files themselves in `ingest/`. The
next sync takes them into the store and deletes them.

### Is the copy complete?

Every name in `files` (or in the default list) should be a `name` in
`perseus_files`. What did not come is in the store's `problems` table,
under `perseus_files:<name>`: `fetch_failed` for one that did not
download, and `over_size_limit` for one larger than 64 MiB. The row held
of it before stays, and the problem goes when the file comes. A run in
which no file came at all fails.

### `perseus_files`

One row per TEI file, `__cts__.xml` among them.

| column | what it holds |
|---|---|
| `id` | `#<name>` |
| `owner_id` | always empty |
| `name` | the file's base name, `tlg0003.tlg001.<edition id>.xml` |
| `blake3` | the hash its bytes are stored under in `blobs.sqlite` |
