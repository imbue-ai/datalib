# A curated overlay: a person's own stores over synced data

`datalib_curated/` holds what a person made, which nothing can rebuild
([`app_stores.md`](../../../docs/dev/app_stores.md#the-curated-stores)):
their contacts (`datalib_contacts/contacts.doltlite_db`), their labels
and what they said about things
the problems they muted and their bookmarks
(`datalib_annotations/annotations.doltlite_db`). No sync writes
them. A set frozen at release 0.63 or before also holds the bookmarks
store of its day (`datalib_home/home.doltlite_db`), which the
Annotations store's first open copies. After an upgrade, the new build opens files the previous one
wrote, and has to bring them forward and fit them to the new data.

Two kinds of store come into a test, and each checks what the other
cannot:

1. **Stores made afresh by this build.** `//tests/fixtures/curated:tng`
   lays down the TNG root, serves the applets that write
   `datalib_curated/` over it, and runs
   [`curate_tng.py`](../../../tests/fixtures/curated/curate_tng.py)
   against their routes: Picard's contacts, a merge, `me`, mutes, and
   in the Annotations app bookmarks, some under a label inside
   *Bookmarks*, a label
   inside a label, stars, a thumb up and down, comments with a reply and
   an agent's suggestions waiting for him. Every build's routes make
   them, so they check the routes and are what the TNG sample library,
   `dev_tng` and the copy-restore test take
   (`datalib_curated.tar`). They are always in this build's shape, so
   they cannot show an upgrade.
2. **Stores a release left, frozen.** `tests/fixtures/curated/shapes/<X.Y.Z>/`
   holds the stores as release X.Y.Z made and left them, and is never
   changed. This build opens each set, as it would open a person's after
   an upgrade, and must bring it to the shape the made stores are in. A
   store that release did not have is not there.

| test | the stores | the root |
|---|---|---|
| `:tng_overlay_test` here | made by `curate_tng.py`, and each frozen set | `materialize_tng_root`, the TNG corpus |
| `//datalib/backend/dag:manual_e2e_live_sync_golden` | `datalib_curated/` in the private test-data repo, beside `dag.toml`, carried forward | the live bake's three syncs |

Both go through this crate, in this order:

1. **`copy_in`** puts a checked-in set into the root (the made stores are
   unpacked from their archive instead), and refuses a curated store it
   does not know, so a new one cannot go unchecked.
2. **`assert_every_table_has_a_row`**: a table with no row cannot show
   a missing rung, because an open rebuilds an empty table whatever
   shape it is in. A frozen set is checked before its open; the made
   stores must have a row in every table too, so the set frozen from
   them at the next release can show one. `MAY_BE_EMPTY` names the
   exceptions and why. The made stores must also be all the stores the
   app has (`assert_every_store_is_there`).
3. **`open_as_owners`** opens each the way its one writer does at
   launch: the contacts and Annotations applets' `Store::open`. That runs each store's migrations up to this build's
   shape, as an upgrade would. A frozen set must then be in the shape
   the made stores are in, as `_datalib_meta` records it (`shapes`).
4. **`overlay`** asks the shipped search (`datalib-applet search`), as
   the app's search box does, what each store reaches, and fails if:
   - a contact, or a handle linked to one, finds nothing. A handle that
     only a source's record of a person holds (a Signal ACI) still
     fits: the person card shows that record.
   - a contact merged into another finds other rows than its survivor;
   - a group misses a member's rows;
   - a label a person filed something under that `label:` finds
     nothing for;
   - a rating, a thumb or a comment a person gave that `rating:`,
     `pick:` or `comment:` finds nothing for;
   - `from:me` misses a row that one of the "me" contact's handles
     finds;
   - a mute names no problem the root has, or a search for the
     ones not muted, which every count is, still finds it;
   - a bookmark (a filing under *Bookmarks* or a label inside it) names
     something the root does not have: a node or a photo the index
     holds, a source or step it holds rows of, an applet the config
     runs, a label the Annotations store places. A place's uuid is
     minted from upstream ids, so this is the check that a bookmark made
     on one render still finds its place on a root rendered afresh.

   It answers with the sources each contact, handle, label, rating,
   thumb, comment and `from:` reaches, each mute's problem and what each
   bookmark names. The TNG test snapshots it for the made stores
   (`overlay.snap`) and for each frozen set (`frozen_<X.Y.Z>.snap`), with
   a dump of each made store and the Library tree as the app opens it
   (`library_tree.snap`, `datalib-applet tree`); the bake snapshots the
   same, its tree counted.

A made store gets new uuids, times and commits on every build. `Named`
names each uuid it holds for what it is (a contact by its name, a label
by its path, an annotation by its kind and what it is about) and
redacts the times and commits, so its snapshot moves only when what the
routes write does. Read the diff, then write the snapshots back:

```sh
bazelisk run //datalib/backend/curated_overlay:tng_overlay_test.update
```

The bake keeps one set, its own, and carries it forward:
**`changed_by_this_build`** names each store whose rows or shape this
build changed, leaving out the line naming the build that opened it,
and each store this build made that is not checked in (an app's first
open of a store the set does not hold). The bake writes each back over the
checked-in file, or beside the others when there is none, as it writes the
config's upgrade back over `dag.toml`, so the next bake starts from it.

## Changing what the TNG stores hold

Change [`curate_tng.py`](../../../tests/fixtures/curated/curate_tng.py)
or [`curate_tng_annotations.py`](../../../tests/fixtures/curated/curate_tng_annotations.py)
beside it, which call the routes through `curated_client.py`; never
write SQL into a store. `GET /` on the contacts applet lists its routes.
Then build `//tests/fixtures/curated:tng` and run the `.update` target.
A new curated store, or a table in one, needs a call that writes a row
there.

To try calls by hand, build a root (`bazelisk run
//tests/fixtures:materialize_tng_root -- <dir>`), serve the applets that
write `datalib_curated/` on it without `datalib-http`'s sync loop
(`tests/fixtures/curated/serve_applets.sh <root> <state_dir>`) and run
`curate_tng.py <state_dir>`. For the bake, `cp -cR` the root the last
bake left (it prints `[test] data_root = …`), copy its `datalib_curated/`
in, serve the applets the same way, and keep the calls in
`curate_bake.py` in the test-data repo.

## At a release

A release that moved a curated store's shape leaves a new set:

```sh
bazelisk run //tests/fixtures/curated:freeze -- <X.Y.Z>
```

unpacks the stores this build makes into `shapes/<X.Y.Z>/`. The TNG
test fails when two sets in a row are in one shape; a release that moved
no store's shape needs no set, so delete the new one then. Delete a set
whose shape should no longer be carried forward.

Nothing from a real mirror goes into the TNG stores: they link the
corpus's made-up handles, and their photo is a solid square.
