# Baby Connect: what becomes what

One document per child, from the `kids`, `users` and `entries` tables
(`../baby_connect/INGEST.md`). A child with no entry has no document.

## The document

- **Title**: the child's name, `Wesley`, and the note that times are
  read as UTC where it applies (below): the body of the child's
  `Opening`.
- **Days**: a `##` heading per day, a `<time>` of the date, in order,
  each the body of a `Part` named by the date (`Undated` for entries
  with no date, first).
- **Entries**: one `msg` block each, in clock order, keyed by the
  entry's uuid. Its first line is the time, the kind of entry in bold
  (`categories.rs`: the web page's own codes, a kind every 50, its
  variants just above it) and who logged it. Then the app's sentence
  for it (`Txt`), then the note typed with it (`n`) as a block quote.

## The time

An entry's `Pdt` and `Utm` are a clock reading with no zone. The render
step's `time_zone` (an IANA name) makes it a moment, with that date's
daylight saving. A reading in the hour the clocks skip is moved past
it, which is what the clock on the wall read; one in the hour they
repeat is the first of the two. With no `time_zone` the reading is
taken as UTC and written `Z` (the clock unknown), the page says so, and
each document carries a warning problem row
(`entry_time_assumed_utc`).

## Nodes

| node | kind | notes |
|---|---|---|
| the child | `Child` | the document; created and modified are its first and last entry |
| the opening | `Opening` | the title |
| a day | `Part` | named by the date, or `Undated` |
| an entry | the kind's name (`Nursing`, `Diary`, …) | `author` who logged it, with an `email:` handle when the account names their address; the body is the sentence and the note. Its child is the document it sits in (below) |

## The tree

A child (`Child`) is the document's one container, both a place and
what is read together, as a chat is. Its opening and its days sit in
it, and each entry sits in its day, sorted by its time.

## Ids

A child and an entry are keyed by Baby Connect's id. An entry's uuid
carries its time. The opening and a day are keyed by the child's id and
what they are, a day by its date (`ids::part`).
