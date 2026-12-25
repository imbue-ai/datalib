# Messages render

The raw store is `chat.db` table for table
([`../apple_messages/INGEST.md`](../apple_messages/INGEST.md)), so
everything that reads meaning into it is here. Each `chat` row is one
document (kind `Messages Chat`) through
[chat-common](../../chat-common/README.md), its messages under it.

## Incrementality

`src/organize.rs` is a list of functions for the
[organize engine](../../organize/README.md), which runs each again when a
row it read changes.

| function | one for each | makes |
| --- | --- | --- |
| `placed` | `chat` row | its `organize_chats` row: its guid, which its node is minted from |
| `called` | `message` row | its `organize_messages` row, by which an inline reply finds it |
| `tapback` | `message` row that is one | its `organize_reactions` row, by which the message it is on finds it |
| `message` | `message` row | the message, with its attachments and the tapbacks on it |
| `chat` | `chat` row | the chat, with its members and what its messages add up to |

## The body is not in `message.text`

Since macOS Ventura the `text` column is usually NULL and the body is in
`attributedBody`: Apple's `typedstream` archive of an NSAttributedString.
The archive is a fixed prefix, the class name, then the string as a
length-prefixed UTF-8 run:

```
… NSString 01 94 84 01 2b <len> <utf-8 bytes> 86 …
```

The `94` is a back-reference to NSObject, the third class the archive
named. Some bodies are an NSMutableAttributedString holding an
NSMutableString instead; that names two more classes first, the
reference is `95`, and the rest is the same. So the decoder takes any
back-reference there (`0x92` and up), not one fixed byte.

`<len>` is one byte below 0x80, else `0x81` and two little-endian bytes,
else `0x82` and four. `typedstream.rs` reads exactly that and nothing
else; the attribute runs after it (message parts, mentions, the
attachment's transfer guid) are not needed. A message that is only an
attachment has the body `U+FFFC`, which is dropped. A body that is not
such an archive becomes a message with no text, and a problem on that
message says so, with the size of the body and none of its bytes.

A tapback carries an `attributedBody` too ("Liked “…”"), which is never
read. A count of undecodable bodies over the whole table is therefore
larger than the problem count by the tapbacks among them.

### Diagnosing an undecodable body without reading it

The problem says only the body's size, so a person can share what is
wrong without sharing what was said. Group the bodies that fail by their
structure: the header, the five bytes after the `NSString` class name
(they end at `+`, before the length and the text) and the classes the
archive names. Run against the source's store, read-only:

```sql
SELECT count(*) AS n,
       associated_message_type BETWEEN 2000 AND 3999 AS tapback,
       hex(substr(attributedBody, 1, 16)) AS header,
       hex(substr(attributedBody,
                  instr(attributedBody, CAST('NSString' AS BLOB)) + 8, 5)) AS after_NSString,
       instr(attributedBody, CAST('NSMutableString' AS BLOB)) > 0 AS mutable
  FROM message
 WHERE (text IS NULL OR text = '') AND attributedBody IS NOT NULL
 GROUP BY 2, 3, 4, 5;
```

```sh
datalib-doltlite -readonly <root>/<source>/ingest/entities.doltlite_db < probe.sql
```

A header that is not `040B73747265616D7479706564…` ("streamtyped") is a
different format; an `after_NSString` other than `01 9x 84 01 2B` is a
layout the decoder does not know.

## Which chat a message is in

A `message` row that no `chat_message_join` row puts in a chat has
nowhere to go. It is left out and reported as a problem on
`message:<rowid>`, saying whether no join row names it or the join names
a chat the `chat` table lacks.

A message that a damaged `chat.db` joins to two chats is the chat with
the larger rowid's, so that one item is never in two documents.

## Dates, tapbacks, replies and group events

`message.date` is nanoseconds since 2001-01-01, or seconds in a database
older than about 2011; the two are told apart by magnitude. `0` is "no
date" and becomes a null `created_at`, not the epoch.

A tapback is a `message` row whose `associated_message_type` is
2000–2005 (love, like, dislike, laugh, emphasize, question; 2006 is a
custom emoji in `associated_message_emoji`) with
`associated_message_guid` naming the target as `p:<part>/<guid>`. A
3000-series row withdraws one; they are applied in date order, so a
withdrawn tapback is absent rather than struck.

An inline reply carries `thread_originator_guid`, the guid of the
message that started the thread it was sent in; it is a reply edge to
that message when the chat holds it. A `chat.db` from before inline
replies has no such column. `item_type != 0` marks a group event
(participant added or removed, a rename, someone leaving), drawn as a
system line that names who did it (`handle_id`, or "You") and, for one
added or removed, who it was done to (`other_handle`), each a chip.

## Ids

A chat is keyed by its `chat.guid` and a message by its `message.guid`,
both minted by Messages and the same in every copy of one Apple ID's
database ([`entity_ids.md`](/docs/dev/entity_ids.md)).
