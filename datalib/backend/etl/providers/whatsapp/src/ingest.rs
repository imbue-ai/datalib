//! Decrypt → mirror → register media, for a single WhatsApp backup directory.
//!
//! [`fetch`] decrypts `Databases/msgstore.db.crypt15` to a tempfile, hands
//! that file to the shared SQLite mirror engine (every table, drop-and-
//! refill, doltlite dedups), copies `wa.db`'s contacts into
//! `wa_db_contacts`, then walks `Media/` into the sidecar CAS and the
//! `wa_media_files` registry. The caller commits.
//!
//! A backup folder can be made by anyone, so no symbolic link in it is
//! followed (`etl/files/README.md` § "An export can be made by anyone").
//!
//! No plaintext ever reaches a user-visible path — the decrypted msgstore is a
//! `NamedTempFile` dropped at the end, and media are read in place from
//! `backup_dir/Media/`, which WhatsApp already stores in the clear.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnection, SqlitePool};
use sqlx::Connection;

use datalib_etl::blob_cas::{BlobCas, CasInsert};
use datalib_etl::doltlite_raw;
use datalib_etl::download_problems::RecordProblem;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl::stop::StopFlag;
use datalib_etl_files::export_files::refuse_links_below;
use datalib_etl_files::file_changes_scan;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_files::fswalk::Links;
use datalib_etl_sqlite_mirror::{mirror, MirrorOptions, MirrorStats};
use datalib_whatsapp_backup::decrypt_file;

use crate::schema_raw::{
    full_ddl, WaMediaFileRow, LADDER, MSGSTORE_INDEXES, WA_DB_CONTACTS, WA_MEDIA_FILES,
};
use datalib_sql::{sql, sql_id, Sql};
use datalib_time::IsoOffsetTimestamp;

/// The plaintext attachment tree inside a WhatsApp backup, and the prefix
/// msgstore puts on every `message_media.file_path`.
const MEDIA_DIR: &str = "Media";

/// Where WhatsApp backs up `wa.db`, the database that holds the names.
const WA_DB_BACKUP: &str = "Backups/wa.db.crypt15";

/// The encrypted message database.
const MSGSTORE_BACKUP: &str = "Databases/msgstore.db.crypt15";

/// How many bytes of media may sit in memory before a CAS flush.
const PUT_BATCH_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct IngestSummary {
    pub mirror: MirrorStats,
    pub media_files: u64,
    /// `wa.db` contact rows copied; `None` when the backup has no `wa.db`.
    pub contacts: Option<u64>,
}

impl IngestSummary {
    pub fn summary(&self) -> String {
        let contacts = self
            .contacts
            .map_or_else(|| "none (no wa.db)".to_string(), |n| n.to_string());
        format!(
            "{} media_files={} contacts={contacts}",
            self.mirror.summary(),
            self.media_files
        )
    }
}

/// The mirror engine's knobs, minus the source path (that is the tempfile
/// [`fetch`] decrypts into) and minus `snapshot` (a tempfile nobody else
/// has open needs none).
#[derive(Debug, Clone, Default)]
pub struct MirrorKnobs {
    pub include_tables: Vec<String>,
    pub exclude_tables: Vec<String>,
    pub exclude_columns: Vec<String>,
    pub gc: bool,
}

impl MirrorKnobs {
    pub fn everything() -> Self {
        Self {
            include_tables: vec!["*".to_string()],
            ..Default::default()
        }
    }
}

datalib_etl::raw_db! {
    /// Opened once by the download processor (`processor.rs`) at the
    /// start of a run and passed into `fetch`.
    pub RawDb: CasEntityStore, full_ddl(), LADDER
}

/// Standalone: open, fetch, commit, close. The DAG step goes through
/// [`fetch`] with a store its download processor opened.
pub async fn ingest(
    backup_dir: &Path,
    root_key: &[u8; 32],
    target_db_path: &Path,
    cache: &FingerprintCache,
) -> Result<IngestSummary> {
    let db = RawDb::open(target_db_path).await?;
    let out = fetch(
        backup_dir,
        root_key,
        &db,
        cache,
        &MirrorKnobs::everything(),
        &Progress::noop(),
        &IsoOffsetTimestamp::now_local(),
    )
    .await;
    if out.is_ok() {
        doltlite_raw::commit_run(db.pool(), "whatsapp ingest").await?;
    }
    db.close().await;
    out
}

pub async fn fetch(
    backup_dir: &Path,
    root_key: &[u8; 32],
    db: &RawDb,
    cache: &FingerprintCache,
    knobs: &MirrorKnobs,
    progress: &Progress,
    now: &IsoOffsetTimestamp,
) -> Result<IngestSummary> {
    // The mirror has no stop to honour, so it always reads the whole backup.
    let never_stops = StopFlag::new();
    run_problems::collecting(db.pool(), &never_stops, now, |found| {
        read_backup(backup_dir, root_key, db, cache, knobs, progress, found)
    })
    .await
}

async fn read_backup(
    backup_dir: &Path,
    root_key: &[u8; 32],
    db: &RawDb,
    cache: &FingerprintCache,
    knobs: &MirrorKnobs,
    progress: &Progress,
    found: RunProblems,
) -> Result<IngestSummary> {
    let crypt_path = backup_dir.join(MSGSTORE_BACKUP);
    tracing::info!(crypt_path = %crypt_path.display(), "whatsapp::ingest start");
    refuse_links_below(backup_dir, MSGSTORE_BACKUP)?;

    let plaintext = decrypt_file(&crypt_path, root_key)
        .with_context(|| format!("decrypt {}", crypt_path.display()))?;
    tracing::info!(
        decrypted_bytes = plaintext.len(),
        "whatsapp::ingest: msgstore decrypted"
    );
    let tmp = tempfile::Builder::new()
        .prefix("wa-msgstore-")
        .suffix(".db")
        .tempfile()
        .context("create tempfile for decrypted msgstore")?;
    std::fs::write(tmp.path(), &plaintext).context("write decrypted msgstore to tempfile")?;
    drop(plaintext);

    let options = MirrorOptions {
        snapshot: false,
        include_tables: knobs.include_tables.clone(),
        exclude_tables: knobs.exclude_tables.clone(),
        exclude_columns: knobs.exclude_columns.clone(),
        gc: knobs.gc,
        sidecar_tables: vec![WA_MEDIA_FILES.to_string(), WA_DB_CONTACTS.to_string()],
        indexes: MSGSTORE_INDEXES,
        ..MirrorOptions::new(tmp.path())
    };
    let mut summary = IngestSummary {
        mirror: mirror::run_or_report(db.pool(), &options, progress, &found)
            .await?
            .unwrap_or_default(),
        media_files: 0,
        contacts: None,
    };
    drop(tmp);

    mirror_beside_msgstore(
        backup_dir,
        root_key,
        db,
        cache,
        progress,
        &mut summary,
        &found,
    )
    .await?;
    tracing::info!(summary = %summary.summary(), "whatsapp::ingest done");
    Ok(summary)
}

/// What the backup holds beside msgstore: `wa.db`'s contacts and `Media/`.
/// One that will not read is a `problems` row, and what an earlier run
/// stored of it stays; msgstore itself is mirrored by then.
async fn mirror_beside_msgstore(
    backup_dir: &Path,
    root_key: &[u8; 32],
    db: &RawDb,
    cache: &FingerprintCache,
    progress: &Progress,
    summary: &mut IngestSummary,
    found: &RunProblems,
) -> Result<()> {
    let wa_db = backup_dir.join(WA_DB_BACKUP);
    if let Err(e) = refuse_links_below(backup_dir, WA_DB_BACKUP) {
        found.phase("wa.db contacts", format!("{e:#}"));
    } else if wa_db.is_file() {
        match read_wa_db_contacts(&wa_db, root_key).await {
            Ok(rows) => summary.contacts = Some(store_contacts(db.pool(), &rows).await?),
            Err(e) => found.phase("wa.db contacts", format!("{e:#}")),
        }
    } else {
        // Like a missing `Media/`: a copy of the backup made without
        // `Backups/` says nothing about the contacts, so the ones stored
        // stay.
        tracing::info!(
            wa_db = %wa_db.display(),
            "whatsapp::ingest: no wa.db backup; keeping the stored contacts"
        );
    }

    let media_root = backup_dir.join(MEDIA_DIR);
    if let Err(e) = refuse_links_below(backup_dir, MEDIA_DIR) {
        found.listing("media", format!("{e:#}"));
    } else if media_root.is_dir() {
        mirror_media_files(
            db.pool(),
            db.cas(),
            &media_root,
            cache,
            progress,
            summary,
            found,
        )
        .await?;
    } else {
        tracing::info!(
            media_root = %media_root.display(),
            "whatsapp::ingest: no Media/ dir; skipping media-file registry"
        );
    }
    Ok(())
}

/// Decrypt `wa.db` to a tempfile and read its `wa_contacts`, every column
/// as JSON (see [`crate::schema_raw::WA_DB_CONTACTS_DDL`]), through one
/// plain connection closed before returning.
async fn read_wa_db_contacts(
    crypt_path: &Path,
    root_key: &[u8; 32],
) -> Result<Vec<(String, String)>> {
    let plaintext = decrypt_file(crypt_path, root_key)
        .with_context(|| format!("decrypt {}", crypt_path.display()))?;
    let tmp = tempfile::Builder::new()
        .prefix("wa-db-")
        .suffix(".db")
        .tempfile()
        .context("create tempfile for decrypted wa.db")?;
    std::fs::write(tmp.path(), &plaintext).context("write decrypted wa.db to tempfile")?;
    drop(plaintext);

    let opts = datalib_sqlite_open::file(tmp.path())
        .read_only(true)
        .create_if_missing(false);
    let mut src = SqliteConnection::connect_with(&opts)
        .await
        .context("open decrypted wa.db")?;
    let rows = read_contacts(&mut src).await;
    let _ = src.close().await;
    rows
}

/// Drop-and-refill `wa_db_contacts`. Returns the rows copied.
async fn store_contacts(dst: &SqlitePool, rows: &[(String, String)]) -> Result<u64> {
    let mut tx = dst.begin().await.context("begin wa_db_contacts tx")?;
    sql!("whatsapp.clear_contacts", "DELETE FROM wa_db_contacts")
        .query()
        .execute(&mut *tx)
        .await
        .context("clear wa_db_contacts")?;
    for (jid, contact_rows) in rows {
        sql!(
            "whatsapp.insert_contact_rows",
            "INSERT INTO wa_db_contacts (jid, rows) VALUES (?, ?)"
        )
        .query()
        .bind(jid)
        .bind(contact_rows)
        .execute(&mut *tx)
        .await
        .context("insert wa_db_contacts")?;
    }
    tx.commit().await.context("commit wa_db_contacts tx")?;
    Ok(rows.len() as u64)
}

/// `(jid, [every column of each of its rows as a JSON object])`, one per
/// jid. A BLOB column goes in as hex: JSON cannot hold one.
async fn read_contacts(src: &mut SqliteConnection) -> Result<Vec<(String, String)>> {
    let columns: Vec<String> = sql!(
        "whatsapp.list_wa_contacts_columns",
        "SELECT name FROM pragma_table_info('wa_contacts')"
    )
    .query_scalar()
    .fetch_all(&mut *src)
    .await
    .context("wa_contacts columns")?;
    if columns.is_empty() {
        anyhow::bail!("wa.db has no wa_contacts table");
    }
    let pairs: Vec<String> = columns
        .iter()
        .map(|c| {
            let lit = c.replace('\'', "''");
            let ident = c.replace('"', "\"\"");
            format!(
                "'{lit}', CASE WHEN typeof(\"{ident}\") = 'blob' THEN hex(\"{ident}\") ELSE \"{ident}\" END"
            )
        })
        .collect();
    let sql = Sql::dynamic(
        sql_id!("whatsapp.read_contacts_grouped_by_jid"),
        format!(
            "SELECT jid, json_group_array(json(obj)) FROM \
           (SELECT jid, json_object({}) AS obj FROM wa_contacts \
             WHERE jid IS NOT NULL ORDER BY _id) \
         GROUP BY jid ORDER BY jid",
            pairs.join(", ")
        ),
    );
    // Audited: the column names come from the file's own
    // `pragma_table_info`, quoted as identifiers and as string literals.
    let rows = sql
        .query_as::<(String, String)>()
        .fetch_all(&mut *src)
        .await
        .context("read wa_contacts")?;
    Ok(rows)
}

/// Register every media file in `wa_media_files`, one row per path, and make
/// sure its bytes are in the sibling blob CAS. Render joins
/// `message_media.file_path` → `wa_media_files.relative_path`, and a page
/// links the file by that path's key.
///
/// **`relative_path` is relative to the backup root, not to `Media/`.** That is
/// what makes the join above match: msgstore spells a message's attachment
/// `Media/WhatsApp Images/IMG-….jpg`, so a registry keyed on the path below
/// `Media/` matches nothing and every attachment renders as "not yet fetched"
/// while its bytes sit in the CAS unreferenced.
///
/// One scan of `Media/` produces path, size and hash without opening a file,
/// because the host fingerprint cache vouches for anything whose stat has not
/// moved; bytes are read only for hashes the CAS lacks, in bounded batches.
/// A real `Media/` folder is gigabytes. The scan's hash only decides what to
/// skip: a file it misjudged, rewritten with its mtime put back or changed
/// after the scan read it, is registered under the key the CAS gave the
/// bytes actually read.
///
/// Dot-prefixed entries (`.Thumbs`, `.Shared`, `.trash`, `.wamocache`) are
/// WhatsApp's own scratch state, not message media.
async fn mirror_media_files(
    dst: &SqlitePool,
    cas: &BlobCas,
    media_root: &Path,
    cache: &FingerprintCache,
    progress: &Progress,
    summary: &mut IngestSummary,
    found: &RunProblems,
) -> Result<()> {
    let scan = file_changes_scan::list(
        cache,
        media_root,
        &file_changes_scan::ScanOptions {
            ignore: vec![".*".to_string()],
            links: Links::Refused,
            progress: progress.clone(),
            ..Default::default()
        },
        |_| true,
    )
    .await?;
    scan.report_problems(found, "media");

    // Bytes first, only for hashes the CAS does not already hold, so the
    // registry below can name each file by the key its bytes went in
    // under. Through the caller's handle: opening one here would be a
    // second opener for a store the handle already owns.
    let known: HashSet<String> = sql!(
        "whatsapp.list_cas_blake3s",
        "SELECT blake3 FROM cas_objects"
    )
    .query_scalar()
    .fetch_all(cas.pool())
    .await
    .context("read cas_objects blake3s")?
    .into_iter()
    .collect();

    // `rel → hash` of every file this run knows the bytes of. A file not here
    // would not open, and keeps the row it had.
    let mut hashes: HashMap<&str, String> = HashMap::new();
    // With the hash the cache knows it by: a copy of the same bytes elsewhere
    // may still read.
    let mut unreadable: Vec<(Option<String>, RecordProblem)> = Vec::new();
    // Hash → the file read for it, whose key its copies take.
    let mut staged: HashMap<String, String> = HashMap::new();
    // `rel → key` for every file this run read.
    let mut stored: HashMap<String, String> = HashMap::new();
    let mut pending: Vec<(String, Vec<u8>, Option<String>)> = Vec::new();
    let mut pending_bytes: u64 = 0;
    for f in &scan.files {
        let cached = f.known.map(|hash| file_changes_scan::hex(&hash));
        if let Some(hex) = &cached {
            if known.contains(hex) || staged.contains_key(hex) {
                hashes.insert(&f.rel, hex.clone());
                continue;
            }
        }
        let file = match scan.read(f).await {
            Ok(file) => file,
            Err(e) => {
                let why = e.root_cause().to_string();
                let problem = match &cached {
                    Some(hex) => {
                        hashes.insert(&f.rel, hex.clone());
                        RecordProblem::new(WA_MEDIA_FILES, &format!("{MEDIA_DIR}/{}", f.rel), why)
                    }
                    None => RecordProblem::new("media", &f.rel, format!("could not open: {why}")),
                };
                unreadable.push((cached, problem));
                continue;
            }
        };
        let hex = file_changes_scan::hex(&file.file.blake3);
        hashes.insert(&f.rel, hex.clone());
        if known.contains(&hex) || staged.contains_key(&hex) {
            continue;
        }
        staged.insert(hex, f.rel.clone());
        pending_bytes += file.bytes.len() as u64;
        pending.push((f.rel.clone(), file.bytes, mime_from_ext(&f.path)));
        if pending_bytes >= PUT_BATCH_BYTES {
            stored.extend(put_media_batch(cas, &pending).await?);
            pending.clear();
            pending_bytes = 0;
        }
    }
    stored.extend(put_media_batch(cas, &pending).await?);
    scan.finish().await?;

    // Drop-and-refill, like the mirrored tables: a byte-identical refill
    // is not a change to doltlite, and a file gone from `Media/` goes
    // from the registry. Not after a walk that could not read part of the
    // tree: the files under it are not gone. A file there and unread
    // keeps the row it had.
    let mut tx = dst.begin().await.context("begin wa_media_files tx")?;
    let mut kept: Vec<(String, String)> = Vec::new();
    let unopened = scan
        .files
        .iter()
        .map(|f| &f.rel)
        .filter(|rel| !hashes.contains_key(rel.as_str()));
    for rel in scan.present_unread.iter().chain(unopened) {
        kept.extend(
            sql!(
                "whatsapp.find_media_file_by_path",
                "SELECT relative_path, blake3 FROM wa_media_files \
                  WHERE relative_path = ? AND blake3 IS NOT NULL"
            )
            .query_as()
            .bind(format!("{MEDIA_DIR}/{rel}"))
            .fetch_optional(&mut *tx)
            .await
            .context("read the row of an unread media file")?,
        );
    }
    if scan.errors.is_empty() {
        sql!("whatsapp.clear_media_files", "DELETE FROM wa_media_files")
            .query()
            .execute(&mut *tx)
            .await
            .context("clear wa_media_files")?;
    }
    for (relative_path, blake3) in &kept {
        insert_media_file(&mut tx, &WaMediaFileRow::new(relative_path, blake3))
            .await
            .context("keep the row of an unread media file")?;
    }
    for f in &scan.files {
        let Some(hex) = hashes.get(f.rel.as_str()) else {
            continue;
        };
        let read_as = staged.get(hex).unwrap_or(&f.rel);
        let blake3 = stored.get(read_as).unwrap_or(hex);
        let row = WaMediaFileRow::new(&format!("{MEDIA_DIR}/{}", f.rel), blake3);
        insert_media_file(&mut tx, &row)
            .await
            .context("insert wa_media_files")?;
    }
    tx.commit().await.context("commit wa_media_files tx")?;
    summary.media_files = scan.files.len() as u64;

    found.records_failed(
        unreadable
            .into_iter()
            .filter(|(hex, _)| hex.as_ref().is_none_or(|hex| !staged.contains_key(hex)))
            .map(|(_, problem)| problem),
    );
    // Every run reads again whatever the CAS still lacks, so a row stands
    // only on a file under a folder this walk could not list.
    let unseen = scan.unseen();
    found.records_tried_all_but(WA_MEDIA_FILES, move |id| {
        id.strip_prefix(MEDIA_DIR)
            .and_then(|rel| rel.strip_prefix('/'))
            .is_some_and(&unseen)
    });
    Ok(())
}

async fn insert_media_file(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    row: &WaMediaFileRow,
) -> Result<()> {
    sql!(
        "whatsapp.insert_media_file",
        "INSERT OR IGNORE INTO wa_media_files (id, folder, relative_path, blake3) \
         VALUES (?, ?, ?, ?)"
    )
    .query()
    .bind(&row.id)
    .bind(&row.folder)
    .bind(&row.relative_path)
    .bind(&row.blake3)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `rel → key` for each `(rel, bytes, content type)` stored.
async fn put_media_batch(
    cas: &BlobCas,
    items: &[(String, Vec<u8>, Option<String>)],
) -> Result<HashMap<String, String>> {
    let inserts: Vec<CasInsert<'_, &str>> = items
        .iter()
        .map(|(rel, b, ct)| CasInsert {
            id: rel.as_str(),
            bytes: b.as_slice(),
            content_type: ct.as_deref(),
        })
        .collect();
    let keys = cas
        .put_many(inserts)
        .await
        .context("blob_cas put_many wa_media_files")?;
    Ok(items
        .iter()
        .map(|(rel, _, _)| (rel.clone(), keys[rel.as_str()].clone()))
        .collect())
}

fn mime_from_ext(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg".to_string(),
        "png" => "image/png".to_string(),
        "gif" => "image/gif".to_string(),
        "webp" => "image/webp".to_string(),
        "mp4" => "video/mp4".to_string(),
        "mov" => "video/quicktime".to_string(),
        "webm" => "video/webm".to_string(),
        "mp3" => "audio/mpeg".to_string(),
        "ogg" | "opus" => "audio/ogg".to_string(),
        "m4a" => "audio/mp4".to_string(),
        "amr" => "audio/amr".to_string(),
        "pdf" => "application/pdf".to_string(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_sql::{test_sql, test_sql_id};

    /// The media registry and msgstore have to spell an attachment's path
    /// the same way, because render's only link between a message and its
    /// bytes is `message_media.file_path = wa_media_files.relative_path`.
    /// Registering the path below `Media/` made that join match nothing, so
    /// every WhatsApp attachment rendered as "(not yet fetched)" while its
    /// bytes sat in the CAS.
    #[tokio::test]
    async fn media_registry_paths_are_anchored_where_msgstore_anchors_them() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        let media_root = backup_dir.join(MEDIA_DIR);
        std::fs::create_dir_all(media_root.join("WhatsApp Images")).expect("mkdir");
        std::fs::write(
            media_root.join("WhatsApp Images").join("IMG-0001.jpg"),
            b"jpeg-ish bytes",
        )
        .expect("write media file");

        let db = RawDb::open(&tmp.path().join("wa_raw.doltlite_db"))
            .await
            .expect("open raw store");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        let mut summary = IngestSummary::default();
        let found = RunProblems::unwritten(&IsoOffsetTimestamp::now_local());
        mirror_media_files(
            db.pool(),
            db.cas(),
            &media_root,
            &cache,
            &Progress::noop(),
            &mut summary,
            &found,
        )
        .await
        .expect("mirror media");

        let paths: Vec<String> =
            test_sql!("SELECT relative_path FROM wa_media_files ORDER BY relative_path")
                .query_scalar()
                .fetch_all(db.pool())
                .await
                .expect("read wa_media_files");
        db.close().await;

        // Exactly the string msgstore stores in `message_media.file_path`.
        assert_eq!(paths, vec!["Media/WhatsApp Images/IMG-0001.jpg"]);
        assert_eq!(summary.media_files, 1);
    }

    /// Two files with the same bytes were one registry row, under the hash,
    /// so a message naming the second path found no file. Each path is a
    /// row now, over the one blob.
    #[tokio::test]
    async fn two_files_with_the_same_bytes_are_two_rows() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        write_media(&backup_dir, "WhatsApp Images/IMG-0001.jpg", b"tribble");
        write_media(&backup_dir, "WhatsApp Images/IMG-0002.jpg", b"tribble");
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        let rows: Vec<(String, String)> =
            test_sql!("SELECT relative_path, blake3 FROM wa_media_files ORDER BY relative_path")
                .query_as()
                .fetch_all(db.pool())
                .await
                .expect("read wa_media_files");
        assert_eq!(cas_count(&db).await, 1, "one blob");
        db.close().await;
        let tribble = datalib_etl::blob_cas::blake3_hex(b"tribble");
        assert_eq!(
            rows,
            [
                (
                    "Media/WhatsApp Images/IMG-0001.jpg".to_string(),
                    tribble.clone()
                ),
                ("Media/WhatsApp Images/IMG-0002.jpg".to_string(), tribble),
            ]
        );
    }

    /// A store from before rung 1 keeps every file it registered, keyed by
    /// its path on the edge table with its folder as the owner, as a file
    /// registered now is.
    #[tokio::test]
    async fn the_first_rung_keys_each_media_file_by_its_path() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let path = tmp.path().join("wa.doltlite_db");
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        {
            let pool = doltlite_raw::open(
                &path,
                &["CREATE TABLE IF NOT EXISTS wa_media_files (
                    blake3 TEXT PRIMARY KEY,
                    relative_path TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL,
                    mime_type TEXT,
                    CHECK (length(blake3) = 64)
                )"],
            )
            .await
            .expect("open the old shape");
            test_sql!(
                "INSERT INTO wa_media_files (blake3, relative_path, size_bytes, mime_type)
                 VALUES (?1, 'Media/WhatsApp Images/IMG-1701.jpg', 3, 'image/jpeg'),
                        (?2, 'Media/WhatsApp Video/VID-1701.mp4', 5, NULL)"
            )
            .query()
            .bind(&a)
            .bind(&b)
            .execute(&pool)
            .await
            .expect("seed");
            doltlite_raw::commit_run(&pool, "rung 0's rows")
                .await
                .expect("commit");
            pool.close().await;
        }

        let db = RawDb::open(&path).await.expect("the first rung carries it");
        let rows: Vec<(String, String, String, Option<String>)> = test_sql!(
            "SELECT id, folder, relative_path, blake3 FROM wa_media_files ORDER BY relative_path"
        )
        .query_as()
        .fetch_all(db.pool())
        .await
        .expect("read wa_media_files");
        db.close().await;
        let as_registered = |rel: &str, hash: &str| {
            let r = WaMediaFileRow::new(rel, hash);
            (r.id, r.folder, r.relative_path, r.blake3)
        };
        assert_eq!(
            rows,
            [
                as_registered("Media/WhatsApp Images/IMG-1701.jpg", &a),
                as_registered("Media/WhatsApp Video/VID-1701.mp4", &b),
            ]
        );
        assert_eq!(
            rows[0].0,
            "Media/WhatsApp Images#Media/WhatsApp Images/IMG-1701.jpg"
        );
    }

    /// A store a build before rung 3 mirrored msgstore into holds no index
    /// on `message.chat_row_id`, and the render reads a chat's messages by
    /// it; the rung makes it, and the store's shape records the rung.
    #[tokio::test]
    async fn the_third_rung_makes_the_renders_indexes() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let path = tmp.path().join("wa.doltlite_db");
        {
            let ddl = full_ddl();
            let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
            let pool = doltlite_raw::open_migrating(&path, &ddl, &LADDER[..2])
                .await
                .expect("open at rung 2");
            for statement in [
                "CREATE TABLE message (_id INTEGER PRIMARY KEY, chat_row_id INTEGER)",
                "CREATE TABLE message_add_on (_id INTEGER PRIMARY KEY,
                                              parent_message_row_id INTEGER)",
                "INSERT INTO message (_id, chat_row_id) VALUES (1, 7)",
            ] {
                Sql::dynamic(test_sql_id!(), statement)
                    .query()
                    .execute(&pool)
                    .await
                    .expect(statement);
            }
            doltlite_raw::commit_run(&pool, "msgstore at rung 2")
                .await
                .expect("commit");
            pool.close().await;
        }

        let db = RawDb::open(&path).await.expect("rung 3 carries it");
        let held: Vec<String> = test_sql!(
            "SELECT name FROM sqlite_master WHERE type = 'index'
               AND tbl_name IN ('message', 'message_add_on') ORDER BY name"
        )
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .expect("read the indexes");
        db.close().await;
        assert_eq!(held, ["message_add_on_by_parent", "message_by_chat_row_id"]);
    }

    /// The half of a fetch after msgstore, its problems written as a
    /// fetch writes them.
    async fn mirror_beside_msgstore(
        backup_dir: &Path,
        root_key: &[u8; 32],
        db: &RawDb,
        cache: &FingerprintCache,
        summary: &mut IngestSummary,
    ) -> Result<()> {
        run_problems::collecting(
            db.pool(),
            &StopFlag::new(),
            &IsoOffsetTimestamp::now_local(),
            |found| async move {
                super::mirror_beside_msgstore(
                    backup_dir,
                    root_key,
                    db,
                    cache,
                    &Progress::noop(),
                    summary,
                    &found,
                )
                .await
            },
        )
        .await
    }

    async fn problems(db: &RawDb) -> Vec<(String, String)> {
        test_sql!("SELECT scope_key, severity FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(db.pool())
            .await
            .expect("read problems")
    }

    async fn registry(db: &RawDb) -> Vec<String> {
        test_sql!("SELECT relative_path FROM wa_media_files ORDER BY relative_path")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .expect("read wa_media_files")
    }

    /// `path` set to `mode`; `false` when that left it readable.
    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        std::fs::read_dir(path).is_err() && std::fs::read(path).is_err()
    }

    fn write_media(backup_dir: &Path, rel: &str, bytes: &[u8]) {
        let path = backup_dir.join(MEDIA_DIR).join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, bytes).expect("write media file");
    }

    /// A walk that could not list part of `Media/` still dropped the whole
    /// registry and refilled it from what it saw, so every file under the
    /// unreadable folder left the registry, and only a log line said why.
    #[cfg(unix)]
    #[tokio::test]
    #[cfg_attr(
        target_os = "linux",
        ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
    )]
    async fn a_media_folder_that_will_not_list_deletes_nothing() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        write_media(&backup_dir, "WhatsApp Images/IMG-1701.jpg", b"enterprise");
        write_media(
            &backup_dir,
            "WhatsApp Video/VID-1701.mp4",
            b"saucer separation",
        );
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        let run = || async {
            mirror_beside_msgstore(
                &backup_dir,
                &[0u8; 32],
                &db,
                &cache,
                &mut Default::default(),
            )
            .await
            .expect("ingest beside msgstore");
        };
        run().await;
        let both = registry(&db).await;
        assert_eq!(both.len(), 2);

        let video = backup_dir.join(MEDIA_DIR).join("WhatsApp Video");
        assert!(set_mode(&video, 0o000), "this user lists a mode-000 folder");
        run().await;
        assert_eq!(
            registry(&db).await,
            both,
            "a file it could not see is not gone"
        );
        assert_eq!(
            problems(&db).await,
            vec![("listing:media".into(), "error".into())]
        );
        set_mode(&video, 0o755);
        run().await;
        assert!(problems(&db).await.is_empty());
        db.close().await;
    }

    /// A media file that will not open keeps its registry row while one
    /// deleted beside it loses its own. It was a walk error, which kept
    /// every row; then, once it was not, the refill dropped its row too.
    #[cfg(unix)]
    #[tokio::test]
    #[cfg_attr(
        target_os = "linux",
        ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
    )]
    async fn a_media_file_that_will_not_open_keeps_its_registry_row() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        write_media(&backup_dir, "WhatsApp Images/IMG-0010.jpg", b"phaser");
        write_media(&backup_dir, "WhatsApp Images/IMG-0011.jpg", b"tricorder");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");

        let images = backup_dir.join(MEDIA_DIR).join("WhatsApp Images");
        std::fs::remove_file(images.join("IMG-0011.jpg")).expect("rm");
        let locked = images.join("IMG-0010.jpg");
        assert!(set_mode(&locked, 0o000), "this user reads a mode-000 file");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        let paths: Vec<String> =
            test_sql!("SELECT relative_path FROM wa_media_files ORDER BY relative_path")
                .query_scalar()
                .fetch_all(db.pool())
                .await
                .expect("read registry");
        assert_eq!(paths, ["Media/WhatsApp Images/IMG-0010.jpg"]);
        assert_eq!(
            problems(&db).await,
            vec![(
                "record:media:WhatsApp Images/IMG-0010.jpg".into(),
                "error".into()
            )]
        );
        set_mode(&locked, 0o644);
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        assert!(problems(&db).await.is_empty());
        db.close().await;
    }

    /// A media file whose bytes would not read was a log line, and the
    /// message that names it rendered as "not yet fetched" with nothing
    /// to say why.
    #[cfg(unix)]
    #[tokio::test]
    #[cfg_attr(
        target_os = "linux",
        ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
    )]
    async fn a_media_file_that_will_not_read_is_a_problem_until_it_does() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        write_media(&backup_dir, "WhatsApp Images/IMG-1701.jpg", b"enterprise");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        // A first store, so the host cache vouches for the file's hash and
        // the next walk does not open it.
        // Its own folder: a store's blob CAS is the folder's.
        let first = RawDb::open(&tmp.path().join("first").join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &first,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        first.close().await;

        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let file = backup_dir
            .join(MEDIA_DIR)
            .join("WhatsApp Images/IMG-1701.jpg");
        assert!(set_mode(&file, 0o000), "this user reads a mode-000 file");
        cache.restamp_for_test(&file).await.expect("restamp");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        assert_eq!(
            problems(&db).await,
            vec![(
                "record:wa_media_files:Media/WhatsApp Images/IMG-1701.jpg".into(),
                "error".into()
            )]
        );
        set_mode(&file, 0o644);
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        assert!(problems(&db).await.is_empty());
        db.close().await;
    }

    /// A media file rewritten under a hash the host cache still vouched for
    /// went into the CAS under the old bytes' hash: a key naming other
    /// bytes, kept for good by `INSERT OR IGNORE`. It goes in, and into the
    /// registry, under the hash of what was read.
    #[tokio::test]
    async fn bytes_the_scan_misjudged_are_stored_under_their_own_hash() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        write_media(&backup_dir, "WhatsApp Images/IMG-0047.jpg", b"AAAA");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        let first = RawDb::open(&tmp.path().join("first").join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &first,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        first.close().await;

        let file = backup_dir
            .join(MEDIA_DIR)
            .join("WhatsApp Images/IMG-0047.jpg");
        std::fs::write(&file, b"BBBB").expect("rewrite");
        cache.restamp_for_test(&file).await.expect("restamp");

        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        let stored: Vec<(String, Vec<u8>)> = test_sql!("SELECT blake3, bytes FROM cas_objects")
            .query_as()
            .fetch_all(db.cas().pool())
            .await
            .expect("read cas");
        let bbbb = datalib_etl::blob_cas::blake3_hex(b"BBBB");
        assert_eq!(stored, [(bbbb.clone(), b"BBBB".to_vec())]);
        let registered: String = test_sql!("SELECT blake3 FROM wa_media_files")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .expect("read registry");
        assert_eq!(registered, bbbb);
        db.close().await;
    }

    /// One unreadable copy of a file kept a readable copy of the same bytes
    /// from being read, so the bytes never reached the CAS.
    #[cfg(unix)]
    #[tokio::test]
    #[cfg_attr(
        target_os = "linux",
        ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
    )]
    async fn an_unreadable_copy_does_not_block_a_readable_one() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        write_media(&backup_dir, "WhatsApp Images/IMG-0001.jpg", b"tribble");
        write_media(&backup_dir, "WhatsApp Images/IMG-0002.jpg", b"tribble");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        // A first store, so the host cache vouches for both hashes.
        let first = RawDb::open(&tmp.path().join("first").join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &first,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        first.close().await;

        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let file = backup_dir
            .join(MEDIA_DIR)
            .join("WhatsApp Images/IMG-0001.jpg");
        assert!(set_mode(&file, 0o000), "this user reads a mode-000 file");
        cache.restamp_for_test(&file).await.expect("restamp");
        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        assert!(problems(&db).await.is_empty());
        let stored: i64 = test_sql!("SELECT count(*) FROM cas_objects")
            .query_scalar()
            .fetch_one(db.cas().pool())
            .await
            .expect("count cas");
        assert_eq!(stored, 1);
        set_mode(&file, 0o644);
        db.close().await;
    }

    /// A `wa.db` that would not decrypt failed the step after msgstore
    /// had been mirrored. It is a row now, and the stored names stay.
    #[tokio::test]
    async fn a_wa_db_that_will_not_read_keeps_the_stored_contacts() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        let crypt = backup_dir.join(WA_DB_BACKUP);
        std::fs::create_dir_all(crypt.parent().expect("parent")).expect("mkdir");
        std::fs::write(&crypt, b"not a crypt15 file, Captain").expect("write wa.db");
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        store_contacts(
            db.pool(),
            &[(
                "1701@s.whatsapp.net".into(),
                "[{\"display_name\":\"Data\"}]".into(),
            )],
        )
        .await
        .expect("store a contact");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");

        let mut summary = IngestSummary::default();
        mirror_beside_msgstore(&backup_dir, &[0u8; 32], &db, &cache, &mut summary)
            .await
            .expect("a wa.db that will not read does not fail the run");
        assert_eq!(summary.contacts, None);
        let kept: Vec<String> = test_sql!("SELECT jid FROM wa_db_contacts")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .expect("read contacts");
        assert_eq!(kept, vec!["1701@s.whatsapp.net".to_string()]);
        assert_eq!(
            problems(&db).await,
            vec![("phase:wa.db contacts".into(), "error".into())]
        );
        db.close().await;
    }

    async fn problem_samples(db: &RawDb) -> Vec<(String, String)> {
        test_sql!("SELECT scope_key, sample FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(db.pool())
            .await
            .expect("read problems")
    }

    async fn cas_count(db: &RawDb) -> i64 {
        test_sql!("SELECT count(*) FROM cas_objects")
            .query_scalar()
            .fetch_one(db.cas().pool())
            .await
            .expect("count cas_objects")
    }

    /// A backup folder can be made by anyone. A link in `Media/` put the
    /// file it pointed at, anywhere on the machine, in the blob store.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_in_media_puts_nothing_from_outside_in_the_store() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("mkdir");
        std::fs::write(outside.join("secret"), b"not from the backup").expect("write");
        write_media(&backup_dir, "WhatsApp Images/IMG-0001.jpg", b"holodeck");
        let images = backup_dir.join(MEDIA_DIR).join("WhatsApp Images");
        std::os::unix::fs::symlink(outside.join("secret"), images.join("IMG-0002.jpg"))
            .expect("link a file");
        std::os::unix::fs::symlink(&outside, backup_dir.join(MEDIA_DIR).join("WhatsApp Video"))
            .expect("link a folder");
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");

        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");

        assert_eq!(registry(&db).await, ["Media/WhatsApp Images/IMG-0001.jpg"]);
        assert_eq!(cas_count(&db).await, 1, "only the backup's own file");
        let problems = problem_samples(&db).await;
        assert!(
            problems
                .iter()
                .any(|(key, sample)| key == "listing:media" && sample.contains("symbolic link")),
            "{problems:?}"
        );
        db.close().await;
    }

    /// `Media` itself a link had the walk read the folder it pointed at.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_media_folder_that_is_a_link_is_not_walked() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        std::fs::create_dir_all(&backup_dir).expect("mkdir");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("mkdir");
        std::fs::write(outside.join("secret"), b"not from the backup").expect("write");
        std::os::unix::fs::symlink(&outside, backup_dir.join(MEDIA_DIR)).expect("link Media");
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");

        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");

        assert!(registry(&db).await.is_empty());
        assert_eq!(cas_count(&db).await, 0);
        let problems = problem_samples(&db).await;
        assert!(
            problems.iter().any(|(key, sample)| key == "listing:media"
                && sample.starts_with("Media: a symbolic link")),
            "{problems:?}"
        );
        db.close().await;
    }

    /// The backup's databases are at fixed names, and a link at one is
    /// refused before anything is decrypted: `wa.db` is a row, msgstore
    /// fails the run.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_link_at_a_database_is_refused() {
        let tmp = tempfile::tempdir().expect("tmpdir");
        let backup_dir = tmp.path().join("WhatsApp");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&outside).expect("mkdir");
        std::fs::write(outside.join("secret"), b"not from the backup").expect("write");
        std::fs::create_dir_all(backup_dir.join("Backups")).expect("mkdir");
        std::os::unix::fs::symlink(outside.join("secret"), backup_dir.join(WA_DB_BACKUP))
            .expect("link wa.db");
        std::os::unix::fs::symlink(&outside, backup_dir.join("Databases")).expect("link Databases");
        let db = RawDb::open(&tmp.path().join("wa.doltlite_db"))
            .await
            .expect("open raw store");
        let cache = FingerprintCache::open(&tmp.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");

        mirror_beside_msgstore(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &mut Default::default(),
        )
        .await
        .expect("ingest beside msgstore");
        let problems = problem_samples(&db).await;
        assert!(
            problems
                .iter()
                .any(|(key, sample)| key == "phase:wa.db contacts"
                    && sample.starts_with("Backups/wa.db.crypt15: a symbolic link")),
            "{problems:?}"
        );

        let err = fetch(
            &backup_dir,
            &[0u8; 32],
            &db,
            &cache,
            &MirrorKnobs::everything(),
            &Progress::noop(),
            &IsoOffsetTimestamp::now_local(),
        )
        .await
        .expect_err("a link at msgstore fails the run");
        let err = format!("{err:#}");
        assert!(err.contains("Databases: a symbolic link"), "{err}");
        db.close().await;
    }

    /// End-to-end against the developer's real WhatsApp backup.
    /// `#[ignore]`d: needs the backup and WHATSAPP_BACKUP_DECRYPTION_KEY.
    #[tokio::test]
    #[ignore]
    async fn real_backup() {
        let key_hex = std::env::var("WHATSAPP_BACKUP_DECRYPTION_KEY")
            .expect("WHATSAPP_BACKUP_DECRYPTION_KEY env var must be set");
        let root = datalib_whatsapp_backup::decode_hex_key(&key_hex).expect("decode hex key");
        let backup_dir =
            std::path::PathBuf::from(std::env::var("WHATSAPP_BACKUP_DIR").unwrap_or_else(|_| {
                let h = std::env::var("HOME").expect("HOME set");
                format!("{h}/backups/WhatsApp")
            }));
        let tmpdir = tempfile::tempdir().expect("tmpdir");
        let target = tmpdir.path().join("wa_raw.doltlite_db");
        let cache = FingerprintCache::open(&tmpdir.path().join("fp.sqlite"))
            .await
            .expect("open fingerprint cache");
        let summary = ingest(&backup_dir, &root, &target, &cache)
            .await
            .expect("ingest ok");
        assert!(summary.mirror.tables > 0);
        assert!(summary.mirror.rows > 0);
        assert_eq!(
            summary.contacts.is_some(),
            backup_dir.join(WA_DB_BACKUP).is_file(),
            "a backup with a wa.db has its contacts copied: {}",
            summary.summary()
        );
    }
}
