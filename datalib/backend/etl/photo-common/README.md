# photo-common — one way every photo source renders a photo

Lightroom and Apple Photos each read their own database into a
`NormalizedPhoto` (`datalib/backend/photo_schema`) and hand it to this
crate. This crate makes the photo's node, the words it answers to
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
`albums` written as those paths joined by ` › `, its node, its
front matter and its one section. `document` makes the
`RenderedDocument`: a photo is one node, the document itself, filed where its source's tree puts it.

A photo with no time zone the source can name is read as UTC, answers
to `time_zone:unknown`, and carries a warning on its own document
(`problems::assumed_utc`). One warning on the source counting them could
not be kept right by a render that reads only the photos that changed.

## A pass

`pass::run` is one render of a photo source, the same for both:

1. With no cursor to diff from, it walks every photo's key in its
   table's key order, `ctx.page_size.render_units` (500) at a time,
   through the index the source names (`KeyColumn`). Otherwise it reads
   only the keys the source's own scan of what changed names, with the
   ones the driver found stale (`RawRange::narrow`).
2. For each page it calls the source to read and build those photos. A
   photo built is emitted and declared as a render unit with the rows
   it read; a photo the source leaves out on purpose (Photos' trash) is
   excluded, so its document goes; a key the page returns nothing for
   is a photo that left the store, declared with no rows, so its
   document goes too.

A photo's render unit key is the source's stable id for it: Apple
Photos' `ZASSET.ZUUID`, Lightroom's `Adobe_images.id_global`. The
mirror keys both tables on those, so the key a diff names is the key the
unit was declared under.

The albums, keywords, people and folders are one more render unit,
`containers`, emitted from those tables read whole
(`RenderCtx::emit_containers`), so a renamed album re-emits the
containers whether or not a photo in it changed.

## What a photo declares

A changed row reaches a photo one of two ways:

- **A row only one photo has**, its caption, its EXIF, its faces, a
  row of a join table: the source's scan of what changed
  (`changed_assets`, `changed_images`) diffs each such table and maps
  the column that names the photo (`ZASSET`, `image`) back to the
  photo's key. `pass::changed_owners` does the diffing; a table the
  diff cannot read sends the pass back to walking every photo.
- **A row many photos share**, a keyword, an album, a person, a
  folder, an interned camera or place name: each photo declares it as
  one of its inputs, and the driver's reverse lookup over
  `render_inputs` names every photo that declared a row that changed.
  A photo declares every such row it names, whether the render shows it
  or not, since a change to it may make the render show it.

Each source keeps an index on every column the scan or a page read
looks a photo up by (`schema_raw.rs`'s `PHOTOS_INDEXES`,
`CATALOG_INDEXES`), made each time the mirror fills the table, so no
read walks a whole table to find one photo's rows.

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
