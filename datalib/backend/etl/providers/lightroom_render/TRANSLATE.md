# Lightroom: what becomes what

The raw store is the catalog, table for table
([`../lightroom/INGEST.md`](../lightroom/INGEST.md)). Render reads it
into one `NormalizedPhoto` (`datalib_photo_schema`) per image, and
[`photo-common`](../../photo-common/README.md) makes the photo's node,
its terms and its one section from that.

## Where a photo sits

A photo sits in its folder, under its root folder and the catalog's
Folders section. It is also filed under each keyword and collection it
has (the Keywords and Collections sections) and each person in it (the
People section) (`src/tree.rs`). Every container is emitted once, from
the catalog's own tables, as the Library panel lists it, an empty one
too: the catalog and its four sections, each root folder and folder, each
keyword, each person keyword (under People rather than Keywords), and
each collection and set. A smart collection holds nothing: the catalog
keeps its rules (`AgLibraryCollectionContent`), not its members.

A container's uuid comes from the catalog's id for it, not its name or
path, so a rename or a move inside Lightroom keeps its node:

- **A keyword or collection** by its table's `id_local`. A collection
  has no `id_global`.
- **A folder** by its `AgLibraryFolder.id_global`.
- **A root folder** by its own `AgLibraryFolder` row, the one whose
  `pathFromRoot` is empty, not by its `AgLibraryRootFolder` row, which
  Lightroom replaces, `id_global` and all, when a copied catalog is
  pointed at the photos again.
- **A folder level or a root with no `AgLibraryFolder` row** by its
  path, so renaming it makes a new node.

## Where a photo's facts are

**One photo or video is one `Adobe_images` row**, named everywhere else
by its `id_local`, mostly in a column called `image`; its `id_global` is
a UUID, which the mirror keys the table on. Each photo is a render unit
of its own, keyed by that `id_global` and read 500 at a time, so a sync
that changed one photo renders that one ([photo-common §"A
pass"](../../photo-common/README.md#a-pass)). A row of a table keyed by
`image` (`../lightroom/src/schema_raw.rs::IMAGE_TABLES`), or a face's
keyword, is mapped back to its photo; a keyword, collection, folder or
interned name it names is one of its declared inputs, so renaming one
renders the photos under it. The catalog's folders, keywords and
collections, and `Adobe_variablesTable` where the catalog has it, are
read whole, as one more unit that lays out the tree.

| what | where |
| --- | --- |
| capture time | `Adobe_images.captureTime`, a clock reading with no offset; the offset only in the XMP ([The offset](../lightroom/INGEST.md#the-offset)) |
| title, headline | only in the XMP: `dc:title`, `photoshop:Headline` |
| the XMP | `Adobe_AdditionalMetadata.xmp`: a 4-byte big-endian length, then the packet, zlib-compressed (`xmp.rs`) |
| last edited | `Adobe_images.touchTime`, seconds since 2001-01-01 UTC, so an instant |
| rating, pick, color label, size | `Adobe_images.rating`, `.pick`, `.colorLabels`, `.fileWidth`, `.fileHeight` |
| a virtual copy | `Adobe_images.copyName`, empty on the master |
| caption, copyright | `AgLibraryIPTC.caption`, `.copyright` |
| GPS | `AgHarvestedExifMetadata.gpsLatitude`, `.gpsLongitude`, where `.hasGPS = 1` |
| camera, lens, exposure | the same row: `cameraModelRef` → `AgInternedExifCameraModel`, `lensRef` → `AgInternedExifLens`; `isoSpeedRating`, `focalLength`, and `shutterSpeed` and `aperture` as APEX values |
| place names, creator | `AgHarvestedIptcMetadata` → `AgInternedIptcCity`, `…State`, `…Country`, `…Location`, `…Creator`. |
| keywords | `AgLibraryKeywordImage` → `AgLibraryKeyword`, a tree by `parent` whose root has no name |
| people | a keyword with `keywordType = 'person'`. A face is an `AgLibraryFace` row, its corners `tl_x`, `tl_y`, `br_x`, `br_y` as fractions of the picture turned but not cropped ([Turn and crop](#turn-and-crop)), named through `AgLibraryKeywordFace.tag`; a face counts once a person confirmed it (`userPick = 1`, `userReject` not set). Their handle is `lightroom:` and the keyword's `id_global` |
| collections | two trees of the same shape, each with its `…Image` table of members: `AgLibraryCollection` (collections, their sets, the quick collection, which is the one `systemOnly` collection read, and saved books, slideshows, prints and web galleries) and `AgLibraryPublishedCollection` (each publish service's) |
| a video's length | `AgVideoInfo.duration` |
| the file | `Adobe_images.rootFile` → `AgLibraryFile` (`id_global`, `baseName`, `extension`) → `AgLibraryFolder` (`pathFromRoot`, `rootFolder`) → `AgLibraryRootFolder` (`absolutePath`, and `relativePathFromCatalog` for a library that moved with its catalog) |
| where the catalog is | `Adobe_variablesTable`'s `Adobe_lastScannedCatalogPath`, where Lightroom last opened it; a source's `catalog_path` wins, for a catalog moved or read from another machine |

Not in any test catalog yet: a virtual copy, a RAW original, a photo
with no preview.

## The time a photo was taken

`src/photo.rs::capture_time` takes `captureTime` whole when it carries
an offset, and the photo says the offset came from there (`offset_from:
capture_time`). Otherwise it takes the clock time, with the offset from
`exif:DateTimeOriginal`, else `photoshop:DateCreated`, else
`xmp:CreateDate`, else the source's `capture_time_zone`, else UTC.
**A `Z` counts as an offset only on `xmp:CreateDate`**, where it is a
video's QuickTime date, UTC by that format ([Where the time comes from
at import](../lightroom/INGEST.md#where-the-time-comes-from-at-import));
it is the one place the test saw Lightroom write a `Z`. On
`exif:DateTimeOriginal` or `photoshop:DateCreated` a `Z` is read as no
offset, and the next stamp, `capture_time_zone` or UTC applies: a real
catalog's scans whose date was typed in with no time carry
`photoshop:DateCreated=…T00:00:00Z` beside an `exif:DateTimeOriginal`
with no offset, and that `Z` says no clock was recorded, not that it
was UTC. Each photo read as UTC carries a `capture_time_assumed_utc`
warning naming `capture_time_zone`, which fixes them all. A mirror made with `skip_xmp` has no XMP, so no title and
for most photos no offset, which is a warning too.

That is right for an unedited photo whose camera recorded an offset, and
for an unedited video whose camera wrote true UTC. It is wrong for:

- **a time Edit Capture Time moved into another zone**, since the offset
  is from before the edit ([Edit Capture
  Time](../lightroom/INGEST.md#edit-capture-time));
- **an offset copied from a modify date or an import time**, which is
  the zone a file was saved or imported in; and once such a photo's time
  is edited, it has no offset at all, and is read in `capture_time_zone`
  or as UTC;
- **a time with no seconds, or a bare date**, which it cannot parse, so
  the photo gets no capture time;
- **a camera that wrote local time into QuickTime's UTC field**, which
  nothing in the catalog reveals.

## Turn and crop

`original.shown` is how Lightroom turns and crops the file: the crop from
`Adobe_imageDevelopSettings.text`, the turn from
`Adobe_images.orientation` (the same code `previews.db` gives a preview).

Both are of the file's stored pixels, before the turn. `CropLeft`,
`CropTop`, `CropRight` and `CropBottom` are 0–1 fractions of the stored
width and height, and (`CropLeft`, `CropTop`) and (`CropRight`,
`CropBottom`) are opposite corners of the kept rectangle, whose sides are
turned `CropAngle` degrees clockwise. Lightroom leaves out a value at its
default (a `CropTop` of 0, a `CropRight` of 1).

**A face is kept on the turned picture before the crop**, so render
places each through the crop (`datalib_photo_schema::shown::face_as_shown`);
a face the crop drops leaves the person without one. Upright is applied
to neither: a face on a photo with Upright can sit a little off. Nor is
a manual perspective, a lens correction, or any tone or colour edit part
of `original.shown`.
