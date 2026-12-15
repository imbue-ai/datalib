# `facebook` — a "Download your information" export

The `facebook` source mirrors the export Facebook produces under
**Accounts Center → Your information and permissions → Download your
information**, in its **JSON** format. It is file-backed: the one
setting is `export.path`, the directory the zips were unpacked into. The
HTML format of the same export is not read — the two carry the same
records, and JSON is the one a program can trust. What the records read
as is in [`TRANSLATE.md`](../facebook_render/TRANSLATE.md).

The shapes below were read off a real export; the TNG fixture under
`tests/fixtures/facebook_tng/` reproduces them at the same paths.

## What the export looks like

Eight category directories, each holding JSON files two or three levels
down, plus a `no-data.txt` wherever a category was empty and a
`start_here.html` at the root:

```
ads_information/
apps_and_websites_off_of_facebook/
connections/friends/your_friends.json
logged_information/
personal_information/profile_information/profile_information.json
preferences/
security_and_login_information/
your_facebook_activity/
  comments_and_reactions/comments.json
  comments_and_reactions/likes_and_reactions.json
  comments_and_reactions/likes_and_reactions_1.json
  posts/album/0.json, 1.json, …
  posts/media/<Album>_<id>/<photo id>.jpg, posts/media/your_posts/…
  posts/posts_on_other_pages_and_profiles.json
  posts/your_posts__check_ins__photos_and_videos_1.json
  posts/your_uncategorized_photos.json
  posts/your_videos.json
  messages/inbox/<name>_<id>/message_1.json, photos/…
  messages/filtered_threads/…, message_requests/…, e2ee_cutover/…
  messages/stickers_used/…, messaging_settings.json, …
```

Four record shapes recur across the files:

- **An array of records** (`your_posts__…_1.json`,
  `likes_and_reactions_1.json`), or an object wrapping one under a
  versioned key (`{"comments_v2": […]}`, `{"friends_v2": […]}`,
  `{"searches_v2": […]}`). Each record has a `timestamp` in **seconds**,
  a `title` that is Facebook's own sentence about it ("X added 3 new
  photos."), a `data[]` list of one-key objects (`{"post": …}`,
  `{"comment": {…}}`, `{"reaction": {…}}`, `{"backdated_timestamp": …}`)
  and an `attachments[]` list whose `data[]` entries are `{"media":
  {…}}`, `{"place": {…}}`, `{"life_event": {…}}`, `{"external_context":
  {…}}` or `{"text": …}`.
- **`label_values`** (`likes_and_reactions.json`, `posts_on_other_pages
  _and_profiles.json`, `places_you_have_been_tagged_in.json`): a list of
  `{"label": …, "value": …}` pairs, some with a `timestamp_value` or a
  `media` list instead of a `value`, some nesting a `dict` list under a
  `title`. These records carry Facebook's own id in `fbid`.
- **One object** (`album/0.json`, `profile_information.json`).
- **A Messenger conversation**, `messages/<folder>/<dir>/message_<n>.json`:
  `participants[{name}]`, `title`, `thread_path`, `is_still_participant`
  (and `is_pending` in `message_requests/`, `joinable_mode` in some
  groups), and `messages[]`, **newest first**. A message has a
  `sender_name` and a `timestamp_ms` — milliseconds, where every other
  file counts seconds — and any of `content`, `photos[{uri}]`,
  `share{link, share_text}`, `sticker{uri}`, `reactions[{actor,
  reaction, timestamp?}]` and `is_unsent`. Nothing in it has an id. The
  folder is where Facebook filed the conversation: `inbox`,
  `filtered_threads` (what it took for spam), `message_requests`,
  `e2ee_cutover` (moved to end-to-end encryption). The directory is the
  other side's name squashed to lowercase, `_`, and the conversation's
  id (`williamriker_1000000001`); a deleted account's is
  `facebookuser_<id>`, or the bare id when the export names nobody.

Every `media` object names its file by an export-relative `uri`
(`your_facebook_activity/posts/media/…`) and carries a
`creation_timestamp`, an optional `title` (an album photo's title is the
album's name) and an optional `description` (the caption).

Three things every file does that a reader has to know:

- **Non-ASCII text is mis-encoded.** Facebook writes each UTF-8 *byte* as
  its own `\u00XX` escape, so ✊ arrives as `â`. The
  ingest undoes it for every string in every record (`mojibake.rs`), so
  the raw store holds the text the person wrote. A string is only
  rewritten when all its characters fit in one byte and the bytes decode
  as UTF-8, which leaves correct text — and genuine latin-1 — alone.
- **A tagged person is markup.** `@[<id>:2048:<Name>]` in a caption or
  description.
- **A person is a name.** No file gives a person an id. An account
  deleted since is written `Facebook user` or as an empty name, and a
  group can hold several of them, indistinguishable.

## What ingest does

`ingest::fetch` walks every `*.json` under the export root. Each file
becomes one table, named for its path with the extension dropped,
non-alphanumerics collapsed to `_` and a trailing `_<digits>` removed —
that suffix is the chunk index Facebook splits a long file on, and every
chunk belongs in the one table
(`your_facebook_activity_posts_your_posts_check_ins_photos_and_videos`,
`your_facebook_activity_posts_album`). Each record is one row: `id` is
the record's `fbid` when it has one, else a uuidv5 over the table and
the record's canonical JSON; `payload` is the record. An `fbid` is not
always one record's alone — two saved versions of one post can share
it — so where an `fbid` names records that differ, each is keyed by
its content instead, and neither overwrites the other. `schema_raw.rs`
names the tables something reads and pins each to the path it comes from.

An export can be made by anyone (`etl/files/README.md` § "An export can
be made by anyone"). A symbolic link under `export.path` is not followed:
it is a `listing:files` problem naming it, and nothing is deleted that
run. A `uri` is read only if the walk found that file, so one that
reaches past a link is a media file "not in the export".

Messenger is the exception (`ingest/messenger.rs`): every conversation
lands in two tables, not a table each. `messenger_threads` has a row
per conversation, keyed by the digits its directory ends in, holding
`{thread_id, folder, thread}` — the file without its messages.
`messenger_messages` has a row per message, keyed
`<thread id>:<timestamp_ms>:<n>`, holding `{thread_id, message}`; `n`
counts messages of one millisecond from the oldest, so a key stays put
as newer messages arrive. A message's media edges are its own.

The whole run is one snapshot in one transaction: every row is upserted,
then every row of each table the export no longer holds is deleted. A
commit landing at any point therefore sees last run's table or this
run's, never an emptied one — the rule in `docs/dev/step_protocol.md`
§"The rules you must follow".
What stops a table's deletions for a run is under "When part of a
run fails" below.

After the rows are committed, every `uri` in every record is read off
disk once and stored in the sibling `blobs.sqlite`, with one
`media_blobs` edge per `(record, uri)` — a photo an album and a post both
reference is stored once and reached twice. Bytes already in the CAS are
found through the edge table's `blake3` and not re-read; a `uri` no file
answers to (the export left it out, as it does for some videos) is a
`not_found` warning on its edge, `media_blobs:<record>#<uri>`, and a
`media_missing` count, never a failed run. A file that is there and
will not read is an error on its edge instead. Either row is deleted by
the next run that reads the file. The bytes are held in memory only
up to 32 MB between flushes, since a real export's media runs to
gigabytes.

Every run reads the whole export, so an edge's `_bookkeeping` sidecar
is stamped the first time it lands and left alone after, and a chunk
read again with the same bytes keeps its `ingested_files` stamp. A
`uri` with no file is tried again every run, and the same warning
recorded again changes nothing either. Reading an unchanged export
again commits only the run's `sync_runs` row
(`reading_an_unchanged_export_again_commits_only_its_run`).

An edge follows its record. In the transaction that prunes the records,
a deleted record's edges go, and so do those of a record read this run,
in a table that pruned, to a `uri` it no longer names
(`media_edges_removed` in the step summary). A record in a table not
pruned this run (below) keeps its edges, as it keeps its row.

Every file is mirrored, ad preferences, login history, search history
and notification settings among them: they are the record of what
Facebook holds about the account, and a table is cheap. A media file the
export ships but no JSON record names is not.

## When part of a run fails

Every run reads the whole export, so each of these is a `problems` row
that the next run which reads the thing clears:

- **A file that will not read or parse** is a `listing:file <path>` row.
  Its table is upserted but not pruned this run: chunks of one table
  (`album/0.json`, `album/1.json`) share it, and the rows of the chunk
  that failed are missing from this run's set without having gone.
- **A chunk missing from a table the export has the rest of** — an
  export unpacked only in part — is a `listing:file <path>` row, and the
  table is upserted but not pruned. Each run records in `ingested_files`
  (scope `facebook/<table>`) the chunk files it read a table from, and a
  table prunes only while every one of them is there. A table none of
  whose files is in the export was left out of it, and keeps its rows.
  An export that really has fewer parts of a table than the last one
  looks the same as a partial unpack. Resetting the ingest step
  (`datalib-pipeline reset <data_root> <group>/ingest`) deletes every
  row of its store, those `ingested_files` rows included
  (`doltlite_raw::reset_store`), so the next run stores the export as
  it is.
- **A directory the walk could not list** (or an entry it could not
  stat) is a `listing:files` row, and no table is pruned that run.
- **An export path with nothing at it** fails the run: there is nothing
  to mirror, and an empty walk would read as an export that holds
  nothing.

