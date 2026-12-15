# Google Takeout: what becomes what

The raw store is [`../google_takeout/INGEST.md`](../google_takeout/INGEST.md)'s.
Every feed is drawn through chat-common. The kinds are in `src/kinds.rs`;
each document sits in a place of kind `Google Product`, one per product
folder of the export (`render::product_node`).

| feed | documents |
|---|---|
| Google Chat | one per space, titled by its `group_info.json` name; a direct message by its members (`src/chat.rs`) |
| Google Voice | one per conversation; bills and greetings are not rendered |
| Gemini, YouTube history, Google Maps | one activity feed each, oldest first (`src/feeds.rs`) |
| YouTube subscriptions | one; they have no dates |
| a Saved list, a My Maps map, a Play Books book | one each (`src/pages.rs`) |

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
- **A Maps review** draws the questions Maps asked after it, with the
  answers. A review's or saved place's `Comment` is the sentence Google
  writes where it has no location for the place, and is a note, not text.

**What render does not read is a warning**, on the entry, the message or
the conversation's first one, by the value's shape: every unread key of a
Saved list, a placemark, a book's entry, a Chat message,
`group_info.json` or `user_info.json`. So is a date that does not read.
