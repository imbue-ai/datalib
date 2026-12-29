# Repo history: what git cannot tell you

Facts about how this tree came to be that a reader cannot recover from
`git log` alone. Add a note here when you learn one; keep each to a
paragraph. Dated audits live in [`audits/`](audits/).

## Two placeholder git identities

`git shortlog` without `.mailmap` shows two authors who are not people:

- **`Test <test@example.com>`, 123 commits, 2026-05-13 → 2026-05-28.**
  Thad, working in a Sculptor sandbox whose `user.name`/`user.email`
  were never set.
- **`x <x@y.z>`, one commit, `37dfab80`, 2026-07-31.** Qi, from an `mngr`
  agent sandbox.

The root `.mailmap` maps both to their owners so `shortlog` and `blame`
read right. History was left as it is on purpose — rewriting `main` is
off the table (see "Git: prefer merges over rebases" in `AGENTS.md`).

## blake3 is built with its SIMD code, so never with `pure`

blake3's `pure` feature leaves out its C and assembly kernels: NEON on
arm64, AVX-512 on x86-64 (SSE and AVX2 survive there as Rust). On an
Apple M4 that halves hashing speed, and blake3 hashes every file the
fingerprint cache records and every blob in the store. It came back once
by accident, and a profile of an ingest found it a month later. The
hashes are the same either way, so no stored hash shows it;
`//datalib/backend/etl/files:blake3_simd_test` fails to link
without the kernel.

## The index group's three names

The untyped group that holds the grid and the search index was
`unified_index`, then `unified_document_index`, and is now
`unified_grid_and_search_index` (Nov 2026). Older plans, audits and
commit messages use the names of their day. A config that names them is
rewritten; nothing else answers to them
([`config_model.md`](config_model.md#the-retired-shapes)).

## `datalib-pipeline` lives in `dag/`

The runner's binary was called `datalib-dag` until 2026-11. The crate
kept its name, `datalib_dag`, and its directory, `datalib/backend/dag/`,
and the step protocol's variables keep the old prefix (`DATALIB_DAG_NOW`,
`DATALIB_DAG_PARAMS`, …), since every custom step reads them. Audits and
completed plans written before the rename still say `datalib-dag`.
