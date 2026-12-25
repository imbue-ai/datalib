# Google Takeout: what becomes what

The raw store is [`../google_takeout/INGEST.md`](../google_takeout/INGEST.md)'s.
Every feed is drawn through chat-common, except Maps' reviews and
places and what `export_records` holds, which are doc-common documents.
`render::PAGES` lists every page that many rows are on. The kinds are in
`src/kinds.rs`; each document sits in a place of kind `Google Product`, one per product
folder of the export (`render::product_node`).

| feed | documents |
|---|---|
| Google Chat | one per space, titled by its `group_info.json` name; a direct message by its members (`src/chat.rs`) |
| Google Voice | one per conversation (`src/voice.rs`); bills and greetings are not rendered |
| Gemini, YouTube history | one activity feed each, oldest first (`src/gemini.rs`, `src/youtube.rs`); a YouTube entry that names no video shows its lines |
| YouTube subscriptions | one, by channel name; they have no dates |
| Maps reviews | one each, at the place and the time it was made (`src/maps.rs`) |
| Maps starred places | one list, a node per place (`src/maps.rs`) |
| a Maps Saved list | one each, a node per place (`src/maps.rs`) |
| Maps photos | one feed (`src/maps_photos.rs`) |
| a My Maps map, a Play Books book | one each (`src/pages.rs`) |
| a Keep note, a task list, a notebook | one each (`src/exports.rs`) |
| My Activity, Google Play | one per product, one per list, newest first (`src/exports.rs`) |
| Google Meet | one, newest call first (`src/exports.rs`) |

- **A Chat message** draws its text, whose thread it answers, the
  message it quotes, the links, Drive files, videos and Meet links its
  annotations name that its text does not show, a call, its attachments,
  its reactions, its labels and the account's star, and says when it was
  edited. Its earlier versions fold in above it. A quoted message is a
  quote only: the export names it by its author and text, never its id,
  so no reply edge can point at it. A message with nothing to show is a
  note.
- **A Gemini entry** is two items, the prompt by the account and the
  response by Gemini, its HTML turned to markdown. The files the prompt
  attached are the prompt's attachments; the images Gemini generated are
  the response's.
- **A record of `export_records`** draws what reads as words (a note's
  text and checklist, a task's notes, an activity's sentence with its
  links, a chat's turns), then every other field as a two-column table,
  its name in words (`firstInstallationTime` as `First installation
  time`). So a field Google adds shows with no change here, and none is
  a warning. Left out are the `…Html` copies of a Keep note's text, the
  ids nothing can be looked up by, and My Activity's product and "Why is
  this here?", which say the same on every entry.
- **A NotebookLM turn** is a question by the account or an answer by
  NotebookLM. Its id is its place from the oldest, since it has none.
- **A Maps review** draws the questions Maps asked after it, with the
  answers. A review's or saved place's `Comment` is the sentence Google
  writes where it has no location for the place, and is a note, not text.

- **A Saved list's place** is located, first one that answers: by the
  review or starred place whose link holds the same Google id (`cid`);
  by the pin in its own link; by the S2 cell in its link, whose middle
  may be 5 km off, so it is drawn as `Approximate location` with that
  radius (`src/places.rs`, `src/s2.rs`). Google exports no date for it,
  so it has none, and says when the same place was starred or reviewed.
- **A list's title and what it says above its places** are the list's
  own body, its first piece, and each place's box is its own node's. A
  review is one piece, the document's own.

**What render does not read is a warning**, on the entry, the message or
the page, by the value's shape: every unread key of a
Saved list, a placemark, a book's entry, a Chat message,
`group_info.json` or `user_info.json` (on its row). So is a date that
does not read.

## Incrementality

`src/organize.rs` is a list of functions for the
[organize engine](../../organize/README.md), which runs each again when a
row it read changes.

| function | one for each | makes |
| --- | --- | --- |
| `starred` | `chat_users` row | the messages the account starred, in `organize_starred` |
| `found_by` | review, starred place or `export_records` row | what others find it by, in `organize_found_by`: Google's number for the place, or a notebook's folder |
| `item` | row of any table of things | its nodes, and in `organize_takeout_said` what it says of the page it is on |
| `saying` | different thing said of a page | its row of `organize_takeout_sayings`, and the note at the top of a map or a book |
| `page` | page something is on | the page, with what is on it added up |
| `product` | product a page is in | the place it is |

Three things on a page are looked up, each by key or index:

- the message that started a Chat message's thread, whose id is the
  thread's own;
- the starred place and the review of a place on a list, by Google's
  number for it;
- a notebook's own record, which is its page's node, by its folder.
