# How search works

For someone changing search: what a search does from the typed line to
the rows shown, what it reads, how its SQL is kept fast, and how to
measure it. The query language is in
[`searching.md`](../user/searching.md); the columns searched are in
[`datalib_nodes.md`](datalib_nodes.md). Plans:
[`documents_to_blocks.md`](plans/documents_to_blocks.md),
[`index_management.md`](plans/index_management.md).

## Where things are

| what | where |
|---|---|
| the search box's grammar, with no table in it | `query/` (`datalib_query`) |
| every key a grid takes, in one table | `unified_grid_and_search_index/src/keys.rs` |
| the SQL the keys become, the repo that runs it | `unified_grid_and_search_index/` |
| the keyword index, the chunks and the vectors | `search_index/` |
| text and images to vectors | `embedder/` ([README](../../datalib/backend/embedder/README.md)) |
| a request, from its query to its answer | `applets/src/unified_grid_and_search_index/` |
| the writers | `etl/render/src/grid_index.rs` for the grid index, `search_index/src/store.rs` for the words in it, `datalib_step` for each source's `embed` |

All are under `datalib/backend/`. The applet is the one server of a
search: the app, `datalib-applet search` and an agent's HTTP request get
the same answer from it.

## What a search reads

Two plain SQLite files under `unified_grid_and_search_index/`, for every
source together. Neither is doltlite.

**The grid index**, `unified_grid_and_search_index/db.sqlite`, written by
the `unified_grid_and_search_index` step alone. Its nodes and the tables
beside them (`datalib_nodes`, `row_people`, `row_sources`,
`node_descendants`, `node_filings`, `contact_records`) are described in
[`datalib_nodes.md`](datalib_nodes.md), its keyword tables (`search_*`)
in [`search_index/README.md`](../../datalib/backend/search_index/README.md)
§"Two files, two writers", and `edge_kinds` in [`edges.md`](edges.md).
The tables search reads that are described nowhere else:

- `rows`: the same rows as `datalib_nodes`, narrow: each one's row id,
  uuid and document. A uuid typed as it is finds its row and its
  document's rows here, since no term holds a row's own uuid.
- `terms`, `vals`, `names` and their full-text tables: who and what each
  row names, for `from:`, `label:` and an address or an upstream id
  typed as it is. `names` is filled from `row_people` and each row's own
  author (`nodes_by_author_name`).
- `term_kinds`: the word for each number in `terms.kind`
  (`SearchTermKind`). A number missing from it is retired, and is never
  given again.

**The inference cache**, `search_index/inference_cache.sqlite`, holds
each document's chunks and where each one's vector sits in the vectors
file of its model beside it; the applet maps the pinned model's file
read-only ([`search_index/README.md`](../../datalib/backend/search_index/README.md)
§"The vectors files").

A reader requires the shape this build writes, checked inside each read
([`store_meta/README.md`](../../datalib/backend/store_meta/README.md)),
and reads inside one transaction, so one answer is of one state of the
index. The applet reads the grid index up to four requests at once
(`READS_AT_ONCE`), so a slow grouping does not hold up the rest of the
page.

## The keys

Every key is a row of one table (`keys::grid()`): the name it is typed
by, its aliases, what it reads (a column, the search terms, the tree,
what only one kind of row has) and whether its value folds case
(`Case`). A term is parsed, checked and suggested by that row alone:

1. **Parsed**: a key not in the table is refused, naming the ones there
   are. A value whose key takes a closed set of words (`severity:`,
   `change:`, `is:`, `muted:`) or a form (a time, a box, a node's id) is
   checked here, and a folded word is read as the word's own spelling.
2. **Read against the library** (`IndexRepo::read_values`, after
   `with_people` has read the person's stores): a key that matches a
   value whole and folds it (`kind:`, `source:`, `channel:` and the
   other names, `subject:`, `code:`, `step:`) is read as the spellings
   the index holds, so `kind:photo` is `kind:Photo` and the key's own
   index still answers it (`held.rs` says how they are read). Any other
   key's term is tried alone.
3. **Checked against what the key can hold**: a value no row matches
   finds nothing if it is in the set the build or the config defines
   for the key (`keys::Defined`), and refuses the search otherwise,
   naming the values the key holds and then the rest of that set. The
   sets are the kinds `datalib_etl_render` defines for `kind:`, the ids
   of the groups and steps in `config.toml` for `source:` and `step:`
   (the applet reads the file on every search: the index has a node for
   each only once a sync has run since the config changed), and every
   problem `Reason` for `code:`. So `kind:Problem` in a library with no
   problem, or `source:<id>` before that source's first sync, answers
   empty. A key with no such set
   (`channel:`, `subject:`, `camera:`, …) takes only what the library
   holds.
4. **Suggested** (`IndexRepo::key_values`): the values the key holds,
   among the rows the rest of the query keeps, then the rest of its
   set: the same ones a refusal names.

No list names every kind: a source's kinds are in its render crate,
which the applet does not link, and Beeper composes its kinds from
what upstream names. So `kind:` takes the kinds the library holds and
those every library can hold, and a source's kind no row has yet is
refused.

Four kinds of term are not read against the library, so a miss on
them finds nothing rather than being refused:

1. a person key's (`from:`, `to:`, `with:`, …), which also reaches the
   handles the contacts store and the names seen beside them give it;
2. a key that finds what a person said in the Annotations app
   (`label:`, `rating:`, `pick:`, `comment:`);
3. a cell a place key reads as a range of the map;
4. an id (`under:`, `id:`), which names one thing: the Library opens a
   source on `under:` its data before a sync has given the index a node
   for it.

## What a search does

`answer_search` in the applet. A query is parsed into **terms** (the keys,
and the free text that filters: a quoted phrase, `+word`, `-word`, an id
or an address) and **free text** (the words to rank by). `with_people`
then turns `me` and `contact:` into handles.

**With no words**, the terms become one SQL `WHERE`, and the listing is the
uuids it keeps, newest first or in the sort asked for. A page is then read
by uuid. A grid sorted newest first opens at now: how many of its rows are
still to come is a binary search of the listing, which reads the stamps of
some twenty rows.

**With words:**

1. **The terms become the rows they keep** (`keyed`), and per document
   either all of it or certain messages (`kept_of`). Nothing is ranked that
   a term would drop. The answer is worked out once, and a words statement
   takes it as two bound JSON arrays (`KeptRows`): a person filter can take
   a second, too long to evaluate in each statement. Here a term also takes
   what a document hands the rows in it (§"What a node is handed"). A
   quoted phrase or a `+word` is said by a row's own text, or for it by its
   document's title (`text_clause`); of one document, the rows that say it
   themselves come first (`said_first`), and the others are kept only where
   none of those is: `from:` drops a thread's own row, which holds its
   subject. `-word` drops both kinds.
2. **Words rank documents** (`word_hits`): BM25 over the pieces holding
   every word, each document at its best piece, a conversation's
   message holding them itself. A piece holds a word its document's
   title or a place above it names, as long as it says one of the words
   itself, so `netherfield darcy` finds the reply saying "Darcy" in the
   thread titled "Netherfield ball"
   ([`search_index/README.md`](../../datalib/backend/search_index/README.md)
   §"Words").
3. **Meaning ranks documents** (`meaning_ranking`), unless `semantic:off`:
   the query is embedded once and scored by cosine against every chunk
   vector of the kept documents, and separately against every picture
   vector, each down to the one cutoff. The two are one ranking
   (`nearest_first`): each document once, at the nearer of its text and
   its pictures, so a document whose picture is nearer is placed at that
   picture's row.
4. **Words and meaning are fused** by weighted reciprocal rank (`fuse`),
   words first, one entry a document (§"How the rankings are fused").
   **Nothing is cut to its best**: the cutoff on meaning is the one limit
   on what a search finds. The list is sorted by date and grouped after
   this, and a list cut to its best thousand has lost the newest by then.
5. **Each document opens on one of its rows** (`land`): the message its
   hit named where the terms keep it. That is worked out in memory, for
   every document found, since a sort or a grouping needs every row.
6. **A sort or a grouping orders those rows**, which go to SQLite as one
   bound JSON array of uuids (`among_rows`): a hundred thousand take a
   few milliseconds to pass, where reading them back out one row at a time
   costs far more.
7. **A page is quoted** (`quote`): only the rows a page shows have their
   text read, and each reads only the pieces it needs. What a row is
   quoted from is what matched:
   - **found by words**, that row's text, from the line where
     a row's length of it holds the most of the query's words; of several
     such places, the one where they are closest together, then the first
     (`Quoter::closest`). Where that line begins too far back to show
     them, the quote starts at their sentence, or at the first of them;
   - **found by meaning alone**, the chunk that was nearest
     (`search_index::Passage`), from the sentence where the same search of
     it begins, or from its top when it is short or holds none of the
     words. The chunk's bytes count into the text drawn for the index, so
     the render store draws the pieces up to the chunk again and gives back
     its words without the marks (`IndexedMarkdownStore::passages`);
   - **found by both**, that chunk, when both found the same item, unless
     the row's text holds more of the words together somewhere else, and
     then as by words (`Quoter::better_in_item`);
   - **found by a picture**, or moved by the terms to another row, as by
     words.

   A quote from further into the row than its opening words comes with
   `quoted_at` (`search::QuotedAt`): the item or the chunk it is of, the
   byte it starts at and a hash of its words. No store keeps a chunk's
   text, and this copies none: the document reads the words there again as
   it opens (`GET /doc/{document_uuid}/quote`), and gets none if they have
   changed ([`cards.md`](cards.md) §"Prebuilt views").

A part that fails costs that part and says so. The list and what the terms
keep are cached under the query and the grid index's commit, so the next
page slices what the first one ranked; a list ranked by free text also
under the inference cache's file as it was, so an `embed` or
`embed_images` that files new vectors is read by the next search.

**Ahead of any search**, `warm.rs` runs two searches by meaning (`warm
up`, `from:me warm up`), so the model, every vector and where the
messages of the documents `from:me` reaches start are held before a
person asks. It runs them again when the index or the inference cache
moves, at most once every `warm_every_minutes` of the applet's `params`
(5 by default): an `embed` moves them every few seconds, and each run
scores every vector twice.

## What a node is handed

A fact is written on one node and is true of more: a page's author wrote its
headings, a subject is every email's in the thread. A search with words
tests each row by its own facts and by what its document hands it
(`Facts::OwnAndHanded` in `db.rs`), looked up as the search runs, so nothing
is stored twice:

| Fact | Handed to | Where |
|---|---|---|
| the title | every row | `text_clause`; for the words ranked by, each section's `context` column and `kept_on` in `search_index` |
| the author | a row with none | `Handed::WhereUnsaid` on `from:` |
| the time | a row with none | `time_clause` |
| the people in it | every row | `Handed::Always` on `with:` |
| its place | every row | `under:` and `at:`, in a listing too |

**A listing (no words) tests a row's own facts**, which are what it shows:
`from:picard` would otherwise list every heading he wrote.

Three searches still find too little. Each is a test expected to panic in
`applets/src/unified_grid_and_search_index/search_context_tests.rs`, which
fails once the search works:

1. `from:A with:B` with no words, for what A said in a chat B is in: no one
   row is both.
2. A channel by a word of its name: the keyword index holds documents.
3. A problem by a word of what went wrong, for the same reason.

## How the rankings are fused

A document scores, over the rankings it is in, the sum of
`weight / (K + rank)`, with ranks from 1: the words' weight is 0.75,
meaning's 1, and `K` is 5 (`FUSED_WEIGHT`). It is shown with the words'
hit when the words found it, and a tie keeps the words' document first.

Rank, not score, because the two scores are not on one scale: BM25 is
unbounded and depends on the query's words, and EmbeddingGemma 2's
cosines are bunched. A rank means the same whatever the model.

The two numbers were chosen on a private set of about 600 queries against
one real library (`scripts/search_eval.py run --modes 0 --rankings 1000`
keeps every ranking of each query, so a fusion can be scored offline).
Against equal weights and a `K` of 60 they find far more of the queries
written in other words or another language, at the price of a document a
few typed words were copied from now and then falling to second or third
([the evaluation](audits/2026-12-16_search_measurements.md#how-the-rankings-are-fused)).

## The statements, and what each reads

Each takes its `WHERE` from `db::build_where`.

| what it is for | built by | reads |
|---|---|---|
| the listing | `dolt_repo::listing_sql` | indexes alone, when each key has one and the index holds what it is sorted by; else the kept rows too, from the table |
| the rows the terms keep, for ranking (step 1) | `db::matching_sql` | row ids from the indexes, then `rows` |
| a grouped grid's groups | `dolt_repo::groups_sql` | indexes alone by source or by kind; else the kept rows too, from the table |
| the values a key suggests | `group::values_sql` | the kept rows, from the table |
| one page's rows | `rows_by_uuids` | those rows |

`at:<node>` is looked at first: one statement asks which ways the node
holds rows (`at_node::FACTS_SQL`), and the clause asks for those alone.

**A search is fast while it reads index pages alone.** `datalib_nodes` is wide,
and on a big library most of it is not in memory: fetching a row an index
named can be a read from disk, and a search that fetches a few hundred
thousand takes half a minute. Nearly every slow search we have found read
the table to test a second key.

**A search by place or time reads `track_cells` first.** `tracks::read` runs
inside the search's own read, finds the recorded tracks that were there then,
and hands `build_where` their uuids. In an index with no tracks it is one seek
for each resolution. What the table is for:
[`datalib_nodes.md`](datalib_nodes.md) §"Where a track went".

**Where the table has to be read, it is read in its own order.** A listing
sorted by a column its index lacks (`created_at`, a name, a size, an author),
or a grouping by one, finds its rows as a set of row ids first, and reads
them by those. Read as the index named them instead, each row was a page from
another part of the file: 1.4M rows sorted by name took 28 to 40 s from a cold
disk, and by row id 8 to 15 s, the two timed in turn on a busy machine. An
index on one such column would be 0.1 GB on that library and serve that one
sort.

**A listing comes back as one row**, its uuids in one JSON array: the driver
hands rows over one at a time, a second or two for a million of them.

### The indexes

Declared on `DatalibNode` (`#[portable_table(index = …)]`), and made only in
the grid index, not in the render stores that also hold a `datalib_nodes`.
One is for the newest-first order, and one for each key the search bar
filters on:

```
(key, touched_at_utc, is_document, uuid [, source_id, kind])
```

The stamp puts a key's rows in the order the grid shows, and `is_document` and
`uuid` let the listing be answered without the row. A key whose one value many
rows share ends in the source and the kind too: `source`, `kind`, `change`,
`is:document`, and the place, the parent and the document that `at:`,
`channel:`, `project:`, `org:`, `account:`, `calendar:` and `subject:` read.
`source:` and `kind:` beside the key, what `-source:` and `-kind:` leave out,
and a grouping or a sort by either are then all answered without the row.
`is:document -kind:…` took 27 to 52 s when each document's kind was read from
the table, and takes under half a second from the index. A key whose value
names one thing (`id`) has few rows to read, and ends at the `uuid`. Each is
0.15 to 0.2 GB on a 1.4M-row index, the kind about 20 MB of it.

`source:`, `kind:` and the other keys on a column stay columns rather than
search terms: as terms they saved 0.6 GB of a 5.4 GB file, and made a listing,
a grouping and a sort by such a column slower.

A filter with no index (`email:`) and a negated key but `-source:` and
`-kind:` read every row of whatever else the search names, or of the table.

### What the planner is told

SQLite chooses an index by how many rows it thinks a value has. With
nothing to go on it takes every key to narrow alike, and reads a whole
source to find none of it in a channel. We tell it, once, in the table it
reads its statistics from: `sqlite_stat1`, written by
`grid_index/planner_ranks.rs`, the same in every library, and part of the
index's shape.

| rank | rows per value, of a pretended million | of |
|---|---|---|
| flag | 100,000 | `is:document` |
| source | 10,000 | `source` |
| many | 1,000 | kind, change |
| some | 100 | place, author |
| few | 10 | a document's rows, a parent's, a node by name, location |
| one | 1 | id |

**These are ranks, not counts.** The planner compares them and nothing
else, so they need only be in order and far apart, and nothing is measured
in a library. True numbers are worse: a source as a quarter and a kind as
a twentieth are near where SQLite would rather read an index whole than
search it, and plans then turn on small differences. Of 100 tables with
every number wrong by up to 1.5 times, none gave a wrong plan for any of
309 statements; at 3 times, 4 did.

The order can be wrong for one library, a small source beside a large
account. Beside `source:` a wrong order costs little, since the key's
index holds the source. Between two other keys (`account:a kind:k`) no index holds
both, and no figure is right for every value: it reads the rows of one.

Two things statistics cannot say:

- **A set of row ids** (a person's rows, a quoted phrase's) is taken to be
  25 rows, whatever it is, and read from the table. Beside a key an index
  starts with it is tested instead, with a `+` (`db::set_of`); alone, a
  search starts from it.
- **A range** has no figure either, so a place is not asked for as ranges
  (a large `bbox:` is a hundred, a `near:` a thousand) but as the set of row ids
  they hold, read off the location index. As one `OR` a range, SQLite
  added up a price for them that walking every row by date beat: half the
  globe beside `after:1900` took 38 s on a library of 1.4M rows, and 0.03
  s as a set.

Where no key narrows a search it walks `nodes_by_touched`, and what that
costs turns on whether the walk leaves the index. Testing 1.4M rows by
row id takes a second or three; fetching a column the index lacks from the
table, for each of them, took most of a minute. So beside no such key,
what `-under:` and its like leave out is a set of row ids too
(`under_node::left_out_of_a_walk`). Beside one, building the set is the
slower way, and the columns are tested.

Dropping an index deletes its row of `sqlite_stat1`, so the code that
makes the indexes again (`init_schema` and `create_search_indexes` in
`etl/render/src/grid_index.rs`) writes the ranks first and makes the
indexes after: making an index changes the schema, and that is what
makes a connection already open read `sqlite_stat1` again.

### What SQLite's planner does

Each of these is a test in
`unified_grid_and_search_index_tests/planner_facts.rs`, so a new SQLite
that changes one says which:

- **Two equalities with no statistics are a tie**, and which index it goes
  to can rest on the order they were made in. So two files in one shape
  can plan differently: an upgrade makes new indexes last.
- **A `likelihood(…)` on one equality breaks the tie.**
- **An `OR` of two keys, with no statistics, takes a third key's index**:
  `is:document` beside two ways to be at a node read every document.
- **Two `IN` sets one index covers are tried in pairs.** A `+` before a
  column keeps it from its index, and leaves its set to be tested.
- **`ANALYZE` counts the rows with no value as one value**, so a key most
  rows leave empty is rated wider than a source.
- **Our SQLite is built without `STAT4`**, so statistics are one average
  per column: it cannot tell a source of 585,000 rows from one of 2,000.
- **Declared statistics are believed whatever the table holds**, so an
  empty file plans as a full one, and a test can check a plan on an
  empty file.
- **One statement joins at most 500 `SELECT`s, and one expression nests
  at most 1,000 deep**, so a list written into the SQL as one `UNION ALL`
  arm or one `OR` per item fails once the list is long.
- **Ranges bound as one JSON array and joined first are one walk of the
  index each**, however many there are
  (`datalib/backend/etl/README.md` §"Binding a set of values: one JSON
  array").

### Why not `ANALYZE`

It measures what a store holds when it runs, so two libraries plan one
statement two ways ([`etl/README.md`](../../datalib/backend/etl/README.md)
§"Indexes"), and it was measured to be wrong here: on a library of 1.2M
rows it rated one channel as holding more rows than one source, and
searches the ranks answer in milliseconds took seconds or over 30 s
([the timings](audits/2026-12-16_search_measurements.md#analyze-against-declared-ranks)).

### Adding a key or an index

A key on a column is declared on it, `#[col(…, search = "…")]` on
`DatalibNode` (`etl/macros/README.md` §"Searched tables"), with `fold`
when its value matches in any case, so a key, its column and the SQL
that reads it cannot drift apart; a new column is
[`datalib_nodes.md`](datalib_nodes.md) §"Adding a column". Any other key
is a row of `keys.rs`. Then:

1. Give the key an index of the shape above, or put it in `SCANS` in the
   test and say why people rarely narrow by it.
2. Give the index a rank; `every_index_of_the_grids_rows_has_a_rank_and_no_other`
   fails without one.
3. `every_filter_key_is_served_by_an_index` checks each key's plan uses
   its index, and `beside_a_key_a_source_is_tested_never_walked` checks it beside
   `source:`, `is:document`, `after:`, a person and an unindexed key, in
   every statement above but the suggestions, with the indexes made in
   either order.
4. Where one index is always right, name it (`INDEXED BY`).
5. Find rows as a set of row ids first, and fetch last: every index ends in
   the row id, so `rowid IN (SELECT rowid FROM datalib_nodes WHERE …)` costs
   index pages.

## Measuring

**The plan first**, in a test, over an index the step's own code made.

**Then the time, on a clone of a real library** (`cp -c`; never the live
one), with the app's own SQLite and the statement as the code builds it:

```sh
bazelisk build //third-party/doltlite:doltlite
bazel-bin/third-party/doltlite/doltlite -readonly 'file:<clone>?doltlite_engine=sqlite'
```

A near-copy of the statement, or the system's `sqlite3`, can plan
otherwise: both have misled us. Take a cold run (a fresh clone is cold)
and a warm one, and CPU apart from wall time.

**Then the whole search**, with
[`scripts/search_eval.py`](../../scripts/search_eval.py), whose
docstring is its manual: ranks and times over a set of queries, kept
beside the library it was made from. For a first look, one command runs it
over the example library's checked-in questions
([`search_quality/`](../../examples/pride_and_prejudice/search_quality/README.md)).
A slow search worth fixing is worth a case there: a target in the biggest
source, beside a key that keeps much of it, and for a search with no
words, one of its `orderings`.

**And the filters**, with
[`scripts/filter_eval.py`](../../scripts/filter_eval.py): which rows a
search keeps, against an answer worked out without the index's derived
tables, and its times with the same filters typed in every order.

What each kind of search cost on one real library of 1.2M rows, listed
and grouped by author, is in
[the audit of 2026-12-16](audits/2026-12-16_search_measurements.md#what-each-kind-of-search-costs).
