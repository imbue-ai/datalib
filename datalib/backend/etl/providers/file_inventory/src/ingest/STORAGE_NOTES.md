# file_inventory storage decisions

What the schema in [`schema_raw.rs`](schema_raw.rs) decided about its
layout, for tens of millions of files. The measurements behind each are
the [2026-12-16 audit](/docs/dev/audits/2026-12-16_file_inventory_storage.md);
what doltlite does in general is
[`docs/dev/doltlite.md`](/docs/dev/doltlite.md).

1. **`blake3` is a 32-byte `BLOB`, not 64-char hex**, which saves about
   34 B a row. It is rendered as hex only for people (test snapshots,
   `hex(blake3)`). The directory tree-hash concatenates raw 32-byte
   child digests too.
2. **No secondary indexes**, only the path primary keys. The path is
   most of a row, and an index re-stores it: one on `blake3` adds
   120–141 B a row, about as much as the row. The store's jobs are
   durable storage and the diff between scans, and neither uses one.
   Every analysis query (duplicate clusters by `GROUP BY blake3`, fork
   and move detection, the cross-branch compare) is a whole-corpus scan,
   so the intended workflow streams the table into RAM once and indexes
   it there.
3. **The rescan cursor lives outside the store**, in the host-local
   `datalib_etl_files::fingerprint_cache`; why it is host state is
   [`etl/files/README.md`](../../../../files/README.md) §"The fingerprint
   cache is host state, and deliberately not versioned". In the store it
   would repeat every path as its own key, nearly doubling a row, and an
   inode in a versioned row would stop two scans of identical content
   from sharing chunks. The cache keeps the digest too, so an unchanged
   tree rescans into any branch or a fresh store without hashing.
4. **Writes go in batches, sealed by one `dolt_commit`**, and the
   standalone binary then runs `dolt_gc` best-effort: a failed gc warns
   and leaves a larger file, and the scan still succeeds.
   `BATCH_SIZE` (100 000, `walker.rs`) sets how many rows each SQL
   transaction carries.

A file costs about 210 B, so about 2 GB per 10M files. There is no
app-level path compression: paths compress well only across the
collection, so a smaller store waits on per-chunk compression upstream
([dolthub/doltlite#655](https://github.com/dolthub/doltlite/issues/655)).
