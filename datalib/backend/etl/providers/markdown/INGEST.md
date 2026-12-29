# markdown — download

Reads a folder on this machine — an Obsidian vault, a folder of notes —
and stores the text of every `.md` and `.markdown` file under it, one
row per file, keyed by the file's path under the folder, and the bytes
of every image beside them. The options, what the copy leaves out, what
a failed scan leaves, and each table's columns are on the source's page,
[`docs/user/sources/markdown.md`](../../../../../docs/user/sources/markdown.md)
(`datalib-step help markdown`); this file is how the scan works. What
becomes of a note is in
[`../markdown_render/TRANSLATE.md`](../markdown_render/TRANSLATE.md).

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
  that deletes its row from `ingested_files`. For a moved or renamed
  file, the old path's row goes once the new one is stored. With
  `when_deleted_upstream = "keep_local_copy"` the row stays and
  `markdown_deleted_files` names it
  ([`etl/files/README.md`](../../files/README.md) §"When a file is
  deleted"); a moved file's old path still goes.

Folders whose names start with a dot are never opened (`.*/` is always
the first ignore pattern, `MarkdownConfig::scan_ignores`): `.obsidian/`
holds the editor's state, `.trash/` deleted notes, `.git/` and a sync
tool's `.stversions/` old copies. A note found there would be a stale
second copy of one found outside it. `ignore` patterns, a
`.gitignore` inside a git repository and an `.ignore` file are read as
git would read them.

## The store

The two note tables have the usual `_bookkeeping` sidecar;
`markdown_attachments` is a blob edge table (`CasEdgeRow`;
`datalib/backend/blob_store/README.md`).

The image extensions are what Obsidian embeds as a picture. An image is
read, hashed and stored like a note, under the same cursor, and goes
when its file goes; its bytes stay in the blob store, as every blob does
(`datalib/backend/etl/README.md` §"Blob CAS and per-provider edge
tables"). A link to a picture is the picture under the link's path,
stored once.
