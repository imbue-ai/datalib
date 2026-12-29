# Organize: raw rows to nodes

A source's raw rows become nodes here, and stay right as the raw rows
change. A source writes plain functions. This crate decides which of them
to run again after a change, and nothing in a source has to think about
that. Every source is built this way but Perseus, which shows one built
without it (`AllAtOnce`, [`etl/render/src/all_at_once.rs`](../render/src/all_at_once.rs)).

## What a source writes

A [`Source`](src/lib.rs):

- **`functions`**: an ordered list. Each says what it is run once for,
  its **units**: a row of a table, a distinct value of a column ("each
  `channel_id` in `messages`"), or one fixed name. A unit may come from
  several places, and is there for as long as one of them names it.
- **`build(function, unit, reader)`**: returns the nodes and helper rows
  that unit owns. It sees no data but what it asks the reader for: raw
  rows, helper rows, whether the bytes of a file are held and what they
  are, and what a document's nodes add up to. The bytes come last: a batch
  is handed only so many at once (`Reader::bytes`). A source whose files
  stay in the person's own folder asks by path and hash
  (`Reader::bytes_on_disk`).
- **`version`**: one number for the source. Bump it when `build` would
  answer differently for the same rows; every unit is built again.

A node ([`NodeParts`](../render/src/node_parts.rs)) is its row and all
that is stored of it alone: what it says, its links, the pictures it
carries. **There is no way to hand over a document with what is in it.**
Discord's chats are two functions:

| function | units | what it makes |
|---|---|---|
| `message` | each row of `messages` | the message, and a node under it for each reaction |
| `conversation` | each `channel_id` in `messages` | the chat's own node: its name, where it sits, and `adds_up` |

`Reader::adds_up(document)` is the document's first and last date, how
many messages it has, who took part and how it starts, worked out from the
stored nodes by one query for a whole batch of documents. So a new message
in a chat builds two nodes, however long the chat is.

A **helper table** is how a later function finds the rows it needs. A
function reads only helper tables that an earlier function writes.
Calendar's is `organize_events`: which raw row says which event, and
which series and calendar that event is in. Of what an event says it holds only
its status, which is why a cancelled occurrence has no node:

| function | units | what it makes |
|---|---|---|
| `read` | each row of `ics_objects`, `google_events` and `calendly_events` | rows of `organize_events` |
| `event` | each `event_uuid` in `organize_events` | the event's document, from every calendar that has it, its series and its occurrences |
| `calendar` | each row of `calendars`, each `calendar_id` in `organize_events` | the calendar |
| `account` | one | whose account it is |

A run stops when the raw store lacks a table the source reads, unless it
lacks them all: no download has filled it yet, and it holds nothing. One that
only some stores have, such as a kind of file an export left out, the
source names in `Source::optional`: it holds nothing where it is missing,
and its rows are read once it is there.
A column only some have is `text("…").optional()`, and is null where it is
missing. What a row says only in its JSON, or in two columns together, is
`value(&THE_INDEX)`: a
[`RawIndex`](/datalib/backend/etl/src/raw_index.rs) that the ingest declares
and makes. Look something up that way before you write a function that
copies it into a helper table. A join table, keyed by two columns, is
declared with the one it is read by as its key, and `Reader::list` gives
every row that key names.

## What the store records

The nodes go in the source's render store (`IndexedMarkdownStore`), a
batch at a time (`put_parts`), whatever documents they are in. Beside
them:

| table | what |
|---|---|
| `organize_functions` | the functions the store was made by: the table and column each one's units are named by, and the helper table it writes |
| `organize_nodes` | the function and unit each node is from |
| helper tables | their rows, each with the unit that owns it |
| `organize_reads` | every question a unit asked but for the rows that name it: a table, a column, a value (`*` is the whole table). What a document adds up to is asked of `datalib_nodes`, by `document_uuid` |
| `organize_owed` | units still to be built, numbered in the order they will be |
| `organize_problems` | what each unit found wrong with a raw row, and the error of one that would not build |
| `organize_raw_cursor` | the raw store's file, its commit `organize_owed` was worked out for, and a stamp of all else that decides what the store holds: the source's version and settings, and each raw table's shape |
| `organize_shape` | how all of these were declared. A build that declares them otherwise makes them again: a hash of it is among the source's params (`shape_hash`), so the step's `--prepare` asks for a run |

`organize_raw_cursor` is also how a step that is no `Source` follows a raw
store: the sensors' `render_time_series` keeps one in its own store
(`Cursor`, `changed_rows`).

What each column holds is said on the structs that declare them
([`organize_tables.rs`](../../schema/src/organize_tables.rs)) and in the
page generated from those,
[`render_store_tables.md`](../../../../docs/dev/render_store_tables.md). A
helper table's is said where its `Table` is declared.

**From a node to its raw row**, with SQL alone: its `organize_nodes` row
gives a function and a unit, `organize_functions` the table and column that
name the unit, and `organize_raw_cursor` the file and commit to look in.

```sql
-- in the render store: where to look
SELECT f.table_name, f.column_name, n.unit, c.raw_store, c.raw_commit
  FROM organize_nodes n JOIN organize_functions f USING (function), organize_raw_cursor c
 WHERE n.uuid = '<node>';
-- there, if `table_name` is a raw table
SELECT * FROM dolt_at_<table_name>('<raw_commit>') WHERE <column_name> = '<unit>';
```

A `column_name` that is no column is an index of that table, on what a row
says some other way. The `WHERE` then takes its expression, which this
gives, in place of the name:

```sql
SELECT substr(sql, instr(sql, '(')) FROM sqlite_master WHERE name = '<column_name>';
```

A `table_name` that starts `organize_…` is a helper table in the same store, and its
columns say where to go next.

## A run

1. **Owe.** Diff each raw table from the cursor's commit to the new one.
   Every changed row, as it was and as it is, owes the units it names and
   the units that asked a question it answers. The cursor moves in the
   same transaction.
2. **Build**, function by function in order, a batch of units at a time.
   A batch's questions of one kind go out as one statement, and the units
   that are rows of a raw table are taken in the order that table is
   stored, so a batch's own rows are read as one run of neighbours; a row
   the run does not reach is looked up by its key. The next batch's rows
   are read while this one is written, and the units of a batch are built
   side by side. What a unit
   returns replaces what it owned, in the transaction that clears it from
   `organize_owed`. A changed helper row owes later units exactly as a raw one does.

A unit nothing names any more is not built: its nodes, rows and reads are
deleted. That is all there is to deleting.

Everything is owed when there is nothing to diff from, or when the stamp,
`raw_store` or `organize_functions` is not the run's own. That is the same
path with a longer list.

## Why the result is right

**Claim**: when a run finishes and nothing has failed, the store equals
the one a run from nothing makes at the same raw commit, `organize_reads` included.

1. *A unit's output depends only on its name, the settings and the
   answers it got.* `build` is a pure function and the reader is its only
   source of data.
2. *Ask it again and the first answer that differs is one it was
   recorded asking for.* Up to that point it has had the same answers, so
   it asks the same questions.
3. *An answer changes only if a row that matches the question, before or
   after, changed.* Both sides of the diff are looked up in `organize_reads`, so
   that unit is owed. A question with no rows for an answer is recorded
   too, so a row that arrives later is noticed.
   Bytes are not rows, and what is asked of the blob store is not
   recorded: it keeps every file a row names, unchanged.
4. *So a unit that is not owed would return what it returned before.*
5. *Helper tables are the same argument again.* Functions run in order, so
   by the time one is built, all it can read is finished, and by 1 to 4 is
   what a run from nothing has.
6. *What a document adds up to is an answer too.* It is recorded like any
   other, and whoever asked is owed when a node in the document, other than
   its own, is written, changed or removed. A function that asks comes
   after every one that puts nodes in the document, so the answer is
   finished when it is given.
7. *Stopping loses nothing.* The cursor and `organize_owed` move together, and a
   unit leaves `organize_owed` with its rows. A later diff adds to what is owed.
8. *Each node and row has one owner*, so replacing one unit's rows cannot undo
   another's, and the order of building within a function does not matter.

What this rests on, and where each is held:

| rule | held by |
|---|---|
| `build` reads only through the reader | **the author**; the reader is all it is given, and waiting on anything else is an error |
| a changed `build` has a new version | **the author** |
| every setting `build` uses is in `Source::params` | **the author** |
| bytes once held keep their type and are not lost | the blob store's one writer, which forgets only what no row names; an upgrade that gives held bytes another type (`BlobCas::retype`, for email) has to come with a new version |
| a file on disk is what its row says | the hash: one that holds other bytes is answered with none, until a sync gives the row the new hash |
| a table read is one the source lists | refused when read |
| no function reads a table that is not finished | refused when read |
| no function asks what a document adds up to before it is finished | refused when a node in it is written |
| one owner to a row | the first of two units that claim a node has it; for a helper row, refused when written |
| a read by column has an index | refused when read |

## Problems

Nothing here goes only to the log. Each problem is stored with the unit
that found it, and goes when that unit is built without finding it:

| what went wrong | what is shown | the problem is on |
|---|---|---|
| a raw row holds JSON that will not parse | the unit is built without that row | the row, once, however many units read it |
| a unit's `build` returned an error or panicked | what the unit made before | the node it keeps |
| a unit's `build` failed and it had made nothing | nothing | the source |
| two units claim one node | the first one's, by function and then by unit; the other unit's other nodes stay | the source, naming the one left out |
| what a node says cannot be drawn | "This could not be shown." in its place | that node |

The last is found by a trial: what each node says is drawn once as it is
stored ([`trial.rs`](../render/src/trial.rs)). A drawing depends on nothing but
the stored document and the code, so whoever opens it later gets the same
result, and opening a document never has a problem to write.

A unit that failed is tried again when something it read changes, or its
version does. The claim above is only for a store where nothing has
failed: a run from nothing has no old nodes to keep.

## How it is tested

- `tests/engine.rs`: every pair of changes to a
  small source, and random histories with runs cut off, each compared
  with a run from nothing; and each kind of problem.
- [`organize_replay`](../organize_replay): `World`, for a source's own
  tests, fills a raw store with made-up rows and compares with a run from
  nothing after every change; and a tool that walks a copy of a real store
  through its own commits forwards, backwards, shuffled and cut off.
