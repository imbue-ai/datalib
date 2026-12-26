# photo-common — one way every photo source renders a photo

A photo source reads its own database and says what each photo is; this
crate makes the nodes. A source has two things to give:

- **Each photo**, as a [`PhotoDoc`](src/document.rs): the
  `NormalizedPhoto` (`datalib/backend/photo_schema`), its time and offset
  and where its pictures are included, the path of each album it is in,
  the place it sits in and those it is filed under. `PhotoSource::photo`
  makes the photo's node: a document that is one thing, with one section.
- **Each place**, a folder, an album, a keyword or a person: its name and
  what it is in. `PhotoSource::place` makes its node, and `library` that
  of the library and the sections it lists the others under
  ([`places.rs`](src/places.rs)).

A photo with no time zone the source can name is read as UTC, answers
to `time_zone:unknown`, and carries a warning on its own document
(`problems::assumed_utc`).

Both sources mirror a SQLite database whose columns take any type, so
[`rows.rs`](src/rows.rs) reads a column as text or a number, or as
nothing where it is neither.

## What a photo answers to in search

`terms` lists them, and the keys that read them are in
[`searching.md`](../../../../docs/user/searching.md). What is not plain from
the names: a keyword brings every keyword above it in a keyword tree; an
album or collection, each folder or set above it and the whole path;
`label:` finds each keyword, person and album path; the people in it are
the row's `people`, by the handle their source has for them; and the place is its
place names, beside the row's own `h3` column.

Its caption is no term: it is in the photo's one section. A favourite in
Apple Photos is a heart on the photo's page and no search key yet.

## Changing it

A change to what this crate writes changes every photo source's
documents: bump `RENDER_VERSION` in each of
`lightroom_render/src/organize.rs` and
`apple_photos_render/src/organize.rs`.
