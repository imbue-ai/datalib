# The bookmarks store of release 0.63 and before

Releases up to 0.63 kept a person's bookmarks in a store of their own,
`<data_root>/datalib_curated/datalib_home/home.doltlite_db`: folders a
person made and links in them, shown under a top-level *Bookmarks* in
the Library tree and changed through the grid applet's `/library/folder`,
`/link`, `/rename`, `/move` and `/remove` routes.

Bookmarks are now labels and filings in the Annotations store
([`annotations/README.md`](../annotations/README.md) §"Bookmarks"), and
nothing writes this store. This crate is what is left of it:

- `read_all`, which the Annotations store's first open calls once to
  copy every folder and link;
- the migration ladder, which that read runs first, so a file from any
  release that had one is read in the last shape the store had.

## The store

One table:

| `entries` | |
| --- | --- |
| `uuid` | the entry's id, a random v4; a folder's becomes its label's uuid |
| `parent_uuid` | the folder it is in; null directly under *Bookmarks* |
| `name` | a folder's name, or what a link's target was called when it was made |
| `target` | what a link names, any name `datalib_uri::Name` reads or a handle's link; null for a folder |

The file stays in a library that had one. Once the app has opened the
library it can be deleted.

Each frozen set under `tests/fixtures/curated/shapes/` up to 0.63 holds
one, and `//datalib/backend/curated_overlay:tng_overlay_test` checks that
this build copies each (`curated_overlay/README.md`).
