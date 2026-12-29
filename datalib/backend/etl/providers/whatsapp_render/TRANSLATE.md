# WhatsApp: what becomes what

The raw store is msgstore's own tables plus `wa_db_contacts` and
`wa_media_files` ([`../whatsapp/INGEST.md`](../whatsapp/INGEST.md)).
Chats render through
[`chat-common`](../../chat-common/README.md): a `WhatsApp Chat` holds its
`WhatsApp Message`s, and a `WhatsApp Reaction` is on its message.

## Ids and names

The rowid graph is resolved to natural keys and the uuids are minted from
those (`src/ids.rs`; a message is `(chat jid, key_id, from_me)`),
so a uuid never contains a rowid though the store is keyed on them.

A message holds its people's handles: a phone number, or a linked id
where `jid_map` gives it none. Their names are on their cards under the
source's `People`, one for each handle that something names, with every name the address book
and WhatsApp give under any jid of theirs, their company and their title.
A group is named by its subject. A chat with none, or a blank one, is
named by the first of: the address-book name,
the `lid_display_name`, the name the person set, their phone number, the
raw jid.

## What a message draws as

Its body is `message.text_data`, or `message_media.media_caption` where
that is empty; `message_text` is not rendered. The rest depends on its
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
| any other type with no text | a system line naming the type, and an `uncovered_type` problem on the message |

A person a system line names is a chip, by their number.

A system notice whose chat the backup no longer has is dropped, with a
`deliberate_loss` warning. The TNG backup
(`../whatsapp/tests/fixtures/whatsapp_tng/tng.json`) has a message for
each row of the table and one for that dropped notice. The type codes and
where each comes from are beside `body_of` in `src/body.rs`;
WhatsApp publishes none of them.

An attachment is linked by its key, its path under the backup root,
whether or not the file is held, so copying `Media/` in later fills the
links the documents already have.

## Incrementality

`src/organize.rs` is a list of functions for the
[organize engine](../../organize/README.md), which runs each again when a
row it read changes.

| function | one for each | makes |
| --- | --- | --- |
| `person` | jid, of `jid` or the address book | its `organize_people` row: its handle, or its name where it has none |
| `placed` | `chat` row | its `organize_chats` row: its jid, which every id in it is minted from |
| `message` | `message` row | the message, with its media, call or place and the reactions on it |
| `chat` | chat a message is in | the chat, with what its messages add up to |
| `reaction` | `message_add_on_reaction` row | nothing: a problem, where no message shows it |
| `people` | source | `People`, the place the cards are in |
| `card` | handle in `organize_people` | that person's card |

Messages are in the order of `sort_id`, which is WhatsApp's own and what
a chat's `last_read_message_sort_id` is a place in.
