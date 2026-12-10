# markdown — download

Reads a folder on this machine — an Obsidian vault, a folder of notes —
and stores the text of every `.md` and `.markdown` file under it, one
row per file, keyed by the file's path under the folder, and the bytes
of every image beside them, so a note can show the images it embeds. No account and
no credentials: the config is `fswalk.path`. Turning a note into a page
is the render step's job ([`../markdown_render/TRANSLATE.md`](../markdown_render/TRANSLATE.md)).

## What one run does, and what the next costs

The scan is [`file_changes_scan`](../../files/README.md#answering-did-it-change-for-a-file-backed-source)
with a per-path cursor (`ingested_files`, scope `markdown/files`):

- **An unchanged file costs a `stat`.** The host's fingerprint cache
  vouches for its hash, the cursor says this source already stored that
  hash, and nothing is read. A second scan of an unchanged folder
  commits only its `sync_runs` row
  (`a_second_scan_of_an_unchanged_folder_commits_only_its_run` in
  `tests/markdown_e2e.rs`).
- **A file whose stat moved is read once**, hashed as it is read. If
  the bytes are what the cursor holds (a `touch`, a sync tool rewriting
  the same text) nothing is written. Otherwise its row is written and
  the file stamped, in one transaction.
- **A file that is gone takes its note with it**, in the transaction
  that deletes its row from `ingested_files`. A moved or renamed file
  is a new row at its new path; the old path's row goes once the new
  one is stored. Nothing is deleted after a walk that reported an
  error, or while a file that changed could not be read, since a
  vanished note may be where it went.

Folders whose names start with a dot are never opened (`.*/` is always
the first ignore pattern, `MarkdownConfig::scan_ignores`): `.obsidian/`
holds the editor's state, `.trash/` deleted notes, `.git/` and a sync
tool's `.stversions/` old copies. A note found there would be a stale
second copy of one found outside it. `ignore` adds gitignore-shaped
patterns. A `.gitignore` inside a git repository counts as git would
read it, and so does an `.ignore` file anywhere in the tree.

## The store

| table | key | holds |
|---|---|---|
| `markdown_files` | the path under the folder, slash-separated (`Bridge/Warp core.md`) | `blake3` and `size` of the bytes read, `modified_at` (the file's mtime, ending `Z`: a filesystem stamp names no clock), and `text`, the whole file |
| `markdown_scan_meta` | the source's id | `abs_root`, the folder as the config names it, `~` expanded; render builds the link to each note's file from it: `file://` for an absolute folder, `datalib:file/` for one named relative to the library |
| `markdown_attachments` | `<folder>#<path>` | an image's path under the folder (`name`), its folder (`owner_id`) and the `blake3` its bytes are under in `blobs.sqlite`, the blob store beside this one |
| `ingested_files` | `(scope, rel_path)` | the cursor: each file's hash when it was last stored |

The two note tables have the usual `_bookkeeping` sidecar;
`markdown_attachments` is a blob edge table (`CasEdgeRow`), so a page
reaches an image at its key,
`/data/<group>/ingest/ref/markdown_attachments/<path>`
(`datalib/backend/blob_store/README.md`).

An image is a file whose name ends `.png`, `.jpg`, `.jpeg`, `.gif`,
`.webp`, `.avif`, `.bmp` or `.svg`, in any case: what Obsidian embeds as
a picture. It is read, hashed and stored like a note, under the same
cursor, and goes when its file goes; its bytes stay in the blob store,
as every blob does (`datalib/backend/etl/README.md` §"Blob CAS and
per-provider edge tables"). A link to a picture is the picture under
the link's path, stored once.

The note's text is in the store, not read from disk at render time, so
the store's history holds every version a sync read, including notes
since deleted from the folder.

## When part of a scan fails

- **A walk error** (a folder that will not list) is a `listing:files`
  row, and that scan deletes nothing.
- **A file over `max_bytes`** (16 MiB unless set) is not read and is a
  `files:<path>` warning; it keeps whatever row an earlier scan
  stored for it.
- **A file that will not open** is `files:<path>`; it is not
  stamped, so every scan tries it again, and the scan that reads it
  clears the row.
- **A file that is not UTF-8** is stored with each byte that is not
  replaced by U+FFFD, and a `ingested_files:markdown/files:<path>` row saying from
  which byte. The row stays until the file changes.

## What it does not do

- It does not follow Obsidian's links (`[[Note]]`), embeds (`![[x]]`)
  or tags into anything structured: they stay as the text of the note.
- It does not read attachments other than images (PDFs, audio) beside
  the notes; point a `pdf` source at the same folder for those. A
  `media` source over the same folder keeps a second copy of the images.
- It does not store an image outside the folder (`../elsewhere.png`, an
  absolute path) or on the web (`https:`): a note's link to one is left
  as written, the app does not show it, and search does not see it.
- A folder is not yet a container a person can browse by; where a note
  is filed is its `source_path`.

## Inspecting a scan

`datalib-doltlite` reads the store; stock `sqlite3` cannot open a
`.doltlite_db`, but `datalib-doltlite -readonly <store>.doltlite_db .dump
| sqlite3 out.sqlite` turns it into a plain SQLite file.

```sh
datalib-doltlite -readonly <root>/<source>/ingest/entities.doltlite_db \
  "SELECT id, size_bytes, modified_at FROM markdown_files ORDER BY modified_at DESC LIMIT 20"
datalib-doltlite -readonly <root>/<source>/ingest/entities.doltlite_db \
  "SELECT scope_key, sample FROM problems"
```
