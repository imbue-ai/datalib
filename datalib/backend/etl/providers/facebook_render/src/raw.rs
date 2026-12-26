//! The raw rows a render reads. An export is a table for each of its files,
//! and it holds only those Facebook put in it.

use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_etl_facebook::ingest::schema_raw::{
    ALBUMS_TABLE, COMMENTS_TABLE, COMMENT_EDITS_TABLE, FRIENDS_TABLE, GROUPS_JOINED_TABLE,
    GROUP_COMMENTS_TABLE, GROUP_POSTS_TABLE, MESSENGER_MESSAGES_TABLE, MESSENGER_THREADS_TABLE,
    OTHER_POSTS_TABLE, POSTS_TABLE, POST_EDITS_TABLE, PROFILE_TABLE, REACTIONS_TABLE,
};
use datalib_etl_files::file_checkpoint::INGESTED_FILES_TABLE;
use datalib_etl_organize::{json, text, Column, Table};
use datalib_sql::sql;

const PAYLOAD: &[Column] = &[json("payload")];

/// The table of one file: every record of it, by an id the download made.
const fn records(name: &'static str) -> Table {
    Table {
        name,
        key: "id",
        columns: PAYLOAD,
    }
}

pub static PROFILE: Table = records(PROFILE_TABLE);
pub static POSTS: Table = records(POSTS_TABLE);
pub static OTHER_POSTS: Table = records(OTHER_POSTS_TABLE);
pub static GROUP_POSTS: Table = records(GROUP_POSTS_TABLE);
pub static POST_EDITS: Table = records(POST_EDITS_TABLE);
pub static GROUPS_JOINED: Table = records(GROUPS_JOINED_TABLE);
pub static ALBUMS: Table = records(ALBUMS_TABLE);
pub static COMMENTS: Table = records(COMMENTS_TABLE);
pub static GROUP_COMMENTS: Table = records(GROUP_COMMENTS_TABLE);
pub static COMMENT_EDITS: Table = records(COMMENT_EDITS_TABLE);
pub static REACTIONS: Table = records(REACTIONS_TABLE);
pub static FRIENDS: Table = records(FRIENDS_TABLE);
pub static THREADS: Table = records(MESSENGER_THREADS_TABLE);
pub static MESSAGES: Table = records(MESSENGER_MESSAGES_TABLE);

/// Which blob each file a record shows is, by record and file.
pub static MEDIA: Table = Table {
    name: "media_blobs",
    key: "id",
    columns: &[text("blake3")],
};
/// Which files each table was read from.
pub static FILES: Table = Table {
    name: INGESTED_FILES_TABLE,
    key: "rel_path",
    columns: &[text("scope")],
};

/// The tables a function names.
pub static NAMED: &[&Table] = &[
    &PROFILE,
    &POSTS,
    &OTHER_POSTS,
    &GROUP_POSTS,
    &POST_EDITS,
    &GROUPS_JOINED,
    &ALBUMS,
    &COMMENTS,
    &GROUP_COMMENTS,
    &COMMENT_EDITS,
    &REACTIONS,
    &FRIENDS,
    &THREADS,
    &MESSAGES,
];

/// The table of a file no function names, which only the store can.
#[derive(Debug, Clone, Copy)]
pub struct OtherFile {
    pub records: &'static Table,
    /// The same rows by id alone, for a file whose records are only counted:
    /// one holds the cookies that sign in to the account.
    pub counted: &'static Table,
}

impl OtherFile {
    pub fn named(name: &str) -> Self {
        // A process renders one store, and the names in it are few.
        let name: &'static str = Box::leak(name.into());
        OtherFile {
            records: Box::leak(Box::new(records(name))),
            counted: Box::leak(Box::new(Table {
                name,
                key: "id",
                columns: &[],
            })),
        }
    }
}

/// The files the raw store `db` has a table for and no function names;
/// none where nothing was ever downloaded. A table that is empty is among
/// them, so that a file's last record can go and leave the rest as it is.
pub async fn other_files(db: &Path) -> Result<Vec<OtherFile>> {
    if !db.exists() {
        return Ok(Vec::new());
    }
    let Some(store) = doltlite_raw::open_reader(db, None).await? else {
        return Ok(Vec::new());
    };
    let found: sqlx::Result<Vec<String>> = sql!(
        "facebook_render.list_record_tables",
        "SELECT m.name FROM sqlite_master m WHERE m.type = 'table' \
            AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) c WHERE c.name = 'payload') \
          ORDER BY m.name"
    )
    .query_scalar()
    .fetch_all(store.pool())
    .await;
    store.close().await;
    let found = found.context("list the tables of the export's files")?;
    let others = found
        .iter()
        .filter(|name| NAMED.iter().all(|t| t.name != *name));
    Ok(others.map(|name| OtherFile::named(name)).collect())
}
