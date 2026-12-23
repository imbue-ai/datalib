# Organize: raw rows to nodes and documents

A source's raw rows become nodes and documents here, and stay right as
the raw rows change. A source writes plain functions. This crate decides which of them
to run again after a change, and nothing in a source has to think about
that.

## What a source writes

An ordered list of functions ([`Organize`](src/lib.rs)). Each has:

- **units**: what it is run once for. A row of a table, a distinct value
  of a column ("each `thread_id` in `emails`"), or one fixed name.
- **`build(unit, reader)`**: returns the documents, nodes and helper rows
  that unit owns. It sees no data but what it asks the reader for: raw
  rows, helper rows, and whether the bytes of a file are held.
- **`version()`**: bump it when `build` would answer differently for the
  same rows. That function's units are all built again.

A **helper table** passes facts from one function to a later one: which
calendar each event is on, say. A function reads only helper tables that
an earlier function writes.

## What the store records

The documents and nodes go in the source's render store
(`IndexedMarkdownStore`), each under the function and unit that made it.
Beside them:

| table | what |
|---|---|
| helper tables | their rows, each with the function and unit that owns it |
| `organize_reads` | every question a unit asked: a table, a column, a value (`*` is the whole table) |
| `organize_owed` | units still to be built |
| `organize_failed` | units whose `build` returned an error, and the error |
| `organize_problems` | what each unit found wrong with a raw row |
| `organize_raw_cursor`, `organize_raw_shapes` | the raw commit `organize_owed` was worked out for, and each raw table's shape then |
| `organize_functions` | what each function was when it last ran: its version, where its units come from, the source's settings |

## A run

1. **Owe.** Diff each raw table from the cursor's commit to the new one.
   Every changed row, as it was and as it is, owes the units it names and
   the units that asked a question it answers. The cursor moves in the
   same transaction.
2. **Build**, function by function in order, a batch of units at a time.
   A batch's questions of one kind go out as one statement. What a unit
   returns replaces what it owned, in the transaction that clears it from
   `organize_owed`. A changed helper row owes later units exactly as a raw one does.

A unit nothing names any more is not built: its rows and reads are
deleted. That is all there is to deleting.

Everything of a function is owed when there is nothing to diff from, its
row in `organize_functions` would differ, or a raw table it reads changed
shape.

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
   Bytes are not rows: a hash the blob store had lost is recorded, and
   each run starts by owing whoever asked for one it holds now. Bytes it
   holds do not change.
4. *So a unit that is not owed would return what it returned before.*
5. *Helper tables are the same argument again.* Functions run in order, so
   by the time one is built, all it can read is finished, and by 1 to 4 is
   what a run from nothing has.
6. *Stopping loses nothing.* The cursor and `organize_owed` move together, and a
   unit leaves `organize_owed` with its rows. A later diff adds to what is owed.
7. *Each row has one owner*, so replacing one unit's rows cannot undo
   another's, and the order of building within a function does not matter.

What this rests on, and where each is held:

| rule | held by |
|---|---|
| `build` reads only through the reader | **the author**; the reader is all it is given, and waiting on anything else is an error |
| a changed `build` has a new version | **the author** |
| every setting `build` uses is in `Source::params` | **the author**; a function can hold one that is not |
| bytes once held keep their type and are not lost | the blob store's one writer, which forgets only what no row names; an upgrade that gives held bytes another type (`BlobCas::retype`, for email) has to come with a new version |
| a table read is one the source lists | refused when read |
| no function reads a table that is not finished | refused when read |
| one owner to a row | the first of two units that claim a node has it; for a helper row, refused when written |
| a read by column has an index | refused when read |

## Problems

Nothing here goes only to the log. Each problem is stored with the unit
that found it, and goes when that unit is built without finding it:

| what went wrong | what is shown | the problem is on |
|---|---|---|
| a raw row holds JSON that will not parse | the unit is built without that row | the row, once, however many units read it |
| a unit's `build` returned an error or panicked | what the unit made before | each document it keeps |
| a unit's `build` failed and it had made nothing | nothing | the source |
| two units claim one node | the first one's, by function and then by unit | the source, naming the one left out |
| part of a document cannot be drawn | the rest, with "This could not be shown." in its place | that piece's node |

The last is found by a trial: each document is drawn once as it is stored
([`trial.rs`](../render/src/trial.rs)). A drawing depends on nothing but
the stored document and the code, so whoever opens it later gets the same
result, and opening a document never has a problem to write.

A unit that failed is tried again when something it read changes, or its
version does. The claim above is only for a store where nothing has
failed: a run from nothing has no old documents to keep.

## Open

- **A lost file that comes back does not start the step.** The runner
  goes by the raw store's version, which has no blobs in it
  (`raw_store_version`), so a page keeps saying the file is missing until
  something else starts the step.

## How it is tested

- `src/tests.rs`, `src/document_tests.rs`: every pair of changes to a
  small source, and random histories with runs cut off, each compared
  with a run from nothing; and each kind of problem.
- [`organize_replay`](../organize_replay): each real source's functions on
  made-up rows, and a tool that walks a copy of a real store through its
  own commits forwards, backwards, shuffled and cut off.
