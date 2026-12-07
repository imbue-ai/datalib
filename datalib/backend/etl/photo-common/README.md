# photo-common — one way every photo source renders a photo

Lightroom and Apple Photos each read their own database into a
`NormalizedPhoto` (`datalib/backend/photo_schema`) and hand it to this
crate. This crate makes the photo's grid row, the words it answers to
in search, and the `RenderedDocument` the render store keeps. A third
photo source fills the same struct and gets the same grid, search and
`photos` applet without writing any of that again.

What each source still does itself:

- reads its tables (`lightroom_render/src/read.rs`,
  `apple_photos_render/src/read.rs`);
- fills the `NormalizedPhoto`, its time and offset included, and says
  where its pictures are (`Pictures::Lightroom`,
  `Pictures::ApplePhotos`), which the `photos` applet reads;
- lays out its own Library tree: the folders, albums, keywords and
  people a photo is filed under (`src/tree.rs` in each), with
  [`Places`](src/places.rs) to emit each container once.

## What a source hands over

A [`PhotoDoc`](src/document.rs) is the photo, the path of each album or
collection it is in (the folders or sets above it, then its own name),
and the source's own id for it. `build` returns the photo with its
`albums` written as those paths joined by ` › `, its grid row, its
front matter and its one section. `document` makes the
`RenderedDocument`: the row is the photo's own node, so a photo is one
row in the grid, filed where its source's tree puts it.

A photo with no time zone the source can name is read as UTC.
`problems::assumed_utc` writes the one warning row that counts them, and
each such photo answers to `time_zone:unknown`.

## What a photo answers to in search

`terms` lists them; each is a key of the search language
(`docs/user/searching.md`):

| key | from |
| --- | --- |
| `keyword:` | each keyword, and every keyword above it in a keyword tree |
| `pictured:` (read by `with:` too) | each person named in it |
| `collection:` | each album or collection, each folder or set above it, and the whole path |
| `label:` | each keyword, person and album path |
| `rating:`, `pick:` | its stars; `up` or `down` for a Lightroom pick flag |
| `place:` | its place names, and its location's H3 cells through the row's own column |
| `title:` | its title and headline |
| `time_zone:unknown` | a time read as UTC |

Its caption has no key of its own: it is in the photo's one section,
which free text and the embeddings read.

A favourite in Apple Photos is a heart on the photo's page and no search
key yet.

## Changing it

A change to what this crate writes changes every photo source's
documents: bump `RENDER_VERSION` in each of `lightroom_render/src/photo.rs`
and `apple_photos_render/src/photo.rs`, so each re-renders.
