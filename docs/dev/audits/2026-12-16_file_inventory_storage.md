# Audit: what file_inventory's storage choices were measured on, 2026-12-16

A dated record, not reference. These measurements were taken toward
file_inventory's design scale (tens of millions of files), each on the
doltlite version it names, and were kept in
[`STORAGE_NOTES.md`](../../../datalib/backend/etl/providers/file_inventory/src/ingest/STORAGE_NOTES.md)
until they were moved here on 2026-12-16. The decisions they led to are
in that file. No script that took them is checked in. Check the schema
(`schema_raw.rs`) and a current doltlite before you repeat a number here
as current.

## Where the bytes go

1M rows, 55-char synthetic paths, after `dolt_gc`, doltlite 0.50.13:

| schema | size | per row |
|--------|------|---------|
| `id(path) + size` only        | 132 MB | **132 B** |
| `+ blake3` as TEXT (64 hex)   | 200 MB | +68 |
| `+ blake3` as BLOB (32 raw)   | 166 MB | +34 |
| `+ index on blake3` (hex)     | 341 MB | **+141** over the hex row |
| `+ index on blake3` (blob)    | 286 MB | +120 over the blob row |

The path dominates, and a secondary index re-stores it as the index
entry's back-reference. Stock SQLite takes 133 MB for the first row's
table, so doltlite's own overhead here is small; what would shrink it is
compression
([`doltlite.md`](../doltlite.md#disk-space-and-dolt_gc)).

file_inventory's own shape (`files` + `dirs`, 71-char synthetic paths)
was ~210 B per file at 500k rows on doltlite 0.50.13, so about 2 GB per
10M files.

1M paths are 71 MB raw and 6 MB gzipped as a corpus, and larger than raw
if each is gzipped alone.

## The rescan cursor in the store

| 100k entries, doltlite 0.50.13 | size | per row |
|---|---|---|
| `files` alone | 17.1 MB | 171 B |
| `files` + a `file_stats` cursor table | 32.2 MB | 322 B |

The cursor table repeats every path as its own key.

## Rescanning an unchanged tree

With the digest in the fingerprint cache, 8000 files / 64 MB rescanned
onto a new branch in 0.63 s against 1.6 s cold (doltlite 0.50.3). A
1M-file rescan of an unchanged tree reused all 1,000,000 hashes.
First-scan throughput is bound by hashing, ~370–500 MB/s of file
content.
