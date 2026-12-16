# A sample library with every release, and the upgrade tested against it

*Proposal (2026-12-02). Steps 1–4 are built; step 5 waits for the next
release. Where the build differs from what follows, this is what was
built (`datalib/backend/store_diff/README.md`,
`docs/user/sample_library.md` are the reference):*

- *The fresh library is a new folder holding only the config, `inputs/`
  and the raw stores it cannot remake, then synced: a reset empties only
  a download and a render, and every other step rebuilds over what it
  holds. The stores it cannot remake are the kept sources' and those a
  diff group reads, whose `params.diff` names commits of their history.*
- *Both libraries leave out their `embed` steps: the vectors are a
  cache keyed by what they embed, and embedding afresh costs minutes.*
- *A column holding another store's commit hash
  (`volatile::COMMIT_COLUMNS`) and `render_cursor` are not content; a
  store's `problems` are compared without their wall-clock stamps.*
- *The grid index is read with its load-order numbers resolved
  (`grid_index::view`).*
- *A relative path in a config is relative to the library: `data_root`
  to the config's folder, the rest to the data root
  (`config_model.md` §"Paths: relative to the library").*
- *The test's first run found a bug: an incremental calendar render
  dropped what its calendars unit reads.*
- *Pinning a release's sample is a step of the release skill, by hand;
  `pin_release.py` could do it with the tarballs.*

## What a person gets

Each release publishes `star_trek_tng_demo_library.zip` beside its
binaries: the TNG library (`tests/fixtures/README.md`), synced. A person
installs the app, downloads the archive, unpacks it anywhere and opens
the folder. Search, documents, the Library tree, contacts and
annotations work at once, with nothing to sync.

Kept release after release, the archives also record what a library
looked like in each version, and they are the input to the upgrade
test below.

## What is in the archive

A data root, laid out as a sync leaves it:

1. every source's raw stores, and the copies of the files the
   file-reading sources read, under `inputs/` (`library.tar`);
2. every render store and the time-series stores (`rendered.tar`,
   `time_series.tar`);
3. the grid and search index, the inference cache and its vectors, so
   nothing is embedded on first open;
4. Picard's curated stores (`//tests/fixtures/curated:tng`);
5. a `config.toml` that works wherever the folder is unpacked:
   - no `data_root`, which then defaults to the config's folder;
   - input paths relative to the library (`inputs/<source>/…`), which
     resolve because a step runs with the data root as its working
     directory (`step_protocol.md`);
   - the applets by name, as the image's demo names them
     (`datalib/docker/demo/applets.toml`).

Left out: the embedding model, which a search by meaning fetches on
first use; `system/`, so the first open starts with no record of a run;
the `file_inventory_scan/` tree the test roots carry.

## One way to compare two stores

The live bake already decides what counts as a difference between two
syncs: `manual_e2e_live_sync_golden.rs` diffs each raw store's own history
with doltlite (`StoreAtCommit::content_drift_to_head`), leaving out the
tables that are not content (`*_bookkeeping`, `sync_runs`, …) and the
known stamp leaks; its goldens redact the stamps a sync mints
(`VOLATILE_KEYS`). Those move, unchanged in what they decide, into one
crate, `store_diff`, which the bake, the upgrade test and the copy-restore
test all call:

- **Two commits of one store**, as the bake compares before and after
  a reset.
- **Two stores in two files.** Both are fetched into an empty scratch
  store as `file://` remotes and their heads diffed there, as
  `dirtree_diff` does (`dirtree_diff/README.md` §"Can doltlite's prolly
  diff work across two separate files?").
- **The grid index**, plain SQLite, has no prolly tree to diff; its rows
  are compared as `store_dump` reads them, with the same stamps left
  out.

## The upgrade test

For each sample this build's test knows (its own, and each release's,
pinned by sha256 in `MODULE.bazel`), oldest first:

1. Unpack it. Run `datalib-pipeline sync` with this build: the prepare
   pass brings every store to this build's shape (raw stores and the
   render store's `document_sizes` by their ladders, the rest by running
   their steps again), then the sync re-reads what the file-reading
   sources read.
2. **A fresh library to compare with.** A new folder holding the
   config, `inputs/` and the network sources' raw stores (they keep what
   their stores hold, `common.download = false`, and have nothing to
   download from), synced. Every other store in it is then made from
   nothing by this build, from the same inputs.
3. **Upgraded equals fresh.** Every raw store of a file-reading source,
   every render store and the grid index are compared with `store_diff`;
   any difference is a finding, named by store, table and column.
4. **What a network source held, it still holds.** For each kept raw
   store, the diff from the sample's commit to the upgraded head removes
   no row.
5. The curated stores fit, as `tng_overlay_test` checks them
   (`curated_overlay`).
6. A second sync redoes nothing.

The sample this build makes goes through the same steps, so the test
runs before any release has published one, and checks that a library
the app was handed opens and syncs.

## Publishing

- `tng-library` (release.yml) builds the archive beside `library.tar`.
- `attest` signs it with the other assets, and `publish-release`
  uploads it (`scripts/release/publish_release.py`'s expected assets).
- At a release, the skill's step 3 adds that release's pin.

## Steps

1. `store_diff`, with the bake on it.
2. `//tests/fixtures:sample_library`, and the test that unpacks it and
   syncs it twice.
3. The upgrade test, over this build's sample.
4. Publishing it with each release, and the page that tells a person
   how to try it (`docs/user/`).
5. The first pinned sample. The next release's is the first published;
   v0.58.0's could be built at its tag and attached to that release,
   if we want one older than that.
