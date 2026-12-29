//! One download of a Beeper Texts data directory: `index.db` and every
//! on-device bridge's `megabridge.db` through the SQLite mirror, then the
//! cached media files into the blob store. Everything is kept append-only:
//! the app's cache evicts, and keeping what it lets go is the point.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{CasEdgeRow, CasInsert};
use datalib_etl::doltlite_raw::Migration;
use datalib_etl::progress::Progress;
use datalib_etl::raw_index::RawIndex;
use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::fswalk;
use datalib_etl_macros::CasEdgeRow;
use datalib_etl_sqlite_mirror::{create_indexes, mirror, MirrorOptions, MirrorStats};
use datalib_sql::{sql, sql_id, Sql};
use sqlx::SqliteConnection;

pub const MEDIA_FILES: &str = "beeper_media_files";

/// One row per file copied out of `media/`, by its path under it (`name`),
/// `<server>/<media id>`, its server the `owner_id`: the `mxc://` id an
/// attachment names maps onto that path (render's `media_path`), and the
/// path is the file's key.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "beeper_media_files")]
pub struct MediaFileRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl MediaFileRow {
    pub fn new(rel_path: &str, blake3: &str) -> Self {
        let server = server_of(rel_path);
        Self {
            id: Self::id_of(rel_path),
            owner_id: server.to_string(),
            name: rel_path.to_string(),
            blake3: Some(blake3.to_string()),
        }
    }

    /// The row id of the cached file at `rel_path`: what a diff of the
    /// table names it by.
    pub fn id_of(rel_path: &str) -> String {
        Self::pk_recipe(server_of(rel_path), rel_path)
    }
}

/// The server a cached file's path names: what comes before its first
/// `/`, or the whole path when it has none.
fn server_of(rel_path: &str) -> &str {
    rel_path
        .split_once('/')
        .map_or(rel_path, |(server, _)| server)
}

/// The tables this provider keeps beside the mirrored ones.
pub fn full_ddl() -> Vec<String> {
    let mut ddl = MediaFileRow::all_ddl();
    ddl.push(crate::history::HISTORY_STARTS_DDL.to_string());
    ddl
}

/// The tables the mirror leaves alone: this provider's own.
fn sidecar_tables() -> Vec<String> {
    vec![
        MEDIA_FILES.to_string(),
        crate::history::HISTORY_STARTS.to_string(),
    ]
}

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "the reshaped tables go: the store mirrors index.db",
        apply: |conn| Box::pin(drop_reshaped_tables(conn)),
    },
    Migration {
        version: 2,
        name: "beeper_media_files becomes an edge table keyed by path",
        apply: |conn| Box::pin(media_files_become_edges(conn)),
    },
    Migration {
        version: 3,
        name: "the indexes render reads index.db's tables by are made",
        apply: |conn| Box::pin(create_indexes(conn, INDEXES)),
    },
    Migration {
        version: 4,
        name: "the index render finds the reactions sent as messages by is made",
        apply: |conn| Box::pin(create_indexes(conn, INDEXES)),
    },
];

/// The indexes render reads the mirrored tables by, beyond their keys: an
/// event by its own id, the reactions on one, and what is known of a person.
pub const INDEXES: &[RawIndex] = &[
    RawIndex::new("message_by_event", "mx_room_messages", "{eventID}"),
    RawIndex::new("reaction_by_event", "mx_reactions", "{eventID}"),
    RawIndex::new("participant_by_id", "participants", "{id}"),
    RawIndex::new(
        "identifier_by_participant",
        "participant_identifiers",
        "{participant_id}",
    ),
    EVENTS_BY_REACTED_TO,
];

/// The reactions some bridges send as messages, by the event each is on,
/// which only its JSON says. One that does not say is on itself, so that it
/// is on no message there is.
pub const EVENTS_BY_REACTED_TO: RawIndex = RawIndex::new(
    "message_by_reacted_to",
    "mx_room_messages",
    "CASE WHEN {type} = 'REACTION' \
            THEN coalesce({message->$.extra.partialReactionContent.relatedEventID}, {eventID}) END",
);

/// `beeper_media_files` was `(rel_path, blake3, size_bytes)`; it becomes
/// the edge shape every blob store's keys are filled from, keyed by the
/// same path, its server the owning column. The size is the blob
/// store's to know. A store that never copied a file, or one rung 1 just
/// emptied, has no such table yet, and the open creates it.
async fn media_files_become_edges(conn: &mut SqliteConnection) -> Result<()> {
    let held: bool = sql!(
        "beeper.migrate_media_files_exists",
        "SELECT EXISTS (SELECT 1 FROM sqlite_master
                         WHERE type = 'table' AND name = 'beeper_media_files')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await
    .context("look for beeper_media_files")?;
    if !held {
        return Ok(());
    }
    sql!(
        "beeper.migrate_media_files_aside",
        "ALTER TABLE beeper_media_files RENAME TO beeper_media_files_v1"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("set beeper_media_files aside")?;
    for ddl in MediaFileRow::all_ddl() {
        // Audited: the edge table's own DDL, built from literals.
        Sql::ddl(sql_id!("beeper.migrate_media_files_create"), ddl)
            .query()
            .execute(&mut *conn)
            .await
            .context("create beeper_media_files as an edge table")?;
    }
    sql!(
        "beeper.migrate_media_files_copy",
        "INSERT INTO beeper_media_files (id, owner_id, name, blake3)
         SELECT CASE WHEN instr(rel_path, '/') > 0
                     THEN substr(rel_path, 1, instr(rel_path, '/') - 1)
                     ELSE rel_path END || '#' || rel_path,
                CASE WHEN instr(rel_path, '/') > 0
                     THEN substr(rel_path, 1, instr(rel_path, '/') - 1)
                     ELSE rel_path END,
                rel_path, blake3
           FROM beeper_media_files_v1"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("copy beeper_media_files into the edge shape")?;
    sql!(
        "beeper.migrate_media_files_drop",
        "DROP TABLE beeper_media_files_v1"
    )
    .query()
    .execute(&mut *conn)
    .await
    .context("drop the old beeper_media_files")?;
    Ok(())
}

/// An earlier build read `index.db` into tables of its own. The next run
/// mirrors the cache whole, so they go rather than carry rows nothing
/// reads; their indexes go with them.
async fn drop_reshaped_tables(conn: &mut SqliteConnection) -> Result<()> {
    for table in [
        "rooms",
        "rooms_bookkeeping",
        "users",
        "users_bookkeeping",
        "events",
        "events_bookkeeping",
        "beeper_media_attachments",
        "beeper_media_attachments_bookkeeping",
    ] {
        // Audited: `table` is a literal from the list above.
        Sql::dynamic(
            sql_id!("beeper.drop_reshaped_table"),
            format!("DROP TABLE IF EXISTS {table}"),
        )
        .query()
        .execute(&mut *conn)
        .await
        .with_context(|| format!("drop {table}"))?;
    }
    Ok(())
}

/// Bytes read before they go into the blob store in one write.
const PUT_BATCH_BYTES: usize = 64 * 1024 * 1024;

pub fn default_beeper_data_dir() -> PathBuf {
    // The macOS location; Beeper Texts keeps nothing elsewhere that this
    // reads, so another platform names its directory in `texts.path`.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    home.unwrap_or_default()
        .join("Library/Application Support/BeeperTexts")
}

/// The tables of `index.db` render reads: the chats, their people and
/// the numbers and addresses Beeper knows for them, the messages and the
/// reactions. `mx_room_messages` declares its local row number as its
/// key, which changes when the app deletes a message and fetches it
/// again (`INGEST.md`); a message is its Matrix event in its room.
fn index_options(index_db: &Path) -> MirrorOptions {
    MirrorOptions {
        include_tables: [
            "threads",
            "participants",
            "mx_room_messages",
            "mx_reactions",
            "participant_identifiers",
        ]
        .map(String::from)
        .to_vec(),
        exclude_columns: vec!["mx_room_messages.id".to_string()],
        primary_keys: BTreeMap::from([(
            "mx_room_messages".to_string(),
            vec!["roomID".to_string(), "eventID".to_string()],
        )]),
        sidecar_tables: sidecar_tables(),
        indexes: INDEXES,
        append_only: true,
        ..MirrorOptions::new(index_db)
    }
}

/// An on-device bridge's own record of each message: the network's id
/// for it (`id`, `part_id`) beside its Matrix event (`mxid`), which is
/// what matches a message here to the same one in a phone's backup.
/// Every bridge writes the same schema, so their `message` tables land in
/// one, told apart by `bridge_id`.
fn bridge_options(megabridge_db: &Path) -> MirrorOptions {
    MirrorOptions {
        include_tables: vec!["message".to_string()],
        exclude_columns: vec!["message.rowid".to_string()],
        primary_keys: BTreeMap::from([(
            "message".to_string(),
            vec!["bridge_id".to_string(), "mxid".to_string()],
        )]),
        sidecar_tables: sidecar_tables(),
        append_only: true,
        ..MirrorOptions::new(megabridge_db)
    }
}

#[derive(Debug, Default)]
pub struct Summary {
    pub index: Option<MirrorStats>,
    pub bridges: usize,
    pub media_files_copied: usize,
}

impl Summary {
    pub fn summary(&self) -> String {
        let index = self
            .index
            .as_ref()
            .map_or_else(|| "index.db: nothing mirrored".to_string(), |s| s.summary());
        format!(
            "{index} bridges={} media_files_copied={}",
            self.bridges, self.media_files_copied
        )
    }
}

/// Mirror `beeper_dir` into `db`. Does not commit.
pub async fn fetch(
    beeper_dir: &Path,
    db: &RawDb,
    media: bool,
    progress: &Progress,
    found: &RunProblems,
) -> Result<Summary> {
    let index_db = beeper_dir.join("index.db");
    let index = mirror::run_or_report(db.pool(), &index_options(&index_db), progress, found)
        .await
        .with_context(|| format!("mirror {}", index_db.display()))?;

    let mut bridges = 0;
    for (dir, path) in megabridge_dbs(beeper_dir, found) {
        match mirror::run(db.pool(), &bridge_options(&path), progress).await {
            Ok(_) => bridges += 1,
            Err(e) => found.phase(&format!("megabridge {dir}"), format!("{e:#}")),
        }
    }

    let media_files_copied = if media {
        copy_media(db, &beeper_dir.join("media"), found).await?
    } else {
        0
    };
    Ok(Summary {
        index,
        bridges,
        media_files_copied,
    })
}

/// `(directory name, path)` of every `local-*/megabridge.db`, in name order.
fn megabridge_dbs(beeper_dir: &Path, found: &RunProblems) -> Vec<(String, PathBuf)> {
    let entries = match std::fs::read_dir(beeper_dir) {
        Ok(entries) => entries,
        Err(e) => {
            found.phase("megabridge", format!("{}: {e}", beeper_dir.display()));
            return Vec::new();
        }
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let path = e.path().join("megabridge.db");
            (name.starts_with("local-") && path.is_file()).then_some((name, path))
        })
        .collect();
    out.sort();
    out
}

/// Copy every cached file the store does not hold yet. The app names a
/// cached file by its media id and never rewrites it, so one already held
/// is not read again, and one the app has since evicted keeps its row.
async fn copy_media(db: &RawDb, media_root: &Path, found: &RunProblems) -> Result<usize> {
    if !media_root.is_dir() {
        return Ok(0);
    }
    let held: HashSet<String> = sql!(
        "beeper.list_media_paths",
        "SELECT name FROM beeper_media_files"
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .context("read beeper_media_files")?
    .into_iter()
    .collect();
    let (files, errors) = fswalk::walk_files(media_root, &[], None, |_| true)?;
    if let Some(first) = errors.first() {
        found.phase(
            "media",
            format!(
                "{} entries under {} would not list; first {}: {}",
                errors.len(),
                media_root.display(),
                first.path.display(),
                first.error
            ),
        );
    }

    let mut copied = 0;
    let mut pending: Vec<(String, Vec<u8>)> = Vec::new();
    let mut pending_bytes = 0;
    for f in files.into_iter().filter(|f| !held.contains(&f.rel)) {
        match std::fs::read(&f.path) {
            Ok(bytes) => {
                pending_bytes += bytes.len();
                pending.push((f.rel, bytes));
            }
            Err(e) => found.record_failed(MEDIA_FILES, &f.rel, e.to_string()),
        }
        if pending_bytes >= PUT_BATCH_BYTES {
            copied += store_media(db, std::mem::take(&mut pending)).await?;
            pending_bytes = 0;
        }
    }
    copied += store_media(db, pending).await?;
    // A folder that would not list hid the files under it from this run.
    if errors.is_empty() {
        found.records_tried_all(MEDIA_FILES);
    }
    Ok(copied)
}

async fn store_media(db: &RawDb, files: Vec<(String, Vec<u8>)>) -> Result<usize> {
    let inserts = files
        .iter()
        .map(|(rel, bytes)| CasInsert {
            id: rel.as_str(),
            bytes: bytes.as_slice(),
            content_type: None,
        })
        .collect();
    let keys = db
        .cas()
        .put_many(inserts)
        .await
        .context("put media files into the blob store")?;
    let mut tx = db.pool().begin().await.context("begin media files tx")?;
    for (rel, _) in &files {
        let row = MediaFileRow::new(rel, &keys[rel.as_str()]);
        sql!(
            "beeper.insert_media_file",
            "INSERT OR IGNORE INTO beeper_media_files (id, owner_id, name, blake3) \
             VALUES (?, ?, ?, ?)"
        )
        .query()
        .bind(&row.id)
        .bind(&row.owner_id)
        .bind(&row.name)
        .bind(&row.blake3)
        .execute(&mut *tx)
        .await
        .context("insert beeper_media_files")?;
    }
    tx.commit().await.context("commit media files tx")?;
    Ok(files.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::doltlite_raw as dr;
    use datalib_sql::test_sql;

    /// A store from before rung 2 keeps every cached file it held, keyed
    /// by its path on the edge table with its server as the owner, as a
    /// file copied now is.
    #[tokio::test]
    async fn the_second_rung_keys_each_cached_file_by_its_path() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("entities.doltlite_db");
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        {
            let pool = dr::open(
                &path,
                &["CREATE TABLE IF NOT EXISTS beeper_media_files (
                    rel_path TEXT PRIMARY KEY,
                    blake3 TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL,
                    CHECK (length(blake3) = 64)
                )"],
            )
            .await
            .unwrap();
            test_sql!(
                "INSERT INTO beeper_media_files (rel_path, blake3, size_bytes)
                 VALUES ('beeper.com/Enterprise', ?1, 3), ('localhostsignal', ?2, 5)"
            )
            .query()
            .bind(&a)
            .bind(&b)
            .execute(&pool)
            .await
            .unwrap();
            test_sql!("UPDATE _datalib_meta SET value = '1' WHERE key = 'schema_version'")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            dr::commit_run(&pool, "rung 1's rows").await.unwrap();
            pool.close().await;
        }

        let db = RawDb::open(&path)
            .await
            .expect("the second rung carries it");
        let rows: Vec<(String, String, String, Option<String>)> =
            test_sql!("SELECT id, owner_id, name, blake3 FROM beeper_media_files ORDER BY name")
                .query_as()
                .fetch_all(db.pool())
                .await
                .unwrap();
        db.close().await;
        let as_copied = |rel: &str, hash: &str| {
            let r = MediaFileRow::new(rel, hash);
            (r.id, r.owner_id, r.name, r.blake3)
        };
        assert_eq!(
            rows,
            [
                as_copied("beeper.com/Enterprise", &a),
                as_copied("localhostsignal", &b)
            ]
        );
        assert_eq!(rows[0].0, "beeper.com#beeper.com/Enterprise");
    }
}
