# `datalib_search_index`: the search index

The search index is what a search reads to rank documents: a keyword
index of every searched document's messages, and each document's
embedded chunks with their vectors. It holds no document text. A
document comes in as a value (`IndexDoc`, drawn by `text.rs` from what
the source's render store says each piece says), so nothing here reads a
file or any markup. The text keeps the marks that say what a line or a
run is, such as a heading's `#` and a code's language, for the embedding
model; the keyword index's tokenizer reads past them. Everything here is
derived: lost or in an old shape, it is rebuilt from the render stores,
never migrated, with one exception: the vectors cost hours of embedding,
so each change of their shape, into the vectors file and then into a
file per model, is a migration (§"Meaning").

## Two files, two writers

| file | tables | written by |
|---|---|---|
| the grid index's file, `unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite` (plain SQLite, WAL) | `search_documents`, `search_nodes`, `search_fts`, `search_state`, `search_sources`, `search_uncounted` (`store.rs`) | the `unified_grid_and_search_index` step's keyword pass; `search_nodes.embedded`, each source's `embed` |
| the inference cache, `unified_grid_and_search_index/search_index/inference_cache.sqlite` | `vectors`, `vector_file` (`cache.rs`, `vector_file.rs`); `search_chunked`, `search_cut_nodes`, `search_chunks`, `search_discarded` (`chunked.rs`); `search_images` (`images.rs`) | each source's `embed` and `embed_images`, one at a time under the `embedder` lock; the index step's sweep, which never runs beside one |
| a vectors file per model beside it, `search_index/vectors.<model>.<generation>.f16` | the vectors themselves, no tables (`vector_file.rs`) | the inference cache's writers, in the same transactions |

**The keyword tables sit beside `datalib_nodes`** so that one query can
narrow by a filter through `datalib_nodes`' own indexes and rank what is
left. They are a *part* of that file (`grid_index::Part::Keywords`): the
file records each part's shape under its own key, and a change of shape
empties only that part's tables, so a new node column does not cost every
source's keyword index, and a new keyword table costs no node
(`datalib/backend/store_meta/README.md`). Every table this crate owns starts
with `search_` (`TABLE_PREFIX`).

**Each part of the file keeps its own cursor**, in a table emptied with
it, since one table for every part would go on saying an emptied part
holds rows it no longer does:

1. `source_cursors`, in the nodes' part (`Part::Grid`): the render store
   commit and tree the nodes are in line with. The grid's writer
   (`build_grid_index_for` in `etl/render/src/grid_index.rs`) reads each
   store's change list from that commit to HEAD
   (`IndexedMarkdownStore::changes_since`) and copies the nodes it names,
   and nothing else of their documents, a page at a time (`NODES_AT_ONCE`). After a
   compaction folds the store's history and the commit is gone, the diff
   starts from the commit that holds the same tree. Each source is one
   transaction with its cursor inside it, so a pass that stops or fails
   keeps every source it finished.
2. `contact_cursors`, in the contacts' part: written in the same
   transaction with the same commit. It is missing only after the
   contacts' part alone was emptied, and the next pass then fills the
   source's cards without reading its nodes again.
3. `search_sources`, in the keyword part: below.

**Several writers share the grid index's file.** Every write transaction
begins `IMMEDIATE`, so a writer waits for the other's lock rather than
failing when the other commits between its read and its write. The grid
holds the file for one source's load at a time, which is many minutes for
a large source loaded whole, so a keyword write waits up to an hour
(`WAIT_FOR_THE_GRID`), and writes in transactions of about a megabyte of
text (`PUT_BYTES`) and removes 500 documents at a time, so it never holds
the grid back for long either.

**`search_state.generation`** rises with every write that changes what the
index holds, so search knows to read its documents again without watching a
file the node tables' writes move far more often. A new index starts the
generation at a random number, so tables emptied and made again never count
up to the number a reader last saw.

**A keyword pass reads what moved since the last one.** `search_sources`
keeps, per source, the render store commit its last finished pass read,
that commit's tree and the text version it drew with. A pass runs after
the grid copy and reads each render store at the commit that copy read
(`source_cursors`), so the words indexed are those of the rows beside
them. A source the grid could not copy keeps the words it had.

The pass reads the render store's change list since the commit its last
one read (`IndexedMarkdownStore::changes_since`, the one the grid copy
reads too) and looks only at these documents:

1. Each one the list names: one of its nodes, pieces, edges, filings,
   images or photos changed, or its own render row or contact record did.
2. Each one under a node that was renamed or moved, or that came or went.
   Nothing of the document's own changed, but the names above it did, and
   its `In:` line and context (§"Words") hold them. The render store keeps
   no index to find these by, so they are read from `node_descendants`
   (`grid_index::nodes_under`): a renamed folder costs what is in it, not
   what is in its source.

Of each it reads the key and the *frame*: the title, the context and,
for a page, its facts line, which every row of the document repeats or
is found by (`IndexedMarkdownStore::index_frames`, `IndexDoc::frame`).
Then it files one of these:

1. **Nothing**, where the key is the one it holds.
2. **The pieces the list names, alone** (`Index::put_nodes`), where the
   frame is the one it holds. A message appended to a chat of ten
   thousand writes that message's row (`tests/cost.rs`).
3. **The whole document** (`Index::put`), where the frame moved or the
   index holds none of it.

`an_index_that_followed_every_change_is_one_filled_from_nothing` checks
that the three end as filing everything does.

It reads every document's key only when there is no commit to diff from:
the first pass, a new text version, or a pass after one cut short. The
tree names the commit again after a compaction folds the store's history,
as the grid index's cursor does. A pass writes a source in many short
transactions, so it deletes the source's `search_sources` row before it
writes anything of the source and writes it again once every document is
in (`keyword_pass` in `datalib_step/lib/src/search_index.rs`): a pass that
stops halfway leaves no row, and the next one compares each of the
source's documents with what the index holds. So does a pass whose
people's names moved since the last (`indexed_names`, below).

**A new text version empties the keyword tables once.** Every document's
key and frame hold `INDEX_TEXT_VERSION`, so a build that raises it owes
every row. FTS5 takes longer to clear a batch's old rows
than to write the new ones: it marks them deleted, and each time a tenth
of a segment is marked it rewrites the segment, looking every posting up
among the marks. So when no document in the index is in this build's
drawing, the step empties the tables before its passes
(`empty_if_all_owed` in `datalib_step/lib/src/search_index.rs`).
Until a source's pass has put its documents back, search finds none of
them, by words or by meaning. A pass stopped part way leaves documents
in this build's drawing, so the next step keeps them and puts the rest.
`search_sources` is emptied in the same transaction: an `embed` deletes
the chunks of documents a finished pass left out, and a later sweep
their vectors. Nothing is emptied while a searched source's render store
is in a shape this build cannot read, since no pass would put that
source back.

**Someone a message names by handle alone** (the people of Slack, Discord and most chat apps) is in
neither its text nor its envelope: a mention is a bare `@`. So a person's
new name moves no text and no vector. Where the text is read, in a
search's quote, the name on their card is put back (`text::Mark`). A library can ask for the
names in the text (`params.resolve_names`,
[`config_model.md`](/docs/dev/config_model.md#the-fan-ins-read-exactly-their-inputs)).
The step then works out what to call each person who has a card in the
source and writes that to `indexed_names`, one row for each source and
handle. What draws the text again later, an `embed` or a quote, reads the
names from there and never from a card or a contact, which may have moved
since. Any document may name anyone, so a pass that finds a name differs
from its row compares every document of the source; a chunk whose text
comes out the same keeps its vector. `indexed_names` is a part of the grid
index's file of its own (`grid_index::Part::Names`), so a file from before
it keeps its keyword tables.

**Rows are named by uuid**, the message's `datalib_nodes.uuid`, not by the
index's integer row id. A row removed and written again (a source reset,
then rendered anew) gets a new row id, and the keyword tables are
rewritten only when a document's text changes, so a row id stored here
would then name the wrong row.

## Nodes

**A document is cut into chunks node by node.** A node here is a message
of a conversation, or the part of a document before its first message
(`IndexDoc::nodes`). A node starts at a section that has a `lead` (the
author line a message is drawn with) and a uuid of its own, holds words,
and is not named by an earlier node or by the document; every section
before the first such one is the document's own node, named by its
`document_uuid`, and a section that starts no node stays with the node
before it. A document with no sections is one empty node.

**Each node has a hash** (`IndexNode::hash`): the blake3 of everything
that makes up its chunks' prompts, which is its
sections' uuids, leads and text, the document's title, head and context
(§"Words"), whether the node opens the document, and whether another
node of the document has words. When a document's text changes, the
cache compares each node's hash with the one it filed, cuts and files
only the nodes whose hash moved, and drops the nodes the document no
longer has. What still grows with the thread is reading it: an `embed`
draws the whole document again and reads the hashes held, one small row
per node.

**Cut node by node, a document gives exactly the prompts it gave cut
whole** (`a_document_cut_by_node_prompts_as_it_did_whole`). A chunk never
crosses a message, so a message's chunks are the same either way; the
two things a chunk's prompt knew about the whole document are carried
on the node: whether its text opens the document, which decides whether
the chunk is shown the document's head, and whether another node has
words, which decides whether a chunk that is only the head is dropped
(`chunk::Frame`).

**`search_chunked` looks like `search_documents`, and is kept apart from
it on purpose.** Each has one row per document, with its source, text
hash and text version, and while every source's `embed` is current the
two agree row for row. The text hash is the rendering's
`node_renders.text_hash_blake3` (each piece's text and the node it is
the body of) hashed with its front matter, its row's name, the names
of the places the document sits in and the names its people are drawn
under, if any (`IndexKey::drawn_now_of`), since its
title and facts come from the first two and its text's `In:` line and
its context (§"Words") from the last: a pull request closed, a document
renamed, or one whose folder is renamed, is drawn again though its
pieces did not change. They record different things: `search_documents`
is the rendering the keyword index holds, and `search_chunked` is the
rendering an `embed` cut the chunks beside it from. The cache cannot
read the second from the first:

1. **They differ whenever a source's `embed` is behind.** The keyword
   pass runs in the `unified_grid_and_search_index` step; the cutting
   runs in each source's `embed`, which comes after it and may be turned
   off or run by hand. Until it runs, `search_documents` names the new
   rendering and `search_chunked` the one the chunks were cut from, and
   the `embed` compares the two to find what to cut again (`cut_owed` in
   `datalib_step/lib/src/search_index.rs`).
2. **The keyword tables are emptied when their shape moves; the cache is
   not.** If the cache read the keyword index's rows, a keyword index
   rebuilt from nothing would make every source cut every document
   again.
3. **A chunk names its node by `node_id`**, a row of `search_cut_nodes`
   in its own file, which names its document by `doc_id`.
4. **Each text model has its own chunks.** A model counts the chunk
   budget in its own tokens and frames its own prompts, so the hashes
   one model's chunks are filed under name none of another's vectors.
   `search_chunked` names the model each document was cut for
   (`UNIQUE (document_uuid, model)`), and an `embed` cuts, files and
   owes only the pinned model's.
   An `embed` writes the cache as it goes and the grid index's file only
   when it marks what is embedded, and SQLite keys no row across two
   files.

**A row of `search_nodes` is marked `embedded`** so that how much of a
library is embedded is a sum in one file. The mark is kept in three steps
(`datalib_step/lib/src/search_index.rs`):

1. The keyword pass writes a piece that changed as a new row, which is not
   marked. The document's other rows keep theirs.
2. When a source's `embed` ends, finished or not, it takes the documents
   with a row not marked, and marks every row of those that were cut from
   the rendering the index holds and have a vector for every chunk. So
   what a killed `embed` did is marked by the next, and so is everything
   after the keyword index is built again.
3. An `embed` first takes the marks off the documents the cache has never
   cut, which is all of them after a change of model.

Each write notes its documents in `search_uncounted` in the same
transaction, and `grid_index::count_searched` adds them up the tree and
takes them off ([`datalib_nodes.md`](../../../docs/dev/datalib_nodes.md)).

## Words

`search_fts` is FTS5 with `content=''` and `contentless_delete=1`: the
postings and no stored copy of the text. `bm25()` works on it;
`snippet()` and `highlight()` do not, and nothing uses them.
`tests/fts_facts.rs` holds each fact on the SQLite we link. One FTS row is
one row of `search_nodes`: a piece of a document (a message, or a piece
of a page), named by its node's uuid and its order key, or the document's
title, named by the document's uuid with no order key. So one is dropped
and written without touching another. Its three columns:

1. `title`, on the title's row only: the `title` its renderer put in
   `node_renders.front` where it wrote one (a name it cut, whole), else
   its row's name (`text::title`). It finds the document, on no message,
   whichever of its messages a filter drops.
2. `body`: the piece's text.
3. `context`, on every row: the document's title, then the names of
   the places above it, where it sits and each place it is filed under
   (`text::context`): a Slack message's thread title, workspace and
   channel; a page's title and folders; an email's subject, account and
   the path of each label it is filed under. Names only, never a place's
   text. It is in no chunk's prompt, so it moves no vector.

`bm25` weighs them 2, 1 and 0.3: a word the row says itself counts
over three times one it is only filed under, so a message that says
"warp" ranks above one that is only in the `Warp core` folder. A search
asks through `bm25_counted` (`bm25.rs`), which scores the same but is told
how many rows hold each word, where `bm25` reads the whole list of a
word's rows to count them, for each statement. `Reader::rows_matching`
counts them, and `WordCounts` keeps the counts from one search to the next
until the index is written: a word such as "the" takes tens of
milliseconds to count on a large library, and is in every other search.

Every word typed is required, each quoted, so none is matched as a
prefix (`fts5_query` in `unified_grid_and_search_index/src/hits/lex.rs`,
`WordsQuery::every`). A row matches when every word is in its title,
body or context **and** at least one is in its own title or body:

```text
("netherfield" AND "darcy") AND {title body} : ("netherfield" OR "darcy")
```

So a reply saying "Darcy" in a thread titled "Netherfield ball" is found
by `netherfield darcy`, and a page's third piece saying "plasma" in
the folder `Warp core` by `warp plasma`. A row whose context alone
holds the words does not match: the place above it is what they name,
and it is found by its own title; one word is asked of the row's own
words alone. A conversation matches where one message holds every word
in this way, and the hit lands on that message: the words are ranked per
message, not per thread, so a thread whose words are spread over several
messages is found by meaning, not by its words. A page
(`search_documents.conversation = 0`) may also hold the words across its
pieces and their context, as long as its pieces say one of them
(`Reader::page_words`), ranked below one that says them in one place.
That takes one lookup per word. The rarest word goes first, and each one
after it is looked for only in the pages still left. When those are a
few, FTS5 is asked about each of their pieces in turn; when they are
many, reading the word's whole list is quicker (`few_enough_to_ask`).
`Reader::words` takes each document's best message in SQL before its
cut, so one long chat cannot fill the cut by itself.

A word, phrase or `-word` that filters (`text_clause` in
`unified_grid_and_search_index/src/db.rs`) is one word, so it is asked of
a row's own title and body alone.

**Words are indexed as written**, case and accents folded
(`tokenize='unicode61 remove_diacritics 2'`), with no stemming. A quoted
phrase is then exact, and meaning finds the other forms of a word. A
stemmer would only strip regular English endings, would merge words that
differ ("universe" and "university"), and would need a second keyword table
for quoted phrases.

**No symbol is indexed.** FTS5 drops the symbols it knows, and it knows
Unicode as of 2012: it reads `🤣` as a letter, so `thanks🤣` was one word
and `thanks` did not find it. `without_symbols` puts a space for every
symbol and punctuation mark outside ASCII, in what is indexed and in what
is asked for.

## Meaning

**A chunk is what is embedded.** Each message starts a chunk of its own;
a message longer than the budget (900 of the model's tokens, counted by
its tokenizer) is cut inside itself at the last paragraph, line, sentence
or word break, its pieces overlapping by 135 tokens; a heading of level
one or two starts a chunk too. `chunk.rs` says why each of those is so.

**The inference cache keys a vector by the prompt it was made from.**
`search_chunks.hash` is the blake3 of the exact string the model is shown
(`prompt.rs`: the frame, the title, the chunk's text), and `vectors` holds
`(model, hash) → vector`. A model is a pure function, so an entry is never
wrong, only unused: another model or another prompt simply misses, with
nothing to invalidate. An `embed` asks which of its chunks' hashes the
cache lacks and embeds only those, which means:

- a thread that grows re-embeds its new messages and nothing before them
  (`a_grown_thread_keeps_its_earlier_chunks`);
- an edit under one heading re-embeds that heading's chunks
  (`an_edit_under_one_heading_moves_only_its_chunks`);
- the same chunk under the same title in many documents, a signature or
  a footer, is embedded once;
- a change to the chunker re-embeds only the chunks whose text moved.

A document whose title changes re-embeds all its chunks, since the title
is part of every chunk's prompt. So does a page whose facts change: each
of a page's chunks opens with them (`text.rs`), `Source:` first, then an
`In:` line for where the page sits and one for each place it is filed
under, both read off its render store's tree, then what its front
matter says (`Kind:`, `Author:`, …). A folder renamed above a page
reaches its `In:` line on the next keyword pass
(`a_document_that_moves_is_put_again`).

**A picture is embedded as an image, by the node it is of.** A
source's `embed_images` step reads the pictures the grid index lists
for it: a Lightroom photo's preview or the JPEG an Apple Photos
library drew of a photo, else the photo's original drawn turned and
cropped as its app shows it (`source_photos`), or an image a
message, an email or a note carries (`row_images`, read from the
source's blob store, an email's out of the stored message). It decodes
each one, turns it as it is shown, scales it to what the model reads, and
hands the model those pixels. The vector depends on them alone, so it is
kept under their blake3 (`datalib_embedder::ModelPicture`), and that hash
decides whether a picture is embedded: pixels with a vector are not
embedded again, whichever file or node they come from. It is in the
same `vectors` table and vectors files as text, under a model of its
own (`image_key`: the text model, its image projector and the tokens an
image is scaled to). `search_images` files each picture by its node and
which of the node's pictures it is (`picture`: `""` for a photo, which
is its own one picture, else the blob's blake3), with the document it
is in, the words its reader used for what it read (for Lightroom, the
render, its size and its turn; for Apple Photos, the file's name, size
and modification time; for a blob, its hash), and either that
hash or why there were no pixels to hand the model. What is filed decides
only whether a file is read: one whose filing has not changed is not read
again. A picture that did not decode is filed under its words and the
formats this build decodes (`datalib_embedder::DECODES`), so a build that
decodes more reads it again. A vector filed before pictures were kept by
their pixels stays under the hash of its file until that picture is read
again. A picture is not cut into chunks: one picture, one vector.
`Reader::held_images` hands them out as chunks, each covering its node's
row, so a picture is scored as a chunk is.

**The sweep keeps a short list of models** (`kept_models`): the pinned
one, its image key, and any listed in
`datalib_runtime::models::KEPT_EMBED_MODELS`, which nothing embeds with
any more but whose vectors are kept so the two can be compared on one
library. It deletes every vector, chunk, image and vectors file of a
model off the list. A model leaves the list when its
comparison is done, and the next sweep deletes what it held. The cache
is a file of its own so that rebuilding the keyword index, or the grid
index, never throws embedding work away.

**A vector nothing names is deleted in time, not at once.** Finding
them reads every chunk and every vector, and one left behind costs only
its bytes. So each write that deletes or replaces filed chunks or images
adds how many to `search_discarded`, and the sweep looks for unnamed
vectors once that count reaches a quarter of the slots the vectors files
hold, then starts it from nothing. It deletes every vector of a listed
model that none of that model's chunks or images names; a listed model
with nothing filed keeps all its vectors.

**A cache in another shape is emptied; one a newer line wrote is
refused.** Opening the cache as its writer (`InferenceCache::open`)
drops every table when the tables `_datalib_meta` records are not this
build's, and makes them again. When only the chunk and image tables
moved it drops those alone: each `embed` cuts its documents again and
each `embed_images` reads its pictures again, and both find their vectors
cached. Two older shapes of the vectors it moves instead, one after the
other, each in one transaction, keeping every vector; a reader refuses
either until then:

1. Vectors in the `vectors` table, before the vectors file (`cache::convert`).
2. One vectors file for every model, which is named for EmbeddingGemma
   300M (`cache::key_by_model`).

The open then rewrites the file in 16 KB pages (`cache::PAGE_SIZE`). The
`unified_grid_and_search_index` step's `--prepare` does both
and the pages (`cache::rewrite`), and says so on its progress line.

A cache whose `datalib_version` is a
newer `major.minor` than this build's is refused before that, with the
`NewerBuild` error naming the build that wrote it, and keeps every
vector (`a_cache_a_newer_line_reshaped_is_refused_and_kept`): those
vectors cost hours of embedding.

## The vectors files

**The vectors are in files of their own, not in SQLite, one per
model.** `vectors.<model>.<generation>.f16` beside the cache holds every
vector one model made as a unit vector in half precision (`half.rs`),
`dim` values each, little-endian, end to end, with no header: slot `n`
is at byte `n × dim × 2`. `<model>` is the stem of the model's file and
the first 8 hex digits of the BLAKE3 of its key
(`vector_file::name_of`), so a person sees which model a file holds, and
two pins of one model file are two files. A row of `vectors` names its
slot in its model's file; a vector of zeros, which no query is near, has
no slot. The 32-bit vector the model returns is not kept: something that
needs more precision embeds again. Each model's file has its own
generation and its own `dim`, so a search reads only the file of the
model it embedded its query with.

The cache's `vector_file` row of each model names its current
generation, `dim`, and how many slots are committed. Its rules, which
are what make mapping a file safe:

1. **An append** (`InferenceCache::put`), under the write lock, cuts the
   file to its committed length (dropping what an interrupted writer
   left), appends, calls `sync_data`, and then commits the new rows and
   the new committed length in one transaction.
2. **A committed byte never changes, and the file never shrinks below
   its committed length.** A reader maps only the committed bytes of the
   generation it read in the same snapshot as the slots, so it never
   sees a byte move and never reads past the end of the file, which
   would end the process with `SIGBUS`.
3. **The sweep deletes rows and leaves their slots unused.** When fewer
   than half of a model's slots are named, it compacts that model's file
   (`InferenceCache::compact`): it writes the file of `generation + 1`
   holding the named vectors,
   ordered by source and document so each document's chunks sit
   together, then commits every row's new slot and the new generation in
   one transaction, and deletes the old file. A reader that has the old
   one mapped keeps reading it (a deleted file stays readable while it
   is mapped); one that read the old generation but had not opened it
   yet finds it gone and reads again. After its commit it deletes only
   that model's generations below its own.
4. **A file the cache does not name is deleted only under the write
   lock.** Opening the cache, and the sweep, delete every vectors file
   lying beside it that is not a model's committed generation: one a
   writer that stopped left, a model's the sweep forgot, or one an
   earlier build named. They read which generations are
   committed and delete inside one `BEGIN IMMEDIATE` transaction. A
   compaction holds that lock from before it writes the next generation
   until it commits it, so the file it is writing is never one found
   unnamed.

**Search ranks by brute force, over the mapped file.** The applet maps
the committed part of the file (`vector_file::Mapped`) and holds, per
document, only its pieces' uuids and its chunks' places and slots; the
vectors are file pages, which the operating system can drop under memory
pressure without writing them anywhere and read back from the disk. The
rows it is built from are several times its size as text, so they are
read a few hundred documents at a time (`read::BUILT_AT_ONCE`): all of
them together once took the applet to over 1 GB on a library of 230,000
documents. A search compares the query with
every chunk its filters keep, which is exact. It walks the chunks in
slot order, not document by document (`Held::best_chunks`), so it reads
the file front to back, each vector once, and the operating system's
read-ahead serves it. There is no approximate-nearest-neighbour index:
doltlite's `vec1` is compiled out of what we ship, and what it would and
would not do with a filter is in
[`doltlite.md`](../../../docs/dev/doltlite.md) § "Vector search: vec1".
An index is worth building when a search's time is the problem, not
before.

The model, and why its vectors can be trusted, are
[`../embedder/README.md`](../embedder/README.md).

How a search uses the index is [`docs/dev/search.md`](../../../docs/dev/search.md).
