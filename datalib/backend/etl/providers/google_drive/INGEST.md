# `google_drive` — how the download works

A backup of a Google account's Docs, Sheets and Slides. The store keeps
each file in Google's own native form at every version a run saw. Beside
it are the file's comments, its revision list and the images it shows,
and, when the config asks, an export LibreOffice can open (`exports`,
`revision_exports`, both off by default). The Docs, Sheets and decks render to markdown
([`../google_drive_render/TRANSLATE.md`](../google_drive_render/TRANSLATE.md)).
Why it is shaped this way, what Google offers and what is still to come:
[`docs/dev/plans/google_drive.md`](../../../../../docs/dev/plans/google_drive.md).

## Where it comes from

Four Google APIs, each signed by its own latchkey built-in service, all
signed in as the same account:

| host | service | what for |
|---|---|---|
| `www.googleapis.com/drive/v3` | `google-drive` (any of the four also signs `files`) | the listing, revisions, comments, exports |
| `docs.googleapis.com` | `google-docs` | a Doc's native JSON |
| `sheets.googleapis.com` | `google-sheets` | a Sheet's native JSON |
| `slides.googleapis.com` | `google-slides` | a deck's native JSON |

Image links in the native JSON (`docs.google.com/*-images-rt/…`) are
signed by Google for about 30 minutes and go out as plain `curl`
(`api::req_signed`). Google signs them afresh on every read, so they are
taken out of the JSON that is stored (`shape::take_image_links`). The
image bytes, which do not change, are stored by where each link was.
An image larger than one plain request takes (1 GiB) is left out: its
part has no bytes, the rest of the capture is kept, and a warning on the
file says how many were left out. So is an image whose link is not
https on `docs.google.com` or `googleusercontent.com`, written exactly
as it parses (`datalib_etl_web::google::is_google_image_link`): it is
never asked for, and the warning names its scheme, host and path.

A refusal from one service (latchkey has no sign-in for it, the token
lacks a scope, or the API is off for the OAuth project) ends that kind
only. The others still run, and the refused kind is a `phase:` problem
naming the service to sign in to again. Each kind's owed files are
therefore fetched by an `owed::drain` loop of their own, and the kinds'
loops run at the same time.

## What one run does

1. **List.** `files.list` over the configured kinds, not trashed, shared
   drives included, 1,000 a page (`api::list_url`). With `file_ids` set,
   one `files.get` per named file instead; a missing one is a config
   problem (`file_ids:<id>`).
   Then where the files sit, which is what the render puts each Doc
   under (`list_places`):
   - every folder not trashed, whoever owns it and whatever the config
     names, 1,000 a page, with only `id, name, parents, driveId`
     (`api::folders_url`);
   - My Drive's root, which no listing names (`files/root`);
   - the shared drives, by `drives.list`. A shared drive's root folder
     has the drive's id, so that is the parent its top folders name;
   - every shortcut not trashed, 1,000 a page, with only `id, parents,
     shortcutDetails(targetId)` (`api::shortcuts_url`). Since September
     2020 Drive puts a file in one folder only, and a shortcut is how a
     person keeps it in a second. Drive cannot be asked for only the
     shortcuts to Docs, Sheets and decks, so shortcuts to folders and to
     other files come too, and are counted and kept nowhere. The others
     are kept on the `file_parents` row of the file they point at
     (`shape::shortcuts_by_target`), so a shortcut deleted upstream is
     gone from it on the next run. A shortcut listing cut short would
     take files out of the folders its missing pages put them in, so
     that run writes no `file_parents` row at all, and says so in a
     `listing:shortcuts` problem.

   All three, and each listed file's `parents`, are upserted in one
   transaction every run (`db::store_places`). The listing is the
   content, so nothing is owed: an unchanged folder is a no-op write, a
   rename or a move lands on the next run, and a listing that fails
   partway keeps what came, with a `listing:folders` or `listing:drives`
   problem.
2. **Owe.** A file is owed when `files_bookkeeping.held_version` is not
   the `version` the listing names (`owed::owed`). Drive's `version`
   goes up on every change to the file.
3. **Capture.** Up to four files of each kind are fetched at once
   (`Captures::capture`). Each fetch reads the first three of these
   together, then the images, six at a time. All of it shares the
   source's request slots (`download_params.maximum_requests_at_once`,
   8 unless set), so the run never has more than that out at once:
   - the revision list, paged, unless the account may only comment
     (`capabilities.canReadRevisions = false`), when Drive lists none.
     It is listed twice, and every revision either listing named is
     kept: Drive leaves a file's first revision out of some listings,
     the first after a quiet spell above all, and of one Sheet 9 of 12
     made in a row. So both can miss it, and a later capture then adds
     it; the live bake passes over that one row
     (`datalib_store_diff::content::UPSTREAM_LEAVES_OUT`). A file whose
     two listings disagreed is logged and counted in
     `revision_listings_disagreed`;
   - the comments, paged, with `includeDeleted=true`;
   - the native JSON, gzipped, as Google sent it less its image links
     and its `revisionId`, which go in the capture's sidecar
     (`volatile_payload`). Docs and Slides name a `revisionId`, and one
     unedited Doc's alternated between two values, hours or minutes
     apart, with the rest of the JSON the same to the byte. A Doc comes
     with its suggestions inline, unless the account may only view it
     (`capabilities.canComment = false`): the Docs API refuses a
     viewer's suggestions with a 403, so that Doc is asked for in
     Google's default mode, which leaves them out. The stored JSON's
     `suggestionsViewMode` says which it got (`SUGGESTIONS_INLINE` or
     `PREVIEW_WITHOUT_SUGGESTIONS`);
   - every image link in it, once per distinct URL, six at a time,
     stored with the type its response names. An image a stored capture
     of the same file already holds at the same place, under a native
     JSON naming the same `revisionId`, is not fetched again: the new capture's
     part names the held blob, and the run counts it in `images_held`.
     Google signs each link afresh on every read, so only the revision
     can say the image is unchanged; when Google names the same revision
     another way, the images are fetched again. Drive moves a file's `version`
     with nothing in it edited: in one sync of a real account, 5 of the
     6 files owed were shared with it and came back byte-identical,
     and fetching the 152 images of the three decks among them took
     most of the run's minute. Sheets have no `revisionId`, so a
     Sheet's images are always fetched;
   - one export per format `exports` names for the file's kind: a list
     for every kind, `[]` for none, or a table per kind. None is asked
     for when the owner has turned off download for those who may not
     edit (`capabilities.canDownload = false`): Drive refuses every
     export of that file (`cannotExportFile`).

   Each part's bytes go into the CAS as soon as they arrive, and the
   capture keeps only their hashes (`Captures::stash`). A file's images
   can run to hundreds of MB (one Doc's came to 334 MB in 122 images).
   Kept in memory until the capture was written, they took a download of
   four such Docs to 1.3 GB.

   A capture's rows are written whole, in one transaction, or not at
   all. If any request fails, the file stays owed with the error on its
   sidecar and a `files:<id>` problem; bytes it had already put in the
   CAS stay there, unnamed, and the next capture that fetches them adds
   nothing. An export Google declines is the one
   exception, whether as too large (`exportSizeLimitExceeded`, over
   10 MB) or as not allowed (`canDownload = false`, or a
   `cannotExportFile` answer): the capture is kept, its export part has
   no bytes, and a warning on the file says which format was declined
   and why.
4. **Old revisions.** For every Doc and Sheet in this run's listing,
   each stored revision with an export link for a format
   `revision_exports` names is owed that export, until it is held
   (`revision_exports`, held at no version, since a revision's content
   does not change). Each export is two requests:
   - the revision's `exportLinks` URL on `docs.google.com`, which
     latchkey signs (≥ 3.19.2) and Drive answers with a `307`;
   - the `Location` it names, a signed `googleusercontent.com` download,
     fetched plain so the credential never follows it to another host
     (`api::get_revision_export`). A `Location` that is not https on
     `googleusercontent.com` fails the export rather than being fetched.
     A download past the 1 GiB cap is kept as an edge with no bytes and
     a warning, and not asked for again.

   A `404` means Drive no longer has that revision's content: the edge
   is kept with no bytes and a warning, and not asked for again. A
   deck's revisions are never fetched: its export link ignores
   `revision=` and exports the deck as it is now. Measured on one deck,
   revision 1 and the newest exported identical ODP, PPTX and PDF.
   Docs and Sheets honour it: three revisions of a Doc and three of a
   Sheet each came back different.

Each run leaves a row in `sync_runs`: its config, its summary (`listed`, `owed`, `captured`, …) and what it changed in each table.

**A second run** with nothing edited costs the listings alone: one
request per 1,000 files, one per 1,000 folders, one for My Drive's root,
one per 100 shared drives and one per 1,000 shortcuts. Measured on 2026-10-21, on 4 real files (a Doc, a
Sheet, a deck and a Doc shared with the account): the first run made 4
captures with 4 exports and 17 images in 58 s, and the second run owed
nothing.

The shortcut listing was checked on a real account on 2026-12-04, with
five shortcuts in My Drive: to a Doc the account owns, to a Doc shared
with it that is in no folder it can see, to a Doc in a shared drive whose
folder it cannot see, and to a folder. Drive returned all five, each
with one `parent` and `shortcutDetails.targetId`. The shared Doc and the
shared-drive Doc then sat in the shortcuts' folder, the owned Doc was
filed under its shortcut's folder too, and after one shortcut was moved
to the trash, the next run took its Doc out of that folder. A run with
nothing changed captured nothing. A shortcut kept inside a shared drive
was not tried.

**Why nothing is re-fetched for a version already held.** An export is
not byte-stable: two exports of one version differ in their zip
timestamps. A second capture of an unchanged file would store a second
3 MB copy of the same thing. The native JSON, less its image links,
is the same on every read, but it is only fetched with the rest. A
`version` Drive moved without an edit is still captured again, every
request but the held images included.

## The store

`entities.doltlite_db`, beside the CAS `blobs.sqlite`. Every key is
Drive's:

| table | key | holds |
|---|---|---|
| `files` | file id | the listing entry, as of the newest capture. `permissionIds`, `permissions`, `owners`, `parents` and `spaces` are sorted (`shape::order_file_entry`); `thumbnailLink`, `isAppAuthorized` and every `photoLink` go to the sidecar's `volatile_payload` |
| `revisions` | `{file}#{revision}` | each revision Drive listed: number, time, author, its `exportLinks` |
| `comments` | `{file}#{comment}` | each thread with its replies inline, deleted ones marked `deleted` |
| `captures` | `{file}#{version}` | one row per version captured: the listing's `modifiedTime` and the newest Drive revision listed. The native JSON's own `revisionId` (Docs and Slides) and its image links are in the sidecar's `volatile_payload`; rung 4 of the ladder moved the `revisionId` there from a column |
| `capture_parts` | `{capture}#{part}` | a CAS edge per part: `native:<file id>`, `export:<file id>.<ext>`, `image:<file id><JSON pointer>`. A part is also its key in the blob store (`…/ref/capture_parts/<part>`), so each names its file. Two captures of one file share each key: a sync points it at the newer capture's bytes, the pass over every key an upgrade makes at either. Rung 1 of the ladder added the file id to an image's part, rung 3 to the native JSON's and an export's: without it every file's `native.json.gz` was one key |
| `revision_exports` | `{file}#{revision}#export:{file}:{revision}.<ext>` | a CAS edge per old revision's export, NULL `blake3` for one Drive no longer has. The part, `export:<file id>:<revision>.<ext>`, is its key in the blob store (rung 3; it was `export.<ext>`) |
| `folders` | folder id | `{id, name, parents, driveId}` as listed, `parents` sorted; My Drive's root among them |
| `drives` | drive id | `{id, name}`, each shared drive the account belongs to |
| `file_parents` | file id | `{id, parents, shortcuts}` from the newest listing, `parents` sorted, since Drive gives them in no fixed order; `shortcuts` is each shortcut to the file as `{id, parents}`, sorted by id, left out for none (which one a Doc sits in: [`TRANSLATE.md`](../google_drive_render/TRANSLATE.md) §"Where a row sits"). `files` holds the entry as of the newest capture, and a move is not worth a capture |

Every table has its `_bookkeeping` sidecar. `files_bookkeeping.held_version`
is the one held version in the store.

**What is never deleted.**
- **Files.** A file that leaves the listing (trashed, unshared, deleted)
  keeps everything it had.
- **Folders and drives.** One that leaves the listing keeps its row.
- **Revisions and comments** are upserted on each capture, so one Google
  later merges away or drops stays.
- **Captures** are append-only.

The history of a file is its `captures` rows, never this store's commit
log.

**Why the native JSON is in the CAS** and not a JSONB payload:
- doltlite stores a large value whole, so a one-cell edit to a 5 MB
  Sheet payload grew the store by 5.1 MB in a measurement;
- gzipped, the same Sheet is about 44 KB;
- the gzip header carries no time, so an unchanged file packs to the
  same blob, and the CAS stores it once.

**What it costs.** Measured on the 4 files above:
- the CAS held 24 MB: 14.6 MB of ODF exports, 8 MB of images and
  1.6 MB of native JSON;
- `entities.doltlite_db` was 0.4 MB.

The exports are big because Google embeds the document's fonts in each.

## What it does not do

- **No native JSON before the first sync.** Google's native APIs read
  only the current version, so a version from before the first sync is
  kept only as its export, and a deck's not at all.
- **No delta listing.** Drive's `changes` API is not used; the whole
  listing is read every run.
- **Only native files.** Other Drive files (PDFs, images, uploaded
  Office files) are not listed. Folders are, but only for their names
  and where they sit.
- **A capture can be newer than its version.** It is keyed by the
  `version` the listing named. If the file was edited while it was being
  fetched, the content is newer, and the next listing captures it again
  under its new version.

## Inspecting a store

Stock `sqlite3` cannot open a `.doltlite_db`; use the doltlite shell
(`bazelisk build //third-party/doltlite:doltlite`), or turn the store
into plain SQLite:
`datalib-doltlite -readonly entities.doltlite_db .dump | sqlite3 out.sqlite`.

```sh
DL=bazel-bin/third-party/doltlite/doltlite
# Each file's versions, newest first, and what each capture holds
$DL -readonly entities.doltlite_db "
  SELECT c.file_id, c.version, c.modified_time,
         (SELECT group_concat(p.name, ' ') FROM capture_parts p
           WHERE p.owner_id = c.id AND p.name NOT LIKE 'image:%') AS parts
  FROM captures c ORDER BY c.file_id, CAST(c.version AS INTEGER) DESC"
# Files by kind and name
$DL -readonly entities.doltlite_db "
  SELECT payload->>'\$.mimeType', payload->>'\$.name' FROM files ORDER BY 1, 2"
# Open comment threads
$DL -readonly entities.doltlite_db "
  SELECT file_id, payload->>'\$.content' FROM comments
  WHERE payload->>'\$.resolved' = 0 AND payload->>'\$.deleted' = 0"
# Pull one version's native JSON out of the CAS (its part is `native:<file id>`)
sqlite3 blobs.sqlite "SELECT writefile('native.json.gz', bytes) FROM cas_objects
  WHERE blake3 = '<blake3 from capture_parts>'" && gunzip native.json.gz
```

The hermetic tests are `//datalib/backend/etl/providers/google_drive:google_drive_tests`,
on a TNG tape (`tests/google_drive_tests/tape.rs`). The TNG fixture
pipeline (`//tests/fixtures:ingested_tng`) syncs the account in
`tests/fixtures/google_drive_tng/tng.json`, which
`datalib-step synthesize google_drive` (`src/synthesize.rs`) expands into
playback tapes. The live check runs
against the signed-in account:
`GOOGLE_DRIVE_TEST_FILE_IDS=<id>,<id> DATALIB_RUNTIME_DIR=<staged runtime> bazel run //datalib/backend/etl/providers/google_drive:google_drive_live`
(`scripts/stage_runtime.sh` stages one).
