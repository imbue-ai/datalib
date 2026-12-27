# `datalib_etl_files` — what changed on disk, for a file-backed source

A source that reads local files asks this crate what changed rather than
walking a folder or re-reading an input itself: `fswalk.rs` walks a tree,
`fingerprint_cache.rs` remembers each file's hash per host, `file_changes_scan.rs`
answers "what is there now and what changed", `file_checkpoint.rs` keeps
what one feed already ingested, and `export_files.rs` finds the files of
an unpacked export (Facebook, LinkedIn). It sits on `datalib_etl`, whose
README has the store rules; a source that never reads a local file does
not link it, so an edit here rebuilds only the sources that do.

## The fingerprint cache is host state, and deliberately not versioned

Every tree-scanning provider keeps a Unison-style cursor so a rescan can skip
hashing a file whose `(mtime, size, ctime, inode, dev)` has not moved. It lives in a
host-local cache rather than in the provider's versioned store:

- **It is host state.** An inode number means nothing on another machine, so
  a branch fetched from elsewhere carries a cursor that cannot match — and
  nothing records which host a cursor came from, so you cannot detect it.
- **Branching it is a category error.** The cursor describes the live
  filesystem, which has no history; rolling a branch back does not un-modify
  the files on disk.
- **It would be half the store**, since the cursor repeats the full path
  as its own primary key
  (`providers/file_inventory/src/ingest/STORAGE_NOTES.md`, decision 3).

It is plain SQLite (via the `doltlite_engine=sqlite` URI parameter, the same
way `datalib_runs::store` opens its file), because losing a cache costs a rehash
rather than correctness, and it needs no commits, no history and no prolly
tree.

Keys are **absolute paths**, so there is one cache per host rather than
per root, and two sources that scan overlapping trees hash a file once.

It lives at `$DATALIB_CACHE_DIR/fingerprints.sqlite`, else under
`$XDG_CACHE_HOME/datalib`, else `~/Library/Caches/datalib` (macOS) or
`~/.cache/datalib`. **A test names its own `DATALIB_CACHE_DIR`**, and
names it in `DATALIB_CHILD_ENV` too, since a runner hands it to a step only
then (`.bazelrc` does that for every bazel test). Under
a bazel test (`TEST_TMPDIR` set, which the processes a test spawns inherit)
`default_cache_path` refuses to fall through to the host's. A test scans a
sandbox path that is gone by the next run, so in the host cache every one
stays as a dead row: one mac measured 191k of them, 94% of its cache. The
fixture pipeline (`tests/fixtures/run_sync_pipeline.py`) keeps its cache
inside the data root it builds.

## Answering "did it change?" for a file-backed source

`file_changes_scan` walks a tree and stats it, reading no file; `file_checkpoint` stores
what one feed already ingested. The split between the cache and the cursor is
the point:

- the **fingerprint cache** is host-wide, shared and unversioned — expensive
  to compute, identical for every consumer, and a description of a machine
  rather than of a history;
- the **cursor** is what *this* source already ingested, and lives in that
  source's own store.

The cache cannot answer "since I last looked" alone, and that is not a gap to
close: it is shared, so another consumer's scan moves it. The question is only
well-posed relative to a particular looker.

```text
let listing = file_changes_scan::list(cache, root, opts, accept).await?;
let prev    = load_cursor(pool, SCOPE).await?;
let changes = listing.changes_since(&prev, |rel| this_feed_reads(rel));
for &f in changes.to_read() {
    let Some(read) = changes.read_if_changed(f).await? else { continue };
    …; record_file(&mut tx, SCOPE, &read.file, found.now()).await?;
}
listing.finish().await?;
```

**A source that reads a whole file gets its hash with its bytes.** A listing
knows a file's hash only where the cache vouches for it, which costs a stat. For
any other file the only way to know whether the bytes moved is to read them, so
the source reads through the listing: one read, hashed as it comes in, and the
hash goes to the cache under the stat taken before the read. A file only
touched comes back `None`, read once and neither parsed nor stamped.
`finish` writes the hashes the reads left, in batches because the cache's
rollback journal makes one write per file slow. `wanted`, in `changes_since`,
says which files are this source's: a file it left out is not one it failed to
read, and a file it named and did not read holds back every deletion, since a
vanished file may have gone there. Most sources read this way.

**A source that needs hashes before it reads calls `file_changes_scan::scan`**, which is
`list` then `Listing::hashed`, hashing on every core. Three reasons to: it never
reads the whole file (`media` reads headers, `email` streams an mbox, `lightroom`,
`chatgpt` and a Takeout archive are zips), the hash is the question (`ReadStamp`,
`signal`), or it decides what to read from the changes (`sms_backup_restore` and
Takeout's Voice feed read every file once a record may have left, so a touched
file must not look rewritten). `Listing::hashed_where` hashes part of a listing,
which is how Voice shares one with the feeds around it.

A warm scan writes nothing to the cache. A row is written only when a file was
hashed.

A scope namespaces cursor rows per `(provider, feed)`, so two feeds can claim
the same file without colliding. Stamping is per file and inside the caller's
transaction, so a crash partway through keeps what landed and re-reads only
the rest. A file stamped again with the same bytes keeps its stamp, so a
source that reads an unchanged file again commits nothing for it.

**A file that is gone takes its records with it.** A source whose rows are
keyed by path (a `.vcf` file is one address book, an `.ics` file one calendar)
reads each file through `read_if_changed_by_path`, which reads a moved file as
new at its new path, then deletes the rows of each path in
`gone_by_path(&read)` and calls `delete_file_stamp` in the same transaction.
The path is removed from the cursor only then, so a crash in between just
retries. `gone_by_path` is empty whenever the walk reported an error, because a
folder that failed to list looks the same as one whose files were deleted.
Report `scan.walk_problems()` to the run's `RunProblems`, so a person learns of
the skipped deletions. Key rows against `scan.given_resolved`, not the configured
path: the scan's paths are resolved, and stripping an unresolved prefix
fails whenever a symlink is in the way.

A source keyed by *content* (SMS backups, Takeout Voice) cannot map
a path to rows, and its files overlap: two exports hold one message. When
`changes.may_have_dropped_records()` (a file removed or rewritten, after a
clean walk) it reads every file, and a run that read every file without a
failure prunes what it did not see (`prune::prune_scope`, then
`prune::delete_owned` for CAS edges) and calls `delete_file_stamps` on the removed paths.
A failed read holds the prune back and reports
`Scan::deletions_held_back`. The read costs a pass over every file, but only
on the run where the input shrank.

A feed whose one file is its whole table (Takeout's Maps reviews, YouTube
subscriptions, …) goes through `file_checkpoint::ingest_snapshot`: a
changed file is upserted and the table pruned to what it lists, in one
transaction. The caller also says whether the rows hold all of the file,
which is stamped with them. A file the parser cannot read as a whole list — no list at
all, or entries none of which it could read — is an error: nothing is
stored or deleted, and the file is not marked read. A file missing from
the scan deletes nothing either: for an export,
a product left out of the request looks exactly like that. Takeout's
folder feeds hold to the same rule one level up (`Scan::any_under`).

**A file as the root is that file.** `scan` of a file walks only that
file's folder, one level deep, and keeps that one name: its `rel` is the
bare file name and its cache key is the one a scan of the folder would
use. A caller that wants a few files side by side — a SQLite file and its
`-wal` — scans the folder with `max_depth: Some(1)` and names them in
`accept`; no folder beside them is opened. The cache read is not
depth-limited: `load_under` still fetches every cached entry under the
folder, which is a database read, not a walk.

**Why content and not `(size, mtime)`.** A cursor on the stat pair
re-ingests a file that was only *touched* (`rsync` without `-t`, a restore
from backup, re-downloading the same export), re-reading and re-parsing the
whole thing though not one byte moved. The cache makes hashing cheap enough
that the cursor can be the content.

**What it does not fix**, because "content hash" invites the wrong assumption:
the cache still decides whether to re-hash from the stat. It compares the
change time as well as Unison's `(mtime, size, inode, dev)`, because ctime
moves on every write and cannot be set back, so an edit whose mtime was put
back (`cp -p`, `touch -r`) is seen (`an_edit_with_its_mtime_put_back_is_seen`).
A second write inside one tick of the filesystem clock moves neither time
and is still invisible, in one place rather than once per provider. So a
scan's hash decides what to skip reading; whoever stores bytes names them by
the hash of what it read (`etl/README.md` §"Blob CAS and per-provider edge
tables"). A chmod or an xattr write also moves ctime, and costs a re-hash.
The cache file carries its shape in `user_version`; one in another shape is
dropped and refilled.

**Some files must not be read at all.** A macOS file evicted to iCloud is
"dataless": it has a size and an mtime, and reading one byte silently pulls
the whole thing back over the network. Only the stat can see that, so
`list_with` takes a veto consulted after the stat and before any read. A
refused file is absent from `files` and leaves the cache untouched, so
nothing later mistakes "we declined to look" for "we looked and it was empty".
It is listed in `present_unread`, as is a file over `max_bytes`: both are
there, so a source keyed by path keeps their rows, and `changes_since`
does not count them as removed.

**A file over `max_bytes`** is in `over_max_bytes` too.
`Scan::report_problems` makes it a `<name>:<path>` warning
(`Reason::OverSizeLimit`), which is how a person learns of a file no scan has
ever read, since it has no row to keep. The warning is deleted on the run
in which the file is read, or is gone: the file shrank, the limit rose or
the file was deleted.

**A file the walk found and could not open** (a mode that will not let us
read it) is there too: it goes in `present_unread` and in `unreadable`, not
in `errors`. A walk error says the walk may have missed paths, so it holds
back every deletion under the root; one unopenable file says nothing about
any other path. `Scan::report_problems` makes it a `<name>:<path>`
row beside the walk's `listing:<name>` row, and the row is deleted on the
run in which the file opens. A source that deletes only after reading
every file still holds back while one is unread, since that file may hold
anything.

## Why every scan still stats every file

The walk lists folders on every core and takes each file's stat with its
folder's listing where the platform can (`getattrlistbulk` on macOS). Measured
on 1.2M files in 13.6k folders, warm: about 13s one stat at a time on one core,
2.85s this way. Skipping the listing of an unchanged folder, as `file_inventory`'s walker
does, saves almost nothing here: the listing is the cheap part, and a folder's
mtime does not move when a file in it is written in place, so its files still
need their stats. Asking macOS what changed instead would skip those stats, and
`//datalib/backend/fsevents_facts:fsevents_facts_test` holds what stands in the
way: a file held open is not reported until it closes, and a burst of changes
can lose events without saying so.

The walk follows the same `.gitignore` and `.ignore` rules as the `ignore`
crate, which it uses to parse them, and a test holds it to that crate's answer.

## Skipping a whole read

Most file-backed sources read all of their input or none of it (a
local source may re-read everything; it keeps no per-file cursor of
its own). For those, `read_stamp::ReadStamp` is the whole question:
the scan's files, each with its hash, kept in `ingested_files` under
the source's scope, and the settings the read depends on (a label
filter, an account name), kept as the source wrote them in
`read_settings` under the same scope (`READ_SETTINGS_DDL`, which a
store that uses it declares). `is_current` says whether the
last complete read saw exactly that; `record` writes it, and is called
only after a read that finished cleanly: not stopped, no file it could
not read, no record it could not parse. A scan with a walk error or an
unreadable file makes no stamp, so it never matches. Leaving a setting
out of the stamp is the bug to watch for: a widened filter would then
never read the unchanged file again.

The `email` mbox mode and a Gmail source's Takeout use it. The
`chatgpt` export keeps an equivalent of its own, and `google_takeout`
stamps its parts per feed, so turning a feed off does not count as a
change.

## A folder indexed in place

`in_place` is the whole download of a source whose files stay the person's
own: it lists the folder, hands each file it has not met to the source to
read, and keeps what the source says of it. `pdf` and `gpx` are on it. A
source gives it a table name's prefix, a way to tell its files by their path,
and a function from bytes to one row (`InPlace::Content`), and gets these:

| table | what it holds |
|---|---|
| the source's own | one row for each distinct content, by the hash of its bytes |
| `<p>_paths` | each file in the folder, and the hash of its bytes |
| `<p>_scan_meta` | the folder scanned |
| `<p>_deleted_files` | each file that is gone and kept |
| `<p>_copies` | which files' bytes are in the blob store |

- **A content is read once**, and never again while a path has it. A file
  that would not read is tried again every scan.
- **Files are read on every core**, about `InPlace::BYTES_AT_ONCE` of them
  together, and two copies met together are both read. A source whose parser
  can take far more memory than the file is long says 0, for one at a time.
- **A path is named by the bytes that were read**, not by the hash the
  scan's cache gave, which only decides whether to look.
- **Copies are made only for a source that keeps deleted files**, and go
  when the setting does or when nothing names them.
- **A scan commits at its end.** One that is killed leaves the store as the
  scan before left it.

The render reads the tables through `datalib_etl_doc_common::in_place`,
which says where a content's bytes are now: in the folder, or for a deleted
file, in the blob store.

`markdown` and `media` are not on it. A note is its path and not its bytes,
and its text is kept; a media library is read in passes over files too large
to hold, and is never copied.

## When a file is deleted

A complete scan that does not find a file deletes what was kept of it, or
with `when_deleted_upstream = "keep_local_copy"` keeps it and marks it
([`deleted_upstream.md`](/docs/dev/deleted_upstream.md)). `in_place` does
this for its sources. A source that keeps its rows by path calls
`deleted_files::settle`, which is given what was marked, what is there and
what is gone, and says which rows to mark, unmark and delete. The same rules
hold for both:

- **Bytes that are in the folder under another path were moved**, so the old
  path is deleted and not marked.
- **A scan that could not read part of the folder deletes and marks
  nothing.**
- **A mark is made once** and keeps its time until the file is back or the
  setting is turned off, which deletes everything marked at the next
  complete scan.

## An export as it was sent

`archive` reads an export left as its `.zip` or `.tgz` parts, without
unpacking it: `parts_at` says whether a configured path is one (a
single part, or a folder holding the parts of one export, by Google
Takeout's part names; parts of two exports are refused), and
`for_each_entry` hands over each file of a part with its name, size and
a reader. An entry nobody reads is skipped (a zip) or read past (a
`.tgz`). `safe_rel` refuses an entry name that would resolve to a
path outside the folder it is unpacked into. `google_takeout` unpacks
the entries its feeds read into a temporary folder; the `email` source
streams a Takeout's `.mbox` entries straight into its reader.

## An export can be made by anyone

A person may be handed an export, or unpack one they did not make. So a
source that reads one assumes its contents are hostile, however it reads
them. A person's own live folder (a tree of PDFs, a Claude Code projects
folder) is not an export: a link there is one they made, a link to a file
is that file, and [`fswalk::walk_files`] says so.

**A link in an export is not followed**, to a file or to a folder. It could
read anything on the machine into the store, and one back to a folder above
it would have the walk go round. `ExportFiles::walk` puts a link in
`errors`, and `ScanOptions { links: Links::Refused, .. }` makes it a walk
error, so the person sees a problem row saying which, and because what it
stood for was not seen, nothing is deleted that run. A reader that stops at
an export it cannot see whole takes `ExportFiles::walk_whole`. A file an
export holds at a fixed name (WhatsApp's `Databases/msgstore.db.crypt15`, a
Signal snapshot's `main`) is checked part by part with
`export_files::refuse_links_below` before it is opened. The path a
person configured is theirs to choose, and may itself be a link. A tree bazel
stages is all links, so a test copies its fixture first, as a person's
unpacked export is real files.

**A name from inside an export is never joined to a path and opened.** A
record's `uri` is the export's own text. Look it up in the walk
(`ExportFiles::file`): what the walk did not find is not in the export,
however the name is spelled. Checking the name for `..` is not enough; it
says nothing about the links on the way.

**A compressed file is counted as it comes out**, by
`datalib_etl::expansion::Allowance`, because what an archive says about its
own sizes may be false, and entries may share their compressed bytes. One
archive may expand to 200 times its own size, or 256 MiB if that is more, and
hold 5,000,000 entries. `Allowance::read_all` also takes the most of one entry
a reader will hold in memory, since a part the allowance lets through can
still be more than a machine has. A real archive that is refused is one more
step for the person: the message says to unpack it and point the source at
the folder, where a file can be no larger than it takes up on disk.
