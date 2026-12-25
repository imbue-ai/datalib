# WhatsApp: what becomes what

The raw store is msgstore's own tables plus `wa_db_contacts` and
`wa_media_files` ([`../whatsapp/INGEST.md`](../whatsapp/INGEST.md)).
Chats render through
[`chat-common`](../../chat-common/README.md): a `WhatsApp Chat` holds its
`WhatsApp Message`s, and a `WhatsApp Reaction` is on its message.

## Ids and names

The rowid graph is resolved to natural keys and the uuids are minted from
those (`src/render/ids.rs`; a message is `(chat jid, key_id, from_me)`),
so a uuid never contains a rowid though the store is keyed on them.

A jid is named by the first of: its address-book name, its
`lid_display_name`, the name the person set, its phone number, the raw
jid, each looked up under the jid and, for a linked id, under the phone
number `jid_map` gives it. The same rows are each person's card under the
source's `People` (`JidNames::directory`): every name the entries give,
the name they set, company and title, keyed by the number.

## What a message draws as

Its body is `message.text_data`; `message_text` and
`message_media.media_caption` are not rendered. The rest depends on its
`message_type` and on which table has a row for it:

| the message | draws as |
| --- | --- |
| has a `message_media` row | an attachment, whatever its type |
| has a `message_call_log` row (type 90) | a system line: "Missed voice call from Riker", "Video call to Riker, 4:12" |
| has a `message_location` row (type 5, or 16 for a live location) | a message: "Location: [Ten Forward, Deck 10](geo:37.8,-122.47)", the place's name and address where it has them and its coordinates otherwise, and a live location where its sharing ended; the message's row is placed there |
| type 15, deleted | a system line: "Riker deleted a message" |
| type 99, an album (the media messages after it are its photos) | a system line: "Riker sent an album" |
| type 7, a system notice | a system line, its text if it has one |
| a media type (1–4, 9, 13, 20) with no media row and no text | a message: "Photo, not in this backup" |
| any type with text | a message (a system line from type 50 up) |
| any other type with no text | a system line naming the type, and an `uncovered_type` problem on the document |

A person a system line names is a chip, by their number.

A system notice whose chat the backup no longer has is dropped, with a
`deliberate_loss` warning. The TNG backup
(`../whatsapp/tests/fixtures/whatsapp_tng/tng.json`) has a message for
each row of the table and one for that dropped notice. The type codes and
where each comes from are beside `body_of` in `src/render/parse.rs`;
WhatsApp publishes none of them.

An attachment is linked by its key, its path under the backup root,
whether or not the file is held, so copying `Media/` in later fills the
links the documents already have.

## Reading the store

`src/render/parse.rs` reads up front only what every chat looks up:
`chat`, `jid`, and for names `lid_display_name`, `jid_map` and
`wa_db_contacts`. It finds from their keys alone, reading no message's
text, what no page will show (a chat with no jid, a message in no such
chat or a second with one's natural key, a reaction to a message no page
shows), so their `problems` are whole every pass. Then it reads a page of
chats at a time, cut by how many messages they hold, counted without
reading one: their `message` rows, and for those messages `message_media`
⋈ `wa_media_files`, `message_call_log` ⋈ `call_log`, `message_location`
and `message_add_on` ⋈ `message_add_on_reaction`.

The incremental scan (`src/render/render.rs`) asks `dolt_diff_<table>`
for each table's changed rows and walks them up to a `chat._id` — at HEAD
for a row that still exists, at the previous commit for one that was
removed, since a rowid is the same row at either — and then to a JID the
same way. A chat only the previous commit can name is one the phone
deleted, and its documents are dropped.
