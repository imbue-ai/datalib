# Facebook (`facebook`)

## Facebook

`type = "facebook"` — Facebook's "Download your information" export,
in JSON (`export`). Mirrors posts, photo albums, comments, reactions
and Messenger conversations; friends as contacts; and nearly every other
file of the export as a page of its own (search history, notifications,
settings, logins, what advertisers know). Exports of either format are
read: the older one, whose records carry an `fbid`, and the newer one,
whose records don't.

**Settings & privacy** → **Settings** → **Accounts Center** → **Your
information and permissions** → **Download your information**. Choose
**Facebook**, pick **JSON** as the format, **High** media quality, and
the date range you want, then unzip
the files it emails you into one directory:

```sh
unzip ~/Downloads/facebook-*.zip -d ~/backups/Facebook
```

A large account comes as several zips; unzipping them all into the one
directory is right, because they are slices of one tree
(`your_facebook_activity/`, `connections/`, …). Point `export.path` at
that directory. Every JSON file in it becomes a table in the raw store,
and every photo or video a record points at is copied into the store.

### Limitations

- **The copy holds what the export you gave it holds, and nothing newer.**
  Datalib reads a folder of files that Facebook produced once; it never
  contacts Facebook. Cause: the export format (a one-time "Download your
  information" archive). What changes it: request a new export, unzip it
  into the folder `export.path` names, and sync again.
- **There is no `since` option; the date range is the one you chose when
  you requested the export.** Everything in the export is mirrored, from
  every category. Cause: Datalib's implementation (the `export` method
  takes only `path`, and `since` is refused as an unknown key). What
  changes it: choose the date range and categories on Facebook's
  "Download your information" page.
- **A newer export with a narrower date range deletes the older records
  from the copy.** Each export is treated as the complete state of the
  account: a post, comment, reaction, friend or message that a file
  held last time and the same file no longer holds is deleted from the
  raw store on the next sync (it stays in the store's history but no
  longer renders or shows in search). Cause: Datalib's implementation.
  `when_deleted_upstream` is not offered for this source, so nothing
  can keep them except requesting each export with the full date range.
  A whole file or category missing from the newer export is different:
  its table is left as it was.
- **A newer export that splits a file into fewer numbered parts than the
  last one keeps the older records of that file.** It looks the same as
  an export unzipped only in part, so the table keeps last sync's rows
  and a `listing:file` problem names the missing part. Cause: Datalib's
  implementation, chosen so a partial unzip never deletes. What changes
  it: reset the ingest step (`datalib-pipeline reset <data_root>
  <group>/ingest`), which empties the store, and sync again.
- **Something you deleted on Facebook disappears from the copy only when
  you ingest an export made after the deletion.** Cause: the export
  format. Nothing makes it sooner.
- **An edited post or comment shows the versions Facebook put in the
  export, matched by text, so a version can land under the wrong post.**
  The export's edit files (`edits_you_made_to_posts.json`,
  `your_comment_edits.json`) do not say which post or comment each
  version belongs to. Render ties each version to the most similar post
  or comment made no later than it, and only when the texts are at
  least 60% alike; a version that matches nothing is shown as a post of
  its own with a note. Cause: the export format; the matching rule is
  Datalib's. Nothing changes it.
- **Two posts, comments or edits made in the same second lose their
  links when one of them changes.** The export gives a post no id, so
  each is known by the second it was made in, and keeps its identity
  when its text is edited or Facebook adds a field. Two made in one
  second are told apart by their whole records instead, so a change to
  one makes it a new document. The same goes for friends added in the
  same second. Cause: the export format gives no id. Nothing changes it.
- **An album with no photos is known by its name.** An album with photos
  keeps its identity, and its photos theirs, when photos are added or
  captioned, its description is edited or it is renamed: the export
  names its media folder and each photo's file by Facebook's own ids. An
  album with no photo and no cover has only its name, so renaming it, or
  adding its first photo, makes it a new document, and links to the old
  one stop working. Cause: the export format.
- **Comments and reactions are not attached to the post they were left
  on.** All your comments are one document and all your reactions are
  another, oldest first, because a comment record names no post and a
  reaction names only a URL. Cause: the export format. Nothing changes
  it.
- **Two reactions of the same kind made in the same second become one
  reaction in the rendered copy, and a reaction with no time is left
  out.** Render merges the export's two reaction files on (second,
  reaction kind), which also folds together two different reactions
  that happen to match. Cause: Datalib's implementation (an accidental
  limitation); both raw rows are still in the raw store. Nothing changes
  it.
- **A person is only a name.** The export gives no person an id, so two
  friends with the same name are one handle, and an account deleted
  since shows as "Facebook user". In a group conversation with several
  deleted accounts, their messages cannot be told apart. Cause: the
  export format. Nothing changes it.
- **Two files are never shown, and a cookie never is.**
  `device_login_cookies.json` holds a whole browser cookie, which signs
  in to your account, and `browser_cookies.json` a masked one. They stay
  in the raw store, and a warning in the render step's `problems` names
  them. A cookie field in
  another file (`datr_cookie` beside a login) reads "kept in the raw
  store, not shown here". Any other file of `security_and_login_information/`
  Datalib does not know, and any file of a top folder it does not know,
  is kept back and named the same way. Cause: Datalib's choice. Nothing
  in the config changes it; read those tables from the raw store.
- **A page of an export file shows the fields as Facebook names them,
  less those it leaves empty.** The page says when there were some.
  Cause: Datalib's implementation. Read the raw store for the rest.
- **Some photos and videos the export mentions are missing.** Facebook
  leaves some media files (often videos) out of the export while its
  JSON still names them; each one is a warning in `problems`. Media
  files the export ships but no JSON record names are not copied at
  all. The HTML version of the export is not read. Cause: the export
  format (missing files); Datalib's implementation (unnamed files, HTML).
  What changes it: request the export in JSON with media included.
- **A field Facebook adds that render does not know is left out of the
  document.** Each one is recorded as a warning in the render step's
  `problems` with its name and shape, and the value stays in the raw
  store. Cause: Datalib's implementation. Nothing in the config changes
  it.
- **Every sync re-reads and re-parses every JSON file of the export.**
  Photos and videos already stored are not read again. On a large
  export this makes each sync take as long as the JSON takes to parse,
  even when nothing changed (nothing is committed in that case). Cause:
  Datalib's implementation. Nothing changes it.

### Reading the copy

The render step makes one document per post (your timeline posts,
posts on other pages, group posts), one per photo album, one per
Messenger conversation, one document holding every comment you made,
one holding every reaction, and one contact per friend. Every other
file (but those above) is one page, named for the file, which says in a
sentence what it holds and where in the export it was. Each record in
the file is a node on its page, newest first: its time, its photo or
video, and its fields beside their names, with a long list folded under
its name. The page sits under the top folder of the export it came from
(`Logged information`, `Preferences`, …). The kinds are `Facebook Post` with `Facebook Post Message` and `Facebook Post
Version` rows; `Facebook Album` with `Facebook Album Message` (the
description) and `Facebook Photo` rows; `Facebook Comments` with
`Facebook Comment` and `Facebook Comment Version`; `Facebook Reactions`
with `Facebook Reaction`; `Facebook Conversation` with `Facebook
Message` (and `Facebook Reaction` for a reaction on a message); and
`Contact` for a friend, each under the source's one `People` place
(kind `People`), which has no record in the export; and `Facebook Export
Page` with `Facebook Export Record` (or `Facebook Photo` and `Facebook
Video`, where the record is one), under a `Facebook Export Folder`. A conversation
sits under the Messenger folder Facebook filed it in, a node of kind
`Facebook Inbox` (`Messenger`, `Messenger · requests`, `Messenger ·
filtered`, `Messenger · end-to-end encrypted`, …), and a group post
under its group, a node of kind `Facebook Group`; `project:` finds
either by name (`project:Messenger`). It renders no time series.

## The raw store

The raw store, `<data_root>/<source id>/ingest/entities.doltlite_db`,
mirrors Facebook's "Download your information" export in its JSON
format, read from the folder `export.path` names. Its tables are
not fixed: **every JSON file of the export becomes a table of its own**,
created the first time a sync meets that file, so `current.json` lists
no record tables for this source. Use `.tables` in the shell to see
which an export produced. Of the tables listed in `current.json`, only
`media_blobs` (below) is this source's own; the record tables have no
`_bookkeeping` sidecar.

A table's name is the file's path relative to the export folder,
lowercased, with the `.json` dropped, every run of other characters
turned into `_`, and a trailing `_<digits>` removed, since Facebook
splits a long file into numbered parts that all land in one table
(`your_facebook_activity/posts/album/0.json` and `…/1.json` are both
`your_facebook_activity_posts_album`). A name that would start with a
digit gets a `t_` prefix. Each table has two columns:

| column | what it holds |
|---|---|
| `id` | for a post, a comment, a saved version or a friend, a uuidv5 of the table name and the record's `timestamp`; for an album, its id (below); otherwise the record's `fbid` where it has one, else a uuidv5 of the table name and the record's JSON |
| `payload` | the record as the export wrote it (JSONB), with Facebook's mis-encoded non-ASCII text repaired |

One record is one element of the file's top-level array, or of the
single array an object wraps (`{"comments_v2": […]}`); a file that is
one object (an album, the profile) is one row. An album's `id` is the
digits ending the name of the media folder most of its photos are in,
else its cover's; for an album with neither, a uuidv5 of the table name
and the album's name. Where one `timestamp`, `fbid` or album's id names
two records that differ, both are kept, each keyed by its content. A
reaction is always keyed by its content, less any `fbid`.

The tables most people want:

| table | what one row is |
|---|---|
| `your_facebook_activity_posts_your_posts_check_ins_photos_and_videos` | one of your timeline posts |
| `your_facebook_activity_posts_posts_on_other_pages_and_profiles` | a post you made on another page or profile |
| `your_facebook_activity_groups_group_posts_and_comments` | a post you made in a group |
| `your_facebook_activity_groups_your_group_membership_activity` | a group you joined |
| `your_facebook_activity_posts_album` | one photo album |
| `your_facebook_activity_comments_and_reactions_comments` | one comment you made |
| `your_facebook_activity_groups_your_comments_in_groups` | one comment you made in a group |
| `your_facebook_activity_comments_and_reactions_likes_and_reactions` | one reaction (from both of Facebook's reaction files) |
| `your_facebook_activity_posts_edits_you_made_to_posts` | one saved version of a post |
| `your_facebook_activity_comments_and_reactions_your_comment_edits` | one saved version of a comment |
| `connections_friends_your_friends` | one friend: a name and the time the friendship began |
| `personal_information_profile_information_profile_information` | the profile, one row |
| `messenger_threads` | one Messenger conversation |
| `messenger_messages` | one Messenger message |

**Messenger is the exception to one table per file.** Every
conversation file (`messages/<folder>/<dir>/message_<n>.json`) lands in
the two Messenger tables. A `messenger_threads` row has `id` = the
conversation id and `payload` = `{thread_id, folder, thread}`, where
`folder` is where Facebook filed it (`inbox`, `filtered_threads`,
`message_requests`, `e2ee_cutover`, …) and `thread` is the file without
its messages (`participants`, `title`, `is_still_participant`, …). A
`messenger_messages` row has `id` =
`<thread id>:<timestamp_ms, 13 digits>:<n>` and `payload` =
`{thread_id, message}`, where `message` is Facebook's own object
(`sender_name`, `timestamp_ms`, `content`, `photos`, `share`,
`reactions`, `is_unsent`, …) and `n` counts messages sent in the same
millisecond, from the oldest.

**Which id is which**

| upstream id | where it is |
|---|---|
| a record's `fbid` (reactions, posts on other pages, edits) | `<table>.id` |
| an album's id (the digits ending its media folder's name, `TenForwardNights_100000000000001` → `100000000000001`) | `your_facebook_activity_posts_album.id` |
| a photo's id | the file name in its `uri`, without the extension |
| a Messenger conversation id (the digits ending its folder name, `williamriker_1000000001` → `1000000001`) | `messenger_threads.id`, `json_extract(payload, '$.thread_id')` in both Messenger tables, and the first part of `messenger_messages.id` |
| an export-relative media path (`uri`) | `media_blobs.name` |
| a record that references a media file | `media_blobs.owner_id` = that record's `id` |

Nothing in the export gives a person an id: a person is a name. **"Me"**
is the profile's `profile_v2.name.full_name`; your messages are the ones
whose `sender_name` is that name.

Your messages in one conversation, oldest first:

```sql
SELECT m.id,
       json_extract(m.payload, '$.message.timestamp_ms') AS sent_ms,
       json_extract(m.payload, '$.message.content') AS content
  FROM messenger_messages m
 WHERE json_extract(m.payload, '$.thread_id') = '1000000001'
   AND json_extract(m.payload, '$.message.sender_name') = (
         SELECT json_extract(payload, '$.profile_v2.name.full_name')
           FROM personal_information_profile_information_profile_information)
 ORDER BY m.id
```

Conversations with their folder and how many messages each holds:

```sql
SELECT t.id, json_extract(t.payload, '$.folder') AS folder,
       json_extract(t.payload, '$.thread.title') AS title,
       count(m.id) AS messages
  FROM messenger_threads t
  LEFT JOIN messenger_messages m ON json_extract(m.payload, '$.thread_id') = t.id
 GROUP BY t.id
 ORDER BY messages DESC
```

Every table the export produced and how many rows each has is
`.tables` followed by `SELECT count(*) FROM <table>`.

The media bytes are in the store's sibling `blobs.sqlite`, addressed by
`media_blobs.blake3`.

### Is the copy complete?

This source keeps no record of anything owed: each sync reads the whole
export, so the copy is complete for that export unless a sync recorded a
problem. The newest `sync_runs` row says how the last read ended.

1. What the last read of the export could not do. A `listing:` row means
   part of the export was not read and nothing in the affected tables
   was deleted that run; a `media_blobs:` row is one photo or video not
   stored.

   ```sql
   SELECT severity, reason, scope_key, sample FROM problems
    WHERE scope_key LIKE 'listing:%' OR scope_key LIKE 'media_blobs:%'
    ORDER BY severity, scope_key
   ```

   - `listing:file <path>`: that file would not read or parse, or it is
     a numbered part of a table whose other parts are present but it is
     not (an export unzipped only in part). Its table kept last sync's
     rows.
   - `listing:the export's layout`: none of the folders Facebook puts in a
     JSON export is there. The sample says what was found: another
     folder (often an export unpacked one level too deep), or an export
     in HTML. Nothing already stored was deleted.
   - `listing:files`: a folder under the export could not be listed, or
     a symbolic link was found (links are not followed). No table was
     pruned that run.
   - `media_blobs:<record id>#<uri>`, `not_found`, warning: the export
     names a media file it does not contain. An `error` instead means
     the file is there and would not read.

2. Media named and not stored, counted:

   ```sql
   SELECT count(*) AS media_missing FROM media_blobs WHERE blake3 IS NULL
   ```

3. What render could not show, in the render step's own store
   (`<data_root>/<source id>/render_markdown/indexed_markdown.doltlite_db`):

   ```sql
   SELECT p.severity, p.code, n.name, count(*)
     FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid
    GROUP BY 1, 2, 3 ORDER BY 4 DESC
   ```

   A warning there names a field Facebook added that render does not
   read, or a message the export withholds; the value, where the export
   has one, is still in the raw store.

### `media_blobs`

One row per pair of a record and a media file it names by `uri`; a file
that two records name (an album and the post that added its photos) is
two rows and stored once.

| column | what it holds |
|---|---|
| `id` | `<owner_id>#<uri>` |
| `owner_id` | the `id` of the record that names the file, in whichever table it is |
| `name` | the file's path relative to the export folder, as the JSON spells it (`your_facebook_activity/posts/media/…`) |
| `blake3` | the hash of the file's bytes in `blobs.sqlite`; NULL when the export did not include the file or it would not read |
