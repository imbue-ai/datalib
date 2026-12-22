# Google Takeout (`google_takeout`)

## Google Chat (Takeout)

`type = "google_takeout"` — the **Chat** product of a Google Takeout
export (`export`, with `google_chat = true`). Mirrors your Google Chat
DMs, spaces and bots with their attachments, rendered to markdown.

Request a Takeout with **Chat** ticked — see
[Google Takeout](#google-takeout), which is the source this is one
feed of. The Add source form ticks it; in a hand-written config, set
`google_chat = true` beside `export.path`.

### Limitations

- **A deleted message leaves the copy only when a newer export
  arrives**, and then it is deleted, with its attachments, whatever
  `when_deleted_upstream` would say (not offered). Cause: the export
  format.
- **An edit is seen, with its earlier versions.** Takeout lists a
  message's `previous_message_versions` and its `updated_date`; the
  render folds the earlier versions in above the message.
- **A quote is shown as a quote, not as a link to the message it
  quotes.** Takeout names the quoted message by its author and text,
  never by its id. Cause: the export format.
- **Reactions have no time.** Takeout gives the emoji and who reacted,
  nothing else. Cause: the export format.
- **A Drive file, link or video a message points at is not
  downloaded.** Only its title and link are kept. Only files Takeout
  wrote beside `messages.json` are stored. Cause: the export format,
  and this source makes no network requests.
- **An attachment the export does not hold, or that could be any of
  several files in it, is a warning, looked for again every run.** It
  is a `chat_attachments:<message>#<message>/<name>` row with reason
  `not_found`, and its `chat_attachments.blake3` stays NULL. Takeout
  often saves an attachment under another name than the message gives
  (`?` and `%` become `_`, a long name is cut short with its extension
  kept, a name with no extension gets one), and the file is found under
  that name; but where two names were cut to one and
  Takeout numbered the files (`x.jpg`, `x(1).jpg`), nothing says which
  goes with which message, so neither is guessed and the warning says
  how many files it could be. Cause: the export format (Takeout also
  sometimes names files it did not include).
- **Nothing from before May 2013 is in the export.** The oldest message
  Takeout's Google Chat gives is from Hangouts' launch. Chats from
  before it, in Google Talk, were kept by Gmail as one message per
  conversation under the label `Chat`; an `email` source reading the
  **Mail** product draws each as the chat it holds. Cause: the service.

## Google Takeout

`type = "google_takeout"` — an unpacked Takeout tree on disk
(`export`). Mirrors Google Chat and Voice messages; Maps reviews, saved
places, saved lists and photos, and My Maps maps; YouTube watch history
and subscriptions; Play Books highlights, notes and bookmarks;
Gemini Apps activity, each prompt with Gemini's response and the files
and images either one carried; Keep notes with their pictures; Tasks;
NotebookLM notebooks with their sources, web searches and chat; the
other products of My Activity (searches, videos, files opened); what
Google Play installed and sold; and Google Meet calls. Everything is rendered to markdown: a
conversation, and each of Gemini and YouTube, as one page
(subscriptions are one list); each product of My Activity, each Google
Play list and all Meet calls as one page too; each Keep note, task list
and notebook, each Maps review, each saved list, My
Maps map and Play Books book as a page of its own; and the starred
places as one list. Voice bills and greetings
are kept in the raw store only.

Self-service export at <https://takeout.google.com>. Deselect all, then
tick just what you want and request a `.zip` (or `.tgz`). Put every part
of the export in a folder of its own and point the source at that
folder; the parts are read as they are, with no need to unpack them.
An export you have already unpacked works too: point the source at its
`Takeout` folder.

Useful products: **Chat**, **Voice**, **Maps**, **Saved** (Maps'
lists), **My Maps**, **YouTube history**, **Play Books**,
**Gemini**, **Keep**, **Tasks**, **NotebookLM**, **My Activity**,
**Google Play Store** and **Google Meet** (read by this source), and **Mail**
(a single `.mbox`, read by the [email](email.md#email-mbox-or-jmap) source instead). The
Add source form ticks every product, spam included; untick what you
want left out. In a hand-written config every feed is off until its
flag beside `export.path` turns it on: `google_chat`, `google_voice`,
`gemini_apps`, `maps_reviews`, `maps_saved_places`, `maps_saved_lists`,
`maps_photos`, `my_maps`, `play_books`, `youtube_watch_history`,
`youtube_subscriptions`, `keep`, `tasks`, `notebooklm`, `my_activity`,
`play_store`, `google_meet`, `other_files`, and `google_voice_include_spam`, each `false`
unless set. [Google Chat](#google-chat-takeout) and
[Google Voice](#google-voice-takeout) have sections of their own. A
Takeout is a complete snapshot, so putting a newer export in its place
is also the way to notice what Google has deleted since the last one.

**Deleting the export once it is read.** With `other_files` on
("Keep every other file" in the form), the copy holds everything in the
export but four things, each of which you have to keep yourself or get
another way:

- **Drive**: the `google_drive` source copies Google Docs, Sheets and
  Slides from Google itself, but not your other files.
- **Mail**: the messages (`Mail/*.mbox`), which the
  [email](email.md#email-mbox-or-jmap) source reads.
- **Google Photos**.
- **The videos you uploaded to YouTube**.

First see that the sync reported nothing missing but Google Photos and
uploaded videos ([Is the copy complete?](#is-the-copy-complete)). Then delete the whole
folder, not some of its parts: a part missing from an export that is there
takes the records only it held. A sync with the export gone deletes
nothing and says so (`listing:export`).

### Limitations

- **The copy is only as new as the export in the folder.** Nothing
  asks Google for a new one: each sync reads the export at
  `export.path` and finds it unchanged until the person puts a newer
  export there. Cause: the export format (a Takeout is a one-off
  snapshot you download yourself); this source never reaches the
  network. Nothing in the config changes it.
- **A hand-written config reads nothing until each product is turned
  on.** Cause: Datalib's own choice, so a missing key never reads a
  product. Change it by setting the product's switch to `true`.
- **Much of a Takeout is kept but not shown.** Of the products below,
  the copy holds each file as it is, in `export_files`, when
  `other_files` is on, and nothing of them when it is off. None is a
  page and none is searched. They are Chrome, Timeline, payments,
  health, the text NotebookLM drew from each source (its title and dates
  are read), Google Play's devices and settings, YouTube comments,
  playlists and uploads, the Gemini Gems and scheduled actions under
  `Gemini/`, the other folders under `Maps/` (questions and answers,
  followed places, vehicle settings), Voice's `Phones.vcf`, and the
  books themselves (the PDF or EPUB) beside Play Books' notes. Calendar
  and Contacts are read by the `calendar` and `contacts` sources. Cause:
  Datalib's implementation (no reader exists for those products).
  Nothing in the config changes it.
- **Drive, Mail's messages, Google Photos and uploaded YouTube videos are
  never copied by this source.** Google Photos and the videos are a
  `skipped:unread_files:…` warning in `problems`, as is any kind of file
  no feed reads while `other_files` is off. What another source or a feed
  that is off would read is in the download's log
  (`google_takeout_files_left_out`). Cause: Datalib's own choice: they are
  most of an export's size. Nothing in the config changes it.
- **A file over 990 MB is not kept.** It is a `skipped:other_files:…`
  error. Cause: SQLite's limit on one value.
- **There is no `since`.** Everything in the export is read, as far
  back as Google put it in the export; nothing older is held back and
  nothing newer can be added. Cause: Datalib's implementation (the
  `export` table has no such key). Nothing changes it.
- **Every attachment in the export is stored, whatever its size.**
  `blob_size_limit_bytes` is not read by this source. Cause: Datalib's
  implementation. Nothing changes it; leave a large product out of the
  export or turn its feed off.
- **A newer export deletes from the copy what it no longer holds,
  including what Google itself discarded.** Put a newer export in the
  folder and every record of a product it holds that is not in it
  leaves the mirror on the next sync: a Chat message you deleted, but
  also a YouTube watch or Gemini prompt that Google's own activity
  auto-delete removed. `when_deleted_upstream` is not offered (the
  config refuses it). Cause: Datalib's implementation (each feed treats
  its file or folder as the whole of its records). The removed rows stay
  in the store's history (`dolt_at_<table>('<older commit>')`); to keep
  them rendered, keep the older export as a source of its own.
- **A product missing from the newer export deletes nothing, but a
  product missing some of its files looks emptied.** An export
  requested without, say, Voice leaves the Voice records alone. A large
  Takeout comes as several `.zip` parts; a part left out of the folder
  is not noticed, and the records only it held are deleted. Cause: the
  export format (the parts do not say how many there are). Keep every
  part in the folder (or, unpacking by hand, unpack every part).
- **A Gemini or YouTube watch history that Google emptied is never
  seen as emptied.** A page with no activity on it is refused as a
  layout this reader does not know (`phase:<feed>`), and nothing of
  that feed is deleted. Cause: Datalib's implementation; no emptied
  export has been seen to tell the two apart.
- **One folder holds one export.** A folder holding the parts of two
  exports is refused and the sync fails; so is one in which a part
  cannot be read. Cause: Datalib's implementation, on purpose (two
  snapshots read as one would hide what the newer one deleted).
- **Dates written with a time zone this reader does not know are lost,
  and for Gemini the whole feed fails.** Takeout's HTML pages and Chat's
  JSON end each date with the zone's short English name. The reader
  knows a fixed list (the North American, Western/Central/Eastern
  European, British, Moscow, Australian, New Zealand, Japanese and
  Korean names, and any `GMT±h[:mm]`) and refuses a name two zones share
  (`IST`). With any other name a YouTube watch or a Chat message is
  stored with no time, and every Gemini entry is dropped as "no date
  line", which fails the `gemini_apps` feed as a whole (`phase:gemini_apps`).
  Cause: Datalib's implementation. Nothing in the config changes it.
- **An export in a language other than English is not read.** The
  reader looks for the English folder and file names (`Google Chat`,
  `YouTube and YouTube Music/history/watch-history.html`,
  `My Activity/Gemini Apps/MyActivity.html`, …) and parses English
  month names. Cause: Datalib's implementation. Request the export with
  the Google account set to English.
- **My Activity repeats what other products hold.** A video watched is
  in YouTube's own history and in My Activity's YouTube page, so with
  both feeds on it is two nodes. Gemini Apps is left to its own feed.
  Cause: the export format. Turn `my_activity` off to have each once.
- **My Activity shows no picture or map, and a NotebookLM chat has no
  dates.** An activity's words, links, time and details are shown, not
  its preview picture, which the export only links to. NotebookLM writes no time beside a question or an
  answer. Cause: Datalib's implementation for the first, the export
  format for the second.
- **A Keep note made in the same millisecond as another has no page.** A note has no id in the export, and its file is renamed with
  its title, so it is keyed by when it was made. The one left out is a
  `skipped:keep_notes:…` problem, and its file is kept whole. Cause: the
  export format.
- **Edits show only as a changed record, and some edits replace the
  record.** A Play Books note whose text changed, a Gemini entry, a My
  Maps placemark that moved or was renamed, and a Saved list place whose
  title or link changed are keyed by what they say, so an edit is the old
  row deleted and a new one added, not one record updated. Cause: the
  export format (none of these has an id upstream).
- **A zipped export is unpacked into the system's temporary directory
  on each sync that has something to read.** Only the files of the
  feeds that are on are unpacked, but that needs as much free space as
  those files take. A sync over the same parts with the same feeds on
  reads nothing. Cause: Datalib's implementation.
- **With a zipped export, a file that failed to read is not tried
  again until the parts change.** A run that finished marks the parts
  read, so a file left with a problem (an unreadable Voice record, a
  Chat attachment that would not read) is not looked at again over the
  same parts. A failed feed (`phase:` row) does keep the parts unmarked.
  Cause: Datalib's implementation. Unpack the export into a `Takeout/`
  folder to have every run retry such a file.
- **A Maps review whose link has no place id has no page.** Reviews
  are keyed by the `!1s…` place id in `google_maps_url` and the date;
  one without either is a `skipped:maps_reviews:…` row, and
  `Reviews.json` is then kept whole. Saved places
  also accept a `cid=` or, for a dropped pin, the `q=` query. Cause:
  Datalib's implementation.
- **A place in a saved list may be shown only roughly where it is, and
  the list says no dates.** A list's file gives each place a name, a
  note and a link, but no coordinates and not when it was added. Where
  a review or a starred place is of the same place, the list shows where
  that one says it is, and when you starred or reviewed it. Otherwise
  the link still names a map square a few kilometres wide, and the
  place is shown at its middle as `Approximate location`. Cause: the
  export format.
- **A Maps photo is not shown with the review it was added to.**
  Takeout gives each photo a date and sometimes coordinates, but not
  which review or place it belongs to, so the photos are one page.
  Cause: the export format.
- **Voice bills and voicemail greetings are kept but not rendered.**
  They are in `voice_bills` and `voice_greetings` only. Cause: Datalib's
  implementation.

### Reading the copy

One rendered document per Google Chat space or DM, per Google Voice
conversation, per Maps review, per Saved list, per My Maps map and per
Play Books book, per Keep note, per task list, per notebook, per
product of My Activity and per Google Play list, and one each for all
Meet calls, all of Gemini, all of YouTube watch history, all of YouTube subscriptions, all starred places and all Maps
photos. A review, a list's place, a starred place, a photo and a My
Maps pin carry where they are, so `near:` and the places map find them.
A review's date is when it was made. Grid `kind` values, document first:

| document | its rows |
|---|---|
| `Google Chat Space` (a named space, which `channel:` finds), `Google Chat` (a group chat or DM) | `Google Chat Message`, `Google Chat Message Version`, `Google Chat Reaction` |
| `Google Voice Conversation` | `Google Voice Message` |
| `Gemini Activity` | `Gemini Prompt`, `Gemini Response` |
| `YouTube History` | `YouTube Watch` |
| `YouTube Subscriptions` | `YouTube Subscription` |
| `Google Maps Review` | |
| `Google Maps List` (`Starred places`) | `Google Maps Saved Place` |
| `Google Maps List` (a saved list) | `Google Maps Saved Item` |
| `Google Maps Photos` | `Google Maps Photo` |
| `My Maps Map` | `My Maps Pin`, `My Maps Line`, `My Maps Shape`, `My Maps Placemark`, plus a `Note` or `Description` |
| `Play Books Book` | `Play Books Note`, `Play Books Highlight`, `Play Books Bookmark`, `Play Books Listening Position`, `Play Books Entry`, plus a `Note` |
| `Google Keep Note` | |
| `Google Task List` | `Google Task` |
| `NotebookLM Notebook` | `NotebookLM Source`, `NotebookLM Source Search`, `NotebookLM Question`, `NotebookLM Answer` |
| `Google Activity` (one per product) | `Google Activity Entry` |
| `Google Play List` (installs, library, purchases) | `Google Play Item` |
| `Google Meet History` | `Google Meet Call` |

A field of a Keep note, task, notebook, app or call that its page has no
place for is shown as a row of a small table, under the name Google gives
it.

Each document sits under its product, a node of kind `Google Product`
named `Google Chat`, `Google Voice`, `Gemini`, `YouTube`, `Google Maps`,
`My Maps`, `Play Books`, `Google Keep`, `Google Tasks`, `NotebookLM`,
`My Activity`, `Google Play` or `Google Meet`, which `project:` finds by that name
(`project:"Google Chat"`).

It renders no time series.

## Google Voice (Takeout)

`type = "google_takeout"` — the **Voice** product of a Google Takeout
export (`export`, with `google_voice = true`). Mirrors your texts,
voicemails and call records, rendered to markdown.

Request a Takeout with **Voice** ticked — see
[Google Takeout](#google-takeout), which is the source this is one
feed of. Set `google_voice = true` beside `export.path`; the spam
folder stays out unless `google_voice_include_spam = true`.

### Limitations

- **The spam folder is left out of a hand-written config.**
  `google_voice_include_spam` reads `Voice/Spam/`. Spam messages render
  in the same conversation as the number's other messages.
- **A conversation is a phone number, or a set of numbers.** Texts and
  calls with one number are one conversation whatever name Takeout
  gives the file. A group text is keyed by its set of numbers, so a
  group whose members change becomes a new conversation. A file with no
  number is keyed by the name in its file name. Cause: the export format
  (Voice has no conversation id) and Datalib's implementation.
- **Only pictures in a text are attached.** A text's attachments are
  the `<img>` files its page shows; any other file Takeout writes beside
  it is not stored and no problem row says so. Cause: Datalib's
  implementation. An attachment the page names and the export does not
  hold is a `skipped:google_voice:…` warning on the file, saying how
  many could not be matched to a file in the export. A file Takeout
  saved under a changed name is found as in
  [Google Chat](#google-chat-takeout); one that could be any of several
  numbered files is not guessed.
- **There are no edits, reactions or read state in Voice.** Takeout's
  Voice pages do not carry them. A deletion upstream is seen only with a
  newer export, and only after the sync has read every Voice file
  cleanly; if one would not read, nothing is deleted that run
  (`listing:removed_records`). Cause: the export format.

## The raw store

The store, `<data_root>/<group id>/ingest/entities.doltlite_db`, holds
what one Takeout export said, feed by feed. There is
no API response: each `payload` is the export's own record, kept
whole where the export is JSON and rebuilt as JSON where it is HTML or
CSV. Chat's `payload` is the message object from `messages.json`, the
`group_info.json` or the `user_info.json`, as Google wrote it. Maps
reviews and saved places are one GeoJSON `Feature` each; a Maps photo is
its `.json` sidecar. Voice, YouTube, Gemini, Saved lists, My Maps and
Play Books are read from HTML, CSV or KML into small JSON objects,
described per table below; an entry of a Gemini, YouTube or My Activity
page keeps the page's own HTML beside them, as `html`. Attachment bytes
(Chat files, Voice pictures and recordings, Gemini files, Maps photos,
greetings) are in `blobs.sqlite`'s `cas_objects`, by `blake3`, and so is
each file of the export that the rows do not hold all of, named in
`export_files`.

Each feed writes its own tables: `google_chat` the four `chat_*`,
`google_voice` the four `voice_*`, `gemini_apps` `gemini_activity` and
`gemini_attachments`, `maps_photos` `maps_photos` and
`maps_photo_files`, `my_maps` `my_maps_placemarks`, `play_books`
`play_books_annotations`; `keep`, `tasks`, `notebooklm`, `my_activity`,
`play_store` and `google_meet` share `export_records`, and `keep` writes
`keep_attachments` too; `other_files` writes `export_files`; and each
other feed the table of its name.

Most ids are minted by the ingest, as a uuidv5 of what the record says,
because the export gives most records no id. A record that changes what
it is keyed by gets a new id. Google writes the dates of YouTube, Gemini,
Play Books and My Activity in the time zone the account is in on the day
of the export, so an id is minted from the moment a date names, not from
its text: an export made in winter keeps the ids of one made in summer.

**Which id is which:**

| you have | it is in the mirror as |
|---|---|
| a Google Chat message id (`<space>/<topic>/<message>`, from `messages.json`) | `chat_messages.id` |
| a Chat space or DM's id (`AAAA…`) | the last word of `chat_groups.id` (`Space AAAA…`, `DM …`), and the first part of each of its `chat_messages.id` |
| a Chat export folder name (`Google Chat/Groups/<name>`) | `chat_groups.id`, `chat_messages.group_id` |
| a Chat user folder (`Google Chat/Users/User <id>`) | `chat_users.id` |
| a Chat attachment's `export_name` | `chat_attachments.name` is `<message id>/<export_name>`; the row's `id` is `<message id>#<attachment>` |
| a Voice phone number | `voice_messages.conversation_key` for a one-to-one conversation |
| a YouTube video id (`watch?v=<id>`) | `youtube_watch_history.video_id` |
| a YouTube channel id (`UC…`) | `youtube_watch_history.channel_id`, `youtube_subscriptions.id` |
| a Maps photo's file name in `Maps/Photos and videos/` | `maps_photos.id`, and `maps_photo_files.name` for its media |
| a Saved list, My Maps map or Play Books page | `maps_saved_lists.file`, `my_maps_placemarks.file`, `play_books_annotations.file`, its path under `Takeout/` |

**Who is "me".** Chat: the address in
`chat_users.payload -> '$.user.email'`; compare it with
`chat_messages.sender_email`. Voice: `payload -> '$.is_me'` on a text;
a call's `party` is always the other side, and `kind` says the
direction (`placed`, `received`, `missed`). The other feeds hold only
the account's own records.

**Times.** `occurred_at` keeps the offset it was written in; sort with
`datetime(occurred_at)`.

A Chat conversation, oldest first, with the account's messages marked:

```sql
SELECT m.occurred_at,
       lower(m.sender_email) = (SELECT lower(json_extract(payload, '$.user.email'))
                                  FROM chat_users LIMIT 1) AS is_me,
       json_extract(m.payload, '$.creator.name') AS author,
       json_extract(m.payload, '$.text') AS text
  FROM chat_messages m
 WHERE m.group_id = 'Space AAAATenFwd'
 ORDER BY datetime(m.occurred_at), m.id;
```

A Voice conversation, texts and calls together:

```sql
SELECT occurred_at, kind,
       json_extract(payload, '$.is_me') AS is_me,
       coalesce(json_extract(payload, '$.body'), json_extract(payload, '$.transcript')) AS text
  FROM voice_messages
 WHERE conversation_key = '+12025550102'
 ORDER BY datetime(occurred_at);
```

The files kept whole, by product, with their size:

```sh
datalib-doltlite -readonly google_takeout/ingest/entities.doltlite_db \
  "ATTACH 'file:google_takeout/ingest/blobs.sqlite?mode=ro' AS cas;
   SELECT f.owner_id, count(*), sum(c.size_bytes)
     FROM export_files f JOIN cas.cas_objects c ON c.blake3 = f.blake3
    GROUP BY f.owner_id"
```

A Chat message's attachments with their bytes' size:

```sh
datalib-doltlite -readonly google_takeout/ingest/entities.doltlite_db \
  "ATTACH 'file:google_takeout/ingest/blobs.sqlite?mode=ro' AS cas;
   SELECT a.name, c.content_type, c.size_bytes
     FROM chat_attachments a JOIN cas.cas_objects c ON c.blake3 = a.blake3
    WHERE a.owner_id = 'TNG-BRIDGE/T1/T1'"
```

The channels watched most:

```sql
SELECT channel_id, json_extract(payload, '$.channelTitle') AS channel, count(*) AS watches
  FROM youtube_watch_history
 WHERE channel_id IS NOT NULL
 GROUP BY channel_id
 ORDER BY watches DESC
 LIMIT 10;
```

`ingested_files` keeps one scope per feed (`google_takeout/<feed>`) of
the files that feed last read, and `google_takeout/archives`, the
`.zip`/`.tgz` parts each feed last finished reading, keyed
`<feed>/<part>`. The files whose every value is in a row are the scope
`google_takeout/held_in_rows`; every other file of the export is in
`export_files`. This source writes no `sync_scope_state` rows.

### Is the copy complete?

This source keeps no owed-record bookkeeping: a Takeout is read whole,
so "complete" means "this sync read every product it was told to, and
every file of it". The newest `sync_runs` row says how the last read
ended. Check three things.

1. **Problems that mean something is missing.**

   ```sql
   SELECT scope_key, severity, reason, sample
     FROM problems
    ORDER BY scope_key;
   ```

   What each `scope_key` prefix means:

   | prefix | what is missing |
   |---|---|
   | `phase:<feed>` | that whole feed failed this run (an error, or a file in a layout the reader does not know); nothing of it was stored, deleted or marked read |
   | `listing:files` | the export could not be walked in full (a link, an entry that would not list); nothing was deleted this run |
   | `listing:export` | nothing: the export is not in its folder any more, and what was read from it is kept |
   | `listing:removed_records` | Voice files were removed or rewritten but one would not read; no Voice record was deleted |
   | `files:<path>` | a file of the export would not open |
   | `skipped:<feed>:<hash>` | an entry read and not stored, or a file that would not read or parse; `sample` says which |
   | `skipped:other_files:<hash>` | a file to be kept whole that would not open, or is too large to store |
   | `skipped:unread_files:<hash>` | a kind of file the copy does not hold and no other source reads |
   | `chat_attachments:…`, `gemini_attachments:…`, `keep_attachments:…` | an attachment the export does not hold (`not_found`; for Chat, also one whose name matches several numbered files, `x.jpg` and `x(1).jpg`, with nothing saying which is its) or that would not read |
   | `maps_photos:<file>` | a Maps photo whose media is missing or would not read |

2. **Attachments with no bytes**, the one thing a later sync can still
   fill in from the same export:

   ```sql
   SELECT 'chat' AS feed, count(*) FROM chat_attachments WHERE blake3 IS NULL
   UNION ALL SELECT 'gemini', count(*) FROM gemini_attachments WHERE blake3 IS NULL
   UNION ALL SELECT 'keep', count(*) FROM keep_attachments WHERE blake3 IS NULL
   UNION ALL SELECT 'maps_photos', count(*) FROM maps_photos p
              WHERE NOT EXISTS (SELECT 1 FROM maps_photo_files f
                                 WHERE f.owner_id = p.id AND f.blake3 IS NOT NULL);
   ```

   A Voice attachment that is missing, or whose name matches several
   numbered files, has no row at all; it shows only as a
   `skipped:google_voice:…` warning.

3. **That the last sync ran to its end.** The store's newest commit
   message is the last download's summary, and names the feeds that
   failed:

   ```sql
   SELECT date, message FROM dolt_log() ORDER BY date DESC LIMIT 1;
   ```

   `feeds_failed=0` means every feed that was on read. A sync that failed
   as a whole (a folder holding two exports, a part that would not read)
   commits nothing and leaves no row here; the step shows as failed on
   the Manage screen. A sync over an unchanged export commits only its
   `sync_runs` row.

### `chat_groups`

One Google Chat space or DM: its `group_info.json`.

| column | what it holds |
|---|---|
| `id` | the export's folder name for it (`Space <id>`, `DM <id>`) |
| `payload` | `group_info.json` as Google wrote it: `name` (a named space's), `members` (each `name`, `email`, `user_type`) |

### `chat_users`

The account's own Chat user record, from `Users/User <id>/user_info.json`.

| column | what it holds |
|---|---|
| `id` | the export's folder name (`User <id>`) |
| `payload` | `user_info.json`: `user` (`name`, `email`, `user_type`), `membership_info` per space, `starred_group_id`, `starred_message_ids` |

### `chat_messages`

One Chat message, from its space's `messages.json`.

| column | what it holds |
|---|---|
| `id` | the message's `message_id` (`<space>/<topic>/<message>`) |
| `payload` | the message object as Google wrote it: `creator`, `created_date`, `updated_date`, `text`, `annotations`, `attached_files`, `previous_message_versions`, `quoted_message_metadata`, `reactions`, `message_labels`, `topic_id` |
| `group_id` | the folder it came from, `chat_groups.id` |
| `sender_email` | `creator.email`; NULL for a sender with none |
| `occurred_at` | `created_date` as an RFC 3339 time with the offset it was written in; NULL where the date or its zone did not read |

### `chat_attachments`

One file a Chat message names, its earlier versions included. A page
links the file by its key, `…/ref/chat_attachments/<attachment>`,
whether or not it is held.

| column | what it holds |
|---|---|
| `id` | `<message id>#<attachment>` |
| `owner_id` | the message, `chat_messages.id` |
| `name` | `<message id>/<export_name>`, the file's name as `attached_files[].export_name` gives it under the message that names it, since two groups' files can share a name |
| `blake3` | the key of its bytes in `blobs.sqlite`; NULL when the export does not hold the file, its name matches several numbered files, or it would not read |

### `export_files`

One file of the export kept as it is, because no rows hold all of it.

| column | what it holds |
|---|---|
| `id` | `<owner_id>#<name>` |
| `owner_id` | the product folder it is in (`Calendar`, `Keep`); under `Maps`, `My Activity` and `YouTube and YouTube Music`, the folder inside that too. While that folder is in the export, a file gone from it is deleted here |
| `name` | its path under `Takeout/` |
| `blake3` | the key of its bytes in `blobs.sqlite` |

### `export_records`

One record of a product whose files each hold the whole of their
records: a Keep note, a task list, an entry of My Activity, a piece of a
notebook, an app or a purchase, a Meet call.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the feed and what tells the record from the others: when a Keep note or a notebook was made (to the millisecond), a task list's id, an activity's product, time and words, a Google Play entry's date (and its title, where two share a date), a Meet call's ids; a notebook's source is keyed by its file |
| `payload` | the record as Google wrote it, where the export is JSON; a Meet call by its CSV header; an activity's `product`, `lines` and `caption` (each line a list of `text` and `href`) `whenStr` (the date as written) and `html` (the entry's own HTML); a chat's `turns`, oldest first, each `speaker` (`USER`, `MODEL`) and `html` |
| `feed` | `keep`, `tasks`, `my_activity`, `notebooklm`, `play_store` or `google_meet` |
| `file` | the file it is from, by its path under `Takeout/` |
| `occurred_at` | when it was made or happened, with its offset; NULL for a chat |

### `gemini_activity`

One entry of Gemini Apps activity (`My Activity/Gemini Apps/MyActivity.html`): a prompt and Gemini's response.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the prompt and its date line |
| `payload` | `promptText`, `responseHtml` (the response as the page's HTML), `attachedFiles` (each `file`, the name in the export, and `name`, as uploaded), `generatedImages`, `whenStr` (the date as written), `html` (the entry's own HTML) |
| `occurred_at` | the date as an RFC 3339 time with its offset |

### `gemini_attachments`

One file a Gemini entry names: an attached file, a generated image, or a preview.

| column | what it holds |
|---|---|
| `id` | `<activity id>#<attachment>` |
| `owner_id` | the entry, `gemini_activity.id` |
| `name` | `<activity id>/<filename>`, the file's name in `My Activity/Gemini Apps/` under the entry that names it, since a later export can give the name to another file |
| `blake3` | the key of its bytes in `blobs.sqlite`; NULL when the export does not hold it or it would not read |

### `keep_attachments`

A picture or recording on a Keep note.

| column | what it holds |
|---|---|
| `id` | `<note>#<file>` |
| `owner_id` | the note, `export_records.id` |
| `name` | the file's name as the note gives it |
| `blake3` | the key of its bytes in `blobs.sqlite`; NULL when the export does not hold it |

### `maps_photos`

One photo or video the account added to a Maps place, from `Maps/Photos and videos/`.

| column | what it holds |
|---|---|
| `id` | the media's file name (its sidecar's name less `.json`) |
| `payload` | the sidecar JSON: `title`, `description`, `creationTime`, `photoTakenTime`, `geoData`, `geoDataExif`, `imageViews` |
| `occurred_at` | `creationTime.timestamp`, Unix seconds, as an RFC 3339 time ending `Z` (the export names no time zone); kept as written when it is not a whole number |

### `maps_photo_files`

A Maps photo's media. A page links it by its key,
`…/ref/maps_photo_files/<file>`, whether or not it is held.

| column | what it holds |
|---|---|
| `id` | `<file>#<file>` |
| `owner_id` | the photo, `maps_photos.id` |
| `name` | the media's file name in `Maps/Photos and videos/`, the same as `owner_id` |
| `blake3` | the key of the media's bytes in `blobs.sqlite`; NULL when the media is missing or would not read |

### `maps_reviews`

One review the account wrote, from `Maps (your places)/Reviews.json`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the place id in `google_maps_url` and the review's `date` |
| `payload` | the GeoJSON `Feature`: `geometry`, and `properties` with `date`, `google_maps_url`, `location`, `five_star_rating_published`, `review_text_published`, `questions` |
| `occurred_at` | `properties.date` as written |

### `maps_saved_lists`

One place on a Maps list, from `Saved/<list>.csv`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the file, the place's `Title` and `URL`, and how many identical entries came before it |
| `payload` | `list` (the list's name, from its file name), `description` (the lines before the header), `position`, `row` (the CSV row by its header: `Title`, `Note`, `URL`, `Tags`, `Comment`) |
| `file` | the list's path under `Takeout/` |

### `maps_saved_places`

One starred or saved place, from `Maps (your places)/Saved Places.json`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the place's id (its `!1s…` id, else `cid=`, else the `q=` query of a dropped pin) and its `date` |
| `payload` | the GeoJSON `Feature`: `geometry`, and `properties` with `date`, `google_maps_url`, `location`, `Comment` |
| `occurred_at` | `properties.date` as written |

### `my_maps_placemarks`

One pin, line or shape on a My Maps map, from `My Maps/<map>.kmz`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the file, the layer's and placemark's names, its geometry, and how many identical ones came before it |
| `payload` | `map` (the KML `Document`: name, description), `folder` (the layer), `placemark` (the KML `Placemark` as JSON: `@attr` for attributes, `#text` for text), `position` |
| `file` | the map's path under `Takeout/` |

### `play_books_annotations`

One highlight, note, bookmark or listening position, from `Google Play Books/<book>/<book>.html`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the file, the entry's section, kind, quoted text, note, position and the moment its date names, and how many identical ones came before it |
| `payload` | `book` (title, author, narrator, links), `section` (`My notes`, `My bookmarks`, `Listening History`), `kind`, `fields` (the entry's parts by class name, `book-text`, `annotation-text`, `document-position-text`, `last-modified-date`, …), `position` |
| `file` | the book page's path under `Takeout/` |
| `occurred_at` | `last-modified-date` as an RFC 3339 time, read in the zone the page names; NULL when it did not read |

### `voice_attachments`

One file a Voice record carries: a picture in a text, or a call's recording.

| column | what it holds |
|---|---|
| `id` | `<message id>#<ref_name>` |
| `owner_id` | the record, `voice_messages.id`, or a greeting's `voice_greetings.id` |
| `name` | the file's name in `Voice/Calls/` (or `Voice/Spam/`, `Voice/Greetings/`) |
| `blake3` | the key of its bytes in `blobs.sqlite` |

### `voice_bills`

One row of the table in `Voice/Bills.html`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the row's cells |
| `payload` | `kind` (`bill`), `headers` (the table's column names), `cells` (this row's values) |

### `voice_greetings`

One voicemail greeting, from `Voice/Greetings/`.

| column | what it holds |
|---|---|
| `id` | a uuid minted from the file's name |
| `payload` | `kind` (`greeting`), `filename` |
| `blake3` | the key of the audio's bytes in `blobs.sqlite` |

### `voice_messages`

One text, or one call or voicemail, from a page under `Voice/Calls/` (or `Voice/Spam/`).

| column | what it holds |
|---|---|
| `id` | a uuid minted from the folder, conversation, time, sender and text (a text), or kind, folder, other party and time (a call) |
| `payload` | `id`, `kind`, `folder`, `conversation_key`, `conversation_display`, `when`, `when_raw`; a text adds `sender` (`tel`, `name`), `is_me`, `body`, `attachments`; a call adds `party` (`tel`, `name`), `transcript`, `duration` (ISO 8601, `PT13S`), `audio`; a recording with no page adds `orphan: true` |
| `conversation_key` | the other party's number; `group:<hash>` for a group; `label:<name>` when the file names no number; `unknown` |
| `occurred_at` | the time as RFC 3339 with milliseconds and its offset; NULL where it did not read |
| `kind` | `text`, `voicemail`, `missed`, `placed`, `received` or `recorded` |
| `folder` | `calls` or `spam` |

### `youtube_subscriptions`

One channel the account subscribes to, from `subscriptions.csv`.

| column | what it holds |
|---|---|
| `id` | the channel id (`UC…`) |
| `payload` | `channelId`, `channelUrl`, `channelTitle` |
| `channel_title` | the channel's title |

### `youtube_watch_history`

One entry of `watch-history.html`: a video watched, or an entry that names
no video (one since removed, a community post, an ad).

| column | what it holds |
|---|---|
| `id` | a uuid minted from the video id and the moment it was watched; from its words and that moment where it names no video |
| `payload` | `videoUrl`, `videoId`, `videoTitle`, `channelUrl`, `channelId`, `channelTitle`, `whenStr` (the date as written), `html` (the entry's own HTML); an entry that names no video has `lines` (each a list of `text` and `href`) in place of the first six |
| `occurred_at` | the date as an RFC 3339 time with its offset; NULL where its zone did not read |
| `video_id` | the video's id; NULL when the entry names no video |
| `channel_id` | the channel's id; NULL when the entry names no channel |
