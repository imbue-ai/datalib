# Search's vectors in a mapped file, not in the applet's memory

**Status: built (2026-12-02), kept as the record of what was decided
and why.** Steps 2 to 5 of §"Order of work" landed together; the
measurements, steps 1 and 6, were not taken: they need a large real
library, and none was at hand. How it works now is
[`search_index/README.md`](../../../../datalib/backend/search_index/README.md)
§"The vectors file". Where the build differs from this plan is
§"What was built differently", at the end.

## The problem

The search applet loads every embedded chunk's vector into its own
memory and keeps it there. On a large library that is most of the
applet's memory, and on a laptop with little memory to spare the
operating system compresses it and writes it to swap, which slows the
whole machine.

Measured on one real library on a 16 GB mac (2026-12-01):

- The cache held 1,043,030 vectors of 768 dimensions, for 227,407
  documents. Two sources held 84% of them.
- The applet process (`datalib-applet unified_grid_and_search_index`)
  had a footprint of 2.2 GB, and its peak had been 3.6 GB. Of the
  2.2 GB, 1.6 GB is the vectors (1,043,030 × 768 × 2 bytes). The rest
  is small allocations: each chunk's hash as a string, and each
  document's ids and its sections' ids.
- The embedding model is not the cost: its 312 MB file was mapped, and
  144 KB of it was in memory.
- The machine had 12 GB of its 14 GB of swap in use, and the applet's
  memory was almost all compressed or swapped out.

Three things load every vector into memory:

1. **The applet**, through `HeldVectors::current`
   (`unified_grid_and_search_index/src/search_index.rs`), which keeps
   them between searches.
2. **The applet again, during a reload.** `current` keeps the old
   `Held` while `Reader::held_after` (`search_index/src/read.rs`)
   builds the new one. When at least half the documents changed,
   `held_after` reads every vector again (`whole`), so for a while the
   process holds two full copies. This is the likely cause of the
   3.6 GB peak; it has not been measured.
3. **The `embedding_map` step**, once per run, through
   `Held::document_vectors` (`datalib_step/lib/src/embedding_map.rs`).

## What stays the same

- **Ranking is exact**: the query is compared with every kept chunk,
  as today. Nothing here adds an approximate index.
- **Filters work as today**: the terms of a query decide which
  documents, and which messages of each, may rank (`Kept`), before
  anything is compared.
- **The vectors search compares are 16-bit unit vectors**, made as
  `read.rs` makes them now: the 32-bit vector scaled to length one, then
  each value converted by `half::from_f32`. A search's results do not
  change.
- **The cache is keyed by model and prompt hash** (`vectors(model,
  hash)`), and its writers run one at a time: each source's `embed`
  under the one-slot `embedder` lock, and the
  `unified_grid_and_search_index` step's sweep, which never runs beside
  an `embed`.

## The design

### The file

Beside `inference_cache.sqlite` sits
`search_index/vectors.<generation>.f16`: 16-bit unit vectors, `dim`
values each, little-endian, laid end to end, with no header. Slot `n`
is the `n`-th vector, at byte `n × dim × 2`.

The cache records where each vector is and how much of the file is
committed:

- `vectors(model, hash, slot)`: the slot of each vector. A vector that
  cannot be scaled to length one (all zeros) gets no slot, and the
  reader skips its chunk, as `Found::Zero` does today.
- `vector_file(generation, dim, committed_slots)`: one row. A reader
  reads it in the same snapshot as the slots it uses.

### Writing

1. **An append.** `InferenceCache::put` opens the file and cuts it to
   `committed_slots × dim × 2` bytes, which removes anything a writer
   that was interrupted left past the committed end. It appends the new
   vectors, calls `File::sync_data`, and then, in one SQLite
   transaction, inserts their rows and raises `committed_slots`. A
   crash before that commit leaves bytes no row names, and the next
   writer cuts them off.
2. **A committed byte never changes, and the file never shrinks below
   its committed length.** This is what makes mapping safe. A reader
   maps only the committed bytes, so it never sees a byte change under
   it, and never reads past the end of the file, which would kill the
   process with `SIGBUS`.
3. **The sweep deletes rows and leaves their slots unused.** The
   number of unused slots is `committed_slots` minus the number of
   rows.
4. **Compaction writes a new file.** When the sweep finds more than
   half the slots unused, it writes `vectors.<generation + 1>.f16`
   with only the vectors still named, ordered by document so that each
   document's chunks sit together. In one transaction it then rewrites
   every slot and the `vector_file` row, and after that commit it
   deletes the old file. A reader that still has the old file mapped
   keeps reading it: on macOS and Linux a deleted file stays readable
   while it is mapped. The reader maps the new file at its next reload.

### Reading

1. `Held` maps the committed part of the file once per generation,
   read-only, with the `memmap2` crate. `memmap2` is already in
   `Cargo.lock`, through `blake3`'s `mmap` feature; it becomes a direct
   dependency in `datalib/backend/Cargo.toml`.
2. `HeldDoc` keeps a `slots: Vec<u32>` per chunk in place of
   `vectors: Vec<u16>` and `hashes: Vec<String>`, and
   `HeldDoc::vector(c)` returns that slot's part of the mapped file.
   `half::dot` and the ranking loop in `HeldVectors::nearest` do not
   change.
3. A reload keeps the documents that did not change, as today. For the
   others it reads `(hash, slot)` pairs, a few tens of megabytes for
   the whole library, not 1.6 GB of vectors, so a reload no longer
   holds two copies of the vectors. A new generation rebuilds every
   document, reading slots only.
4. `Held::document_vectors` reads through the same `HeldDoc::vector`,
   so the `embedding_map` step changes only in how it opens `Held`.

**What a person notices.** The applet's own memory drops by about the
size of the vectors (1.6 GB on the library above). The vectors become
file pages, which the operating system can drop under pressure without
writing them anywhere, and read back from the file. A search on a
machine short of memory then reads the pages it needs from the disk:
1.6 GB from an SSD is expected to take well under a second, but this
has to be measured (order of work, step 1). On a machine with memory
to spare, nothing changes.

### Converting an existing cache

The vectors in a cache cost hours of embedding, so the conversion keeps
every one. There is a precedent: `rewrite_inference_cache` in
`datalib_step/src/prepare.rs`, run by the
`unified_grid_and_search_index` step's `--prepare`, already rewrites
the cache's page size and keeps every row.

1. The same `--prepare` run reads every 32-bit vector in key order (as
   `scan_vectors` does), scales it to length one, converts it to 16 bits,
   appends it to `vectors.1.f16` and records its slot. It then drops the
   32-bit column (§"The 32-bit copy is dropped") and runs `VACUUM` to
   give the space back. The progress line can stay the one `rewrite_inference_cache`
   shows now: "rewriting the stored embeddings so search loads them
   faster".
2. **The old shape must not be emptied.** Today `InferenceCache::open`
   drops every table of a cache whose recorded shape is not this
   build's (`file::keep_in_shape`). Until the cache is converted, the
   open has to refuse it rather than empty it, as `require` refuses a
   cache in other pages today. A test opens a cache in the old shape
   and checks that every vector is still there.
3. A test converts a cache and checks that each vector in the file is
   bit for bit what today's `read.rs` would hold for it.

The conversion reads the whole 32-bit table once, in order (4.4 GB on
the library above), and writes 1.6 GB. Reading every vector in key
order took under 10 s on a 932k-vector cache (`cache::PAGE_SIZE`), so
the conversion is expected to take a minute or two; it is measured on a
copy of that library before it ships.

## The 32-bit copy is dropped

Decided 2026-12-01. Nothing reads the 32-bit vectors except to make the
16-bit ones: search reads `Held`, and the `embedding_map` step reads
`Held::document_vectors`. Dropping them shrinks the cache from 4.4 GB
to about 1.6 GB of file plus the keys, on a disk that was 97% full.

The cost, accepted: if something later needs more precision than 16
bits, every chunk has to be embedded again. An `embed` now writes only
the 16-bit unit vector: `InferenceCache::put` scales and converts what
the model returns before it appends it.

Keeping the 32-bit copy would have made the conversion smaller (add
the slot column, write the file), and left the cache at about 6 GB.

## Alternatives considered

- **doltlite's `vec1` (approximate nearest neighbours).** It applies a
  filter before choosing the K nearest only when the filter is on the
  `vec1` table's own columns. Our filters are terms over `grid_rows`,
  in another file, and many keep only some messages of a document, so
  every filtered search would lose results
  (`docs/dev/doltlite.md` §"Vector search: vec1").
- **Ranking over the filtered set in SQL** (`ORDER BY
  vec1_l2_distance(?, embedding) LIMIT k` after finding the kept chunks
  by the normal indexes). It costs one vector read through SQLite per
  kept chunk: fast for a narrow filter, but a search with no filter
  reads the whole table through SQLite every time, which is slower than
  scanning a mapped file. The file does not rule it out later.
- **The applet builds its own mapped file from the cache.** No change
  to the cache's shape and no conversion, but every full reload writes
  1.6 GB, and the library holds a second copy of the vectors on disk.
- **8 bits per dimension instead of 16.** It halves the vectors again,
  but ranking is no longer exact. It can be done separately, on top of
  this.

## Order of work

1. **Measure the baseline** on a `cp -c` copy of a large library,
   never the live one:
   - the applet's footprint after loading, and after a search;
   - a search's time while the file is in memory, and after its pages
     have been dropped;
   - a reload's time after one source embeds;
   - the `embedding_map` step's `rss_peak_bytes` in `runs.sqlite`.
2. **The file and its writer** in `search_index`: the append, cutting
   off what is past the committed end on open, the sweep's unused
   slots, and compaction. Tests:
   - an append interrupted before its commit leaves no slot named, and
     the next append cuts it off;
   - compaction keeps every vector a row names;
   - a reader that mapped the old generation still reads it after
     compaction deleted it.
3. **The conversion** in `rewrite_inference_cache`, with its two tests
   (§"Converting an existing cache"). It is a rung for a store
   everything else here treats as derived, so the "never migrated" line
   at the top of `search_index/README.md` changes with it.
4. **The reader**: `Held` over the mapped file, the applet and the
   `embedding_map` step. The existing search tests pass unchanged.
5. **The docs**: `search_index/README.md` (§"Two files, two writers",
   the shape paragraph, §"Search ranks by brute force, in memory"),
   `docs/dev/search.md` (its paragraph on the inference cache), and
   `docs/dev/app_stores.md` (the new file under the data root).
6. **Measure again**, the same numbers as step 1.

## What was built differently

1. **A search reads the file in slot order.** The plan kept the ranking
   loop as it was, document by document, each chunk's vector read from
   its slot. Instead `Held` keeps every embedded chunk sorted by slot,
   and `Held::best_chunks` walks that list, keeping each document's best
   chunk as it goes: the file is read front to back, each vector once,
   which the operating system's read-ahead serves and which costs no
   random reads when the pages have been dropped. Two chunks naming one
   vector (the same text in two documents) share one comparison.
2. **A reload no longer reuses vectors from the documents' earlier
   versions.** A document that is built again reads its chunks' slots
   from the cache, which costs a lookup of a key, not a 3 KB read.
   `HeldDoc` keeps neither the vectors nor the hashes, only the slots.
3. **The keys' index, `vectors_keys`, is gone.** It existed because
   each row held a 3 KB vector; a row is now a key and a slot, so the
   primary key answers every lookup. The conversion records the cache's
   indexes as this build's when they were the shape before the file, so
   dropping the index does not cost every source's chunks.
4. **The conversion also runs when the cache is opened by its writer**,
   not only in the `unified_grid_and_search_index` step's `--prepare`,
   as the page-size rewrite already did: whichever writer opens an old
   cache first moves it, and nothing empties it. It gives the table's
   pages back with `PRAGMA incremental_vacuum` rather than `VACUUM`,
   which would need every other connection closed.
5. **A reader that finds its generation's file deleted reads again**
   (`GenerationGone`): a compaction can commit and delete the old file
   between a reader reading the generation and opening the file.
