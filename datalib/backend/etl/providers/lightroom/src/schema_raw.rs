//! The raw store's shape beyond the mirrored tables: the indexes the
//! render finds a photo's rows by, and the ladder that makes them in a
//! store an older build mirrored into.
//!
//! The mirror copies no index of the catalog's (`MirrorOptions::indexes`),
//! and keys each table by `id_global`, so the columns that name a row by
//! its `id_local` (an image's facts, its file) have no key to be found by.

use std::path::Path;

use anyhow::Result;
use datalib_etl::doltlite_raw::{self, Migration};
use datalib_etl::raw_index::RawIndex;
use datalib_etl_sqlite_mirror::create_indexes;
use sqlx::SqlitePool;

/// An `AgLibraryFolder` row by its root folder's `id_local` and its path
/// from it: `1/Enterprise/Bridge/`, and `1/` for the root's own row.
pub const FOLDER_BY_ROOT_AND_PATH: RawIndex = RawIndex::new(
    "aglibraryfolder_by_root_and_path",
    "AgLibraryFolder",
    "{rootFolder} || '/' || {pathFromRoot}",
);

/// `Adobe_images` by `id_global`, each table that holds one photo's facts by
/// the column naming its photo, and each that a photo names a row of by the
/// `id_local` it does it by, kept unique as the catalog does, where the
/// mirror keys the table on `id_global`.
pub const CATALOG_INDEXES: &[RawIndex] = &[
    RawIndex::new("adobe_images_by_id_global", "Adobe_images", "{id_global}"),
    RawIndex::new("aglibraryfile_by_id_local", "AgLibraryFile", "{id_local}").unique(),
    RawIndex::new(
        "aglibraryrootfolder_by_id_local",
        "AgLibraryRootFolder",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aglibraryfolder_by_id_local",
        "AgLibraryFolder",
        "{id_local}",
    )
    .unique(),
    FOLDER_BY_ROOT_AND_PATH,
    RawIndex::new(
        "adobe_variablestable_by_name",
        "Adobe_variablesTable",
        "{name}",
    ),
    RawIndex::new(
        "aglibrarykeyword_by_id_local",
        "AgLibraryKeyword",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternedexifcameramodel_by_id_local",
        "AgInternedExifCameraModel",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternedexiflens_by_id_local",
        "AgInternedExifLens",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternediptccity_by_id_local",
        "AgInternedIptcCity",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternediptcstate_by_id_local",
        "AgInternedIptcState",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternediptccountry_by_id_local",
        "AgInternedIptcCountry",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternediptclocation_by_id_local",
        "AgInternedIptcLocation",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aginternediptccreator_by_id_local",
        "AgInternedIptcCreator",
        "{id_local}",
    )
    .unique(),
    RawIndex::new(
        "aglibrarykeywordface_by_face",
        "AgLibraryKeywordFace",
        "{face}",
    ),
    RawIndex::new("aglibraryiptc_by_image", "AgLibraryIPTC", "{image}"),
    RawIndex::new(
        "agharvestedexifmetadata_by_image",
        "AgHarvestedExifMetadata",
        "{image}",
    ),
    RawIndex::new(
        "agharvestediptcmetadata_by_image",
        "AgHarvestedIptcMetadata",
        "{image}",
    ),
    RawIndex::new(
        "aglibrarykeywordimage_by_image",
        "AgLibraryKeywordImage",
        "{image}",
    ),
    RawIndex::new("aglibraryface_by_image", "AgLibraryFace", "{image}"),
    RawIndex::new(
        "aglibrarycollectionimage_by_image",
        "AgLibraryCollectionImage",
        "{image}",
    ),
    RawIndex::new(
        "aglibrarypublishedcollectionimage_by_image",
        "AgLibraryPublishedCollectionImage",
        "{image}",
    ),
    RawIndex::new(
        "adobe_additionalmetadata_by_image",
        "Adobe_AdditionalMetadata",
        "{image}",
    ),
    RawIndex::new("agvideoinfo_by_image", "AgVideoInfo", "{image}"),
    RawIndex::new(
        "adobe_imagedevelopsettings_by_image",
        "Adobe_imageDevelopSettings",
        "{image}",
    ),
];

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "the indexes the render finds a photo's rows by are made",
        apply: |conn| Box::pin(create_indexes(conn, CATALOG_INDEXES)),
    },
    Migration {
        version: 2,
        name: "a folder is found by its path, and a variable by its name",
        apply: |conn| Box::pin(create_indexes(conn, CATALOG_INDEXES)),
    },
];

/// The raw store, its ladder climbed: the one way this source opens it.
pub async fn open(db_path: &Path) -> Result<SqlitePool> {
    doltlite_raw::open_migrating(db_path, &[], LADDER).await
}
