//! The tables this provider authors.
//!
//! Everything else in the raw store is msgstore.db itself, mirrored table
//! for table by `datalib_etl_sqlite_mirror`, so there is no DDL for it
//! here: the schema is whatever the phone's WhatsApp wrote. Two things a
//! reader of that store trips over. `message.text_data` holds the body
//! only for simple text messages; for links, replies and media captions
//! it is null and the body lives in `message_text` / `message_media` /
//! the add-on tables. And every `*_row_id` column is a rowid foreign key
//! into another mirrored table — `chat.jid_row_id -> jid._id`,
//! `message.chat_row_id -> chat._id` — which render resolves to the
//! natural keys its ids are minted from.

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::doltlite_raw::{self as dr, Migration};
use datalib_etl_macros::CasEdgeRow;
use datalib_etl_sqlite_mirror::MirrorIndex;
use datalib_sql::{sql, sql_id, Sql};
use sqlx::SqliteConnection;

/// Catalog of plaintext media files from the source backup, one row per
/// file: its bytes live in the sibling CAS under `blake3`, and the file is
/// keyed by its path, so a page links it at
/// `/data/<group>/<function>/ref/wa_media_files/<name>` whether or not it
/// is held. Two files with the same bytes are two rows, one blob.
///
/// `name` is the path relative to the **backup root**, so it includes the
/// `Media/` prefix that msgstore puts on `message_media.file_path`. The
/// shipped join is `wa_media_files.name = message_media.file_path` and it
/// only matches because both sides are anchored there. `owner_id` is the
/// directory the file sits in; nothing looks a file up by it, so it has
/// no index.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "wa_media_files", owner_index = false)]
pub struct WaMediaFileRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl WaMediaFileRow {
    pub fn new(relative_path: &str, blake3: &str) -> Self {
        Self {
            id: Self::id_of(relative_path),
            owner_id: folder_of(relative_path).to_string(),
            name: relative_path.to_string(),
            blake3: Some(blake3.to_string()),
        }
    }

    /// The row id of the file at `relative_path`: what a diff of the table
    /// names it by.
    pub fn id_of(relative_path: &str) -> String {
        Self::pk_recipe(folder_of(relative_path), relative_path)
    }
}

/// The directory a file's path names: everything before its last `/`.
pub fn folder_of(relative_path: &str) -> &str {
    relative_path
        .rsplit_once('/')
        .map_or("", |(folder, _)| folder)
}

pub const WA_MEDIA_FILES: &str = "wa_media_files";

/// `wa.db`'s `wa_contacts`, row for row: the phone's address-book names
/// (`display_name`, `given_name`, `family_name`) and each person's own
/// WhatsApp name (`wa_name`), keyed by `jid`. msgstore has no names
/// beyond `lid_display_name`, which a real backup can leave empty.
///
/// `wa.db` is a second database, backed up as `Backups/wa.db.crypt15`,
/// and the mirror engine mirrors one source per store (a second run
/// would drop the first's tables), so it is copied here instead. One row
/// per `jid`, because that is what render looks a name up by and so what
/// a document declares it read — found or not, so a contact that arrives
/// later re-renders the chats that asked. `rows` is every `wa_contacts`
/// row for that jid (one per address-book entry), in `_id` order, each
/// with every column as JSON, so a column WhatsApp adds or drops costs
/// no schema change.
pub const WA_DB_CONTACTS_DDL: &str = "CREATE TABLE IF NOT EXISTS wa_db_contacts (
    jid TEXT PRIMARY KEY,
    rows TEXT NOT NULL
);";

pub const WA_DB_CONTACTS: &str = "wa_db_contacts";

/// All DDL this provider owns. The mirror engine keeps these tables
/// beside the mirrored ones (`MirrorOptions::sidecar_tables`).
pub fn full_ddl() -> Vec<String> {
    let mut out = WaMediaFileRow::all_ddl();
    out.push(WA_DB_CONTACTS_DDL.to_string());
    out
}

/// The indexes the render reads msgstore's tables by, beyond their keys:
/// a chat's messages, a message's reactions, and the row of a jid. The mirror copies no
/// index of the phone's, so it makes these each time it fills a table
/// (`MirrorOptions::indexes`).
pub const MSGSTORE_INDEXES: &[MirrorIndex] = &[
    MirrorIndex {
        name: "message_by_chat_row_id",
        table: "message",
        columns: &["chat_row_id"],
        unique: false,
    },
    MirrorIndex {
        name: "message_add_on_by_parent",
        table: "message_add_on",
        columns: &["parent_message_row_id"],
        unique: false,
    },
    MirrorIndex {
        name: "jid_by_raw_string",
        table: "jid",
        columns: &["raw_string"],
        unique: false,
    },
];

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "wa_media_files becomes an edge table keyed by path",
        apply: |conn| Box::pin(media_files_become_edges(conn)),
    },
    Migration {
        version: 2,
        name: "the indexes no statement reads are dropped",
        apply: |conn| Box::pin(dr::run_statements(conn, &UNREAD_INDEXES)),
    },
    Migration {
        version: 3,
        name: "the indexes the render reads msgstore's tables by are made",
        apply: |conn| {
            Box::pin(datalib_etl_sqlite_mirror::create_indexes(
                conn,
                MSGSTORE_INDEXES,
            ))
        },
    },
    Migration {
        version: 4,
        name: "the index a jid's row is found by is made",
        apply: |conn| {
            Box::pin(datalib_etl_sqlite_mirror::create_indexes(
                conn,
                MSGSTORE_INDEXES,
            ))
        },
    },
];

/// Rung 2.
const UNREAD_INDEXES: [dr::Statement; 1] = [dr::Statement {
    what: "dropping wa_media_files_by_folder",
    sql: "DROP INDEX IF EXISTS wa_media_files_by_folder",
}];

/// `wa_media_files` was `(blake3, relative_path, size_bytes, mime_type)`,
/// one row per distinct content; it becomes the edge shape every blob
/// store's keys are filled from, one row per path. The size and the type
/// are the blob store's to know. A store no run has registered media in
/// has no such table yet, and the open creates it.
async fn media_files_become_edges(conn: &mut SqliteConnection) -> Result<()> {
    let held: bool = sql!(
        "whatsapp.migrate_media_files_exists",
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'wa_media_files')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await
    .context("look for wa_media_files")?;
    if !held {
        return Ok(());
    }
    sql!(
        "whatsapp.migrate_media_files_aside",
        "ALTER TABLE wa_media_files RENAME TO wa_media_files_v0"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("set wa_media_files aside")?;
    for ddl in WaMediaFileRow::all_ddl() {
        // Audited: the edge table's own DDL, built from literals.
        Sql::ddl(sql_id!("whatsapp.migrate_media_files_create"), ddl)
            .query()
            .execute(&mut *conn)
            .await
            .context("create wa_media_files as an edge table")?;
    }
    let rows: Vec<(String, String)> = sql!(
        "whatsapp.migrate_media_files_read",
        "SELECT relative_path, blake3 FROM wa_media_files_v0"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read the old wa_media_files")?;
    for (relative_path, blake3) in rows {
        let row = WaMediaFileRow::new(&relative_path, &blake3);
        sql!(
            "whatsapp.migrate_media_files_copy",
            "INSERT OR IGNORE INTO wa_media_files (id, owner_id, name, blake3)
             VALUES (?, ?, ?, ?)"
        )
        .query()
        .bind(&row.id)
        .bind(&row.owner_id)
        .bind(&row.name)
        .bind(&row.blake3)
        .execute(&mut *conn)
        .await
        .context("copy wa_media_files into the edge shape")?;
    }
    sql!(
        "whatsapp.migrate_media_files_drop",
        "DROP TABLE wa_media_files_v0"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("drop the old wa_media_files")?;
    Ok(())
}
