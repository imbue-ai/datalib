# File inventory (`file_inventory`)

## File inventory (Local)

`type = "file_inventory"` — any directory tree on disk (`fswalk.path`).
Keeps a record of every entry — path, kind, size, blake3 hash;
download-only, nothing is rendered.

Nothing but a path. The scan is incremental, keyed on mtime, size and
inode, so a rescan of a big tree is fast, and it stays read-only
against its input unless you turn `stamp` on. Query the record in the
source's raw store.

### Limitations

- **The copy records what each entry is, not when it changed or who owns it.** A row holds the path, whether it is a file or a symbolic link, its size and a hash of its bytes; there is no modified time, creation time, permission, owner or extended attribute. Cause: Datalib's own implementation (the `files` and `dirs` tables have no such columns; the walk reads those values only to decide whether to re-hash a file). Nothing in the config changes it. The commit history of the store is the only record of when a scan saw a change.
- **Only regular files, folders and symbolic links are recorded.** Sockets, named pipes and device files are skipped without a problem row. Cause: Datalib's own implementation. Nothing changes it.
- **Symbolic links are not followed.** A link is one `files` row with `kind = 'symlink'`; its `symlink_target` is the link's text, its `size` is the length of that text, and its `blake3` hashes the text, not the file it points to. Cause: Datalib's own implementation. Nothing changes it.
- **Hidden files and folders are included.** Unlike the `markdown` source, a name starting with a dot (`.git`, `.DS_Store`) is recorded like any other. The only thing left out by default is the options file `.file_inventory.toml` itself. To leave entries out, list gitignore-style patterns under `ignore` in a `.file_inventory.toml` in the scanned folder (none by default).
- **The scan follows folders onto other disks.** A folder that is a mount point of another volume is walked like any other folder, so a tree that contains a mounted disk records that disk too. Cause: Datalib's own implementation (the walk has no same-device check). Nothing in the config changes it; an `ignore` pattern for the mount point leaves it out.
- **A file or folder whose name is not valid UTF-8 is not recorded.** It becomes an error row in `problems` instead. Cause: Datalib's own implementation (every row is keyed by its path as text). Nothing changes it.
- **Making an `ignore` rule narrower does not bring the newly allowed entries back until their folder changes.** If you remove a pattern from an existing `.file_inventory.toml`, the files it used to hide stay missing from the copy, with no error, until something is added to, removed from or renamed in the folder that holds them. A pattern that is added takes effect on the next scan. Cause: Datalib's own implementation, a known bug pinned by a test (an unchanged folder's list of children is taken from this computer's cache of the last scan). Touching the folder, or deleting the cache file (below), makes the next scan list it again.
- **A pattern in a nested `.file_inventory.toml` is matched from the scan root, not from its own folder.** It applies only inside the folder whose file names it, and an unanchored pattern such as `*.tmp` works as expected there. A pattern with a `/` in it (`/raw/`, `drafts/old`) names a path from the scan root, so written in `photos/.file_inventory.toml` it does not match `photos/raw/`. Cause: Datalib's own implementation, a deliberate simplification of gitignore. Write the path from the scan root (`/photos/raw/`).
- **Deletions are noticed on the next scan, and the row is gone from the current copy.** Every scan walks the whole tree and deletes the rows of entries it did not find. There is no `when_deleted_upstream` option; the deleted row is still readable in the store's earlier commits. Cause: Datalib's own implementation. 
- **An entry that could not be read keeps its last row.** A folder that will not list, or a file that will not open, keeps the row (and, for a folder, every row under it) that the last successful scan wrote, so the copy can be stale there. Each such entry has an error row in `problems`. The sizes and folder hashes of the folders above it are computed without it, so they disagree with its kept row. Cause: Datalib's own implementation, deliberate (otherwise an unreadable folder would look emptied).
- **An unchanged file is not re-read; its hash is taken from this computer's cache.** A file whose size, modified time, change time, inode and device all match the last scan keeps its old hash. The cache is a plain SQLite file outside the data root (`fingerprints.sqlite` under `$DATALIB_CACHE_DIR`, else `$XDG_CACHE_HOME/datalib/`, else `~/Library/Caches/datalib/` on a Mac or `~/.cache/datalib/` elsewhere), shared by the `file_inventory`, `media` and `pdf` sources on this computer. Resetting the step does not clear it. Cause: Datalib's own implementation. Deleting the cache file makes the next scan re-hash every file.
- **A first scan reads every byte of every file.** The scan hashes the full contents of each file it has not seen before, so a first scan of a large disk takes as long as reading the disk. Later scans read only files whose size or times moved. Cause: Datalib's own implementation.
- **A scan cannot be stopped part way, and a scan that is killed keeps nothing.** The walk does not check for a stop request, and the store is committed once, at the end. A scan killed before it finishes leaves the copy as the previous scan left it. Cause: Datalib's own implementation. Nothing changes it.
- **`since` has no effect.** Every scan covers the whole tree, whatever its files' dates. Cause: Datalib's own implementation.
- **`scan_meta.case_sensitive` and `scan_meta.inode_stable` are guesses, not measurements.** `case_sensitive` is 0 on macOS and 1 everywhere else, whatever the volume is formatted as; `inode_stable` is always 1. Cause: Datalib's own implementation (marked as a heuristic in the code). Don't rely on either column.
- **With `stamp = true`, the scan writes into the folder it reads.** Each folder whose `.file_inventory.toml` (or a parent's) sets `stamp_me_with_uuid = true` gets an `[identity]` table with a new id written into that file, which rewrites the file and drops any comments in it. Off unless `stamp` is set (false by default). Copying a stamped folder copies its id, so two folders can carry the same `identity_uuid`.

### Reading the copy

`file_inventory` renders no documents and has no nodes; the Manage screen counts its files. Everything is in the raw store, `<data_root>/<group id>/ingest/entities.doltlite_db`: `files` has one row per file or symbolic link, `dirs` one per folder (the scan root is the row whose `id` is the empty string), and `scan_meta` one row naming the root that was scanned.

- **An `id` is a path relative to the scan root**, with `/` between parts and no leading `/`. The absolute path is `scan_meta.abs_path || '/' || id`.
- **`blake3` is 32 raw bytes, not text.** Compare it as is, or show it with `hex(blake3)`, which prints uppercase hex; `lower(hex(blake3))` matches the hashes other sources store as text.
- **A folder's `blake3` covers everything below it**, by name, kind and content, so two folders with equal `blake3` hold identical trees, even under different names. Its `size` and `entries` count everything below it, not only its direct children.
- **What changed in the last scan** is the store's diff between its last two commits (`dolt_diff_dirs('HEAD^1', 'HEAD')`, then `dolt_diff_files`). A scan that found nothing changed makes no commit, so the newest commit's date is when something last changed, not when the tree was last scanned.

## The raw store

`file_inventory` keeps no upstream payload: there is no `payload` column on any table. Each row is what the scan learned from the filesystem for one entry under the scan root (`fswalk.path`): its path, kind, size and the blake3 hash of its contents. The store has no `blobs.sqlite`; it hashes bytes and never stores them.

Every scan walks the whole tree, rewrites a row for each entry it finds and deletes the rows of entries it did not find. Rewriting an unchanged row is no change to the store, so each commit is exactly what changed on disk since the last scan, besides the scan's own `sync_runs` row, and a scan of an unchanged tree commits only that row. `files`, `dirs` and `scan_meta` hold the tree as of the last scan; earlier states are earlier commits.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a file or symbolic link's path under the scan root | `files.id` |
| a folder's path under the scan root | `dirs.id`; the root itself is `''` |
| the scan root's absolute path | `scan_meta.abs_path` |
| the source's id (its group) | `scan_meta.id` |
| a folder's breadcrumb id from its `.file_inventory.toml` | `dirs.identity_uuid` |
| a file's blake3 hash, as lowercase hex | `lower(hex(files.blake3))` |

**Files with the same contents** (the same bytes under two or more paths):

```sql
SELECT lower(hex(blake3)) AS blake3, size_bytes, count(*) AS copies,
       group_concat(id, ' | ') AS paths
  FROM files
 WHERE kind = 'file'
 GROUP BY blake3
HAVING count(*) > 1
 ORDER BY size_bytes * (count(*) - 1) DESC
 LIMIT 20;
```

**The largest folders**, by the bytes of everything below them:

```sql
SELECT id, size_bytes, entries FROM dirs ORDER BY size_bytes DESC LIMIT 20;
```

**Folders that are exact copies of each other** (the same tree, by contents and names):

```sql
SELECT lower(hex(blake3)) AS tree_hash, size_bytes, entries, group_concat(id, ' | ') AS folders
  FROM dirs
 WHERE entries > 0
 GROUP BY blake3
HAVING count(*) > 1
 ORDER BY size_bytes DESC;
```

**Folders that claim the same breadcrumb id**, which happens when a stamped folder was copied:

```sql
SELECT identity_uuid, count(*) AS n, group_concat(id, ' | ') AS folders
  FROM dirs
 WHERE identity_uuid IS NOT NULL
 GROUP BY identity_uuid
HAVING count(*) > 1;
```

**What the last scan changed**, folders first. Each folder row names a folder that anything changed under:

```sql
SELECT diff_type, from_id, to_id, to_entries, to_size_bytes
  FROM dolt_diff_dirs('HEAD^1', 'HEAD');
```

### Is the copy complete?

`file_inventory` keeps no record of anything owed: every scan walks the whole tree, so the copy is complete as of the last scan except for the entries that scan could not read. Each of those is one row in `problems`, keyed `files:<path>` or `dirs:<path>`, and the row is replaced by the next scan's verdict (it goes once the entry reads):

```sql
SELECT scope_key, sample, changed_at_utc
  FROM problems
 WHERE scope_key LIKE 'record:%'
 ORDER BY scope_key;
```

The `sample` says what failed: `readdir: …` (a folder that would not list: its old rows, and every row under it, are kept from the last scan that read it), `stat: …`, `hash: …` or `read_link: …` (an entry whose old row is kept), `the name is not UTF-8, …` (an entry not recorded at all), `… did not parse, so it was not applied` (a `.file_inventory.toml` whose `ignore` rules were not used, so entries it meant to hide may be in the copy), or `could not stamp: …`.

The newest `sync_runs` row says when the last scan ran and how it ended. A scan commits once, at its end, and the newest commit of the branch `datalib_content` (`SELECT date, message FROM dolt_log('datalib_content') LIMIT 1`) is the last scan that changed something; its message starts `download <source id>: entries=… errors=…`. A scan that was killed leaves no commit, no `sync_runs` row and no `problems` rows.

### `files`

One row per file or symbolic link under the scan root that no `ignore` pattern hides.

| column | what it holds |
|---|---|
| `id` | its path relative to the scan root, `/`-separated |
| `kind` | `file` or `symlink` |
| `size_bytes` | a file's size in bytes; for a symbolic link, the length in bytes of its target text |
| `blake3` | the blake3 hash of a file's contents, or of a link's target text, as 32 raw bytes |
| `symlink_target` | a symbolic link's target, as the link spells it (not resolved); NULL for a file |

### `dirs`

One row per folder under the scan root, and one for the root itself.

| column | what it holds |
|---|---|
| `id` | its path relative to the scan root; `''` for the root |
| `size_bytes` | the bytes of every file and symbolic link below it, at any depth |
| `entries` | how many files, symbolic links and folders are below it, at any depth, itself not counted |
| `blake3` | a hash over its direct children's names, kinds and hashes, as 32 raw bytes, so it changes when anything below it changes and is the same for two identical trees |
| `identity_uuid` | the id in its own `.file_inventory.toml`'s `[identity]` table, when it has one; NULL otherwise |

### `scan_meta`

One row: the root this source scans. Rows left by another source's id are deleted at each scan.

| column | what it holds |
|---|---|
| `id` | the source's id |
| `abs_path` | the absolute path of the scan root, with symbolic links in it resolved |
| `os` | the operating system the scan ran on (`macos`, `linux`, …) |
| `case_sensitive` | 0 on macOS, 1 elsewhere; a guess, not a check of the volume |
| `inode_stable` | always 1; not measured |
| `options_fingerprint` | a hash of the `ignore` patterns and `stamp_me_with_uuid` setting in the root's own `.file_inventory.toml` |
| `scanner_version` | the version of the scanner that wrote the row |

`scan_meta_bookkeeping.fetched_at_utc` is when this source's root was first scanned; later scans do not change it.
