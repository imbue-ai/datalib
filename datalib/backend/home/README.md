# Home: a person's folders and links in the Library tree

The Library tree's top is *Data*, *Applets*, *Home* and *Manage*.
Everything but *Home* is Datalib's: what is in it comes from the config,
the index and the contacts store, and a person cannot put anything there.
*Home* is the person's, the way a home directory is a user's: it holds
only what they made, and nothing in it appears or goes on its own.

What it holds is kept like a directory:

- **a folder**, with a name, holding folders and links;
- **a link**, naming anything with a name that `datalib_uri::Name`
  reads: a source's group (`datalib:group/<id>`), a step
  (`datalib:step/<id>`), an applet (`datalib:applet/<id>`), a node
  (`datalib:node/<uuid>`: a source's data, a place, a document or a
  message in one, an area of the tree, a label a person made in the
  Annotations app, or a folder of *Home*), a photo, a contact
  (`datalib:contact/<uuid>`), an annotation (`datalib:annotation/<uuid>`), a
  file in the library (`datalib:file/<path>`) or a handle, by its chip's link
  (`mailto:…`, `tel:…`).

The app's ☆ over a tab is one more way to make a link: it puts one in
the folder of *Home* called *Favorites*, making that folder the first
time, and ★ removes it (`datalib/ui/src/views/favorites.ts`).

A source stays in *Data*; putting it in a folder puts a link to it
there. Removing a folder removes the folders and links in it, never what a
link names. A link whose target is gone (a source removed from the
config, a place no longer rendered) stays, with the name its target had
when the link was made, until the person removes it.

## The store

`<data_root>/datalib_curated/datalib_home/home.doltlite_db`, one table:

| `entries` | |
| --- | --- |
| `uuid` | the entry's id, a random v4 minted when it is made; its name is `datalib:node/<uuid>` |
| `parent_uuid` | the folder it is in; null directly under *Home* |
| `name` | a folder's name, or what a link's target was called when it was made |
| `target` | what a link names; null for a folder |

A folder is an entry with no target. There is no order to keep: a folder
lists its folders first, then its links, each by name as a person reads a
list. The index on `parent_uuid` answers a folder's listing, whether it
holds anything, and the walk that removes a folder with what is in it.
A folder is never above itself: moving one into itself or a folder in it
is refused. A store that holds such a loop anyway (a bug, a hand edit)
hangs nothing: walking up from a folder in it fails with an error naming
the loop (`Store::folders_above`), and removing a folder in it removes
the loop, since the walk down keeps each entry once (`UNION`, never
`UNION ALL`).
Each change is one commit (`doltlite_raw::commit_run`), and the file is
made by the first one. It is under `datalib_curated/`, so no reset, purge
or re-download touches it.

Its one writer and reader is the `unified_grid_and_search_index` applet
(`applets/src/unified_grid_and_search_index/home.rs`), which also answers
the tree route, so a level of *Home* and a level of *Data* come from
one place. Its routes are in `docs/user/applets.md` § "Home". The TNG
fixture makes a store through those routes with every build, and keeps
the one each release left (`tests/fixtures/curated/`), so a change that
moves its shape must carry a library's folders forward
(`curated_overlay/README.md`).

Any folder or link can be pinned to the sidebar, as any node of the tree
can: the pin is the Library rooted at it. Not built: Undo (a change is a
commit, so it would be a revert); a folder as a search scope.
