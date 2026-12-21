# `facebook` — a "Download your information" export

The `facebook` source mirrors the export Facebook produces under
**Accounts Center → Your information and permissions → Download your
information**, in its **JSON** format. The HTML format of the same
export carries the same records, and JSON is the one a program can
trust. How to request the export, what is left out, and the store's
tables are on the source's page,
[`docs/user/sources/facebook.md`](../../../../../docs/user/sources/facebook.md)
(`datalib-step help facebook`). What the records read as is in
[`TRANSLATE.md`](../facebook_render/TRANSLATE.md).

The shapes below were read off real exports. The TNG fixture under
`tests/fixtures/facebook_tng/` reproduces the older format at the same
paths, and `facebook_tng_v2/` is the same account's next export in the
newer one.

**What the newer format changed**: no record has an `fbid` any more, and
a post on another page has labels the older one did not (`Location tag`,
`Publish time` and three that say how the post was made). The paths, the
record shapes and the mis-encoded text are as they were.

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
  `title`, or a `vec` list under their label. An older export gives these
  records Facebook's own id, in `fbid`.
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
album's name) and an optional `description` (the caption). The JSON
gives an album and its photos no id, and the paths do: an album's folder
is `<album name>_<album id>` and a photo's file `<photo id>.<ext>`.

Three things every file does that a reader has to know:

- **Non-ASCII text is mis-encoded.** Facebook writes each UTF-8 *byte* as
  its own `\u00XX` escape, so ✊ arrives as `â`. The
  ingest undoes it for every string in every record (`mojibake.rs`), so
  the raw store holds the text the person wrote. A string is only
  rewritten when all its characters fit in one byte and the bytes decode
  as UTF-8, which leaves correct text — and genuine latin-1 — alone.
- **A tagged person is markup.** `@[<id>:2048:<Name>]` in a caption or
  description.
- **A person is a name** (the page says what that costs). An account
  deleted since is written `Facebook user` or as an empty name.

## What ingest does

`ingest::fetch` walks every `*.json` under the export root and makes
each file a table, by the naming and keying rule on the page. The
trailing `_<digits>` it drops is the chunk index Facebook splits a long
file on. What the account wrote (posts, comments, saved versions)
and its friends are keyed by the second they were made in, the one field
that an edit, a rename and both formats leave alone. Two made in one
second are keyed by their content, less the `fbid`, and so is every
reaction, since the export writes each as two records of one second
(`schema_raw::NEVER_BY_FBID`). An album is keyed by the id its media folder ends in
(`ingest/albums.rs`), since its record changes with every photo added
to it. `schema_raw.rs` names the tables something reads and pins each
to the path it comes from.

An export can be made by anyone (`etl/files/README.md` § "An export can
be made by anyone"), so a symbolic link under `export.path` is not
followed. A `uri` is read only if the walk found that file, so one that
reaches past a link is a media file "not in the export".

Messenger is the exception (`ingest/messenger.rs`), with the two
tables the page describes. A message's `n` counts from the oldest so
that its key stays put as newer messages arrive. A message's media
edges are its own.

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
problem on its edge (the page has the row) and a `media_missing` count,
never a failed run. The row is deleted by the next run that reads the
file. The bytes are held in memory only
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
Facebook holds about the account, and a table is cheap. Two of them,
`security_and_login_information/browser_cookies.json` and
`device_login_cookies.json`, are about a browser's cookies, and the
second holds a whole one, which signs in to the account.

## When part of a run fails

Every run reads the whole export, so each of these is a `problems` row
that the next run which reads the thing clears:

- **A file that will not read or parse**: its table is upserted but
  not pruned this run, since chunks of one table (`album/0.json`,
  `album/1.json`) share it, and the rows of the chunk that failed are
  missing from this run's set without having gone.
- **A chunk missing from a table the export has the rest of** — an
  export unpacked only in part — leaves the table upserted but not
  pruned. Each run records in `ingested_files` (scope
  `facebook/<table>`) the chunk files it read a table from, and a table
  prunes only while every one of them is there. A reset deletes those
  `ingested_files` rows with the rest of the store
  (`doltlite_raw::reset_store`).
- **A directory the walk could not list** (or an entry it could not
  stat): no table is pruned that run.
- **A folder that is no layout we know**: none of its JSON files is in
  one of `schema_raw::EXPORT_FOLDERS`, or in a `messages/` at the root.
  The problem names what is there (a folder one level too deep, an HTML
  export). No table an earlier run filled is touched.
- **An export path with nothing at it** fails the run: there is nothing
  to mirror, and an empty walk would read as an export that holds
  nothing.

