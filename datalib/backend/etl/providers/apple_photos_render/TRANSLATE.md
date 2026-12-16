# Apple Photos render

Each asset in the mirrored `Photos.sqlite`
([`../apple_photos/INGEST.md`](../apple_photos/INGEST.md)) becomes a
`NormalizedPhoto`, which
[`photo-common`](../../photo-common/README.md) makes into one node, as it
does for Lightroom. An asset in Recently Deleted (`ZTRASHEDSTATE = 1`)
is left out and its document removed, and the run's summary counts the
ones it looked at.

Each photo is a render unit of its own, keyed by its `ZUUID`, read 500
at a time, so a sync that changed one photo renders that one
([photo-common §"A pass"](../../photo-common/README.md#a-pass)). A row
only that photo has (its attributes, caption, EXIF, faces, or its row in
a join table) is mapped back to it through the column that names it; a
keyword, album or person it names is one of its declared inputs, so
renaming one renders the photos filed under it. The albums, keywords and
people are read whole, as one more unit that lays out the tree.

## Where a photo's facts are

As `src/read.rs` reads them:

| what | where |
| --- | --- |
| a photo or video | `ZASSET`, by `ZUUID`, which the mirror keys it on; every other table names it by `Z_PK`. `ZKIND = 1` is a video, `ZDURATION` its length |
| its time | `ZASSET.ZDATECREATED`, put on the clock of `ZADDITIONALASSETATTRIBUTES.ZTIMEZONEOFFSET` (seconds east of UTC); with no offset, read as UTC, and the photo carries a warning saying so |
| title, size, name at import | `ZADDITIONALASSETATTRIBUTES.ZTITLE`, `ZORIGINALWIDTH`/`ZORIGINALHEIGHT`, `ZORIGINALFILENAME` |
| caption | `ZASSETDESCRIPTION.ZLONGDESCRIPTION`, through `ZADDITIONALASSETATTRIBUTES.ZASSETDESCRIPTION` |
| camera, lens, exposure | `ZEXTENDEDATTRIBUTES`, by `ZASSET` |
| favourite | `ZASSET.ZFAVORITE` |
| location | `ZASSET.ZLATITUDE`, `ZLONGITUDE`; `-180` in both is none |
| keywords | `ZKEYWORD`, joined to an asset's `ZADDITIONALASSETATTRIBUTES` row by the `Z_<n>KEYWORDS` table |
| albums and folders | `ZGENERICALBUM`, a tree by `ZPARENTFOLDER`, joined to assets by the `Z_<n>ASSETS` table that has a `Z_<n>ALBUMS` column |
| people | `ZPERSON` (`ZFULLNAME`, else `ZDISPLAYNAME`), through `ZDETECTEDFACE.ZPERSONFORFACE`; a person nobody named is left out. Their handle is `apple_photos:` and their `ZPERSONUUID` |
| a face's box | `ZDETECTEDFACE`: a square centred on `ZCENTERX`, `ZCENTERY` (shares of the picture as shown, from its bottom left), `ZSIZE` of its longer side (`ZASSET.ZWIDTH`, `ZHEIGHT`) across; a `ZSIZE` of 0 is a person found by their body, and has none |

The join tables are found by their columns, since their digits change
between macOS versions; two tables that both fit one join are refused.
Of `ZGENERICALBUM` only the albums Photos lists are read: `ZKIND` 2 (an
album), 1505 (shared), 1507 (smart), 4000 (a folder) and 3999 (the
untitled folder at the top). An import (1506) and Photos' own system
albums are not albums a person made, and file nothing.

The face's box was worked out on photos never turned or cropped in
Photos. What Photos records for one that was is not known here.

Not read: place names (`ZADDITIONALASSETATTRIBUTES.ZREVERSELOCATIONDATA`,
a binary plist).

## Where a photo sits

A photo sits in the library, and is filed under each album (inside its
folders, under the Albums section), each keyword (under Keywords) and
each person in it (under People), as `src/tree.rs` lays them out. An
empty album or folder is a node too.

## The library's path

The database does not say where its bundle is, and the originals and the
pictures Photos draws are in the bundle. So the render step takes the
path, `library_path`, which the "Add source" form writes from the same
field as the download's `library.path`. Without it a photo's node has no
picture. Where in the bundle each picture is: the header of
`datalib/backend/apple_photos_derivatives/src/lib.rs`.
