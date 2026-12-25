//! The raw store's shape beyond the mirrored tables: the indexes the
//! render reads a page of photos by, and the ladder that makes them in a
//! store an older build mirrored into.
//!
//! The mirror copies no index of the library's (`MirrorOptions::indexes`),
//! and keys `ZASSET` by `ZUUID` where every row has one, so a photo's
//! other rows, which name it by `Z_PK`, have no key to be found by.

use std::path::Path;

use anyhow::Result;
use datalib_etl::doltlite_raw::{self, Migration};
use datalib_etl::raw_index::RawIndex;
use sqlx::SqlitePool;

/// Each walks or finds one photo's rows: `ZASSET` by its uuid (the render
/// unit's key) and by `Z_PK` (what the other tables name it by), and each
/// table that holds one photo's facts by the column naming its photo.
/// Every table the render joins by `Z_PK` keeps it unique, as the library
/// does, where the mirror keys the table on `ZUUID`.
pub const PHOTOS_INDEXES: &[RawIndex] = &[
    RawIndex::new("zasset_by_uuid", "ZASSET", "{ZUUID}"),
    RawIndex::new("zasset_by_pk", "ZASSET", "{Z_PK}").unique(),
    RawIndex::new("zkeyword_by_pk", "ZKEYWORD", "{Z_PK}").unique(),
    RawIndex::new("zgenericalbum_by_pk", "ZGENERICALBUM", "{Z_PK}").unique(),
    RawIndex::new("zperson_by_pk", "ZPERSON", "{Z_PK}").unique(),
    RawIndex::new(
        "zadditionalassetattributes_by_asset",
        "ZADDITIONALASSETATTRIBUTES",
        "{ZASSET}",
    ),
    RawIndex::new(
        "zadditionalassetattributes_by_pk",
        "ZADDITIONALASSETATTRIBUTES",
        "{Z_PK}, {ZASSET}",
    ),
    RawIndex::new(
        "zassetdescription_by_attributes",
        "ZASSETDESCRIPTION",
        "{ZASSETATTRIBUTES}",
    ),
    RawIndex::new(
        "zextendedattributes_by_asset",
        "ZEXTENDEDATTRIBUTES",
        "{ZASSET}",
    ),
    RawIndex::new("zdetectedface_by_asset", "ZDETECTEDFACE", "{ZASSETFORFACE}"),
];

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[Migration {
    version: 1,
    name: "the indexes the render reads a page of photos by are made",
    apply: |conn| {
        Box::pin(datalib_etl_sqlite_mirror::create_indexes(
            conn,
            PHOTOS_INDEXES,
        ))
    },
}];

/// The raw store, its ladder climbed: the one way this source opens it.
pub async fn open(db_path: &Path) -> Result<SqlitePool> {
    doltlite_raw::open_migrating(db_path, &[], LADDER).await
}
