# The `google_takeout` source

A [Google Takeout](https://takeout.google.com) export, read off
`export.path`: either the unpacked `Takeout/` folder, or a folder holding
the `.zip` or `.tgz` parts of one export as Google sent them. The feed
switches sit beside it in the same table. There is no API and no
network: the download step walks files the user exported themselves.
What to export, what is left out, and each table's columns are on the
source's page,
[`docs/user/sources/google_takeout.md`](../../../../../docs/user/sources/google_takeout.md)
(`datalib-step help google_takeout`); this file is how the download
works. What becomes of the rows is in
[`../google_takeout_render/TRANSLATE.md`](../google_takeout_render/TRANSLATE.md).

A feed **stamps** a file once it has read it: it writes the file's path
under `Takeout/` and the hash of its bytes to the `ingested_files`
table, under the feed's scope `google_takeout/<feed>`
(`datalib_etl_files::file_checkpoint`). A file whose hash matches its
stamp is not read again.

## Zipped exports

`src/ingest/unpack.rs`, over the parts and entries
`datalib_etl_files::archive` reads (the `email` source reads a Gmail
Takeout's parts with it too). When `export.path` holds archive parts directly
(`takeout-<stamp>-<n>-<nnn>.zip`, `.tgz` or `.tar.gz`), they are the
export, and anything else in the folder, an unpacked `Takeout/`
included, is ignored. Parts of two exports in one folder are refused.

Each run hashes the parts through the fingerprint cache, so an unchanged
part costs a `stat`. The `google_takeout/archives` cursor holds the
parts each feed last finished reading, keyed `<feed>/<part>`. If every
feed that is on finished reading these very parts, the run reads
nothing. Otherwise the files those feeds read, and nothing else (never
Drive, Mail's messages, Google Photos or YouTube uploads), are unpacked into a temporary directory, which is walked like an
unpacked export and deleted at the end of the run, its paths deleted
from the fingerprint cache. The feeds' own cursors are keyed by the path
under `Takeout/`, so a feed whose file is unchanged reads nothing, and
switching between a zipped and an unpacked copy of one export changes
nothing.

The cursor is written only by a run that finished: not stopped, no feed
failed, no walk error. A failed feed's parts are unpacked again next
run, so it is retried. A file a feed stamped with its problem is not
read again until its part changes, which for the same bytes would fail
the same way. A rung that has feeds read their files again
(`read_again`, below) also clears this cursor.

An export can be made by anyone (`etl/files/README.md` § "An export can be
made by anyone"). A part that expands too far is refused, and the run fails
before any feed reads it. A link in an unpacked export is not read, as a
feed's file or as an attachment. It is a `listing:files` problem naming it,
and like any walk error it keeps the cursor from being written.

## A config turns each feed on; the form ticks them all

`SyncFlags` (`src/ingest/mod.rs`) is one boolean per feed, mirrored by
the `export` table in `google_takeout_config`, and `Default` sets every
one of them to `false`, so a feed is never read because a key was left
out.

The "Add source" form writes each flag out, ticked, because an export
holds what its owner asked Google for and reading all of it is what
they expect. `google_voice_include_spam` stays a second switch under
`google_voice`: spam is bulky and rarely worth searching.

`tests/fixture_walk.rs`'s `sync_flags_default_disables_everything` is
the regression test for the config side: it runs the walk with a
default `SyncFlags` and asserts that the Maps, YouTube, Chat and Gemini
feeds land nothing. `datalib/ui/tests/export_wizards.test.ts` pins the
form's.

## The feeds and what they write

`DATA_TABLES` and `EDGE_TABLES` in `src/ingest/schema_raw.rs` list the
tables the store is created with. Google Voice keeps its own
`schema_raw` under `src/ingest/google_voice/`.

Ids are uuidv5 under a per-provider namespace, minted from a recipe
string (`"maps_review:{ftid}:{date}"`, `"youtube:watch:{id}:{ts}"`);
see `ns_id` in `schema_raw.rs` and
[`docs/dev/entity_ids.md`](../../../../../docs/dev/entity_ids.md).

**An id must come out the same from the next export of the same
record**, or the record is deleted and added again, and what a person
linked to it is lost. What two real exports, two months apart, wrote
differently for one record:

- the zone of every date in YouTube's history and My Activity: Google
  writes them all in the zone the account is in on the day of the export
  (`PDT` in summer, `PST` in winter), so an id takes the moment
  (`time::instant_key`), never the text;
- a Keep note's time, to the microsecond in one and cut to the
  millisecond in the other;
- an app's title, which its maker changes;
- a notebook's `id`, which the older export leaves out.

`tests/fixtures/Takeout_v2/` is the fixture's next export, with each of
these, and `a_later_export_of_the_same_records_keeps_their_ids` reads
one after the other. The shared TNG library reads both too. A new feed
gets its records in both trees.

## Products that share one table

`src/ingest/export_records.rs`. Keep, Tasks, My Activity, NotebookLM,
Google Play and Meet each write whole records to `export_records`; none
needs columns of its own. `ExportFeed` names them, says which files each
reads, and calls the module that turns one file into `Record`s (a key, a
payload and a time). They are read as a list, a map or a book is
(below), except:

- **My Activity** has a folder per product, each ticked on its own, so
  an export without one deletes nothing of it (`Feed::products_inside`).
  `Gemini Apps` is its own feed.
- **A Keep note's picture** is a `keep_attachments` edge, found on disk
  under another extension where Google wrote one (`.jpeg` in the note,
  `.jpg` in the folder).
- **A NotebookLM chat** is written newest turn first, with no dates and
  no ids. It is kept oldest first, so a turn keeps its place as the chat
  grows.

## A list, a map, a book: a file is the whole of its records

`src/ingest/per_file.rs`. A Saved list (`Saved/<list>.csv`), a My Maps
map (`My Maps/<map>.kmz`) and a Play Books book
(`Google Play Books/<book>/<book>.html`) each hold all of their records,
and none has an id upstream. A changed file is read whole; its rows
replace what it held, and a file gone takes its rows, unless its whole
product folder is gone. A row is keyed by its file, what it says (a
place's title and URL; a placemark's layer, name and geometry; an
entry's section, quote, note and the moment of its date) and how many times the same
came before it in the file, so two identical entries keep two rows.
Each row keeps what the export said whole, by the names the export
gives it:

- **A Saved list** is a row per place, keyed by Google's header
  (`Title,Note,URL,Tags,Comment`). A list's description is on the lines
  before its header. A list has no dates.
- **A My Maps map** is a zipped KML. Each placemark is kept as JSON
  (`@attr`, `#text`, a repeated child as a list) with its layer
  (`Folder`) and its map (`Document`); styles are left out. A map has no
  dates.
- **A Play Books page** is a header (title, author, narrator, links)
  and sections (`My notes`, `My bookmarks`, `Listening History`) of
  entries whose parts are `div`s named by class. An entry's date is
  three lines, `Last modified on`, the date and the zone in words
  (`Pacific Time`), read as that place's clock
  (`time::parse_play_books_stamp`), with that place's daylight rules
  however far ahead the date is.

## What no row holds is kept whole

A person should be able to delete an export once it is read. So every
file is either held in rows or kept as it is, but for four kinds
(`other_files::left_to`): Drive's files, Mail's `.mbox`, Google Photos,
and the videos uploaded to YouTube. They would be most of the export over
again, and the first two have sources of their own.

**A file is held in rows only when its rows are compared with it**
(`src/ingest/held.rs`), in the read that made them: every value of a
JSON file, every cell of a CSV, and every entry of an activity page must
be in some row. The file is then stamped in the `google_takeout/held_in_rows`
scope, in the transaction that writes its rows. A file whose reader
passed over an entry, or left out a field, is not stamped. Neither is a
file of any other kind: a Voice record, a My Maps map, a Play Books page
and a NotebookLM chat are read into rows that say less than the file.

**The last feed, `other_files`, keeps every file with no such stamp**
(`src/ingest/other_files.rs`): its bytes in the blob store, under an
`export_files` row named by its path. So a file is kept twice where the
comparison is wrong, and never lost. A picture an entry names is a row
here too, and its bytes are stored once. A file whose rows come to hold it
all, because its feed was turned on or its reader fixed, loses its
`export_files` row.

An entry of an activity page (Gemini, YouTube, My Activity) keeps the
page's own HTML as `html`, beside the fields read out of it. A reader that
is fixed can then read the entry again from the store.

**An export that is gone deletes nothing.** A folder that is missing or
empty is a `listing:export` warning, to a store that holds records; to one
that holds none it is an error, since it is the config that is wrong.

## What no feed reads is a problem row

`src/ingest/coverage.rs`. Every run that reads the export compares its
files with what the feeds read (`feed_of`), and files a
`skipped:unread_files:<hash>` warning for each kind of file no feed reads
at all: what a run over a new export says is still missing. With
`other_files` on, that is only what it leaves out and no other source
reads. A kind is the file's path with every name that might be the
account's replaced (`shape_rel`): `Drive/<name>.json`,
`Google Chat/Groups/DM <id>/<name>.png`,
`Voice/Calls/<name> - Text - <stamp>-N-N.jpg`. Product folders and
Google's own file names stay. The row counts the files and their bytes.

What a feed that is off would read, and what the source leaves out on
purpose (`left_out`), is no problem. The run logs it once, as
`google_takeout_files_left_out`, with the same counts and why. Left out
are mail, calendars and contacts, which their own sources read, and
Chrome, payments, health, location, home devices and account settings,
which are not something a person wrote.

The rows are replaced whole by every run that reads the export, the
zipped one included (the unpacker lists every entry it passes over); a
run that finds the parts unchanged reads nothing and keeps them.

## A problem row says the shape, not the content

The export is private, and its problems table should be safe to read.
`src/ingest/shape.rs` is what a row may say: a file by `shape_rel` or
`shape_name`, never by its path; a URL by `url_kind`, its host and first
word; an entry by its size, never by its text; a value by its JSON shape
(`string(12 chars)`, `object{a,b}`). The rows the
shared file walk writes are the exception: a file that will not open
is keyed `files:<path>`, and a walk error's `listing:files` row
starts with the path it stopped at, both by the path under `Takeout/`.

## A feed that fails costs only itself

`fetch` runs each feed through `RunProblems::run_phase`, which turns an
error or a panic into a `phase:<feed>` row in `problems` and goes on to
the next feed.
Inside a feed read file by file (`per_file.rs`), a file whose parse
panics is skipped the way one that will not parse is, and the rest of
the feed goes on.
The export is someone else's HTML and JSON, so one odd entry must not
stop the other feeds from syncing. `feeds_failed` in the step summary
counts them. A
feed that failed stamped nothing, so the next run tries it again and the
row goes with the run that succeeds.

## When part of a feed fails

A feed reads only the files that changed since it last stamped them
(`file_checkpoint`), so what failed has to be either read again next run
or stamped with its problem. Each kind is a `problems` row:

- **An entry read but not stored** — a review with no place id or
  date, a saved place with no date or nothing to key it on (a place id,
  a `cid`, or for a pin dropped on an address, its `q=` query), a
  subscription row short of columns or with no channel id, a Gemini
  entry with no date line — is a `skipped:<feed>:<hash>` row
  (`RunProblems::skipped`), and its file is kept whole.
  A feed replaces only its own rows, and only when it read its file, so
  an unchanged file keeps last run's rows. A single-file feed's file in
  a layout the reader does not know (a Maps file with no `features`
  list, a watch history or Gemini page with no activity cells, a
  subscriptions file whose header is not three columns, a file listing
  entries none of which could be read) fails its feed: a
  `phase:<feed>` row, nothing stored, deleted or stamped, so the next
  run reads it again (`unknown_layout`, `require_some_read`).
- **A file that will not read or parse** — a Chat `user_info.json`,
  `group_info.json` or `messages.json`, a Maps photo sidecar, a Voice
  record, `Bills.html` or a greeting — is a `skipped:<feed>:<hash>` row
  and is left unstamped, so the next run reads it again. The rest of the
  feed lands. So is a file that reads as nothing: a `messages.json`
  listing entries none of which has a `message_id`, a Voice thread with
  no message, a call record with no time, a `Bills.html` with no table
  header. It deletes nothing, where a `messages.json` whose list is
  empty, or a bills table with no rows, empties what it holds.
- **A Chat attachment** is a file a message names, or one of its
  earlier versions does (`previous_message_versions`). Its ref is
  `<message>/<name>` and a Gemini one's `<activity>/<name>` (rung 6 of
  the ladder): a name alone repeats across groups and exports, and a
  page links each file by its key.
- **A Chat or Gemini attachment** that is not in the export, or a Chat
  one Google wrote one of several numbered files for, is a `not_found`
  warning on its edge (`chat_attachments:<message>#<message>/<name>`,
  `gemini_attachments:<activity>#<activity>/<name>`), and one that is there but
  will not read an error. The file naming it is stamped, so each run
  looks again for every edge with no bytes, and the row goes when the
  bytes land.
- **A Maps photo whose media is missing or unreadable** lands its row
  without bytes and a `maps_photos:<stem>` problem, and its sidecar is
  left unstamped so the next run looks for the media again.
- **A Voice attachment** that is not in the export, or that Google
  wrote one of several numbered files for, is a `not_found` warning, and one that is there but will not read an error, both as a
  `skipped:google_voice:<hash>` row on the file naming it. That file is
  left unstamped: a Voice message names only the attachments it read, so
  reading the file again is the only way to add one. A real export can
  name audio and images it does not hold, and only a new export can add
  them.
- **A file that will not open** is `files:<path>`. It is there,
  so a Maps photo whose sidecar will not open keeps its row.
- **A file to be kept whole that will not open**, or is too large for
  SQLite to hold (990 MB), is a `skipped:other_files:<hash>` error.
- **Nothing is deleted** when a walk had errors (`listing:files`)
  or, for Voice, when files were removed or rewritten but one could not
  be read or would not open (`listing:removed_records`). A rewritten Voice file keeps its
  old stamp on such a run, so the next one still reads every file and
  deletes what the rewrite dropped.

Attachments are flushed before the files naming them are stamped, so a
flush that fails leaves the files to be read again. Chat and Voice
delete what a re-read or gone file no longer holds in the transaction
that stamps the files, so a run that fails before its deletions leaves
the files to be read again too. A run that was
stopped writes a `phase:` or `listing:` row only for what failed before
the stop, and clears none.

## Files are named the way Google names them

What Google writes differs from what one would guess, and the fixture
follows Google:

- A timestamp in an HTML page or in Chat ends with the name the
  account's English locale has for its zone (`PDT`, `CEST`, `AEST`),
  or, for a zone with no name, its offset (`GMT+2`, `GMT+5:30`).
  `src/ingest/time.rs` reads them; the page says which it knows.
- A Voice file is named `<who> - <Type> - <stamp>.html`, except where
  Google leaves the type out (`<who> - <stamp>.html`, mostly placed
  calls; `Group Conversation - <stamp>.html`) or cuts a long name short
  (`<who> - Pla(3).html`, type and stamp gone). Where the name does not
  say, the markup does (`google_voice::parse::record_of`): an
  `hChatLog` is a thread, an `haudio` a call of the kind its
  `rel="tag"` links name (`…/voice#placed`), else its title's first
  word. A file that is neither is a `skipped:google_voice` row.
- A Chat attachment's or a Voice picture's file is not always named as
  its record names it (`src/ingest/attachment_path.rs`; the page lists
  how Google rewrites a name). A `?` or `%` comes from a Chat name that
  was a URL's query, and a name with no extension from a Voice
  picture's `<img src>`. The file is the one whose name, so rewritten,
  is the longest prefix of the record's; a numbered one is never
  guessed.
- A Maps photo's sidecar is named after its media, extension and all:
  `<photo>.jpg.json` describes `<photo>.jpg`.
- A Gemini entry's links are percent-encoded (`Prime%20Directive.pdf`), and
  a generated image can be on disk under another extension than the
  page names it by (`….jpeg` on the page, `….png` on disk). Its cell
  is `Prompted <prompt>`, then optional `N generated image.` and
  `Attached N file.` lines, the date, and the response's HTML; the
  right-hand cell holds a preview `<img>` of an attached image.

## A reader that changes has to reach stores already synced

A feed reads only the files that changed since it stamped them, so a
fix to what a reader makes of an unchanged file reaches nobody's store
on its own. It needs a rung on `schema_raw::LADDER` that deletes that
feed's stamps from `ingested_files` (`read_again`); the next sync then
reads those files whole. `tests/fixture_walk.rs`'s `rung_1_…` is the test to copy.

## Tests

`tests/fixture_walk.rs` points the downloader at the checked-in
TNG-themed Takeout tree (`tests/fixtures/Takeout/`) and asserts, per
Maps, YouTube, Chat and Gemini feed, the rows that land — counts, a
sample of the parsed content, the CAS digest for the photo feed — and
that a second walk over an unchanged tree ingests nothing. Google
Voice's parser and walk are tested in `src/ingest/google_voice/`.
The same file packs the fixture into a `.zip` and a `.tgz` part and
asserts they land what the unpacked tree does, and are not unpacked
again until a part or the feeds change.
