//! The raw store's shape beyond the mirrored tables: the indexes the
//! render reads a page of photos by, and the ladder that makes them in a
//! store an older build mirrored into.
//!
//! The mirror copies no index of the catalog's (`MirrorOptions::indexes`),
//! and keys each table by `id_global`, so the columns that name a row by
//! its `id_local` (an image's facts, its file) have no key to be found by.

use std::path::Path;

use anyhow::Result;
use datalib_etl::doltlite_raw::{self, Migration};
use datalib_etl_sqlite_mirror::MirrorIndex;
use sqlx::SqlitePool;

/// The tables that hold one image's facts, each naming it in `image`.
pub const IMAGE_TABLES: &[&str] = &[
    "AgLibraryIPTC",
    "AgHarvestedExifMetadata",
    "AgHarvestedIptcMetadata",
    "AgLibraryKeywordImage",
    "AgLibraryFace",
    "AgLibraryCollectionImage",
    "AgLibraryPublishedCollectionImage",
    "Adobe_AdditionalMetadata",
    "AgVideoInfo",
    "Adobe_imageDevelopSettings",
];

/// Each walks or finds one photo's rows: `Adobe_images` by `id_global`
/// (the render unit's key) and by `id_local` (what the other tables name
/// it by), its file by `id_local`, a face by `id_local` and a face's
/// person by its face, and each of [`IMAGE_TABLES`] by `image`. Every
/// table the render joins by `id_local` keeps it unique, as the catalog
/// does, where the mirror keys the table on `id_global`.
pub const CATALOG_INDEXES: &[MirrorIndex] = &[
    MirrorIndex {
        name: "adobe_images_by_id_global",
        table: "Adobe_images",
        columns: &["id_global"],
        unique: false,
    },
    MirrorIndex {
        name: "adobe_images_by_id_local",
        table: "Adobe_images",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aglibraryfile_by_id_local",
        table: "AgLibraryFile",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aglibraryface_by_id_local",
        table: "AgLibraryFace",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aglibraryrootfolder_by_id_local",
        table: "AgLibraryRootFolder",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aglibraryfolder_by_id_local",
        table: "AgLibraryFolder",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aglibrarykeyword_by_id_local",
        table: "AgLibraryKeyword",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternedexifcameramodel_by_id_local",
        table: "AgInternedExifCameraModel",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternedexiflens_by_id_local",
        table: "AgInternedExifLens",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternediptccity_by_id_local",
        table: "AgInternedIptcCity",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternediptcstate_by_id_local",
        table: "AgInternedIptcState",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternediptccountry_by_id_local",
        table: "AgInternedIptcCountry",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternediptclocation_by_id_local",
        table: "AgInternedIptcLocation",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aginternediptccreator_by_id_local",
        table: "AgInternedIptcCreator",
        columns: &["id_local"],
        unique: true,
    },
    MirrorIndex {
        name: "aglibrarykeywordface_by_face",
        table: "AgLibraryKeywordFace",
        columns: &["face"],
        unique: false,
    },
    MirrorIndex {
        name: "aglibraryiptc_by_image",
        table: "AgLibraryIPTC",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "agharvestedexifmetadata_by_image",
        table: "AgHarvestedExifMetadata",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "agharvestediptcmetadata_by_image",
        table: "AgHarvestedIptcMetadata",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "aglibrarykeywordimage_by_image",
        table: "AgLibraryKeywordImage",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "aglibraryface_by_image",
        table: "AgLibraryFace",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "aglibrarycollectionimage_by_image",
        table: "AgLibraryCollectionImage",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "aglibrarypublishedcollectionimage_by_image",
        table: "AgLibraryPublishedCollectionImage",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "adobe_additionalmetadata_by_image",
        table: "Adobe_AdditionalMetadata",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "agvideoinfo_by_image",
        table: "AgVideoInfo",
        columns: &["image"],
        unique: false,
    },
    MirrorIndex {
        name: "adobe_imagedevelopsettings_by_image",
        table: "Adobe_imageDevelopSettings",
        columns: &["image"],
        unique: false,
    },
];

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "the indexes the render reads a page of photos by are made",
    apply: |conn| {
        Box::pin(datalib_etl_sqlite_mirror::create_indexes(
            conn,
            CATALOG_INDEXES,
        ))
    },
}];

/// The raw store, its ladder climbed: the one way this source opens it.
pub async fn open(db_path: &Path) -> Result<SqlitePool> {
    doltlite_raw::open_migrating(db_path, &[], LADDER).await
}
