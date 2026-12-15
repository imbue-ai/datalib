# photo-common — one way every photo source renders a photo

Lightroom and Apple Photos each read their own database into a
`NormalizedPhoto` (`datalib/backend/photo_schema`) and hand it to this
crate, which makes the photo's node, its search terms and its
`RenderedDocument`. A third photo source fills the same struct.

What each source still does itself:

- reads its tables (`lightroom_render/src/read.rs`,
  `apple_photos_render/src/read.rs`);
- fills the `NormalizedPhoto`, its time and offset included, and says
  where its pictures are (`Pictures::Lightroom`,
  `Pictures::ApplePhotos`);
- lays out its own Library tree: the folders, albums, keywords and
  people a photo is filed under (`src/tree.rs` in each), with
  [`Places`](src/places.rs) to emit each container once.

## What a source hands over

A [`PhotoDoc`](src/document.rs) is the photo, the path of each album or
collection it is in (the folders or sets above it, then its own name),
and the source's own id for it. `build` returns the photo with its
`albums` written as those paths joined by ` › `, its node, its
front matter and its one section. `document` makes the
`RenderedDocument`: a photo is one node, the document itself, filed where its source's tree puts it.

A photo with no time zone the source can name is read as UTC.
`problems::assumed_utc` writes the one warning row that counts them, and
each such photo answers to `time_zone:unknown`.

## What a photo answers to in search

`terms` lists them, and the keys that read them are in
[`searching.md`](../../../../docs/user/searching.md). What is not plain from
the names: a keyword brings every keyword above it in a keyword tree; an
album or collection, each folder or set above it and the whole path;
`label:` finds each keyword, person and album path; and the place is its
place names, beside the row's own `h3` column.

Its caption is no term: it is in the photo's one section. A favourite in
Apple Photos is a heart on the photo's page and no search key yet.

## Changing it

A change to what this crate writes changes every photo source's
documents: bump `RENDER_VERSION` in each of `lightroom_render/src/photo.rs`
and `apple_photos_render/src/photo.rs`, so each re-renders.
