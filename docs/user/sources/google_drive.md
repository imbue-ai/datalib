# Google Drive (`google_drive`)

## Google Drive

`type = "google_drive"` — your Google Docs, Sheets and Slides through
the Drive API and latchkey (`api`). Each Doc, Sheet and Slides deck
renders as one document with its comment threads folded in after the
text they were made on. Each sync keeps every file whose version moved,
whole and in Google's own form, beside its comments, its revision list
and the images it shows. It can also keep a copy LibreOffice opens
(`exports`, below). Older versions stay, and a file you delete from
Drive stays in the backup. Each sync also reads every folder and shared
drive's name, and every shortcut, so a Doc sits in the library under its
folders, from My Drive or its shared drive down, is filed under every
folder you keep a shortcut to it in, and moves when you move or rename
them.

The download reaches four Google APIs, and latchkey signs each with its
own service, so it needs all four signed in as the same account. In the
Add source form, **Sign in with browser** signs in to Drive, Docs,
Sheets and Slides one after another, each asking only to read your
files. If one is turned down, the button then reads **Finish signing in
as …** and does only the ones left. From a terminal:

```sh
latchkey auth browser google-drive --scopes https://www.googleapis.com/auth/drive.readonly
latchkey auth browser google-docs --scopes https://www.googleapis.com/auth/drive.readonly
latchkey auth browser google-sheets --scopes https://www.googleapis.com/auth/drive.readonly
latchkey auth browser google-slides --scopes https://www.googleapis.com/auth/drive.readonly
```

Each needs an OAuth client first, and one client can serve all four:
[your own Google OAuth client](email.md#your-own-google-oauth-client). The form
asks for one you made and keeps it for all four, rather than creating
one, since latchkey would make a Cloud project for each. If Google
answers that an API is not enabled, turn it on in that client's Cloud
project.

The form asks which files: every file the account can open, only the
ones it owns (`owned_only`), or only the ones you list (`file_ids`, a
link or an id each). `kinds`, `exports` and `revision_exports` are under
Advanced options. `exports` says which copies Drive converts each version to, beside its
native JSON: `["odf"]` for `.odt`, `.ods` and `.odp`, `"ooxml"`,
`"pdf"`, or, written into the config by hand, a list per kind. By
default there are none.
`revision_exports` takes the same values for the revisions Drive lists,
and is the only way to keep versions from before your first sync: each
Doc and Sheet revision is fetched once, as an export. It is off by
default too. A deck's revisions are never fetched, since Google exports
a deck as it is now whatever revision is asked for.

The first sync fetches every file. A later one costs one listing
request per thousand files, plus a few requests per file that changed.
Each version kept costs its native JSON, tens of KB gzipped. An export,
if you turn them on, costs 1–4 MB a version, since Google embeds the
fonts in each, and so does each old revision's; the first sync of a
file with a long history then fetches every revision.

### Limitations

- **By default the copy holds every Google Doc, Sheet and Slides deck the account can open, and nothing else.** That is the files it owns, the files shared with it, and the files in shared drives it belongs to, as long as they are not in the trash. PDFs, images, uploaded Word or Excel files, and other Google file types (Forms, Drawings, Sites, shortcuts) are never copied. Folders are read only for their names and where they sit, and shortcuts only for the folder each is in. Cause: Datalib's implementation lists only the three native types (`files.list` with a `mimeType` filter). `kinds` (default all three), `owned_only` (default `false`) and `file_ids` (default empty, meaning every file) narrow it; nothing widens it.
- **A file named in `file_ids` that is not a Doc, Sheet or deck, or is of a kind `kinds` leaves out, is skipped without any warning.** Cause: Datalib's implementation (an accidental limitation: the kind filter drops it after it is fetched by id, and records nothing).
- **Every sync lists the whole account again.** Drive's `changes` feed is not used, so each sync costs one request per 1,000 files, one per 1,000 folders, one per 1,000 shortcuts, one for My Drive's root and one per 100 shared drives, before anything is fetched. Cause: Datalib's implementation.
- **An edit is seen at the next sync, as a new version beside the old ones.** A file is fetched again whenever Drive's `version` for it has moved since the stored copy. Several edits between two syncs become one stored version. Drive also moves `version` with nothing edited, most often for files shared with the account; each such move fetches the file again (measured: 5 of 6 files owed in one sync came back unchanged). Cause: the Drive API's `version` field. Nothing changes it.
- **Versions from before the first sync are not in Google's own form.** Google's Docs, Sheets and Slides APIs return only the current version. With `revision_exports` set (default none), each Doc and Sheet revision Drive lists is fetched once as an export (`odf`, `ooxml` or `pdf`); a deck's revisions never are, because Drive's export link for a deck ignores the revision asked for and exports the deck as it is now (measured). Drive may already have merged or dropped old revisions. Cause: the Google APIs. `revision_exports` is the only way in.
- **Comments, and the revision list, are read only when the file is fetched again.** They are not checked on their own: a new comment or reply reaches the copy at the next sync after the file's `version` moves. Cause: Datalib's implementation. Nothing changes it.
- **A file deleted, trashed or unshared in Drive stays in the copy, and keeps its rendered document.** Nothing in the store says that a file has left Drive. A comment or revision Google later drops also stays; a deleted comment is kept and marked `deleted`. Cause: Datalib's implementation, on purpose: it is a backup. `when_deleted_upstream` is not offered.
- **Only Google Docs and Sheets are rendered and searchable.** Decks are kept in the raw store only, counted in one note on the source. A Sheet shows what each cell displays: not its formulas, formatting, notes, charts or images. Cause: Datalib's implementation.
- **In a rendered Doc some things are left out.** Headers, footers, page and section breaks, and a table of contents are dropped on purpose; fonts, sizes, colours and underline are lost; an equation shows as `(equation)` because the Docs API says where it is and not what it says. Cause: Datalib's implementation for the layout, the Docs API for equations.
- **A comment's author is known by display name only, except the account's own.** Drive gives no address for a comment's author; the account's own comments get its address when the file names the account as an owner, last editor or sharer. Cause: the Drive API.
- **A comment thread on text that was since rewritten or deleted is shown at the end of the Doc**, under "Comments not tied to the text", not where it was made. Drive's anchor can be resolved only by the Docs editor, so the thread is placed by the text it quoted (measured: 2,311 of 2,966 threads placed). Cause: the Drive API.
- **A Doc the account may only view has no suggestions in it.** The Docs API refuses suggestions to a viewer, so the Doc is read without them. Cause: the Docs API.
- **A file the account may only comment on has no revision list,** since Drive lists none to it. Cause: the Drive API.
- **An export can be missing.** Google declines an export over 10 MB, and every export of a file whose owner turned off download for viewers and commenters. The rest of that version is kept and the file carries a warning. Cause: the Drive API.
- **An image larger than 1 GiB in a Doc or deck is not kept.** The rest of the version is kept, with a warning. `blob_size_limit_bytes` is not read by this source. Cause: Datalib's implementation (one plain download stops at 1 GiB).
- **There is no `since`.** Every file is copied whatever its age. Cause: Datalib's implementation.
- **A stored version can be a little newer than its version number.** If a file is edited while it is being fetched, the content is the newer one; the next sync stores the newer version again under its own number. Cause: the Drive API has no way to fetch a numbered version.
- **Exports are large.** Google embeds the document's fonts in each export, so an export costs 1-4 MB a version (measured), and a first sync with `revision_exports` on fetches every listed revision of every Doc and Sheet. Cause: the Drive API.

### Reading the copy

- One rendered document per Google Doc, from its newest stored version: the text as markdown (headings, lists, tables, images linked to the stored bytes, suggestions as `<ins>`/`<del>`), with each comment thread folded in after the paragraph it was made on. One per Google Sheet: each tab a table of what its cells show, the first row as the header. One per Google Slides deck: each slide a heading, what is on it from top to bottom, then its speaker notes.
- Each heading in a Doc is a node of its own, kind `Heading`, named by its text. It sits under the nearest heading above it with a lower level (`HEADING_2` under `HEADING_1`; `TITLE` counts as level 1), or under the Doc when there is none, so `under:` on a heading finds it and the headings below it. A heading's node holds its text up to the next heading, whatever that heading's level, and a link to it opens the Doc there. A heading is known by the id Google Docs gives it, so renaming it keeps its node and the links to it. A comment thread made on text in a heading's part is under that heading. A heading has no date or place of its own. A Sheet's tabs are not nodes.
- Each slide of a deck is a node of its own, kind `Slide`, directly under the deck. It is named by its title, or `Slide 3` by where it is when it has none. Its node holds the slide's text and speaker notes, a link to it opens the deck there, and a comment made on its text is under it. A slide is known by the id Google Slides gives it, so adding, moving or editing slides keeps its node and the links to it.
- Nodes: a Doc has kind `Google Doc`, a Sheet `Google Sheet`, a deck `Google Slides`; each comment and each reply has kind `Google Doc Comment`, `Google Sheet Comment` or `Google Slides Comment`. Each node's `source_url` opens the file in Google Docs, Sheets or Slides; a comment's opens that comment.
- Each Doc, Sheet and deck sits under its folders, named, from `My Drive` or its shared drive down. A Doc in several folders sits in the one with the lowest folder id and is filed under the others, and under each folder a shortcut to it is in. A Doc in no folder the account can see (most Docs shared with it) sits in the folder its shortcut is in.
- No time series and no occurrences.
- The raw store is `<data_root>/<group id>/ingest/entities.doltlite_db`, beside `blobs.sqlite`. `files` holds each file's Drive listing entry; `captures` one row per stored version; `capture_parts` points at the bytes (the native JSON, gzipped, the images, the exports) in `blobs.sqlite`; `comments` and `revisions` hang off a file by `file_id`.
- **Google's own content is not in `entities.doltlite_db`.** It is a gzipped JSON blob in `blobs.sqlite`, found through `capture_parts` with `name = 'native:<file id>'`. The newest version is the capture with the highest `CAST(version AS INTEGER)`.
- "Me": a file's `owners`, `lastModifyingUser` or `sharingUser` entry with `"me": true` is the account; a comment's `author.me` likewise.

## The raw store

The store keeps each Google Doc, Sheet and Slides deck at every Drive
`version` a sync saw. `files.payload` is the file's entry from Drive's
`files.list` (`fields=files(*)`), as of the newest version captured.
`comments.payload` is one comment thread from `comments.list`
(`includeDeleted=true`), replies inline. `revisions.payload` is one
revision from `revisions.list`. `folders.payload` is a folder's
`{id, name, parents, driveId}`; `drives.payload` a shared drive's
`{id, name}` from `drives.list`. The file's content in Google's own
form (the Docs, Sheets or Slides API's JSON for the whole file) is not
a payload: it is a gzipped blob in `blobs.sqlite`, as are the images it
shows and any exports.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a file id (the `<id>` in `docs.google.com/document/d/<id>/…`) | `files.id`, `file_parents.id`, and `file_id` on `captures`, `comments`, `revisions` |
| a Drive `version` of a file | `captures.version`; the row's `id` is `<file id>#<version>` |
| a revision id | `revisions.id` is `<file id>#<revision id>`; `captures.head_revision_id` is the bare revision id |
| a comment id (the `disco=` in a comment's link) | `comments.id` is `<file id>#<comment id>` |
| a reply id | inside its thread's `comments.payload`, `$.replies[*].id` |
| a folder id | `folders.id`, and in `$.parents` of `files`, `file_parents` and `folders` payloads; a folder a shortcut is in, in `$.shortcuts[*].parents` of `file_parents` |
| a shared drive id | `drives.id`; it is also the id of that drive's root folder, so top folders name it as their parent |
| a blob's blake3 hash | `capture_parts.blake3`, `revision_exports.blake3`, and `cas_objects.blake3` in `blobs.sqlite` |

**"Me".** In a file's payload, the `owners`, `lastModifyingUser` and
`sharingUser` entries carry `"me": true` for the account, and in a
comment the `author` does; a comment author has no address otherwise.

The files the account owns:

```sql
SELECT f.id, json_extract(f.payload, '$.name') AS name
  FROM files f, json_each(f.payload, '$.owners') o
 WHERE json_extract(o.value, '$.me') = 1;
```

Each file's versions, newest first, and what each holds besides its
images:

```sql
SELECT c.file_id, json_extract(f.payload, '$.name') AS name, c.version, c.modified_time,
       (SELECT group_concat(p.name, ' ') FROM capture_parts p
         WHERE p.owner_id = c.id AND p.name NOT LIKE 'image:%') AS parts
  FROM captures c JOIN files f ON f.id = c.file_id
 ORDER BY c.file_id, CAST(c.version AS INTEGER) DESC;
```

The newest version's native JSON, which is the file's content. Fetch
the bytes from `blobs.sqlite` and gunzip them:

```sql
SELECT p.blake3
  FROM captures c JOIN capture_parts p ON p.owner_id = c.id
 WHERE c.file_id = :file_id AND p.name = 'native:' || c.file_id
 ORDER BY CAST(c.version AS INTEGER) DESC LIMIT 1;
```

```sh
sqlite3 <data_root>/<group>/ingest/blobs.sqlite \
  "SELECT writefile('native.json.gz', bytes) FROM cas_objects WHERE blake3 = '<blake3>'"
gunzip native.json.gz
```

Open comment threads, with who started them:

```sql
SELECT file_id, json_extract(payload, '$.author.displayName') AS author,
       json_extract(payload, '$.quotedFileContent.value') AS on_text,
       json_extract(payload, '$.content') AS said
  FROM comments
 WHERE json_extract(payload, '$.resolved') = 0 AND json_extract(payload, '$.deleted') = 0;
```

**Kinds.** `files.payload ->> '$.mimeType'` is
`application/vnd.google-apps.document`, `…spreadsheet` or
`…presentation`.

**A `files` row with a NULL `payload`** is a file whose first fetch
failed: the row exists to carry its sidecar's error.

**Nothing is deleted.** A file that leaves Drive's listing (trashed,
unshared, deleted) keeps every row; so do folders and drives that leave
it, and comments and revisions Google later drops. Nothing in the store
says which files Drive still has.

**Set aside from the payload** (in `volatile_payload`): a file's
`thumbnailLink`, its `isAppAuthorized` (whether the app asking made or
opened it) and every `photoLink` (of `owners`, `permissions`,
`lastModifyingUser`, `sharingUser`); a revision's
`lastModifyingUser.photoLink`; a comment's `author.photoLink` and its
replies'; and on `captures_bookkeeping`, what was taken out of the
native JSON, `{"image_links": {"<JSON pointer>": "<url>"},
"revision_id": "<token>"}`: the image links, which Google signs afresh
on every read and which expire in about 30 minutes, and the JSON's own
`revisionId` (Docs and decks; Sheets have none), which Google can give
two ways for a file nobody edited. `files_bookkeeping.held_version` is the Drive `version` the
stored copy is of.

### Is the copy complete?

1. **Problems.** Anything under these keys means part of the copy is
   missing or stale:

   - `files:<file id>`: a file whose fetch failed (an error when no
     version of it is held; a warning when an older version is), or
     whose version was kept with an export or an image missing. That
     last is a warning with outcome `nulled`, one row for each cause:
     - `over_size_limit` for exports Google declined past its 10 MB
       limit, and again for images too large to download;
     - `forbidden` for exports the owner turned off;
     - `deliberate_loss` with rule `google_hosts_only` for images whose
       link is not on Google's hosts.

     An image row's `path` is where the image sits in the native JSON,
     and its `sample` quotes up to three of the images left out for
     that cause.
   - `revision_exports:<id>`: an old revision's export that failed, or
     that Drive no longer has or will not give past the size cap (a
     warning, outcome `dropped`);
   - `listing:files`, `listing:folders`, `listing:drives`: a listing
     that stopped part-way, or that Drive itself called incomplete;
   - `listing:shortcuts`: the shortcut listing stopped part-way, so
     that run wrote no `file_parents` row, and each file's folders are
     as an earlier run left them;
   - `phase:google-docs`, `phase:google-sheets`, `phase:google-slides`,
     `phase:revision exports`: a kind or a pass that stopped, often a
     sign-in missing or refused for that service;
   - `config:file_ids:<id>`: a file named in `file_ids` that Drive does
     not have or will not show.

   ```sql
   SELECT scope_key, severity, reason, sample FROM problems
    WHERE scope_key LIKE 'files:%' OR scope_key LIKE 'revision_exports:%'
       OR scope_key LIKE 'listing:%' OR scope_key LIKE 'phase:%' OR scope_key LIKE 'config:%'
    ORDER BY severity, scope_key;
   ```

2. **What is owed.** A file is owed when the stored copy is not at the
   `version` Drive lists now. The store does not keep the listed
   version, so only part of that is visible:

   - files the last listing named that no capture has ever landed for:

     ```sql
     SELECT p.id FROM file_parents p
       LEFT JOIN files_bookkeeping b ON b.id = p.id
      WHERE b.fetched_at_utc IS NULL;
     ```

   - files whose last attempt failed, or kept less than everything:

     ```sql
     SELECT id, attempt_count, last_error FROM files_bookkeeping WHERE last_error IS NOT NULL;
     ```

   - with `revision_exports` set, revisions not yet held in a format
     (here `odf` for Docs; Drive names the link by the export's MIME
     type, sometimes with `x-` after `application/`):

     ```sql
     SELECT r.id FROM revisions r JOIN files f ON f.id = r.file_id
      WHERE json_extract(f.payload, '$.mimeType') = 'application/vnd.google-apps.document'
        AND coalesce(json_extract(r.payload, '$.exportLinks."application/vnd.oasis.opendocument.text"'),
                     json_extract(r.payload, '$.exportLinks."application/x-vnd.oasis.opendocument.text"')) IS NOT NULL
        AND NOT EXISTS (SELECT 1 FROM revision_exports_bookkeeping b
                         WHERE b.id = r.id || '#export.odt' AND b.fetched_at_utc IS NOT NULL);
     ```

   A file edited upstream since the last sync, which no sync has
   attempted yet, cannot be seen from the store.

3. **The last run.** The newest `sync_runs` row: `status` `ok` means it
   went through every listing and tried every owed file (a listing that
   failed shows only in `problems`); its `summary` counts
   `owed`, `captured`, `failed` and `left` (owed files a stop or a
   give-up left for the next sync).

   ```sql
   SELECT started_at_utc, status, json_extract(summary, '$.left') AS left,
          json_extract(summary, '$.failed') AS failed
     FROM sync_runs ORDER BY run_id DESC LIMIT 1;
   ```

### `files`

One row per file the listing named and a capture stored, keyed by Drive's file id.

| column | what it holds |
|---|---|
| `id` | the Drive file id |
| `payload` | the file's Drive listing entry (`files(*)`) as of its newest capture, its `permissionIds`, `permissions`, `owners`, `parents` and `spaces` sorted; NULL if no capture of it has ever landed |

### `captures`

One row per version of a file a sync stored. Rows are only ever added: a file's history is its `captures` rows.

| column | what it holds |
|---|---|
| `id` | `<file id>#<version>` |
| `file_id` | the Drive file id |
| `version` | Drive's `version` for the file when it was listed, as text; compare as `CAST(version AS INTEGER)` |
| `modified_time` | the listing's `modifiedTime` |
| `head_revision_id` | the newest revision Drive listed for the file at that capture; NULL when it listed none |

### `capture_parts`

One row per part of a capture, pointing at its bytes in `blobs.sqlite`.
A part is also its key in `blobs.sqlite`, `…/ref/capture_parts/<part>`,
which a page links an image by whether or not it is held. Each part
names its file, so no two files share a key. Two captures of one file
do: a sync points the key at the newer capture's bytes, but the pass an
upgrade makes over every key may point it at either.

| column | what it holds |
|---|---|
| `id` | `<capture id>#<part>` |
| `owner_id` | the `captures.id` it belongs to |
| `name` | `native:<file id>` (Google's own JSON for the file, gzipped, its image links and `revisionId` taken out; a version stored by an older build keeps its `revisionId`), `export:<file id>.<ext>` (`odt`, `ods`, `odp`, `docx`, `xlsx`, `pptx`, `pdf`), or `image:<file id><JSON pointer>` (an image, by its file and where its link was in the native JSON) |
| `blake3` | the bytes' hash in `blobs.sqlite`; NULL for an export Google declined (over 10 MB, or download turned off) or an image over 1 GiB |

### `revisions`

One row per revision Drive listed for a file, written each time the file is captured and never deleted.

| column | what it holds |
|---|---|
| `id` | `<file id>#<revision id>` |
| `payload` | the revision from `revisions.list`: `modifiedTime`, `lastModifyingUser`, `exportLinks` and more |
| `file_id` | the Drive file id |

### `revision_exports`

One row per export of an old revision `revision_exports` asked for, fetched once.

| column | what it holds |
|---|---|
| `id` | `<revisions.id>#<part>` |
| `owner_id` | the `revisions.id` it is an export of |
| `name` | `export:<file id>:<revision id>.<ext>`, also its key in `blobs.sqlite`, `…/ref/revision_exports/<part>` |
| `blake3` | the bytes' hash in `blobs.sqlite`; NULL when Drive no longer has that revision's content, or the download passed 1 GiB |

### `comments`

One row per comment thread on a file, replies inline, written each time the file is captured and never deleted.

| column | what it holds |
|---|---|
| `id` | `<file id>#<comment id>` |
| `payload` | the thread from `comments.list`: `author`, `content`, `htmlContent`, `quotedFileContent`, `resolved`, `deleted`, `createdTime`, `replies` and more |
| `file_id` | the Drive file id |

### `folders`

One row per folder the account can see and is not in the trash, listed every sync, plus My Drive's root.

| column | what it holds |
|---|---|
| `id` | the folder id; My Drive's root is a row of its own |
| `payload` | `{id, name, parents, driveId}` as listed, `parents` sorted |

### `drives`

One row per shared drive the account belongs to, listed every sync.

| column | what it holds |
|---|---|
| `id` | the shared drive's id |
| `payload` | `{id, name}` from `drives.list` |

### `file_parents`

One row per file the listing named, written every sync, so a move shows at the next sync without fetching the file again.

Drive puts a file in one folder only; a person who keeps it in a second
folder makes a shortcut there, and a file shared with the account is
often reached only through a shortcut in My Drive. Each run lists every
shortcut not in the trash, and keeps each one that points at a mirrored
file on that file's row. A shortcut to a folder, or to a file this
source does not mirror, is counted in the run's summary (`shortcuts`)
and kept nowhere.

| column | what it holds |
|---|---|
| `id` | the Drive file id |
| `payload` | `{id, parents}` from the newest listing that named the file, `parents` sorted; no `parents` for a file in no folder. `shortcuts`, where any point at the file: `[{id, parents}]`, one per shortcut: the shortcut's own id and the folder it is in, sorted by that id |
