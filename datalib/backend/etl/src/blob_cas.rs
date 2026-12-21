//! Content-addressable blob store + per-render-unit attachment bundle.
//!
//! Bytes live once in `cas_objects`, keyed by blake3; each provider declares
//! its own `(owner_id, name, blake3)` edge table. Download fills a bundle,
//! parse loads every document's bundle in one pass, and render consumes an
//! already-loaded bag of bytes. See the crate README.
//!
//! One payload can reach a bundle under two refs with different metadata, so
//! the name a page shows for it is chosen by the content hash rather than
//! by the derived name.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::Hash;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions, SqliteRow, SqliteSynchronous};
use sqlx::{Row, SqlitePool};

use crate::doltlite_raw::{quote_ident, NotFetched};
use datalib_sql::{sql, sql_id, Sql};

// Schema

/// The CAS read-only, as a bare pool.
pub use datalib_blob_store::open_reader as open_cas_reader;
/// The CAS's one table; its shape is the blob-store contract
/// `datalib-http` reads (`datalib/backend/blob_store/README.md`).
pub use datalib_blob_store::{CAS_OBJECTS_DDL, REFS_DDL};

// Path helpers

/// Given the entity db path (e.g. `/x/raw/slack/entities.doltlite_db`),
/// return the sibling CAS path `/x/raw/slack/blobs.sqlite`. Both files
/// live inside the per-source directory; the filename comes from
/// [`crate::raw_layout::BLOBS_DB`].
pub fn cas_path_for(entity_db_path: &Path) -> PathBuf {
    let parent = entity_db_path.parent().unwrap_or_else(|| Path::new("."));
    crate::raw_layout::blobs_db(parent)
}

// CAS

/// A row from `cas_objects` — bytes plus the declared content type and
/// length. Hash is implicit (you fetched it by hash).
#[derive(Debug, Clone)]
pub struct CasObject {
    pub blake3: String,
    pub byte_len: i64,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// One entry for [`BlobCas::put_many`]: bytes, and the caller's own name
/// for them (`id`), which `put_many` returns each key under. It carries no
/// hash: the CAS names bytes by hashing them itself, so a key can never
/// disagree with the bytes stored under it.
#[derive(Debug, Clone, Copy)]
pub struct CasInsert<'a, K> {
    pub id: K,
    pub bytes: &'a [u8],
    pub content_type: Option<&'a str>,
}

/// How long the writer waits out another connection's lock. A commit
/// writes bytes already in memory, so it lasts as long as the disk write.
const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The id of the step whose tree holds the CAS at `cas_path`. A page
/// names the CAS by it (`datalib_blob_store::address`).
fn step_of(cas_path: &Path) -> String {
    cas_path.parent().map(step_of_tree).unwrap_or_default()
}

/// The id of the step whose tree holds the raw store at
/// `entity_db_path`, and the blob store beside it.
pub fn step_of_store(entity_db_path: &Path) -> String {
    step_of(&cas_path_for(entity_db_path))
}

/// The id of the step whose tree is `tree`: a step writes
/// `<data root>/<group>/<function>/`, so its last two directories. A
/// render names the blob store beside the raw store it reads by it.
pub fn step_of_tree(tree: &Path) -> String {
    let dirs: Vec<String> = tree
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    dirs[dirs.len().saturating_sub(2)..].join("/")
}

/// The blob store beside the raw store at `entity_db_path`, read-only,
/// or `None` when the source has never had one. Every render opens its
/// CAS here, never by testing for the file itself. An older build's
/// doltlite CAS is refused: the download's `--prepare` converts it before
/// any render of the source runs, and its rows are in an older shape.
pub async fn open_cas_for_render(entity_db_path: &Path) -> Result<Option<BlobCas>> {
    let cas_path = cas_path_for(entity_db_path);
    let step = step_of(&cas_path);
    let old = cas_path.with_file_name(DOLTLITE_CAS);
    if old.is_file() {
        anyhow::bail!(
            "{} is a blob store in the doltlite format an older build wrote; \
             the source's download converts it when it runs with --prepare",
            old.display()
        );
    }
    if !cas_path.is_file() {
        return Ok(None);
    }
    let pool = datalib_blob_store::open_reader(&cas_path).await?;
    Ok(Some(BlobCas { pool, step }))
}

/// Whether the blob store at `cas_path` records this build's shape, so a
/// reader opens it. `true` when there is none: nothing reads a store that
/// is not there.
pub async fn in_this_shape(cas_path: &Path) -> Result<bool> {
    if !cas_path.is_file() {
        return Ok(true);
    }
    let meta = datalib_store_meta::guard::read_at(cas_path).await?;
    Ok(meta.map(|m| m.shape()) == Some(datalib_blob_store::shape()))
}

/// The CAS is plain SQLite rather than a doltlite store: it is its own
/// history, since a hash is present or not and a row never changes, so a
/// doltlite commit log would only keep every page it ever rewrote.
async fn connect(cas_path: &Path) -> Result<SqlitePool> {
    let opts = SqliteConnectOptions::new()
        .filename(datalib_runtime::plain_sqlite::uri(cas_path))
        .create_if_missing(true)
        // The blobs-before-edges order survives a power cut only if the
        // blob's commit reached the disk.
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(BUSY_TIMEOUT);
    SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(opts)
        .await
        .with_context(|| format!("open blob cas {}", cas_path.display()))
}

/// Where the CAS lived while it was a doltlite store. Kept, with
/// [`convert_a_doltlite_cas`] and the doltlite branch of
/// [`open_cas_for_render`], as the forward path for blobs an older build
/// left there (AGENTS.md § "Keep a forward path for existing data").
const DOLTLITE_CAS: &str = "blobs.doltlite_db";

/// How a blob projection reads the refs it is asked for, as one bound
/// JSON array: each time it appears, it is bound to the whole list.
pub const REF_IDS: &str = "SELECT value FROM json_each(?)";

/// Moves a CAS an older build left in doltlite's format into the plain
/// file at `cas_path`, then deletes the old one. Left alone, a new empty
/// CAS beside edge rows that name every hash would read as "all fetched"
/// to the download's skip check, and every attachment would render as
/// missing for good.
///
/// The copy goes to a temporary file and is renamed into place only once
/// its row count and byte total match, so a crash leaves the old store
/// whole and the next open starts over.
async fn convert_a_doltlite_cas(cas_path: &Path) -> Result<()> {
    let dir = cas_path.parent().unwrap_or_else(|| Path::new("."));
    let old = dir.join(DOLTLITE_CAS);
    if !old.exists() {
        return Ok(());
    }
    if !cas_path.exists() {
        copy_doltlite_cas(&old, cas_path).await?;
    }
    for leftover in [
        old.clone(),
        dir.join(format!("{DOLTLITE_CAS}.lock")),
        dir.join(format!(".{DOLTLITE_CAS}-lock")),
    ] {
        match std::fs::remove_file(&leftover) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("remove {}", leftover.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

async fn copy_doltlite_cas(old: &Path, cas_path: &Path) -> Result<()> {
    let tmp = cas_path.with_extension("sqlite.tmp");
    for stale in [tmp.clone(), tmp.with_extension("tmp-journal")] {
        if stale.exists() {
            std::fs::remove_file(&stale).with_context(|| format!("remove {}", stale.display()))?;
        }
    }
    // A connection of its own on the old file, not `doltlite_raw::open`:
    // this reads `main`, where every seal published its blobs, and writes
    // nothing to the file it reads.
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        // `ATTACH` opens with this connection's flags, and the copy it
        // attaches does not exist yet. `old` does, so nothing is created here.
        .connect_with(datalib_sqlite_open::file(old).create_if_missing(true))
        .await
        .with_context(|| format!("open {}", old.display()))?;
    let copied = async {
        Sql::dynamic(
            sql_id!("etl.blob_cas.copy_into_plain_sqlite"),
            conversion_sql(&tmp),
        )
        .raw()
        .execute(&pool)
        .await
        .context("copy the blobs")?;
        // Totals of `length(bytes)` on the new side, not the copied
        // `byte_len` of the doltlite store, so a truncated value cannot pass.
        let (rows_old, rows_new, bytes_old, bytes_new): (i64, i64, i64, i64) = sql!(
            "etl.blob_cas.compare_copy_totals",
            "SELECT (SELECT count(*) FROM main.cas_objects), \
                    (SELECT count(*) FROM out.cas_objects), \
                    (SELECT coalesce(sum(byte_len), 0) FROM main.cas_objects), \
                    (SELECT coalesce(sum(length(bytes)), 0) FROM out.cas_objects)"
        )
        .query_as()
        .fetch_one(&pool)
        .await
        .context("count the copy")?;
        if (rows_old, bytes_old) != (rows_new, bytes_new) {
            anyhow::bail!(
                "the copy holds {rows_new} blobs of {bytes_new} bytes, \
                 the old store {rows_old} of {bytes_old}"
            );
        }
        tracing::info!(
            blobs = rows_new,
            bytes = bytes_new,
            from = %old.display(),
            "converted a doltlite blob store to plain SQLite"
        );
        Ok(())
    }
    .await;
    pool.close().await;
    copied.with_context(|| format!("convert {} to plain SQLite", old.display()))?;
    std::fs::rename(&tmp, cas_path).with_context(|| format!("move {} into place", tmp.display()))
}

/// Copies every blob from the doltlite CAS the connection is on into a
/// new plain CAS at `target`, attached as `out`.
fn conversion_sql(target: &Path) -> String {
    let ddl = CAS_OBJECTS_DDL.replace("IF NOT EXISTS cas_objects", "out.cas_objects");
    format!(
        "ATTACH '{uri}' AS out; PRAGMA out.synchronous = FULL; {ddl}; \
         INSERT INTO out.cas_objects SELECT blake3, byte_len, content_type, bytes FROM main.cas_objects;",
        uri = datalib_runtime::plain_sqlite::uri(target).replace('\'', "''"),
    )
}

/// Per-source CAS handle. Single sqlx pool of size 1, same as every
/// other store in this codebase.
#[derive(Clone, Debug)]
pub struct BlobCas {
    pool: SqlitePool,
    /// The step whose tree holds this CAS, which a page's address names.
    step: String,
}

impl BlobCas {
    /// The download step's handle on its CAS.
    pub async fn open(cas_path: &Path) -> Result<Self> {
        convert_a_doltlite_cas(cas_path).await?;
        let pool = connect(cas_path).await?;
        if let Err(e) = keep_in_shape(&pool).await {
            pool.close().await;
            return Err(e);
        }
        Ok(Self {
            pool,
            step: step_of(cas_path),
        })
    }

    /// Open the CAS to *read* it, for a render pass.
    pub async fn open_reader(cas_path: &Path) -> Result<Self> {
        Ok(Self {
            pool: datalib_blob_store::open_reader(cas_path).await?,
            step: step_of(cas_path),
        })
    }

    /// [`open_cas_for_render`], as a handle.
    pub async fn open_for_render(entity_db_path: &Path) -> Result<Option<Self>> {
        open_cas_for_render(entity_db_path).await
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// The step whose tree holds this CAS: `<group>/<function>`.
    pub fn step(&self) -> &str {
        &self.step
    }

    /// Wait for the connection to actually go away. Dropping the handle
    /// only schedules that, and a store reopened in the meantime is a
    /// second connection — see the crate README.
    pub async fn close(self) {
        self.pool.close().await;
    }

    pub async fn put(&self, bytes: &[u8], content_type: Option<&str>) -> Result<String> {
        let mut keys = self
            .put_many(vec![CasInsert {
                id: (),
                bytes,
                content_type,
            }])
            .await?;
        Ok(keys.remove(&()).expect("put_many answers every id"))
    }

    /// Store each item under the hash of its bytes, in one transaction of
    /// chunked multi-row `INSERT OR IGNORE`, and return, for each item's
    /// `id`, the key its bytes are under. The transaction's `COMMIT` is the
    /// blobs' commit: a caller writing edge rows after this returns names
    /// only bytes already on disk.
    pub async fn put_many<K: Eq + Hash>(
        &self,
        items: Vec<CasInsert<'_, K>>,
    ) -> Result<HashMap<K, String>> {
        if items.is_empty() {
            return Ok(HashMap::new());
        }
        let keys: Vec<String> = items.iter().map(|it| blake3_hex(it.bytes)).collect();
        let types: Vec<Option<&str>> = items
            .iter()
            .zip(&keys)
            .map(|(it, key)| stored_type(key, it.content_type, it.bytes))
            .collect();
        let mut tx = self.pool.begin().await.context("begin cas put_many tx")?;
        for ((chunk, chunk_keys), chunk_types) in items
            .chunks(crate::bulk::SQL_CHUNK)
            .zip(keys.chunks(crate::bulk::SQL_CHUNK))
            .zip(types.chunks(crate::bulk::SQL_CHUNK))
        {
            let mut sql = String::from(
                "INSERT OR IGNORE INTO cas_objects (blake3, size_bytes, content_type, bytes) VALUES ",
            );
            crate::bulk::push_placeholders(&mut sql, chunk.len(), 4);
            // Audited for injection per sqlx 0.9's `SqlSafeStr` bound: `sql` is a
            // `&'static str` prefix plus a `(?,?,?),...` run that `push_placeholders`
            // builds from `chunk.len()`. Every value is bound.
            let mut q = Sql::dynamic(sql_id!("etl.blob_cas.insert_objects_batch"), sql).query();
            for ((it, key), content_type) in chunk.iter().zip(chunk_keys).zip(chunk_types) {
                q = q
                    .bind(key)
                    .bind(it.bytes.len() as i64)
                    .bind(*content_type)
                    .bind(it.bytes);
            }
            q.execute(&mut *tx)
                .await
                .context("bulk insert cas_objects")?;
        }
        tx.commit().await.context("commit cas put_many tx")?;
        // Tally CAS writes against the current source's download metrics
        // (no-op outside an download scope). Counts attempts; some are
        // INSERT-OR-IGNORE dupes, so rows_after - rows_before is the
        // real net-new figure.
        crate::download_metrics::record_upserts("cas_objects", items.len());
        Ok(items.into_iter().map(|it| it.id).zip(keys).collect())
    }

    /// Types every object `keys` names as `content_type`, in one
    /// transaction, and returns how many were typed otherwise. For a
    /// writer whose caller knows what the bytes are better than the type
    /// they were stored with.
    pub async fn retype(&self, keys: &[String], content_type: &str) -> Result<u64> {
        let mut tx = self.pool.begin().await.context("begin cas retype tx")?;
        let mut retyped = 0;
        for chunk in keys.chunks(RETYPE_CHUNK) {
            retyped += sql!(
                "etl.blob_cas.retype_objects",
                "UPDATE cas_objects SET content_type = ?
                  WHERE blake3 IN (SELECT value FROM json_each(?))
                    AND content_type IS NOT ?"
            )
            .query()
            .bind(content_type)
            .bind(serde_json::to_string(chunk)?)
            .bind(content_type)
            .execute(&mut *tx)
            .await
            .context("retype cas_objects")?
            .rows_affected();
        }
        tx.commit().await.context("commit cas retype tx")?;
        Ok(retyped)
    }

    pub async fn get(&self, blake3_hash: &str) -> Result<Option<CasObject>> {
        let row = sql!(
            "etl.blob_cas.read_object_by_hash",
            "SELECT blake3, size_bytes, content_type, bytes FROM cas_objects WHERE blake3 = ?"
        )
        .query()
        .bind(blake3_hash)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("cas get {blake3_hash}"))?;
        row.map(row_to_cas_object)
            .transpose()
            .with_context(|| format!("decode cas object {blake3_hash}"))
    }
}

/// Keys per statement of [`BlobCas::retype`]: one bound JSON array of
/// them is about 670 KB.
const RETYPE_CHUNK: usize = 10_000;

fn stored_type<'a>(key: &str, declared: Option<&'a str>, bytes: &[u8]) -> Option<&'a str> {
    let stored = crate::sniff::content_type_for(declared, bytes);
    if stored != declared {
        tracing::debug!(
            blake3 = key,
            declared = declared.unwrap_or("none"),
            stored = stored.unwrap_or("none"),
            "a blob's bytes name another type than the one declared"
        );
    }
    stored
}

/// Makes the tables, runs the one-time passes over the rows the store has
/// not had (`datalib_blob_store::SHAPE_VERSION` counts them), and records
/// the shape, in one write transaction: two downloads opening one CAS
/// cannot both run a pass, and no reader finds the tables without their
/// shape. Pass 1 re-derived every blob's type from its bytes, for the
/// blobs stored before `put_many` did that itself; pass 2 renamed
/// `byte_len` to `size_bytes`, in a store made before the declared shape
/// did.
async fn keep_in_shape(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .context("lock the blob cas to check its shape")?;
    datalib_blob_store::create_tables_in(&mut tx).await?;
    let passes = passes_run(&mut tx).await?;
    let retyped = if passes < 1 {
        retype_from_bytes(&mut tx).await?
    } else {
        0
    };
    if passes < 2 {
        rename_byte_len(&mut tx).await?;
    }
    datalib_blob_store::record_shape_in(&mut tx).await?;
    tx.commit().await.context("commit the blob cas's shape")?;
    if retyped > 0 {
        tracing::info!(
            retyped,
            "re-derived stored blob types from their bytes, once"
        );
    }
    Ok(())
}

/// How many passes the store has had: its recorded shape's place on the
/// ladder, or for a store an older build wrote before it recorded one, the
/// count it kept in the file's `user_version`.
async fn passes_run(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<u32> {
    if let Some(meta) = datalib_store_meta::read_in(&mut *tx).await? {
        return Ok(meta.schema_version);
    }
    let kept: i64 = sql!("etl.blob_cas.read_passes_version", "PRAGMA user_version")
        .query_scalar()
        .fetch_one(&mut **tx)
        .await
        .context("read the blob cas's user_version")?;
    u32::try_from(kept).with_context(|| format!("the blob cas's user_version is {kept}"))
}

async fn rename_byte_len(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    let has_old_name: bool = sql!(
        "etl.blob_cas.find_byte_len_column",
        "SELECT count(*) > 0 FROM pragma_table_info('cas_objects') WHERE name = 'byte_len'"
    )
    .query_scalar()
    .fetch_one(&mut **tx)
    .await
    .context("look for cas_objects.byte_len")?;
    if has_old_name {
        sql!(
            "etl.blob_cas.rename_byte_len",
            "ALTER TABLE cas_objects RENAME COLUMN byte_len TO size_bytes"
        )
        .query()
        .execute(&mut **tx)
        .await
        .context("rename cas_objects.byte_len to size_bytes")?;
    }
    Ok(())
}

async fn retype_from_bytes(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<usize> {
    let rows: Vec<(String, Option<String>, Vec<u8>)> = sql!(
        "etl.blob_cas.list_object_signatures",
        "SELECT blake3, content_type, substr(bytes, 1, ?) FROM cas_objects"
    )
    .query_as()
    .bind(crate::sniff::SIGNATURE_LEN as i64)
    .fetch_all(&mut **tx)
    .await
    .context("read the stored blob types")?;
    let fixes: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|(key, declared, head)| {
            let stored = stored_type(key, declared.as_deref(), head)?;
            (Some(stored) != declared.as_deref()).then_some((key.as_str(), stored))
        })
        .collect();
    for (key, content_type) in &fixes {
        sql!(
            "etl.blob_cas.update_object_content_type",
            "UPDATE cas_objects SET content_type = ? WHERE blake3 = ?"
        )
        .query()
        .bind(*content_type)
        .bind(*key)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("retype blob {key}"))?;
    }
    Ok(fixes.len())
}

fn row_to_cas_object(r: SqliteRow) -> Result<CasObject, sqlx::Error> {
    Ok(CasObject {
        blake3: r.try_get("blake3")?,
        byte_len: r.try_get("size_bytes")?,
        content_type: r.try_get("content_type")?,
        bytes: r.try_get("bytes")?,
    })
}

pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

// content-type → extension

/// Pick a file extension from a `content_type` like `image/png` or
/// `application/pdf`. Returns `None` for types we don't have a stable
/// extension for; the caller can fall back to the upstream filename's
/// extension or to no extension at all.
pub fn extension_for_content_type(ct: Option<&str>) -> Option<String> {
    let ct = ct?.split(';').next()?.trim().to_ascii_lowercase();
    let ext = match ct.as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "application/json" => "json",
        "application/octet-stream" => return None,
        "text/plain" => "txt",
        "text/markdown" => "md",
        "text/csv" => "csv",
        "text/html" => "html",
        // Calendar invites arrive both as an inline `text/calendar;
        // method=REQUEST` body part (no filename) and as an `invite.ics`
        // attachment part. Without this arm the inline copy derives no
        // extension at all and lands as a bare hex stem.
        "text/calendar" | "text/x-vcalendar" | "application/ics" => "ics",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "audio/wav" | "audio/x-wav" => "wav",
        _ => return None,
    };
    Some(ext.to_string())
}

/// For bytes whose type upstream left vague (ChatGPT labels a generated
/// image `image/*`): a file served with no extension is not shown as
/// an image everywhere.
fn extension_from_magic(bytes: &[u8]) -> Option<String> {
    extension_for_content_type(crate::sniff::content_type_from_bytes(bytes))
}

pub fn extension_from_upstream_name(name: Option<&str>) -> Option<String> {
    let name = name?;
    let (_, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// Total order over the candidate names refs sharing one content hash
/// derive, used by [`BlobBundle::filename_for`] to pick a winner.
/// Higher wins: a name carrying an extension beats a bare stem, and
/// among equals the lexicographically smallest name wins (`Reverse`).
/// Deliberately total — ties broken by `HashMap` order would make the
/// rendered tree differ run to run.
fn name_rank(name: &str) -> (bool, std::cmp::Reverse<&str>) {
    (name.contains('.'), std::cmp::Reverse(name))
}

// BlobBundle — per-doc unit of attachment data, read + write

/// Where a page finds a [`Blob`]'s bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    /// A row of the CAS of `step` (`<group>/<function>`).
    InStore { step: String },
    /// A MIME part of the message the CAS of `step` holds under the key
    /// `(edge, message)`; the blob's own hash is that of the part's decoded
    /// bytes.
    InMessage {
        step: String,
        edge: String,
        message: String,
    },
}

/// One attachment inside a [`BlobBundle`]: its hash, what is known about
/// it, and where a page finds it.
#[derive(Debug, Clone)]
pub struct Blob {
    pub blake3: String,
    pub byte_len: u64,
    pub content_type: Option<String>,
    pub upstream_name: Option<String>,
    pub held: Held,
    /// Present where a loader asked for them
    /// ([`BlobBundle::load_many_with_bytes`]).
    pub bytes: Option<Vec<u8>>,
}

impl Blob {
    pub fn rendered_filename(&self) -> String {
        let ext = extension_for_content_type(self.content_type.as_deref())
            .or_else(|| extension_from_upstream_name(self.upstream_name.as_deref()))
            .or_else(|| self.bytes.as_deref().and_then(extension_from_magic));
        let short = &self.blake3[..16.min(self.blake3.len())];
        match ext {
            Some(e) => format!("{short}.{e}"),
            None => short.to_string(),
        }
    }
}

/// Per-doc bundle of attachment data. Travels through the whole
/// pipeline:
#[derive(Debug, Clone, Default)]
pub struct BlobBundle {
    by_ref: HashMap<String, Blob>,
    /// Refs whose edge names bytes the CAS does not hold: fetched once,
    /// and lost or never readable since.
    missing: BTreeSet<String>,
}

impl BlobBundle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.by_ref.is_empty()
    }

    pub fn len(&self) -> usize {
        self.by_ref.len()
    }

    /// What the bundle's blobs weigh, a blob shared by two refs counted
    /// twice.
    pub fn total_bytes(&self) -> u64 {
        self.by_ref.values().map(|b| b.byte_len).sum()
    }

    pub fn get(&self, ref_id: &str) -> Option<&Blob> {
        self.by_ref.get(ref_id)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Blob)> {
        self.by_ref.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Every ref `other` holds or misses; `other`'s wins a shared ref.
    pub fn extend(&mut self, other: BlobBundle) {
        self.by_ref.extend(other.by_ref);
        self.missing.extend(other.missing);
    }

    /// Record bytes the CAS of `step` holds, for a loader of its own.
    pub fn add_stored(
        &mut self,
        ref_id: impl Into<String>,
        step: impl Into<String>,
        described: Described,
        upstream_name: Option<String>,
    ) {
        self.by_ref.insert(
            ref_id.into(),
            Blob {
                blake3: described.blake3,
                byte_len: described.byte_len,
                content_type: described.content_type,
                upstream_name,
                held: Held::InStore { step: step.into() },
                bytes: None,
            },
        );
    }

    /// [`Self::add_stored`] with the bytes in hand, as
    /// [`Self::load_many_with_bytes`] leaves them.
    pub fn add_stored_with_bytes(
        &mut self,
        ref_id: impl Into<String>,
        step: impl Into<String>,
        bytes: Vec<u8>,
        content_type: Option<String>,
    ) {
        self.by_ref.insert(
            ref_id.into(),
            Blob {
                blake3: blake3_hex(&bytes),
                byte_len: bytes.len() as u64,
                content_type,
                upstream_name: None,
                held: Held::InStore { step: step.into() },
                bytes: Some(bytes),
            },
        );
    }

    /// Record a MIME part of the message `message` holds, by the hash of
    /// the part's decoded bytes. A page links the part inside the stored
    /// message by the message's key, `message_ref` on `edge`, so nothing is
    /// written for it. `false`, and nothing recorded, when `message` is not
    /// in a CAS.
    pub fn add_part(
        &mut self,
        ref_id: impl Into<String>,
        message: &Blob,
        (edge, message_ref): (&str, &str),
        part: Described,
        upstream_name: Option<String>,
    ) -> bool {
        let Held::InStore { step } = &message.held else {
            return false;
        };
        self.by_ref.insert(
            ref_id.into(),
            Blob {
                blake3: part.blake3,
                byte_len: part.byte_len,
                content_type: part.content_type,
                upstream_name,
                held: Held::InMessage {
                    step: step.clone(),
                    edge: edge.to_string(),
                    message: message_ref.to_string(),
                },
                bytes: None,
            },
        );
        true
    }

    /// Whether `ref_id`'s edge says its bytes were stored, though the
    /// CAS does not hold them.
    pub fn is_missing(&self, ref_id: &str) -> bool {
        self.missing.contains(ref_id)
    }

    pub fn has_missing(&self) -> bool {
        !self.missing.is_empty()
    }

    /// For a loader of its own: `ref_id`'s edge holds a hash the CAS
    /// does not.
    pub fn mark_missing(&mut self, ref_id: impl Into<String>) {
        self.missing.insert(ref_id.into());
    }

    // ── parse side ───────────────────────────────────────────────────

    /// A bundle for each key that names at least one ref, from one query
    /// over every key's refs rather than one per key. `projection_sql`
    /// reads the refs as [`REF_IDS`], once or more. The bytes stay in
    /// the CAS: a page links them there. With no CAS (`cas` `None`), every
    /// ref an edge holds a hash for is missing.
    pub async fn load_many<K, R>(
        refs_pool: &SqlitePool,
        cas: Option<&BlobCas>,
        projection_sql: &str,
        refs_by_key: impl IntoIterator<Item = (K, R)>,
    ) -> Result<HashMap<K, Self>>
    where
        K: Eq + Hash + Clone,
        R: IntoIterator,
        R::Item: Into<String>,
    {
        Self::load(refs_pool, cas, projection_sql, refs_by_key, false).await
    }

    /// [`load_many`](Self::load_many) for a render that reads the bytes
    /// themselves: email, which renders each message from its `.eml`.
    pub async fn load_many_with_bytes<K, R>(
        refs_pool: &SqlitePool,
        cas: Option<&BlobCas>,
        projection_sql: &str,
        refs_by_key: impl IntoIterator<Item = (K, R)>,
    ) -> Result<HashMap<K, Self>>
    where
        K: Eq + Hash + Clone,
        R: IntoIterator,
        R::Item: Into<String>,
    {
        Self::load(refs_pool, cas, projection_sql, refs_by_key, true).await
    }

    async fn load<K, R>(
        refs_pool: &SqlitePool,
        cas: Option<&BlobCas>,
        projection_sql: &str,
        refs_by_key: impl IntoIterator<Item = (K, R)>,
        with_bytes: bool,
    ) -> Result<HashMap<K, Self>>
    where
        K: Eq + Hash + Clone,
        R: IntoIterator,
        R::Item: Into<String>,
    {
        let mut out: HashMap<K, Self> = HashMap::new();
        let mut keys_by_ref: HashMap<String, Vec<K>> = HashMap::new();
        for (key, refs) in refs_by_key {
            for r in refs {
                let keys = keys_by_ref.entry(r.into()).or_default();
                if keys.last() != Some(&key) {
                    keys.push(key.clone());
                }
                out.entry(key.clone()).or_default();
            }
        }
        if keys_by_ref.is_empty() {
            return Ok(out);
        }

        // Stage 1: ref_id → (blake3, content_type, upstream_name). The
        // projection may read the refs more than once (email's UNION ALL
        // does); each `json_each(?)` gets the whole list.
        let ref_ids = serde_json::to_string(&keys_by_ref.keys().collect::<Vec<_>>())?;
        let occurrences = projection_sql.matches(REF_IDS).count();
        // Audited for injection per sqlx 0.9's `SqlSafeStr` bound: the
        // projection is caller-supplied, but every caller passes a
        // module-level `const &str` literal (`*_PROJECTION*` in the
        // providers); every value is bound.
        let sql = Sql::dynamic(
            sql_id!("etl.blob_cas.resolve_refs_to_blobs"),
            projection_sql,
        );
        let mut q = sql.query();
        for _ in 0..occurrences {
            q = q.bind(&ref_ids);
        }
        let rows = q
            .fetch_all(refs_pool)
            .await
            .context("BlobBundle::load_many projection")?;
        struct PendingEntry {
            ref_id: String,
            content_type: Option<String>,
            upstream_name: Option<String>,
        }
        let mut pending_by_blake3: HashMap<String, Vec<PendingEntry>> = HashMap::new();
        for r in &rows {
            let ref_id: String = r.try_get("ref_id")?;
            let blake3: String = r.try_get("blake3")?;
            pending_by_blake3
                .entry(blake3)
                .or_default()
                .push(PendingEntry {
                    ref_id,
                    content_type: r.try_get("content_type")?,
                    upstream_name: r.try_get("upstream_name")?,
                });
        }
        drop(rows);

        // Stage 2: what the CAS holds of them, a chunk at a time, each
        // handed out before the next is read. `blake3` is `cas_objects`'
        // key, so a chunk is an index lookup, not a scan.
        let sql = Sql::dynamic(
            sql_id!("etl.blob_cas.load_objects_by_hashes"),
            if with_bytes {
                "SELECT blake3, size_bytes, content_type, bytes FROM cas_objects \
              WHERE blake3 IN (SELECT value FROM json_each(?))"
            } else {
                "SELECT blake3, size_bytes, content_type FROM cas_objects \
              WHERE blake3 IN (SELECT value FROM json_each(?))"
            },
        );
        let hashes: Vec<String> = pending_by_blake3.keys().cloned().collect();
        let chunks = cas
            .map(|cas| hashes.chunks(crate::bulk::SQL_CHUNK).map(move |c| (cas, c)))
            .into_iter()
            .flatten();
        for (cas, chunk) in chunks {
            let cas_rows = sql
                .query()
                .bind(serde_json::to_string(chunk)?)
                .fetch_all(&cas.pool)
                .await
                .context("BlobBundle::load_many cas_objects")?;
            for cr in &cas_rows {
                let blake3: String = cr.try_get("blake3")?;
                let Some(entries) = pending_by_blake3.remove(&blake3) else {
                    continue;
                };
                let byte_len: i64 = cr.try_get("size_bytes")?;
                let bytes: Option<Vec<u8>> = if with_bytes {
                    cr.try_get("bytes")?
                } else {
                    None
                };
                let cas_ct: Option<String> = cr.try_get("content_type")?;
                for entry in entries {
                    for key in &keys_by_ref[&entry.ref_id] {
                        out.entry(key.clone()).or_default().by_ref.insert(
                            entry.ref_id.clone(),
                            Blob {
                                blake3: blake3.clone(),
                                byte_len: byte_len as u64,
                                content_type: entry.content_type.clone().or_else(|| cas_ct.clone()),
                                upstream_name: entry.upstream_name.clone(),
                                held: Held::InStore {
                                    step: cas.step.clone(),
                                },
                                bytes: bytes.clone(),
                            },
                        );
                    }
                }
            }
        }
        // What the CAS did not answer for: an edge holding a hash is
        // written only after its bytes commit, so these were lost since.
        for entry in pending_by_blake3.into_values().flatten() {
            for key in &keys_by_ref[&entry.ref_id] {
                out.entry(key.clone())
                    .or_default()
                    .missing
                    .insert(entry.ref_id.clone());
            }
        }
        Ok(out)
    }

    /// What [`Self::load_many`] would load for each key, in bytes, read
    /// from the blob store's `size_bytes` without touching a byte: what a
    /// render cuts its blob batches by. A key whose refs hold nothing is 0.
    pub async fn sizes_many<K, R>(
        refs_pool: &SqlitePool,
        cas: Option<&BlobCas>,
        projection_sql: &str,
        refs_by_key: impl IntoIterator<Item = (K, R)>,
    ) -> Result<HashMap<K, u64>>
    where
        K: Eq + Hash + Clone,
        R: IntoIterator,
        R::Item: Into<String>,
    {
        let mut out: HashMap<K, u64> = HashMap::new();
        let mut refs_of: Vec<(K, Vec<String>)> = Vec::new();
        let mut all_refs: HashSet<String> = HashSet::new();
        for (key, refs) in refs_by_key {
            let refs: Vec<String> = refs.into_iter().map(Into::into).collect();
            all_refs.extend(refs.iter().cloned());
            out.entry(key.clone()).or_insert(0);
            refs_of.push((key, refs));
        }
        let Some(cas) = cas.filter(|_| !all_refs.is_empty()) else {
            return Ok(out);
        };
        let ref_ids = serde_json::to_string(&all_refs.iter().collect::<Vec<_>>())?;
        let occurrences = projection_sql.matches(REF_IDS).count();
        // Audited: as in `load_many`, a module-level `const`.
        let sql = Sql::dynamic(
            sql_id!("etl.blob_cas.resolve_refs_for_sizes"),
            projection_sql,
        );
        let mut q = sql.query();
        for _ in 0..occurrences {
            q = q.bind(&ref_ids);
        }
        let rows = q
            .fetch_all(refs_pool)
            .await
            .context("BlobBundle::sizes_many projection")?;
        let mut hash_of: HashMap<String, String> = HashMap::with_capacity(rows.len());
        for r in &rows {
            let ref_id: String = r.try_get("ref_id").context("sizes_many ref_id")?;
            if let Some(blake3) = r
                .try_get::<Option<String>, _>("blake3")
                .context("sizes_many blake3")?
            {
                hash_of.insert(ref_id, blake3);
            }
        }
        drop(rows);
        let hashes: Vec<&String> = hash_of
            .values()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let mut len_of: HashMap<String, u64> = HashMap::with_capacity(hashes.len());
        for chunk in hashes.chunks(crate::bulk::SQL_CHUNK) {
            let lens: Vec<(String, i64)> = sql!(
                "etl.blob_cas.read_sizes_by_hashes",
                "SELECT blake3, size_bytes FROM cas_objects \
                  WHERE blake3 IN (SELECT value FROM json_each(?))"
            )
            .query_as()
            .bind(serde_json::to_string(chunk)?)
            .fetch_all(&cas.pool)
            .await
            .context("BlobBundle::sizes_many cas_objects")?;
            len_of.extend(lens.into_iter().map(|(h, n)| (h, n.max(0) as u64)));
        }
        for (key, refs) in refs_of {
            let distinct: HashSet<&String> = refs.iter().filter_map(|r| hash_of.get(r)).collect();
            let bytes: u64 = distinct.iter().filter_map(|h| len_of.get(*h)).sum();
            *out.entry(key).or_insert(0) += bytes;
        }
        Ok(out)
    }

    // ── render side (sync) ───────────────────────────────────────────

    /// Where a page finds `ref_id`'s bytes: their address in the CAS that
    /// holds them or the message they are a part of.
    pub fn href_for(&self, ref_id: &str) -> Option<String> {
        let blob = self.by_ref.get(ref_id)?;
        match &blob.held {
            Held::InStore { step } => Some(datalib_blob_store::address(step, &blob.blake3)),
            Held::InMessage {
                step,
                edge,
                message,
            } => Some(datalib_blob_store::ref_part_address(
                step,
                edge,
                message,
                &blob.blake3,
            )),
        }
    }

    /// The name a page shows for `ref_id`'s bytes, the same for every ref
    /// in the bundle sharing those bytes.
    pub fn filename_for(&self, ref_id: &str) -> Option<String> {
        let blob = self.by_ref.get(ref_id)?;
        let mut best = blob.rendered_filename();
        for other in self.by_ref.values() {
            if other.blake3 != blob.blake3 {
                continue;
            }
            let cand = other.rendered_filename();
            if name_rank(&cand) > name_rank(&best) {
                best = cand;
            }
        }
        Some(best)
    }
}

/// What the CAS holds under one hash, short of the bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub blake3: String,
    pub byte_len: u64,
    pub content_type: Option<String>,
}

impl BlobCas {
    /// What the CAS holds under `blake3`, without reading the bytes.
    pub async fn describe(&self, blake3: &str) -> Result<Option<Described>> {
        let row = sql!(
            "etl.blob_cas.describe_object_by_hash",
            "SELECT blake3, size_bytes, content_type FROM cas_objects WHERE blake3 = ?"
        )
        .query()
        .bind(blake3)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("cas describe {blake3}"))?;
        row.map(|r| {
            Ok(Described {
                blake3: r.try_get("blake3")?,
                byte_len: r.try_get::<i64, _>("size_bytes")? as u64,
                content_type: r.try_get("content_type")?,
            })
        })
        .transpose()
    }

    /// [`Self::describe`] for every hash in `hashes` at once, keyed by
    /// hash; one the CAS lacks has no entry.
    pub async fn describe_many(&self, hashes: &[&str]) -> Result<HashMap<String, Described>> {
        let mut out = HashMap::new();
        for chunk in hashes.chunks(crate::bulk::SQL_CHUNK) {
            let rows = sql!(
                "etl.blob_cas.describe_objects_by_hashes",
                "SELECT blake3, size_bytes, content_type FROM cas_objects
                  WHERE blake3 IN (SELECT value FROM json_each(?))"
            )
            .query()
            .bind(serde_json::to_string(chunk)?)
            .fetch_all(&self.pool)
            .await
            .context("cas describe_many")?;
            for r in rows {
                let blake3: String = r.try_get("blake3")?;
                out.insert(
                    blake3.clone(),
                    Described {
                        blake3,
                        byte_len: r.try_get::<i64, _>("size_bytes")? as u64,
                        content_type: r.try_get("content_type")?,
                    },
                );
            }
        }
        Ok(out)
    }
}

// Per-provider CAS-edge tables — shared shape

/// One blob edge table of a raw store, by name. Every edge table has the
/// columns `id`, `owner_id`, `name` and `blake3` ([`CasEdgeRow`]), and
/// its `name` is a key in the blob store's `refs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub table: String,
}

/// Every blob edge table of the raw store `raw`: each table whose DDL
/// carries the check [`CasEdgeRow::ddl`] gives `blake3` and that has the
/// index `<table>_by_name`. Garmin's `garmin_*_files` have an edge's
/// columns over a `name` every activity shares, and an older store's
/// carry the check too, but no such index, so they are no edge.
pub async fn edges_of(raw: &SqlitePool) -> Result<Vec<Edge>> {
    let found: Vec<String> = sql!(
        "etl.blob_cas.list_edge_tables",
        "SELECT m.name FROM sqlite_master m
          WHERE m.type = 'table' AND m.sql LIKE '%blake3 IS NULL OR length(blake3) = 64%'
            AND EXISTS (SELECT 1 FROM sqlite_master i
                         WHERE i.type = 'index' AND i.name = m.name || '_by_name')
          ORDER BY m.name"
    )
    .query_scalar()
    .fetch_all(raw)
    .await
    .context("find the store's CAS edge tables")?;
    Ok(found.into_iter().map(|table| Edge { table }).collect())
}

/// Pairs per statement, and per page of a full read: one bound JSON
/// array each.
const REFS_CHUNK: usize = 10_000;

/// Which edges [`sync_refs`] reads.
#[derive(Debug, Clone, Copy)]
pub enum Since<'a> {
    /// Every edge that holds its bytes, a page at a time, and every key
    /// no row of its edge names any more is dropped: `--prepare`'s pass
    /// over what an older build stored, and a store's first seal.
    Everything,
    /// Only the edges that changed between two commits of the raw store:
    /// what one seal published, and the keys it left no row naming.
    Between { from: &'a str, to: &'a str },
}

/// Fills the blob store's `refs` from the edges of `edges` that hold their
/// bytes, so each key a document names answers them. A key whose bytes
/// were replaced takes the new hash. How many keys it wrote, moved or
/// dropped.
pub async fn sync_refs(
    raw: &SqlitePool,
    cas: &SqlitePool,
    edges: &[Edge],
    since: Since<'_>,
) -> Result<u64> {
    let mut moved = 0;
    for edge in edges {
        match since {
            Since::Everything => {
                let mut after = String::new();
                loop {
                    let page = held_refs_after(raw, edge, &after).await?;
                    let Some((last, _)) = page.last() else {
                        break;
                    };
                    after = last.clone();
                    moved += upsert_refs(cas, edge, &page).await?;
                    if page.len() < REFS_CHUNK {
                        break;
                    }
                }
                moved += drop_unnamed_refs(raw, cas, edge).await?;
            }
            Since::Between { from, to } => {
                // Audited: the table is the store's own, read from its schema
                // by `edges_of`, and quoted.
                let changed: Vec<(String, String)> = Sql::dynamic(
                    sql_id!("etl.blob_cas.list_changed_held_refs"),
                    format!(
                        "SELECT to_name, to_blake3 FROM {}
                          WHERE from_ref = ? AND to_ref = ? AND to_blake3 IS NOT NULL",
                        quote_ident(&format!("dolt_diff_{}", edge.table))
                    ),
                )
                .query_as()
                .bind(from)
                .bind(to)
                .fetch_all(raw)
                .await
                .with_context(|| format!("list the changed refs of {}", edge.table))?;
                for chunk in changed.chunks(REFS_CHUNK) {
                    moved += upsert_refs(cas, edge, chunk).await?;
                }
                moved += drop_refs_let_go(raw, cas, edge, from, to).await?;
            }
        }
    }
    Ok(moved)
}

/// One page of `edge`'s held names past `after`, in name order, by the
/// `(name, blake3)` index every edge table has.
async fn held_refs_after(
    raw: &SqlitePool,
    edge: &Edge,
    after: &str,
) -> Result<Vec<(String, String)>> {
    // Audited: the table is the store's own, read from its schema by
    // `edges_of`, and quoted.
    Sql::dynamic(
        sql_id!("etl.blob_cas.list_held_refs_page"),
        format!(
            "SELECT name, blake3 FROM {t} INDEXED BY {i}
              WHERE name > ? AND blake3 IS NOT NULL ORDER BY name LIMIT ?",
            t = quote_ident(&edge.table),
            i = quote_ident(&format!("{}_by_name", edge.table)),
        ),
    )
    .query_as()
    .bind(after)
    .bind(REFS_CHUNK as i64)
    .fetch_all(raw)
    .await
    .with_context(|| format!("list the held refs of {}", edge.table))
}

/// Drops each key of `edge` that no row of it names any more, as when a
/// migration renamed a ref: left in place, the old key would go on
/// answering the bytes it held. Walks the edge's refs and the keys side
/// by side in ref order, a page at a time.
async fn drop_unnamed_refs(raw: &SqlitePool, cas: &SqlitePool, edge: &Edge) -> Result<u64> {
    let mut dropped = 0;
    let mut after = String::new();
    loop {
        // Audited: the table is the store's own, read from its schema by
        // `edges_of`, and quoted.
        let named: Vec<String> = Sql::dynamic(
            sql_id!("etl.blob_cas.list_named_refs_page"),
            format!(
                "SELECT DISTINCT name FROM {t} INDEXED BY {i} WHERE name > ? ORDER BY name LIMIT ?",
                t = quote_ident(&edge.table),
                i = quote_ident(&format!("{}_by_name", edge.table)),
            ),
        )
        .query_scalar()
        .bind(&after)
        .bind(REFS_CHUNK as i64)
        .fetch_all(raw)
        .await
        .with_context(|| format!("list the refs of {}", edge.table))?;
        let through = (named.len() == REFS_CHUNK)
            .then(|| named.last().cloned())
            .flatten();
        dropped += sql!(
            "etl.blob_cas.drop_unnamed_refs",
            "DELETE FROM refs
              WHERE edge = ?1 AND ref > ?2 AND (?3 IS NULL OR ref <= ?3)
                AND ref NOT IN (SELECT value FROM json_each(?4))"
        )
        .query()
        .bind(&edge.table)
        .bind(&after)
        .bind(&through)
        .bind(serde_json::to_string(&named)?)
        .execute(cas)
        .await
        .with_context(|| format!("drop the keys {} no longer names", edge.table))?
        .rows_affected();
        match through {
            Some(last) => after = last,
            None => return Ok(dropped),
        }
    }
}

/// Drops each key of `edge` whose last row went between two commits, as
/// when a record is deleted, or read again under another id.
async fn drop_refs_let_go(
    raw: &SqlitePool,
    cas: &SqlitePool,
    edge: &Edge,
    from: &str,
    to: &str,
) -> Result<u64> {
    // Audited: the table is the store's own, read from its schema by
    // `edges_of`, and quoted.
    let let_go: Vec<String> = Sql::dynamic(
        sql_id!("etl.blob_cas.list_refs_let_go"),
        format!(
            "SELECT DISTINCT d.from_name FROM {diff} d
              WHERE d.from_ref = ? AND d.to_ref = ? AND d.from_name IS NOT d.to_name
                AND d.from_name IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM {t} INDEXED BY {i} WHERE name = d.from_name)",
            diff = quote_ident(&format!("dolt_diff_{}", edge.table)),
            t = quote_ident(&edge.table),
            i = quote_ident(&format!("{}_by_name", edge.table)),
        ),
    )
    .query_scalar()
    .bind(from)
    .bind(to)
    .fetch_all(raw)
    .await
    .with_context(|| format!("list the refs {} let go", edge.table))?;
    let mut dropped = 0;
    for chunk in let_go.chunks(REFS_CHUNK) {
        dropped += sql!(
            "etl.blob_cas.drop_refs_let_go",
            "DELETE FROM refs WHERE edge = ? AND ref IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(&edge.table)
        .bind(serde_json::to_string(chunk)?)
        .execute(cas)
        .await
        .with_context(|| format!("drop the keys {} let go", edge.table))?
        .rows_affected();
    }
    Ok(dropped)
}

async fn upsert_refs(cas: &SqlitePool, edge: &Edge, pairs: &[(String, String)]) -> Result<u64> {
    Ok(sql!(
        "etl.blob_cas.upsert_refs",
        "INSERT INTO refs (edge, ref, blake3)
         SELECT ?, value->>0, value->>1 FROM json_each(?) WHERE true
         ON CONFLICT(edge, ref) DO UPDATE SET blake3 = excluded.blake3
         WHERE refs.blake3 != excluded.blake3"
    )
    .query()
    .bind(&edge.table)
    .bind(serde_json::to_string(pairs)?)
    .execute(cas)
    .await
    .with_context(|| format!("write the refs of {}", edge.table))?
    .rows_affected())
}

/// A key of `edge` whose bytes a download no longer needs: the edge row
/// that named it is gone, and what it held can be made again from what the
/// store keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unneeded {
    pub edge: String,
    pub key: String,
    pub blake3: String,
}

/// Deletes the keys of `unneeded` from the blob store's `refs`, then the
/// bytes each held that no key holds any more, in one transaction. How
/// many blobs went.
pub async fn forget(cas: &SqlitePool, unneeded: &[Unneeded]) -> Result<u64> {
    let mut gone = 0;
    for chunk in unneeded.chunks(REFS_CHUNK) {
        let keys: Vec<(&str, &str)> = chunk
            .iter()
            .map(|u| (u.edge.as_str(), u.key.as_str()))
            .collect();
        let hashes: Vec<&str> = chunk.iter().map(|u| u.blake3.as_str()).collect();
        let mut tx = cas.begin().await.context("begin forgetting blobs")?;
        sql!(
            "etl.blob_cas.delete_refs",
            "DELETE FROM refs WHERE (edge, ref) IN
               (SELECT value->>0, value->>1 FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(&keys)?)
        .execute(&mut *tx)
        .await
        .context("delete the keys no edge names")?;
        gone += sql!(
            "etl.blob_cas.delete_unkeyed_objects",
            "DELETE FROM cas_objects
              WHERE blake3 IN (SELECT value FROM json_each(?))
                AND blake3 NOT IN (SELECT blake3 FROM refs)"
        )
        .query()
        .bind(serde_json::to_string(&hashes)?)
        .execute(&mut *tx)
        .await
        .context("delete the bytes no key holds")?
        .rows_affected();
        tx.commit().await.context("commit forgetting blobs")?;
    }
    Ok(gone)
}

/// A blob edge table's row: `id`, `owner_id` (the row or folder that
/// owns the file), `name` (the owner's name for the file, and its key in
/// the blob store's `refs`) and `blake3`, NULL until the bytes are
/// stored. `#[derive(CasEdgeRow)]` refuses any other fields.
pub trait CasEdgeRow: crate::bulk::BulkUpsertable {
    /// `<table>_by_owner_id`, or `None` for a table nothing looks up by
    /// owner (`#[cas_edge_row(owner_index = false)]`).
    const BY_OWNER_ID: Option<&'static str>;
    /// `<table>_by_name`, over `(name, blake3)`.
    const BY_NAME: &'static str;
    /// What [`BlobBundle::load_many`] reads a batch of names' bytes
    /// through, each bundle keyed by its name.
    const BLOB_PROJECTION: &'static str;
    /// `owner_id` and its index, for a prune or a delete by owner.
    /// Naming it on a table with no owner index fails to build.
    const OWNED_BY: crate::prune::OwnedBy<'static> = match Self::BY_OWNER_ID {
        Some(index) => crate::prune::OwnedBy {
            index,
            column: "owner_id",
        },
        None => panic!("this edge table has no index on owner_id"),
    };

    fn ddl() -> String {
        format!(
            "CREATE TABLE IF NOT EXISTS {} (
    id       TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    name     TEXT NOT NULL,
    blake3   TEXT NULL,
    CHECK (blake3 IS NULL OR length(blake3) = 64)
)",
            Self::TABLE
        )
    }

    fn all_ddl() -> Vec<String> {
        let table = Self::TABLE;
        let mut out = vec![Self::ddl()];
        out.extend(
            Self::BY_OWNER_ID
                .map(|index| format!("CREATE INDEX IF NOT EXISTS {index} ON {table}(owner_id)")),
        );
        out.push(format!(
            "CREATE INDEX IF NOT EXISTS {} ON {table}(name, blake3)",
            Self::BY_NAME
        ));
        out
    }

    /// The row's `id`: `"{owner_id}#{name}"`.
    fn pk_recipe(owner_id: &str, name: &str) -> String {
        format!("{owner_id}#{name}")
    }

    /// The owner back out of a [`pk_recipe`](Self::pk_recipe) key. An
    /// owner may hold `#` (Slack's does); a name must not.
    fn owner_id_of(pk: &str) -> Option<&str> {
        pk.rsplit_once('#').map(|(owner, _)| owner)
    }
}

/// Every name of the edge table `E` that holds its bytes, with their
/// hash. Loaded once at the start of a download, so the per-file "have
/// we got these bytes yet?" check is a map lookup.
pub async fn load_blake3_index<E: CasEdgeRow>(
    pool: &SqlitePool,
) -> Result<HashMap<String, String>> {
    // Audited: the table and index are the derive's `&'static str`s.
    let rows: Vec<(String, String)> = Sql::dynamic(
        sql_id!("etl.blob_cas.list_edge_hashes_by_ref"),
        format!(
            "SELECT name, blake3 FROM {} INDEXED BY {} WHERE blake3 IS NOT NULL",
            E::TABLE,
            E::BY_NAME
        ),
    )
    .query_as()
    .fetch_all(pool)
    .await
    .with_context(|| format!("load the held names of {}", E::TABLE))?;
    let mut out: HashMap<String, String> = HashMap::with_capacity(rows.len());
    for (name, blake3) in rows {
        if !name.is_empty() {
            out.entry(name).or_insert(blake3);
        }
    }
    Ok(out)
}

// CAS-edge accumulator

/// Per-bucket attachment-fetch accumulator. Every per-provider
/// download walks an upstream bucket (a conversation, a thread, a
/// channel of messages) and decides per file: did we just fetch
/// bytes, did we discover bytes were already in the CAS, or did
/// the fetch fail? This struct collects those outcomes, then
/// [`Self::flush`] stores the bytes, then hands the edges to
/// [`flush_cas_edges`] via a row builder the caller supplies.
pub struct CasEdgeAccumulator {
    /// Bytes fetched, by ref. Unhashed: the CAS names them at the flush.
    fetched: BTreeMap<String, (Vec<u8>, Option<String>)>,
    edges: Vec<EdgePending>,
    /// Per blob: why it has no bytes. A failure and a deliberate skip
    /// both land here, and they are told apart by the `Reason`.
    errors: Vec<BlobNotFetched>,
    seen: std::collections::HashSet<(String, String)>,
    known_blake3: HashMap<String, String>,
}

struct EdgePending {
    owning_id: String,
    ref_id: String,
}

/// One blob that ended the run without bytes, and why.
#[derive(Debug, Clone)]
pub struct BlobNotFetched {
    pub ref_id: String,
    pub detail: String,
    /// `FetchFailed` for something that went wrong; anything else is a
    /// rule we applied on purpose.
    pub reason: datalib_problems::Reason,
}

impl CasEdgeAccumulator {
    pub fn new() -> Self {
        Self {
            fetched: BTreeMap::new(),
            edges: Vec::new(),
            errors: Vec::new(),
            seen: std::collections::HashSet::new(),
            known_blake3: HashMap::new(),
        }
    }

    /// How many distinct refs this accumulator holds bytes for.
    pub fn fetched_len(&self) -> usize {
        self.fetched.len()
    }

    fn push_edge(&mut self, owning_id: &str, ref_id: &str) -> bool {
        if !self
            .seen
            .insert((owning_id.to_string(), ref_id.to_string()))
        {
            return false;
        }
        self.edges.push(EdgePending {
            owning_id: owning_id.to_string(),
            ref_id: ref_id.to_string(),
        });
        true
    }

    pub fn add_fetched(
        &mut self,
        owning_id: &str,
        ref_id: &str,
        bytes: Vec<u8>,
        content_type: Option<String>,
    ) {
        self.push_edge(owning_id, ref_id);
        self.fetched
            .insert(ref_id.to_string(), (bytes, content_type));
    }

    /// Another record naming a ref this accumulator already holds bytes
    /// for: its edge gets the same key at the flush.
    pub fn add_again(&mut self, owning_id: &str, ref_id: &str) {
        self.push_edge(owning_id, ref_id);
    }

    pub fn add_known(&mut self, owning_id: &str, ref_id: &str, blake3: String) {
        self.push_edge(owning_id, ref_id);
        self.known_blake3
            .entry(ref_id.to_string())
            .or_insert(blake3);
    }

    pub fn add_failed(&mut self, owning_id: &str, ref_id: &str, err: impl Into<String>) {
        self.push_edge(owning_id, ref_id);
        self.errors.push(BlobNotFetched {
            ref_id: ref_id.to_string(),
            detail: err.into(),
            reason: datalib_problems::Reason::FetchFailed,
        });
    }

    /// A blob the download declined to fetch, because a rule in the
    /// config said not to. Not a failure, but a warning all the same:
    /// the mirror is missing the file.
    ///
    /// The bookkeeping is a failure's, which is deliberate — it keeps
    /// the blob where a provider's retry pass looks for what did not
    /// land. See `doltlite_raw::record_object_skipped`.
    pub fn add_skipped(
        &mut self,
        owning_id: &str,
        ref_id: &str,
        reason: datalib_problems::Reason,
        detail: impl Into<String>,
    ) {
        self.push_edge(owning_id, ref_id);
        self.errors.push(BlobNotFetched {
            ref_id: ref_id.to_string(),
            detail: detail.into(),
            reason,
        });
    }

    /// Store the fetched bytes, then write every edge. Returns the key
    /// each fetched ref was stored under, for a caller that meets the
    /// same ref again after this flush.
    pub async fn flush<T, F>(
        &self,
        pool: &sqlx::SqlitePool,
        cas: &BlobCas,
        now: &datalib_time::IsoOffsetTimestamp,
        build_row: F,
    ) -> Result<HashMap<String, String>>
    where
        T: crate::bulk::BulkUpsertable,
        F: Fn(&str, &str, Option<&str>) -> T,
    {
        let stored = self.store(cas, build_row).await?;
        flush_cas_edges(pool, stored.rows, &stored.errors, now).await?;
        Ok(stored.keys)
    }

    /// Store the fetched bytes and build every edge row, for a caller that
    /// writes them in its own transaction ([`flush_cas_edges_in_tx`]).
    pub async fn store<T, F>(&self, cas: &BlobCas, build_row: F) -> Result<StoredEdges<T>>
    where
        T: crate::bulk::BulkUpsertable,
        F: Fn(&str, &str, Option<&str>) -> T,
    {
        let inserts: Vec<CasInsert<'_, &str>> = self
            .fetched
            .iter()
            .map(|(ref_id, (bytes, content_type))| CasInsert {
                id: ref_id.as_str(),
                bytes,
                content_type: content_type.as_deref(),
            })
            .collect();
        let stored = cas
            .put_many(inserts)
            .await
            .with_context(|| format!("put the blobs of {}", T::TABLE))?;

        let mut blake3_by_ref: HashMap<&str, &str> = stored
            .iter()
            .map(|(ref_id, key)| (*ref_id, key.as_str()))
            .collect();
        for (ref_id, hash) in &self.known_blake3 {
            blake3_by_ref
                .entry(ref_id.as_str())
                .or_insert(hash.as_str());
        }

        let rows: Vec<T> = self
            .edges
            .iter()
            .map(|e| {
                build_row(
                    &e.owning_id,
                    &e.ref_id,
                    blake3_by_ref.get(e.ref_id.as_str()).copied(),
                )
            })
            .collect();

        // Error stamps: expand (ref_id → err) failures into per-edge
        // (synth_pk, err) bookkeeping stamps.
        let row_id_by_index: Vec<(String, String)> = rows
            .iter()
            .zip(self.edges.iter())
            .map(|(row, edge)| (row.id().to_string(), edge.ref_id.clone()))
            .collect();
        let mut error_stamps: Vec<BlobNotFetched> = Vec::new();
        for problem in &self.errors {
            for (row_id, edge_ref_id) in &row_id_by_index {
                if *edge_ref_id == problem.ref_id {
                    error_stamps.push(BlobNotFetched {
                        ref_id: row_id.clone(),
                        ..problem.clone()
                    });
                }
            }
        }

        let keys = stored
            .into_iter()
            .map(|(ref_id, key)| (ref_id.to_string(), key))
            .collect();
        Ok(StoredEdges {
            rows,
            errors: error_stamps,
            keys,
        })
    }
}

/// What [`CasEdgeAccumulator::store`] made: the edge rows, the blobs that
/// have no bytes keyed by their row, and the key each fetched ref was
/// stored under.
pub struct StoredEdges<T> {
    pub rows: Vec<T>,
    pub errors: Vec<BlobNotFetched>,
    pub keys: HashMap<String, String>,
}

impl Default for CasEdgeAccumulator {
    fn default() -> Self {
        Self::new()
    }
}

// CAS-edge flush primitive

/// End-of-bucket CAS-edge flush, for edges whose bytes are already in the
/// CAS: put them first ([`BlobCas::put_many`]) and take each edge's hash
/// from the keys it returns. Every caller reads local files, whole or
/// by what changed, so an edge's sidecar is stamped the first time it
/// lands, and the same failure recorded again changes nothing
/// ([`crate::bulk::bulk_stamp_first_seen`],
/// [`crate::doltlite_raw::record_not_fetched_first_seen`]): an unchanged
/// input commits nothing, a standing failure included.
pub async fn flush_cas_edges<T: crate::bulk::BulkUpsertable>(
    pool: &SqlitePool,
    rows: Vec<T>,
    errors: &[BlobNotFetched],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    if rows.is_empty() && errors.is_empty() {
        return Ok(());
    }
    let mut tx = pool
        .begin()
        .await
        .with_context(|| format!("begin flush_cas_edges {} tx", T::TABLE))?;
    flush_cas_edges_in_tx(&mut tx, rows, errors, now).await?;
    tx.commit()
        .await
        .with_context(|| format!("commit flush_cas_edges {} tx", T::TABLE))?;
    Ok(())
}

/// [`flush_cas_edges`] in the caller's transaction.
pub async fn flush_cas_edges_in_tx<T: crate::bulk::BulkUpsertable>(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    rows: Vec<T>,
    errors: &[BlobNotFetched],
    now: &datalib_time::IsoOffsetTimestamp,
) -> Result<()> {
    // Every edge gets its row, but only one that landed is stamped
    // fetched: the stamp is how a later failure tells a stale copy from a
    // record that never arrived. An edge that failed this time but already
    // points at bytes keeps them: a failed read is not news that the file
    // changed, and writing it again would leave the bytes unreachable.
    let not_fetched: HashSet<&str> = errors.iter().map(|e| e.ref_id.as_str()).collect();
    let holding = edges_holding_bytes::<T>(tx, &not_fetched).await?;
    let rows: Vec<T> = rows
        .into_iter()
        .filter(|r| !holding.contains(r.id()))
        .collect();
    crate::bulk::bulk_upsert_entity_in_tx(tx, &rows).await?;
    let landed = rows
        .iter()
        .map(|r| r.id())
        .filter(|id| !not_fetched.contains(id));
    crate::bulk::bulk_stamp_first_seen(tx, T::TABLE, landed, now).await?;
    for problem in errors {
        let not_fetched = match problem.reason {
            datalib_problems::Reason::FetchFailed => NotFetched::Failed(&problem.detail),
            reason => NotFetched::Skipped {
                reason,
                detail: &problem.detail,
            },
        };
        crate::doltlite_raw::record_not_fetched_first_seen(
            tx,
            T::TABLE,
            &problem.ref_id,
            not_fetched,
            now,
        )
        .await?;
    }
    Ok(())
}

/// Which of `ids` already have a stored edge that points at bytes.
async fn edges_holding_bytes<T: crate::bulk::BulkUpsertable>(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ids: &HashSet<&str>,
) -> Result<HashSet<String>> {
    let ids = serde_json::to_string(&ids.iter().collect::<Vec<_>>())?;
    let sql = Sql::dynamic(
        sql_id!("etl.blob_cas.find_edges_holding_bytes"),
        format!(
            "SELECT id FROM {} WHERE blake3 IS NOT NULL AND id IN (SELECT value FROM json_each(?))",
            T::TABLE
        ),
    );
    // Audited: the table is the row type's `&'static str`; the ids are bound.
    let out = sql
        .query_scalar::<String>()
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .with_context(|| format!("edges of {} that hold bytes", T::TABLE))?;
    Ok(out.into_iter().collect())
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    use tempfile::tempdir;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    /// The CAS is a stock SQLite file, not doltlite's format: that is the
    /// whole of why it no longer grows with every checkpoint.
    #[tokio::test]
    async fn a_new_cas_is_plain_sqlite() {
        let d = tempdir().unwrap();
        let path = d.path().join(crate::raw_layout::BLOBS_DB);
        let cas = BlobCas::open(&path).await.unwrap();
        cas.put(b"hello", None).await.unwrap();
        cas.close().await;
        let head = std::fs::read(&path).unwrap();
        assert_eq!(&head[..16], b"SQLite format 3\0");
    }

    /// `cas_objects` as a store made before pass 2 has it.
    fn cas_objects_ddl_before_pass_2() -> String {
        CAS_OBJECTS_DDL.replace("size_bytes", "byte_len")
    }

    /// A CAS as an older build left it: doltlite, with one blob sealed
    /// and published, and its writer lock beside it.
    async fn doltlite_cas_with(dir: &Path, bytes: &[u8]) -> String {
        let ddl = cas_objects_ddl_before_pass_2();
        let pool = crate::doltlite_raw::open(&dir.join(DOLTLITE_CAS), &[ddl.as_str()])
            .await
            .unwrap();
        let hash = blake3_hex(bytes);
        test_sql!("INSERT INTO cas_objects VALUES (?, ?, 'text/plain', ?)")
            .query()
            .bind(&hash)
            .bind(bytes.len() as i64)
            .bind(bytes)
            .execute(&pool)
            .await
            .unwrap();
        crate::doltlite_raw::commit_run(&pool, "download: blobs")
            .await
            .unwrap();
        pool.close().await;
        hash
    }

    /// An upgraded root keeps its attachments: the open moves every blob
    /// into the plain file and deletes the doltlite store and its locks,
    /// rather than starting an empty CAS the edge rows would lie about.
    #[tokio::test]
    async fn a_doltlite_cas_is_converted_once_and_the_old_store_goes() {
        let d = tempdir().unwrap();
        let hash = doltlite_cas_with(d.path(), b"kept").await;
        let new_path = d.path().join(crate::raw_layout::BLOBS_DB);

        let cas = BlobCas::open(&new_path).await.unwrap();
        let got = cas.get(&hash).await.unwrap().expect("carried across");
        assert_eq!(got.bytes, b"kept");
        assert_eq!(got.content_type.as_deref(), Some("text/plain"));
        cas.close().await;

        let left: Vec<String> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, [crate::raw_layout::BLOBS_DB], "nothing else left");
        let head = std::fs::read(&new_path).unwrap();
        assert_eq!(&head[..16], b"SQLite format 3\0");
    }

    /// A render that finds a doltlite CAS the download's `--prepare` has
    /// not converted fails, naming what converts it, and leaves the store
    /// as it was. Rendering on would say "(not yet fetched)" for bytes the
    /// store holds.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_render_refuses_a_doltlite_cas_the_download_has_not_converted() {
        let d = tempdir().unwrap();
        doltlite_cas_with(d.path(), b"kept").await;
        let entities = d.path().join("entities.doltlite_db");

        let Err(refused) = open_cas_for_render(&entities).await else {
            panic!("a doltlite CAS is refused");
        };
        assert!(
            format!("{refused:#}").contains("--prepare"),
            "the refusal names what converts it: {refused:#}"
        );
        assert!(d.path().join(DOLTLITE_CAS).exists());
        assert!(!d.path().join(crate::raw_layout::BLOBS_DB).exists());

        let empty = tempdir().unwrap();
        assert!(
            open_cas_for_render(&empty.path().join("entities.doltlite_db"))
                .await
                .unwrap()
                .is_none()
        );
    }

    /// A conversion killed part-way leaves a temporary copy and maybe its
    /// journal; the next open throws both away and copies again.
    #[tokio::test]
    async fn a_conversion_cut_short_starts_over() {
        let d = tempdir().unwrap();
        let hash = doltlite_cas_with(d.path(), b"kept").await;
        std::fs::write(d.path().join("blobs.sqlite.tmp"), b"half a copy").unwrap();
        std::fs::write(d.path().join("blobs.sqlite.tmp-journal"), b"hot").unwrap();

        let cas = BlobCas::open(&d.path().join(crate::raw_layout::BLOBS_DB))
            .await
            .unwrap();
        assert!(cas.get(&hash).await.unwrap().is_some());
        cas.close().await;
        assert!(!d.path().join("blobs.sqlite.tmp").exists());
        assert!(!d.path().join("blobs.sqlite.tmp-journal").exists());
    }

    /// A conversion that renamed its copy into place and died before
    /// deleting the old store is finished by the next open, which keeps
    /// the new file as it is.
    #[tokio::test]
    async fn an_old_store_beside_a_finished_conversion_is_deleted_not_copied() {
        let d = tempdir().unwrap();
        let new_path = d.path().join(crate::raw_layout::BLOBS_DB);
        let cas = BlobCas::open(&new_path).await.unwrap();
        let kept = cas.put(b"already here", None).await.unwrap();
        cas.close().await;
        let stale = doltlite_cas_with(d.path(), b"only in the old store").await;

        let cas = BlobCas::open(&new_path).await.unwrap();
        assert!(cas.get(&kept).await.unwrap().is_some());
        assert!(cas.get(&stale).await.unwrap().is_none(), "not copied again");
        cas.close().await;
        assert!(!d.path().join(DOLTLITE_CAS).exists());
    }

    /// The key is the hash of the bytes stored under it, whatever the
    /// caller believed about them: a caller that once supplied its own
    /// key could file one file's bytes under another's hash.
    #[tokio::test(flavor = "multi_thread")]
    async fn put_many_names_each_blob_by_the_hash_of_its_own_bytes() {
        let d = tempdir().unwrap();
        let cas = BlobCas::open(&d.path().join("blobs.sqlite")).await.unwrap();
        let keys = cas
            .put_many(vec![
                CasInsert {
                    id: "a",
                    bytes: b"AAAA",
                    content_type: None,
                },
                CasInsert {
                    id: "b",
                    bytes: b"BBBB",
                    content_type: Some("text/plain"),
                },
            ])
            .await
            .unwrap();
        assert_eq!(keys["a"], blake3_hex(b"AAAA"));
        assert_eq!(keys["b"], blake3_hex(b"BBBB"));
        let stored: Vec<(String, Vec<u8>)> =
            test_sql!("SELECT blake3, bytes FROM cas_objects ORDER BY bytes")
                .query_as()
                .fetch_all(cas.pool())
                .await
                .unwrap();
        for (key, bytes) in &stored {
            assert_eq!(key, &blake3_hex(bytes), "a key names its own bytes");
        }
        assert_eq!(stored.len(), 2);
        cas.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cas_put_is_idempotent() {
        let d = tempdir().unwrap();
        let cas = BlobCas::open(&d.path().join("blobs.sqlite")).await.unwrap();
        let h1 = cas.put(b"hello", Some("text/plain")).await.unwrap();
        let h2 = cas.put(b"hello", Some("text/plain")).await.unwrap();
        assert_eq!(h1, h2);
        let got = cas.get(&h1).await.unwrap().unwrap();
        assert_eq!(got.bytes, b"hello");
    }

    const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0\0\x10JFIF\0\x01\x01";
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    /// Pictures pasted into claude.ai as `*.png` came back as JPEG bytes
    /// and were stored as `image/png`, so they rendered as `.png` files.
    #[tokio::test(flavor = "multi_thread")]
    async fn put_stores_the_type_the_bytes_name() {
        let d = tempdir().unwrap();
        let cas = BlobCas::open(&d.path().join("blobs.sqlite")).await.unwrap();
        let jpeg = cas.put(JPEG, Some("image/png")).await.unwrap();
        let png = cas.put(PNG, Some("image/png")).await.unwrap();
        let text = cas.put(b"plain words", Some("text/plain")).await.unwrap();
        for (key, want) in [
            (&jpeg, Some("image/jpeg")),
            (&png, Some("image/png")),
            (&text, Some("text/plain")),
        ] {
            let got = cas.get(key).await.unwrap().unwrap();
            assert_eq!(got.content_type.as_deref(), want);
        }
        cas.close().await;
    }

    /// A CAS the last release left has had both passes, counted in its
    /// `user_version`, and records no shape: a reader refuses it until the
    /// download's open records one, and that open runs no pass again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_cas_from_before_its_shape_was_recorded_gets_one_and_no_pass_again() {
        let d = tempdir().unwrap();
        let path = d.path().join("blobs.sqlite");
        let pool = connect(&path).await.unwrap();
        for ddl in [CAS_OBJECTS_DDL, REFS_DDL] {
            Sql::ddl(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        // A type the first pass would correct: kept, since the pass ran.
        test_sql!("INSERT INTO cas_objects VALUES (?, ?, 'image/png', ?)")
            .query()
            .bind(blake3_hex(JPEG))
            .bind(JPEG.len() as i64)
            .bind(JPEG)
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("PRAGMA user_version = 2")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert!(!in_this_shape(&path).await.unwrap());
        assert!(BlobCas::open_reader(&path).await.is_err());

        BlobCas::open(&path).await.unwrap().close().await;
        assert!(in_this_shape(&path).await.unwrap());
        let reader = BlobCas::open_reader(&path).await.unwrap();
        let got = reader.get(&blake3_hex(JPEG)).await.unwrap().unwrap();
        assert_eq!(got.content_type.as_deref(), Some("image/png"));
        reader.close().await;
    }

    /// A CAS an older build filled holds the types callers declared, and
    /// keeps its sizes in `byte_len`; the download's next open re-derives
    /// the types from the bytes, once, and renames the column.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_older_cas_has_its_types_rederived_from_the_bytes_once() {
        let d = tempdir().unwrap();
        let path = d.path().join("blobs.sqlite");
        let pool = connect(&path).await.unwrap();
        Sql::dynamic(test_sql_id!(), cas_objects_ddl_before_pass_2())
            .query()
            .execute(&pool)
            .await
            .unwrap();
        let rows: [(&[u8], Option<&str>); 4] = [
            (JPEG, Some("image/png")),
            (PNG, Some("image/png")),
            (b"%PDF-1.4\n", None),
            (b"plain words", Some("text/plain")),
        ];
        for (bytes, ct) in rows {
            test_sql!("INSERT INTO cas_objects VALUES (?, ?, ?, ?)")
                .query()
                .bind(blake3_hex(bytes))
                .bind(bytes.len() as i64)
                .bind(ct)
                .bind(bytes)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;

        let cas = BlobCas::open(&path).await.unwrap();
        let type_of = |bytes: &'static [u8]| {
            let cas = cas.clone();
            async move {
                cas.get(&blake3_hex(bytes))
                    .await
                    .unwrap()
                    .unwrap()
                    .content_type
            }
        };
        let sizes: Vec<i64> = test_sql!("SELECT size_bytes FROM cas_objects ORDER BY size_bytes")
            .query_scalar()
            .fetch_all(&cas.pool)
            .await
            .unwrap();
        let mut want: Vec<i64> = [JPEG, PNG, b"%PDF-1.4\n", b"plain words"]
            .iter()
            .map(|b| b.len() as i64)
            .collect();
        want.sort();
        assert_eq!(
            sizes, want,
            "byte_len is renamed size_bytes, every size kept"
        );
        assert_eq!(type_of(JPEG).await.as_deref(), Some("image/jpeg"));
        assert_eq!(type_of(PNG).await.as_deref(), Some("image/png"));
        assert_eq!(
            type_of(b"%PDF-1.4\n").await.as_deref(),
            Some("application/pdf")
        );
        assert_eq!(type_of(b"plain words").await.as_deref(), Some("text/plain"));

        // A row the pass would correct, written behind its back after it
        // ran: a second open leaves it, so the scan is paid once.
        let gif: &[u8] = b"GIF89a\x01\0\x01\0";
        test_sql!("INSERT INTO cas_objects VALUES (?, ?, 'image/png', ?)")
            .query()
            .bind(blake3_hex(gif))
            .bind(gif.len() as i64)
            .bind(gif)
            .execute(cas.pool())
            .await
            .unwrap();
        cas.close().await;
        let cas = BlobCas::open(&path).await.unwrap();
        let got = cas.get(&blake3_hex(gif)).await.unwrap().unwrap();
        assert_eq!(got.content_type.as_deref(), Some("image/png"));
        cas.close().await;
    }

    #[test]
    fn cas_path_for_is_sibling_inside_dir() {
        let p = Path::new("/tmp/raw/slack/entities.doltlite_db");
        assert_eq!(
            cas_path_for(p),
            PathBuf::from("/tmp/raw/slack/blobs.sqlite")
        );
    }

    // ── BlobBundle ──────────────────────────────────────────────────

    /// `bytes` as a step's CAS holds them, recorded under `ref_id`.
    fn held(
        b: &mut BlobBundle,
        ref_id: &str,
        bytes: &[u8],
        content_type: Option<String>,
        upstream_name: Option<String>,
    ) {
        b.by_ref.insert(
            ref_id.to_string(),
            Blob {
                blake3: blake3_hex(bytes),
                byte_len: bytes.len() as u64,
                content_type,
                upstream_name,
                held: Held::InStore {
                    step: "gmail/ingest".into(),
                },
                bytes: Some(bytes.to_vec()),
            },
        );
    }

    /// A step writes `<data root>/<group>/<function>/`, so the two
    /// directories above its CAS are the step a page's address names.
    #[test]
    fn a_cas_is_named_by_the_step_whose_tree_holds_it() {
        assert_eq!(
            step_of(Path::new("/root/gmail/ingest/blobs.sqlite")),
            "gmail/ingest"
        );
    }

    /// Every hash the CAS holds comes back with its stored type, and a
    /// hash it lacks is simply absent.
    #[tokio::test(flavor = "multi_thread")]
    async fn describe_many_answers_only_what_is_held() {
        let d = tempdir().unwrap();
        let cas = BlobCas::open(&d.path().join("blobs.sqlite")).await.unwrap();
        let png = cas
            .put(b"\x89PNG\r\n\x1a\n", Some("application/octet-stream"))
            .await
            .unwrap();
        let text = cas.put(b"tea", None).await.unwrap();
        let absent = blake3_hex(b"earl grey");
        let got = cas.describe_many(&[&png, &text, &absent]).await.unwrap();
        cas.close().await;
        assert_eq!(got.len(), 2);
        assert_eq!(got[&png].content_type.as_deref(), Some("image/png"));
        assert_eq!(got[&text].byte_len, 3);
        assert!(!got.contains_key(&absent));
    }

    /// Bytes a CAS holds are linked at their address.
    #[tokio::test(flavor = "multi_thread")]
    async fn stored_bytes_are_linked_at_their_address() {
        let d = tempdir().unwrap();
        let tree = d.path().join("gmail").join("ingest");
        std::fs::create_dir_all(&tree).unwrap();
        let cas = BlobCas::open(&tree.join("blobs.sqlite")).await.unwrap();
        let hash = cas
            .put(b"\x89PNG\r\n\x1a\n", Some("image/png"))
            .await
            .unwrap();
        let mut b = BlobBundle::new();
        b.add_stored(
            "kept",
            cas.step(),
            cas.describe(&hash).await.unwrap().unwrap(),
            Some("kitten.png".into()),
        );
        cas.close().await;
        assert_eq!(
            b.href_for("kept").as_deref(),
            Some(format!("/data/gmail/ingest/blob/{hash}").as_str())
        );
        assert_eq!(b.href_for("absent"), None);
    }

    /// A part of a stored message is linked inside it, by the message's
    /// key; a part of a part
    /// has no message to be linked in, so it is not recorded.
    #[test]
    fn a_part_is_linked_inside_its_stored_message() {
        let message = blake3_hex(b"From: data@enterprise.example");
        let part = Described {
            blake3: blake3_hex(b"\x89PNG\r\n\x1a\n"),
            byte_len: 8,
            content_type: Some("image/png".into()),
        };
        let mut emls = BlobBundle::new();
        emls.add_stored(
            "eml",
            "gmail/ingest",
            Described {
                blake3: message.clone(),
                byte_len: 29,
                content_type: Some("message/rfc822".into()),
            },
            None,
        );
        let mut b = BlobBundle::new();
        let key = ("email_blobs", "M1");
        assert!(b.add_part("p", emls.get("eml").unwrap(), key, part.clone(), None));
        let inner = b.get("p").unwrap().clone();
        assert!(!b.add_part("q", &inner, key, part.clone(), None));
        assert_eq!(
            b.href_for("p").as_deref(),
            Some(format!("/data/gmail/ingest/ref/email_blobs/M1/part/{}", part.blake3).as_str())
        );
        assert_eq!(b.href_for("q"), None);
    }

    /// A generated ChatGPT image arrives as `image/*` with no name; its
    /// file had no extension.
    #[test]
    fn bytes_of_a_vague_type_are_named_by_their_magic() {
        let blob = |bytes: &[u8]| Blob {
            blake3: "ab".repeat(32),
            byte_len: bytes.len() as u64,
            content_type: Some("image/*".into()),
            upstream_name: None,
            held: Held::InStore {
                step: "chatgpt/ingest".into(),
            },
            bytes: Some(bytes.to_vec()),
        };
        assert!(blob(b"\x89PNG\r\n\x1a\n")
            .rendered_filename()
            .ends_with(".png"));
        assert!(blob(b"RIFF0000WEBPVP8")
            .rendered_filename()
            .ends_with(".webp"));
        assert!(!blob(b"plain").rendered_filename().contains('.'));
    }

    /// `text/calendar` was simply missing from the extension table, so
    /// an inline invite part derived no extension at all.
    #[test]
    fn calendar_content_type_yields_ics() {
        assert_eq!(
            extension_for_content_type(Some("text/calendar; method=REQUEST")).as_deref(),
            Some("ics")
        );
    }

    /// The shape that produced byte-identical `blobs/<stem>` +
    /// `blobs/<stem>.ics` pairs: one payload reaching the bundle under
    /// two refs whose metadata derives different extensions.
    #[test]
    fn identical_bytes_under_two_refs_resolve_to_one_name() {
        const BYTES: &[u8] = b"one payload, two refs";
        let mut b = BlobBundle::new();
        // An inline MIME part whose type maps to no extension, with no
        // upstream filename to fall back to: a bare hex stem.
        held(
            &mut b,
            "inline:x",
            BYTES,
            Some("application/x-thing".into()),
            None,
        );
        // The same bytes again as a named attachment part.
        held(&mut b, "att:x", BYTES, None, Some("report.pdf".into()));
        let inline = b.filename_for("inline:x").unwrap();
        let att = b.filename_for("att:x").unwrap();
        assert_eq!(inline, att, "one payload, one name");
        assert!(att.ends_with(".pdf"), "keeps the usable extension: {att}");
    }

    /// The winner must not come from `HashMap` iteration order, or the
    /// rendered tree differs run to run.
    #[test]
    fn resolved_name_is_deterministic_across_insertion_orders() {
        const BYTES: &[u8] = b"same-payload-either-way";
        let build = |flip: bool| {
            let mut b = BlobBundle::new();
            let refs: [(&str, Option<String>, Option<String>); 3] = [
                ("a", Some("application/octet-stream".into()), None),
                ("b", None, Some("report.pdf".into())),
                ("c", None, Some("report.zip".into())),
            ];
            let order: Vec<usize> = if flip { vec![2, 1, 0] } else { vec![0, 1, 2] };
            for i in order {
                let (r, ct, name) = &refs[i];
                held(&mut b, r, BYTES, ct.clone(), name.clone());
            }
            b
        };
        let fwd = build(false);
        let rev = build(true);
        for r in ["a", "b", "c"] {
            assert_eq!(fwd.filename_for(r), rev.filename_for(r), "ref {r}");
            assert_eq!(fwd.filename_for("a"), fwd.filename_for(r), "ref {r}");
        }
        // `.pdf` < `.zip` lexicographically, and both beat the bare stem
        // `application/octet-stream` alone would give.
        assert!(fwd.filename_for("a").unwrap().ends_with(".pdf"));
    }

    /// One read serves every key: each gets the refs it named and nothing
    /// else, a ref two keys share reaches both, and a projection reading
    /// the refs twice gets the list in both places.
    #[tokio::test(flavor = "multi_thread")]
    async fn bundle_load_many_round_trips_through_cas() {
        let d = tempdir().unwrap();
        let cas_path = d.path().join("blobs.sqlite");
        let cas = BlobCas::open(&cas_path).await.unwrap();
        // CAS side: stash two blobs.
        let h1 = cas.put(b"alpha", Some("image/png")).await.unwrap();
        let h2 = cas.put(b"beta", Some("application/pdf")).await.unwrap();
        // Refs side: an inline mini edge table mimicking a per-provider
        // attachments table, with (ref_id, blake3, content_type,
        // upstream_name) columns.
        let refs_path = d.path().join("refs.sqlite");
        let opts = sqlx::sqlite::SqliteConnectOptions::from_str(&format!(
            "sqlite://{}",
            refs_path.display()
        ))
        .unwrap()
        .create_if_missing(true);
        let refs_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await
            .unwrap();
        test_sql!(
            "CREATE TABLE attachments (
                file_id TEXT PRIMARY KEY,
                blake3 TEXT NOT NULL,
                upstream_name TEXT
            )"
        )
        .query()
        .execute(&refs_pool)
        .await
        .unwrap();
        let gone = blake3_hex(b"gone");
        for (ref_id, blake3, name) in [
            ("a", h1.as_str(), Some("alpha.png")),
            ("b", h2.as_str(), Some("beta.pdf")),
            ("lost", gone.as_str(), None),
        ] {
            test_sql!("INSERT INTO attachments (file_id, blake3, upstream_name) VALUES (?, ?, ?)")
                .query()
                .bind(ref_id)
                .bind(blake3)
                .bind(name)
                .execute(&refs_pool)
                .await
                .unwrap();
        }

        // The refs read twice, as email's UNION ALL has it: each gets the
        // whole list.
        let projection = "SELECT file_id AS ref_id, blake3, NULL AS content_type, upstream_name \
               FROM attachments WHERE file_id IN (SELECT value FROM json_each(?)) AND file_id = 'a' \
             UNION ALL \
             SELECT file_id AS ref_id, blake3, NULL AS content_type, upstream_name \
               FROM attachments WHERE file_id IN (SELECT value FROM json_each(?)) AND file_id <> 'a'";
        let bundles = BlobBundle::load_many(
            &refs_pool,
            Some(&cas),
            projection,
            [
                ("one", vec!["a", "b", "missing", "lost"]),
                ("two", vec!["b"]),
                ("absent", vec!["missing"]),
                ("none", vec![]),
            ],
        )
        .await
        .unwrap();
        let one = &bundles["one"];
        assert_eq!(one.len(), 2);
        let a = one.get("a").expect("a present");
        assert_eq!(a.bytes, None, "the bytes stay in the CAS");
        assert_eq!(a.byte_len, 5);
        assert_eq!(
            a.held,
            Held::InStore {
                step: cas.step().to_string()
            }
        );
        // content_type comes from CAS when projection doesn't supply it
        assert_eq!(a.content_type.as_deref(), Some("image/png"));
        assert_eq!(a.upstream_name.as_deref(), Some("alpha.png"));
        assert!(one.get("missing").is_none());
        assert!(
            !one.is_missing("missing"),
            "no edge: never fetched, not lost"
        );
        assert!(one.is_missing("lost"), "an edge naming bytes the CAS lacks");
        assert!(!one.is_missing("a"));
        assert_eq!(
            bundles["two"].get("b").map(|b| b.blake3.as_str()),
            Some(h2.as_str()),
            "a ref two keys name reaches both"
        );
        assert!(bundles["absent"].is_empty(), "named refs, found none");
        assert!(
            !bundles.contains_key("none"),
            "a key that names no ref gets no bundle"
        );

        let with_bytes = BlobBundle::load_many_with_bytes(
            &refs_pool,
            Some(&cas),
            projection,
            [("k", vec!["a"])],
        )
        .await
        .unwrap();
        assert_eq!(
            with_bytes["k"].get("a").and_then(|b| b.bytes.as_deref()),
            Some(&b"alpha"[..]),
            "a render that reads the bytes gets them"
        );

        let no_cas = BlobBundle::load_many(&refs_pool, None, projection, [("one", vec!["a"])])
            .await
            .unwrap();
        assert!(
            no_cas["one"].is_missing("a"),
            "no CAS at all: every held ref is lost"
        );
        refs_pool.close().await;
        cas.close().await;
    }

    struct WidgetBlob {
        id: String,
        owner: String,
        blake3: Option<String>,
    }

    impl crate::bulk::BulkUpsertable for WidgetBlob {
        const TABLE: &'static str = "widget_blobs";
        const TYPED_COLUMNS: &'static [&'static str] = &["owner", "blake3"];
        const PAYLOAD_COLUMN: Option<&'static str> = None;
        fn id(&self) -> &str {
            &self.id
        }
        fn bind_into<'q>(
            &'q self,
            q: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
        ) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
            q.bind(&self.id).bind(&self.owner).bind(&self.blake3)
        }
    }

    async fn flush_widget_blobs(
        pool: &SqlitePool,
        cas: &BlobCas,
        acc: &CasEdgeAccumulator,
    ) -> HashMap<String, String> {
        acc.flush(
            pool,
            cas,
            &datalib_time::IsoOffsetTimestamp::now_local(),
            |owner, ref_id, blake3| WidgetBlob {
                id: format!("{owner}#{ref_id}"),
                owner: owner.to_string(),
                blake3: blake3.map(String::from),
            },
        )
        .await
        .unwrap()
    }

    /// What a seal publishes is a key: a store's edge tables are found by
    /// their check and their index, and an edge that holds its bytes makes `(edge, ref)`
    /// answer them through the blob store's own reader; one
    /// without bytes answers nothing; a second sync moves nothing, and
    /// bytes replaced under the same ref move the key.
    #[tokio::test]
    async fn a_held_edge_becomes_a_key_the_store_answers() {
        let dir = tempdir().unwrap();
        let raw = crate::doltlite_raw::open(
            &dir.path().join("x.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS file_edges \
               (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, name TEXT NOT NULL, blake3 TEXT NULL, \
               CHECK (blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX IF NOT EXISTS file_edges_by_name ON file_edges(name, blake3)",
            ],
        )
        .await
        .unwrap();
        for look_alike in [
            "CREATE TABLE not_an_edge (id TEXT PRIMARY KEY, a TEXT, b TEXT, blake3 TEXT)",
            "CREATE TABLE kinds (id TEXT PRIMARY KEY, owner_id TEXT, name TEXT, blake3 TEXT)",
            "CREATE INDEX kinds_by_name ON kinds(name, blake3)",
            // An older store's Garmin activity files: the check, no index.
            "CREATE TABLE activity_files (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, \
             name TEXT NOT NULL, blake3 TEXT NULL, CHECK (blake3 IS NULL OR length(blake3) = 64))",
            "CREATE INDEX activity_files_by_owner_id ON activity_files(owner_id)",
        ] {
            Sql::dynamic(test_sql_id!(), look_alike)
                .query()
                .execute(&raw)
                .await
                .unwrap();
        }
        let edges = edges_of(&raw).await.unwrap();
        assert_eq!(
            edges,
            [Edge {
                table: "file_edges".into()
            }],
            "the edge table, by its check and its index; no look-alike"
        );
        let cas_path = dir.path().join(datalib_blob_store::BLOBS_DB);
        let cas = BlobCas::open(&cas_path).await.unwrap();
        let tea = cas.put(b"tea", Some("text/plain")).await.unwrap();
        for (id, file, blake3) in [("m1#F1", "F1", Some(&tea)), ("m2#F2", "F2", None)] {
            test_sql!("INSERT INTO file_edges (id, owner_id, name, blake3) VALUES (?, 'm', ?, ?)")
                .query()
                .bind(id)
                .bind(file)
                .bind(blake3)
                .execute(&raw)
                .await
                .unwrap();
        }
        assert_eq!(
            sync_refs(&raw, cas.pool(), &edges, Since::Everything)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sync_refs(&raw, cas.pool(), &edges, Since::Everything)
                .await
                .unwrap(),
            0
        );
        let read = |r: &'static str| datalib_blob_store::read_ref(&cas_path, "file_edges", r, None);
        assert_eq!(
            read("F1").await.unwrap().map(|s| s.bytes),
            Some(b"tea".to_vec())
        );
        assert_eq!(read("F2").await.unwrap(), None);

        let coffee = cas.put(b"coffee", Some("text/plain")).await.unwrap();
        test_sql!("UPDATE file_edges SET blake3 = ? WHERE name = 'F1'")
            .query()
            .bind(&coffee)
            .execute(&raw)
            .await
            .unwrap();
        assert_eq!(
            sync_refs(&raw, cas.pool(), &edges, Since::Everything)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            read("F1").await.unwrap().map(|s| s.bytes),
            Some(b"coffee".to_vec())
        );
        cas.close().await;
        raw.close().await;
    }

    /// A forgotten key goes, and its bytes with it unless another key
    /// still holds them.
    #[tokio::test]
    async fn a_forgotten_key_takes_bytes_no_other_key_holds() {
        let dir = tempdir().unwrap();
        let cas_path = dir.path().join(datalib_blob_store::BLOBS_DB);
        let cas = BlobCas::open(&cas_path).await.unwrap();
        let tea = cas.put(b"tea", None).await.unwrap();
        let coffee = cas.put(b"coffee", None).await.unwrap();
        for (r, blake3) in [("T1", &tea), ("C1", &coffee), ("C2", &coffee)] {
            test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES ('e', ?, ?)")
                .query()
                .bind(r)
                .bind(blake3)
                .execute(cas.pool())
                .await
                .unwrap();
        }
        let unneeded = |key: &str, blake3: &str| Unneeded {
            edge: "e".into(),
            key: key.into(),
            blake3: blake3.into(),
        };
        let gone = forget(cas.pool(), &[unneeded("T1", &tea), unneeded("C1", &coffee)])
            .await
            .unwrap();
        assert_eq!(gone, 1, "tea; C2 still holds coffee");
        assert!(cas.get(&tea).await.unwrap().is_none());
        assert!(cas.get(&coffee).await.unwrap().is_some());
        let read = |r: &'static str| datalib_blob_store::read_ref(&cas_path, "e", r, None);
        assert_eq!(read("T1").await.unwrap(), None);
        assert_eq!(read("C1").await.unwrap(), None);
        assert!(read("C2").await.unwrap().is_some());
        cas.close().await;
    }

    /// A ref an older build wrote and a migration renamed stayed a key,
    /// still answering the bytes it held: Drive's `native.json.gz` named
    /// every file's JSON and answered one of them after rung 3 renamed
    /// the parts. The pass over every edge drops a key no row of its edge
    /// names, and leaves an edge it does not read alone.
    #[tokio::test]
    async fn a_ref_no_edge_names_is_no_longer_a_key() {
        let dir = tempdir().unwrap();
        let raw = crate::doltlite_raw::open(
            &dir.path().join("x.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS file_edges \
               (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, name TEXT NOT NULL, blake3 TEXT NULL, \
               CHECK (blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX IF NOT EXISTS file_edges_by_name ON file_edges(name, blake3)",
            ],
        )
        .await
        .unwrap();
        let edges = edges_of(&raw).await.unwrap();
        let cas_path = dir.path().join(datalib_blob_store::BLOBS_DB);
        let cas = BlobCas::open(&cas_path).await.unwrap();
        let tea = cas.put(b"tea", Some("text/plain")).await.unwrap();
        for (id, file) in [("m1#old", "old"), ("m2#kept", "kept"), ("m3#zz", "zz")] {
            test_sql!("INSERT INTO file_edges (id, owner_id, name, blake3) VALUES (?, 'm', ?, ?)")
                .query()
                .bind(id)
                .bind(file)
                .bind(&tea)
                .execute(&raw)
                .await
                .unwrap();
        }
        test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES ('another_edge', 'old', ?)")
            .query()
            .bind(&tea)
            .execute(cas.pool())
            .await
            .unwrap();
        sync_refs(&raw, cas.pool(), &edges, Since::Everything)
            .await
            .unwrap();
        for change in [
            test_sql!("UPDATE file_edges SET id = 'm1#new', name = 'new' WHERE name = 'old'"),
            test_sql!("DELETE FROM file_edges WHERE name = 'zz'"),
        ] {
            change.query().execute(&raw).await.unwrap();
        }
        assert_eq!(
            sync_refs(&raw, cas.pool(), &edges, Since::Everything)
                .await
                .unwrap(),
            3,
            "one key written, two dropped"
        );
        let keys: Vec<(String, String)> =
            test_sql!("SELECT edge, ref FROM refs ORDER BY edge, ref")
                .query_as()
                .fetch_all(cas.pool())
                .await
                .unwrap();
        let key = |e: &str, r: &str| (e.to_string(), r.to_string());
        assert_eq!(
            keys,
            [
                key("another_edge", "old"),
                key("file_edges", "kept"),
                key("file_edges", "new")
            ]
        );
        cas.close().await;
        raw.close().await;
    }

    /// A record deleted, or read again under another id, left its old key
    /// answering until the next build's `--prepare`. A seal drops a key
    /// whose last row went, and keeps one another row still names.
    #[tokio::test]
    async fn a_seal_drops_the_keys_it_left_no_row_naming() {
        let dir = tempdir().unwrap();
        let raw = crate::doltlite_raw::open(
            &dir.path().join("x.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS file_edges \
               (id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, name TEXT NOT NULL, blake3 TEXT NULL, \
               CHECK (blake3 IS NULL OR length(blake3) = 64))",
                "CREATE INDEX IF NOT EXISTS file_edges_by_name ON file_edges(name, blake3)",
            ],
        )
        .await
        .unwrap();
        let edges = edges_of(&raw).await.unwrap();
        let cas_path = dir.path().join(datalib_blob_store::BLOBS_DB);
        let cas = BlobCas::open(&cas_path).await.unwrap();
        let tea = cas.put(b"tea", Some("text/plain")).await.unwrap();
        for (id, file) in [
            ("1", "gone"),
            ("2", "moved"),
            ("3", "shared"),
            ("4", "shared"),
        ] {
            test_sql!("INSERT INTO file_edges (id, owner_id, name, blake3) VALUES (?, 'm', ?, ?)")
                .query()
                .bind(id)
                .bind(file)
                .bind(&tea)
                .execute(&raw)
                .await
                .unwrap();
        }
        let from = crate::doltlite_raw::commit_run(&raw, "first")
            .await
            .unwrap();
        sync_refs(&raw, cas.pool(), &edges, Since::Everything)
            .await
            .unwrap();
        for change in [
            test_sql!("DELETE FROM file_edges WHERE id IN ('1', '3')"),
            test_sql!("UPDATE file_edges SET name = 'renamed' WHERE id = '2'"),
        ] {
            change.query().execute(&raw).await.unwrap();
        }
        let to = crate::doltlite_raw::commit_run(&raw, "second")
            .await
            .unwrap();
        let since = Since::Between {
            from: from.as_deref().unwrap(),
            to: to.as_deref().unwrap(),
        };
        sync_refs(&raw, cas.pool(), &edges, since).await.unwrap();
        let keys: Vec<String> = test_sql!("SELECT ref FROM refs ORDER BY ref")
            .query_scalar()
            .fetch_all(cas.pool())
            .await
            .unwrap();
        assert_eq!(keys, ["renamed", "shared"]);
        cas.close().await;
        raw.close().await;
    }

    async fn widget_store(dir: &Path) -> SqlitePool {
        crate::doltlite_raw::open(
            &dir.join("x.doltlite_db"),
            &[
                "CREATE TABLE IF NOT EXISTS widget_blobs \
                 (id TEXT PRIMARY KEY, owner TEXT, blake3 TEXT)",
                &crate::doltlite_raw::bookkeeping_ddl_for("widget_blobs"),
            ],
        )
        .await
        .unwrap()
    }

    /// Every edge to one file gets the key the CAS stored its bytes
    /// under: a second record in the same flush, and one in a later
    /// flush that knows the key from the first.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_ref_met_again_gets_the_key_the_cas_chose() {
        let d = tempdir().unwrap();
        let pool = widget_store(d.path()).await;
        let cas = BlobCas::open(&d.path().join("blobs.sqlite")).await.unwrap();

        let mut acc = CasEdgeAccumulator::new();
        acc.add_fetched("w1", "f", b"bytes".to_vec(), None);
        acc.add_again("w2", "f");
        let stored = flush_widget_blobs(&pool, &cas, &acc).await;
        assert_eq!(stored["f"], blake3_hex(b"bytes"));

        let mut acc = CasEdgeAccumulator::new();
        acc.add_known("w3", "f", stored["f"].clone());
        flush_widget_blobs(&pool, &cas, &acc).await;

        let edges: Vec<Option<String>> = test_sql!("SELECT blake3 FROM widget_blobs ORDER BY id")
            .query_scalar()
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(edges, vec![Some(stored["f"].clone()); 3]);
        cas.close().await;
        pool.close().await;
    }

    async fn fetch_problem(pool: &SqlitePool, id: &str) -> String {
        test_sql!("SELECT severity FROM problems WHERE scope_key = ?")
            .query_scalar()
            .bind(format!("widget_blobs:{id}"))
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// A blob that never landed is an error; one that landed on an earlier
    /// flush and failed now is stale, a warning, and keeps the
    /// bytes it had. The flush used to stamp every edge fetched before
    /// recording its failure, so both read as warnings; and then wrote the
    /// failed edge's NULL over the stored hash.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_blob_is_an_error_until_it_has_landed_once() {
        let d = tempdir().unwrap();
        let pool = widget_store(d.path()).await;
        let cas = BlobCas::open(&d.path().join("blobs.sqlite")).await.unwrap();

        let mut acc = CasEdgeAccumulator::new();
        acc.add_failed("w1", "never", "HTTP 500");
        acc.add_fetched("w1", "landed", b"bytes".to_vec(), None);
        flush_widget_blobs(&pool, &cas, &acc).await;
        assert_eq!(fetch_problem(&pool, "w1#never").await, "error");

        let mut acc = CasEdgeAccumulator::new();
        acc.add_failed("w1", "landed", "HTTP 500");
        flush_widget_blobs(&pool, &cas, &acc).await;
        assert_eq!(fetch_problem(&pool, "w1#landed").await, "warning");
        let kept: Option<String> =
            test_sql!("SELECT blake3 FROM widget_blobs WHERE id = 'w1#landed'")
                .query_scalar()
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            kept,
            Some(blake3_hex(b"bytes")),
            "a failed read keeps the edge on the bytes it already had"
        );

        cas.close().await;
        pool.close().await;
    }
}
