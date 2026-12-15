# `datalib_search_index`: the search index

The search index is what a search reads to rank documents: a keyword
index of every searched document's messages, and each document's
embedded chunks with their vectors. It holds no document text. A
document comes in as a value (`IndexDoc`, drawn by `text.rs` from the
plain words the source's render store makes of each piece), so nothing
here reads a file or any markup. Everything here is
derived: lost or in an old shape, it is rebuilt from the render stores,
never migrated, with one exception: the vectors cost hours of embedding,
so each change of their shape, into the vectors file and then into a
file per model, is a migration (§"Meaning").

## Two files, two writers

| file | tables | written by |
|---|---|---|
| the grid index's file, `unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite` (plain SQLite, WAL) | `search_documents`, `search_nodes`, `search_sections`, `search_fts`, `search_state`, `search_sources` (`store.rs`) | the `unified_grid_and_search_index` step's keyword pass |
| the inference cache, `unified_grid_and_search_index/search_index/inference_cache.sqlite` | `vectors`, `vector_file` (`cache.rs`, `vector_file.rs`); `search_chunked`, `search_cut_nodes`, `search_chunks` (`chunked.rs`); `search_images` (`images.rs`) | each source's `embed` and `embed_images`, one at a time under the `embedder` lock; the index step's sweep, which never runs beside one |
| a vectors file per model beside it, `search_index/vectors.<model>.<generation>.f16` | the vectors themselves, no tables (`vector_file.rs`) | the inference cache's writers, in the same transactions |

**The keyword tables sit beside `datalib_nodes`** so that one query can narrow
by the grid's filters through `datalib_nodes`' own indexes and rank what is
left. They are a *part* of that file (`grid_index::Part::Keywords`): the
file records each part's shape under its own key, and a change of shape
empties only that part's tables, so a new grid column does not cost every
source's keyword index, and a new keyword table costs no grid row
(`datalib/backend/store_meta/README.md`). Every table this crate owns
starts with `search_` (`TABLE_PREFIX`).

**Several writers share the grid index's file.** Every write transaction
begins `IMMEDIATE`, so a writer waits for the other's lock rather than
failing when the other commits between its read and its write. The grid
holds the file for one source's load at a time, which is many minutes for
a large source loaded whole, so a keyword write waits up to an hour
(`WAIT_FOR_THE_GRID`), and writes in transactions of about a megabyte of
text (`PUT_BYTES`) and removes 500 documents at a time, so it never holds
the grid back for long either.

**`search_state.generation`** rises with every write that changes what
the index holds, so search knows to read its documents again without
watching a file the grid writes far more often. The applet's held
chunks (`HeldVectors` in `unified_grid_and_search_index`) are read again
only when it or the inference cache's file has moved; a write of the
grid alone moves the shared file and nothing else, and costs one read of
the generation. A new index starts the generation at a random number,
so tables emptied and made again never count up to the number a reader
last saw.

**A keyword pass reads what moved since the last one.** `search_sources`
keeps, per source, the render store commit its last finished pass read,
that commit's tree and the text version it drew with. The next pass
reads the render store's diff since that commit
(`IndexedMarkdownStore::index_keys_since`) and looks only at the
documents it names: a document whose row, rows, filings, layout or
pieces changed. It reads every document's key instead when there is no
commit to diff from (the first pass, a new text version, a cut-short
pass), or when a place that documents sit under was renamed or moved,
since that moves the `In:` line of every document below it and the
render store keeps no index to find them by. The tree names the commit
again after a compaction folds the store's history, as the grid
index's cursor does.

**Rows are named by uuid**, the message's `datalib_nodes.uuid`, not by the
grid's integer row id. A row removed and written again (a source reset,
then rendered anew) gets a new row id, and the keyword tables are
rewritten only when a document's text changes, so a row id stored here
would then name the wrong row.

## Nodes

**A document is filed node by node.** A node is a message of a
conversation, or the part of a document before its first message
(`IndexDoc::nodes`). A node starts at a section that has a `lead` (the
author line a message is drawn with) and a uuid of its own, holds words,
and is not named by an earlier node or by the document; every section
before the first such one is the document's own node, named by its
`document_uuid`, and a section that starts no node stays with the node
before it. A document with no sections is one empty node.

**Each node has a hash** (`IndexNode::hash`): the blake3 of everything
that makes up its keyword rows and its chunks' prompts, which is its
sections' uuids, leads and text, the document's title and head, whether
the node opens the document, and whether another node of the document
has words. When a document's text changes, the keyword index and the
cache compare each node's hash with the one they filed, and write only
the nodes whose hash moved and drop the nodes the document no longer
has. A message appended to a thread of a thousand writes one node's rows
in each, as one appended to a thread of ten does
(`tests/cost.rs`). What still grows with the thread is reading the
hashes held, one small row per node.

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
`node_renders.text_hash_blake3` hashed with the names of the places the
document sits in (`IndexKey::drawn_now_at`), since its text's `In:` line
names them: a document moved or whose folder is renamed is drawn again
though its rendering did not change. They record different things: `search_documents`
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
   The `embed` steps that write the cache open the grid index's file
   read-only, and SQLite keys no row across two files.

## Words

`search_fts` is FTS5 with `content=''` and `contentless_delete=1`: the
postings and no stored copy of the text. `bm25()` works on it;
`snippet()` and `highlight()` do not, and nothing uses them.
`tests/fts_facts.rs` holds each fact on the SQLite we link. One FTS row is
one section (a message, or a piece of a page), title weighted twice the
body. A section is filed under its node (`search_nodes`), as its
`part`, so a node's rows are dropped and written without touching
another's. The title is on a document's first section: the `title` its
renderer put in `node_renders.front` where it wrote one (a name it cut, whole), else its
row's name (`text::title`).

A conversation matches where one message holds every word, and the hit
lands on that message: the words are ranked per message, not per thread,
so a thread whose words are spread over several messages is found by
meaning, not by its words. A page (`search_documents.conversation = 0`)
may also hold the words across its pieces, ranked below one that says
them in one place. `Reader::words` takes each document's best message in
SQL before its cut, so one long chat cannot fill the cut by itself.

**Words are indexed as written**, case and accents folded
(`tokenize='unicode61 remove_diacritics 2'`), with no stemming. A quoted
phrase is then exact, and meaning finds the other forms of a word.
Porter stemming was tried and dropped: it only strips regular English
endings ("ran" never finds "run", nor "mice" "mouse", nor any German or
Italian form another), it merges words that differ ("universe" and
"university", "news" and "new"), it needed a second keyword table of
about 280 MB for quoted phrases, and a search of eight words or more took
two to three times as long on its words. Meaning covers all of those cases.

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
source's blob store, an email's out of the stored message). It hands the model each one's bytes and how to turn them, and
keeps the vector under the blake3 of those bytes and that turn, in the
same `vectors` table and vectors files as text, under a model of its
own (`image_key`: the text model, its image projector and the tokens an
image is scaled to). `search_images` files each picture by its node and
which of the node's pictures it is (`picture`: `""` for a photo, which
is its own one picture, else the blob's blake3), with the document it
is in, the words its reader used for what it read (for Lightroom, the
render, its size and its turn; for Apple Photos, the file's name, size
and modification time; for a blob, its hash), and either that
hash or why the model did not take it. A picture the model could not
decode is filed under its words and the formats this build decodes
(`datalib_embedder::DECODES`). A picture whose filing has not changed
is not read again, so one a build that decoded less could not take is
read again by a build that decodes more; the same bytes under two nodes are embedded
once. A picture is not cut into chunks: one picture, one vector. A
search reads the pictures as one more `Held` (`Reader::held_images`):
each document with a picture, each picture a chunk covering its node's
row (the photo, the message, the note), so it is scored as a chunk
is.

**The sweep keeps a short list of models** (`kept_models`): the pinned
one, its image key, and any listed in
`datalib_runtime::models::KEPT_EMBED_MODELS`, which nothing embeds with
any more but whose vectors are kept so the two can be compared on one
library. It deletes every vector, chunk, image and vectors file of a
model off the list, and every vector of a listed model that none of
that model's chunks or images names; a listed model with nothing filed
keeps all its vectors. A model leaves the list when its
comparison is done, and the next sweep deletes what it held. The cache
is a file of its own so that rebuilding the keyword index, or the grid
index, never throws embedding work away.

**A cache in another shape is emptied; one a newer line wrote is
refused.** Opening the cache as its writer (`InferenceCache::open`)
drops every table when the tables `_datalib_meta` records are not this
build's, and makes them again. Four shapes it moves instead, one after
the other, the open (and the `unified_grid_and_search_index` step's
`--prepare`, which says so on its progress line) doing each in one
transaction; a reader refuses any of them until then:

1. **Before the vectors file**, the `vectors` table held each model's
   32-bit vector. Every row is read in key order, written to
   `vectors.1.f16` scaled to unit length and in half precision, and
   given a slot, and the table is dropped (`cache::convert`).
2. **One vectors file for every model**, `vectors.<generation>.f16`,
   named by a `vector_file` table of one row, and chunks that name no
   model. Every build that wrote it embedded with one model,
   EmbeddingGemma 300M (`cache::MODEL_BEFORE_KEYS`), so the file and
   every chunk are named for it; another model's vector, which those
   builds' sweep deleted, is deleted. The file is hard-linked under its
   new name before the commit and its old name removed after it, so
   neither an interrupted move nor a failed commit loses it
   (`cache::key_by_model`).
3. **No `search_images` table.** The table and its index are made, and
   nothing else moves (`cache::add_images`).
4. **Chunks filed by document, not by node.** `search_chunked` and
   `search_chunks` are dropped and made in the shape that files each
   chunk under its node; the vectors, the vectors files and the
   pictures stay (`cache::cut_by_node`). Each source's next `embed` cuts
   every document again, which costs the tokenizer's time, and finds
   every vector it needs already cached under its prompt's hash, since
   the prompts are the same: no chunk is embedded again.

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
   unnamed; read without the lock, it was, and the compaction committed
   a file that had been deleted.

**Search ranks by brute force, over the mapped file.** The applet maps
the committed part of the file (`vector_file::Mapped`) and holds, per
document, only its chunks' slots; the vectors are file pages, which the
operating system can drop under memory pressure without writing them
anywhere and read back from the disk. A search compares the query with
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

## How a search uses it

What a person can type, and what each part does, is
[`docs/user/searching.md`](../../../docs/user/searching.md). Behind it, in
the `unified_grid_and_search_index` applet:

- **The filters are worked out once**, for the query and the grid
  index's commit (`keyed` in
  `applets/src/unified_grid_and_search_index/mod.rs`, cached), before
  anything is ranked. Every ranker and the landing read that one answer.
  A words statement takes it as two bound JSON arrays (`KeptRows`: the
  messages kept, and the documents kept whole) and applies it before its
  cut. Writing the filter's SQL into each words statement instead was
  measured slower: a person filter can take a second to evaluate, and it
  was evaluated in every statement.
- **Words, meaning and pictures are fused by reciprocal rank**, one
  entry a document, then cut once (`RANK_DEPTH`). A picture is held to
  the text's cutoff: on the three made-up images the embedder is tested
  on, a caption is about 0.73 from its own picture and 0.57 from the
  others, either side of the default 0.65. No real library has been
  measured.
- **Bare words are all required** of the words ranker, as in Gmail, Slack
  and FTS5's own default. They are not a filter: meaning still finds a
  document holding none of them. There is no prefix matching: a search
  runs on Enter, so no word is half typed.
- **A document's own terms are on its row alone.** Its title, its
  containers, its participants and its subject are terms of the
  document's row, and a message answers to them through its document
  (`datalib_schema::search_terms::search_terms_of`), so the thousand
  messages of one long chat cannot crowd every other document out of a
  match on their title.
- **A uuid is stored in one spelling.** An id that is a uuid is written
  lowercase with dashes (`search_terms::stored_value`), so a uuid
  however typed is one comparison. `id:` is not a terms key: a uuid typed
  after it reads the row's `UpstreamId` term, and anything else compares
  the `upstream_id` column as the source wrote it.
- **The column keys stay columns.** `source:`, `kind:` and the other
  keys on `datalib_nodes` columns are filtered through their own indexes,
  not as terms. Moving them into the terms table was measured on a real
  library: it saved about 0.6 GB of a 5.4 GB file but made a listing with
  no words, grouping and sorting by such a column slower. Leaving empty
  values out of those indexes was measured too, and would make grouping
  and sorting read the whole table.
