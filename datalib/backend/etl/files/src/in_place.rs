//! A folder that is indexed where it is: the files stay the person's own,
//! and the store keeps what each one is, by the hash of its bytes, and the
//! paths that name it. `README.md` §"A folder indexed in place".

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{load_blake3_index, BlobCas, CasEdgeRow, CasInsert, Unneeded};
use datalib_etl::bulk::{bulk_upsert_entity_in_tx, bulk_upsert_first_seen_in_tx, BulkUpsertable};
use datalib_etl::doltlite_raw::bookkeeping_ddl_for;
use datalib_etl::entity_store::CasEntityStore;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::{catching_panics, RunProblems};
use datalib_source_common::WhenDeletedUpstream;
use datalib_sql::{sql_id, Sql};
use datalib_time::IsoOffsetTimestamp;
use sqlx::query::Query;
use sqlx::sqlite::SqliteArguments;
use sqlx::{Sqlite, SqlitePool, Transaction};

use crate::deleted_files;
use crate::file_changes_scan::{self, ListedFile, ReadFile, ScanOptions};
use crate::fingerprint_cache::FingerprintCache;
use crate::fswalk;

/// Files written in one transaction. A scan commits at its end, so this
/// bounds memory and nothing else.
const BATCH_FILES: usize = 2_000;
/// The bytes of a batch's kept copies, over which it is written early.
const BATCH_COPY_BYTES: usize = 64 * 1024 * 1024;

/// The tables a source indexed in place has beside the one its contents
/// are in, all named from one prefix ([`in_place_tables!`](crate::in_place_tables)).
#[derive(Debug, Clone, Copy)]
pub struct Tables {
    /// Each file in the folder: its path and the hash of its bytes.
    pub paths: &'static str,
    pub paths_by_blake3: &'static str,
    /// One row: the folder the last scan read.
    pub scan_meta: &'static str,
    /// Each file that has gone from the folder and is kept.
    pub deleted: &'static str,
    pub deleted_by_blake3: &'static str,
    /// The files whose bytes are in the source's own blob store.
    pub copies: &'static str,
    pub copies_by_name: &'static str,
}

#[macro_export]
macro_rules! in_place_tables {
    ($prefix:literal) => {
        $crate::in_place::Tables {
            paths: concat!($prefix, "_paths"),
            paths_by_blake3: concat!("idx_", $prefix, "_paths_blake3"),
            scan_meta: concat!($prefix, "_scan_meta"),
            deleted: concat!($prefix, "_deleted_files"),
            deleted_by_blake3: concat!("idx_", $prefix, "_deleted_files_blake3"),
            copies: concat!($prefix, "_copies"),
            copies_by_name: concat!($prefix, "_copies_by_name"),
        }
    };
}

/// A source whose files stay where they are.
pub trait InPlace: Send + Sync + 'static {
    const TABLES: Tables;
    /// What a kept copy is served as.
    const CONTENT_TYPE: &'static str;
    /// About how many bytes of files are read together, on every core. Zero
    /// reads one file at a time, for a parser whose memory a file's size
    /// does not bound.
    const BYTES_AT_ONCE: u64;
    /// What the source keeps of one file, by the hash of its bytes
    /// (`ID_COLUMN` is `blake3`), however many paths name it.
    type Content: BulkUpsertable + Send;
}

/// A file in the folder.
#[derive(Debug, Clone)]
pub struct PathRow<S> {
    /// Its path under the folder, slash-separated.
    pub id: String,
    pub blake3: String,
    source: PhantomData<fn() -> S>,
}

struct ScanMetaRow<S> {
    id: String,
    root: String,
    source: PhantomData<fn() -> S>,
}

struct DeletedRow<S> {
    id: String,
    blake3: String,
    deleted_at_utc: String,
    tz_offset: String,
    source: PhantomData<fn() -> S>,
}

struct CopyRow<S> {
    id: String,
    blake3: String,
    source: PhantomData<fn() -> S>,
}

impl<S: InPlace> PathRow<S> {
    pub fn new(path: &str, blake3: &str) -> Self {
        PathRow {
            id: path.to_string(),
            blake3: blake3.to_string(),
            source: PhantomData,
        }
    }
}

impl<S: InPlace> CopyRow<S> {
    fn new(blake3: &str) -> Self {
        CopyRow {
            id: Self::pk_recipe(blake3, blake3),
            blake3: blake3.to_string(),
            source: PhantomData,
        }
    }
}

type Bound<'q> = Query<'q, Sqlite, SqliteArguments>;

impl<S: InPlace> BulkUpsertable for PathRow<S> {
    const TABLE: &'static str = S::TABLES.paths;
    const TYPED_COLUMNS: &'static [&'static str] = &["blake3"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.id
    }
    fn bind_into<'q>(&'q self, q: Bound<'q>) -> Bound<'q> {
        q.bind(&self.id).bind(&self.blake3)
    }
}

impl<S: InPlace> BulkUpsertable for ScanMetaRow<S> {
    const TABLE: &'static str = S::TABLES.scan_meta;
    const TYPED_COLUMNS: &'static [&'static str] = &["root"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.id
    }
    fn bind_into<'q>(&'q self, q: Bound<'q>) -> Bound<'q> {
        q.bind(&self.id).bind(&self.root)
    }
}

impl<S: InPlace> BulkUpsertable for DeletedRow<S> {
    const TABLE: &'static str = S::TABLES.deleted;
    const TYPED_COLUMNS: &'static [&'static str] = &["blake3", "deleted_at_utc", "tz_offset"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.id
    }
    fn bind_into<'q>(&'q self, q: Bound<'q>) -> Bound<'q> {
        q.bind(&self.id)
            .bind(&self.blake3)
            .bind(&self.deleted_at_utc)
            .bind(&self.tz_offset)
    }
}

impl<S: InPlace> BulkUpsertable for CopyRow<S> {
    const TABLE: &'static str = S::TABLES.copies;
    const TYPED_COLUMNS: &'static [&'static str] = &["owner_id", "name", "blake3"];
    const PAYLOAD_COLUMN: Option<&'static str> = None;
    fn id(&self) -> &str {
        &self.id
    }
    fn bind_into<'q>(&'q self, q: Bound<'q>) -> Bound<'q> {
        q.bind(&self.id)
            .bind(&self.blake3)
            .bind(&self.blake3)
            .bind(&self.blake3)
    }
}

impl<S: InPlace> CasEdgeRow for CopyRow<S> {
    const BY_OWNER_ID: Option<&'static str> = None;
    const BY_NAME: &'static str = S::TABLES.copies_by_name;
}

/// The DDL of every table here, with their sidecars and indexes. A source
/// adds its contents' own.
pub fn ddl<S: InPlace>() -> Vec<String> {
    let t = S::TABLES;
    let mut out = vec![
        format!(
            "CREATE TABLE IF NOT EXISTS {} (
    id     TEXT PRIMARY KEY,
    blake3 TEXT NOT NULL
)",
            t.paths
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {} (
    id   TEXT PRIMARY KEY,
    root TEXT NOT NULL
)",
            t.scan_meta
        ),
        deleted_files::ddl(t.deleted),
        bookkeeping_ddl_for(t.paths),
        bookkeeping_ddl_for(t.scan_meta),
        format!(
            "CREATE INDEX IF NOT EXISTS {} ON {} (blake3)",
            t.paths_by_blake3, t.paths
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS {} ON {} (blake3)",
            t.deleted_by_blake3, t.deleted
        ),
    ];
    out.extend(CopyRow::<S>::all_ddl());
    out
}

/// The folder to scan, and how.
pub struct Folder {
    /// The source's group id, which the scanned folder is recorded under.
    pub source_id: String,
    pub root: PathBuf,
    pub ignore: Vec<String>,
    pub max_bytes: Option<u64>,
    pub when_deleted: WhenDeletedUpstream,
    pub cache: FingerprintCache,
    pub progress: Progress,
}

#[derive(Debug, Default, Clone)]
pub struct Summary {
    pub files: usize,
    /// Files whose bytes were read and hashed.
    pub hashed: usize,
    /// Files the host cache vouched for by their stat.
    pub reused: usize,
    /// Distinct contents this scan met for the first time.
    pub new_contents: usize,
    pub too_large: usize,
    /// Contents no path names any more, deleted here.
    pub contents_removed: usize,
    /// Files gone from the folder and kept, whenever they went.
    pub kept_deleted: usize,
    pub errors: usize,
    /// Copies nothing names any more, for `Sealer::forget_once_sealed`.
    pub unneeded: Vec<Unneeded>,
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "files={} new={} hashed={} reused={} too_large={} removed={} kept_deleted_upstream={} errors={}",
            self.files,
            self.new_contents,
            self.hashed,
            self.reused,
            self.too_large,
            self.contents_removed,
            self.kept_deleted,
            self.errors,
        )
    }
}

struct Prev {
    paths: HashMap<String, String>,
    contents: HashSet<String>,
    copies: HashSet<String>,
}

struct Batch<S: InPlace> {
    contents: Vec<S::Content>,
    paths: Vec<PathRow<S>>,
    copies: Vec<(CopyRow<S>, Vec<u8>)>,
    copy_bytes: usize,
}

impl<S: InPlace> Batch<S> {
    fn new() -> Self {
        Batch {
            contents: Vec::new(),
            paths: Vec::new(),
            copies: Vec::new(),
            copy_bytes: 0,
        }
    }

    fn is_full(&self) -> bool {
        self.paths.len() >= BATCH_FILES || self.copy_bytes >= BATCH_COPY_BYTES
    }

    /// The bytes first, so a row never names a copy that is not there.
    async fn write(
        self,
        pool: &SqlitePool,
        cas: Option<&BlobCas>,
        now: &IsoOffsetTimestamp,
    ) -> Result<()> {
        let mut tx = pool.begin().await.context("begin a batch of files")?;
        if let Some(cas) = cas {
            let bytes = self.copies.iter().map(|(row, bytes)| CasInsert {
                id: row.blake3.as_str(),
                bytes: bytes.as_slice(),
                content_type: Some(S::CONTENT_TYPE),
            });
            cas.put_many(bytes.collect()).await?;
            let rows: Vec<_> = self.copies.into_iter().map(|(row, _)| row).collect();
            bulk_upsert_entity_in_tx(&mut tx, &rows).await?;
        }
        bulk_upsert_first_seen_in_tx(&mut tx, &self.contents, now)
            .await
            .context("write contents")?;
        bulk_upsert_first_seen_in_tx(&mut tx, &self.paths, now)
            .await
            .context("write paths")?;
        tx.commit().await.context("commit a batch of files")
    }
}

/// Bring the store up to what the folder holds now. `read` makes a file's
/// row from its bytes, once for each distinct content; one that fails, or
/// panics, costs that file alone and is tried again next scan.
pub async fn scan<S: InPlace>(
    store: &CasEntityStore,
    folder: &Folder,
    found: &RunProblems,
    accept: impl Fn(&Path) -> bool + Sync,
    read: impl Fn(&Path, &[u8]) -> Result<S::Content> + Sync,
) -> Result<Summary> {
    let mut summary = Summary::default();
    let now = found.now().clone();
    let pool = store.pool();
    let cas = folder.when_deleted.keeps().then(|| store.cas());
    let prev = load_prev::<S>(pool).await?;
    // Written before the walk, so a reader can find the folder even after
    // a scan that stopped.
    write_scan_meta::<S>(pool, folder, &now).await?;

    let scan = file_changes_scan::list(
        &folder.cache,
        &folder.root,
        &ScanOptions {
            ignore: folder.ignore.clone(),
            max_bytes: folder.max_bytes,
            progress: folder.progress.clone(),
            ..Default::default()
        },
        accept,
    )
    .await?;
    summary.errors += scan.errors.len();
    scan.report_problems(found, "files");
    summary.files = scan.files.len();
    summary.too_large = scan.over_max_bytes.len();
    folder.progress.set_length(Some(scan.files.len() as u64));
    let name = file_changes_scan::file_name(&folder.root);
    folder.progress.set_message(&format!("reading {name}"));

    let mut contents = prev.contents;
    let mut copies = prev.copies;
    let mut batch = Batch::<S>::new();
    // Paths whose row says something the file no longer is.
    let mut unread: Vec<String> = Vec::new();

    let files: Vec<&ListedFile> = scan.files.iter().collect();
    // The cache knowing a file does not say that this store does.
    let size = |f: &ListedFile| f.size as u64;
    for files in file_changes_scan::batches_of_bytes(&files, S::BYTES_AT_ONCE, size) {
        let mut to_read = Vec::new();
        for f in files {
            let known = f.known.map(|hash| fswalk::to_hex(&hash));
            match known.is_some() {
                true => summary.reused += 1,
                false => summary.hashed += 1,
            }
            // A hash from the cache only decides whether to look. What is
            // kept of a file is named by the hash of the bytes it was read
            // from.
            let whole =
                |hash: &String| contents.contains(hash) && (cas.is_none() || copies.contains(hash));
            match known.filter(whole) {
                Some(hash) => {
                    folder.progress.inc(1);
                    batch.paths.push(PathRow::new(&f.rel, &hash));
                }
                None => to_read.push(*f),
            }
        }
        let read_one = |f: &ListedFile, file: ReadFile| {
            let hash = fswalk::to_hex(&file.file.blake3);
            let new = !contents.contains(&hash);
            let content = new.then(|| catching_panics(|| read(&f.path, &file.bytes)));
            folder.progress.inc(1);
            (hash, content, cas.is_some().then_some(file.bytes))
        };
        let each = scan.read_each(&to_read, read_one).await?;
        for (f, came) in to_read.into_iter().zip(each) {
            let (hash, content, bytes) = match came {
                Ok(read) => read,
                Err(e) => {
                    summary.errors += 1;
                    found.record_failed(S::TABLES.paths, &f.rel, format!("{e:#}"));
                    // Still there, so its row stays as the last scan wrote it.
                    continue;
                }
            };
            match content {
                // Two files read together can be the same.
                Some(Ok(row)) if !contents.contains(&hash) => {
                    anyhow::ensure!(
                        row.id() == hash,
                        "{} is kept under another hash than its own",
                        f.rel
                    );
                    batch.contents.push(row);
                    contents.insert(hash.clone());
                    summary.new_contents += 1;
                }
                Some(Err(e)) => {
                    summary.errors += 1;
                    found.record_failed(S::TABLES.paths, &f.rel, format!("{e:#}"));
                    unread.push(f.rel.clone());
                    continue;
                }
                _ => {}
            }
            batch.paths.push(PathRow::new(&f.rel, &hash));
            if let Some(bytes) = bytes.filter(|_| copies.insert(hash.clone())) {
                batch.copy_bytes += bytes.len();
                batch.copies.push((CopyRow::new(&hash), bytes));
            }
        }
        if batch.is_full() {
            let full = std::mem::replace(&mut batch, Batch::new());
            full.write(pool, cas, &now).await?;
        }
    }
    batch.write(pool, cas, &now).await?;
    scan.finish().await?;

    // A walk that could not read part of the folder may only have failed
    // to see a path, so nothing it did not see is gone.
    if scan.errors.is_empty() {
        let there: HashSet<&str> = scan
            .files
            .iter()
            .map(|f| f.rel.as_str())
            .chain(scan.present_unread.iter().map(String::as_str))
            .collect();
        let gone: Vec<DeletedRow<S>> = prev
            .paths
            .into_iter()
            .filter(|(path, _)| !there.contains(path.as_str()))
            .map(|(path, blake3)| DeletedRow::new(path, blake3, &now))
            .collect();
        settle::<S>(pool, folder.when_deleted, unread, gone, &mut summary).await?;
    }
    // Every scan tries every file it could not read again, so a problem
    // stands only on a path under an entry the walk could not read.
    found.records_tried_all_but(S::TABLES.paths, scan.unseen());
    Ok(summary)
}

impl<S: InPlace> DeletedRow<S> {
    fn new(id: String, blake3: String, now: &IsoOffsetTimestamp) -> Self {
        let (deleted_at_utc, tz_offset) = now.to_utc_and_offset();
        DeletedRow {
            id,
            blake3,
            deleted_at_utc,
            tz_offset,
            source: PhantomData,
        }
    }
}

// Audited, for every statement below: the names are the `&'static str`s of
// `S::TABLES` and `S::Content::TABLE`, and each value is bound.

async fn load_prev<S: InPlace>(pool: &SqlitePool) -> Result<Prev> {
    let t = S::TABLES;
    let paths: Vec<(String, String)> = Sql::dynamic(
        sql_id!("etl.files.in_place.list_paths"),
        format!("SELECT id, blake3 FROM {}", t.paths),
    )
    .query_as()
    .fetch_all(pool)
    .await
    .context("load the paths of the last scan")?;
    let contents: Vec<String> = Sql::dynamic(
        sql_id!("etl.files.in_place.list_contents"),
        format!("SELECT blake3 FROM {}", S::Content::TABLE),
    )
    .query_scalar()
    .fetch_all(pool)
    .await
    .context("load the contents held")?;
    let copies = load_blake3_index::<CopyRow<S>>(pool).await?;
    Ok(Prev {
        paths: paths.into_iter().collect(),
        contents: contents.into_iter().collect(),
        copies: copies.into_keys().collect(),
    })
}

async fn write_scan_meta<S: InPlace>(
    pool: &SqlitePool,
    folder: &Folder,
    now: &IsoOffsetTimestamp,
) -> Result<()> {
    let row = ScanMetaRow::<S> {
        id: folder.source_id.clone(),
        root: folder.root.to_string_lossy().into_owned(),
        source: PhantomData,
    };
    let mut tx = pool.begin().await.context("begin recording the folder")?;
    bulk_upsert_first_seen_in_tx(&mut tx, std::slice::from_ref(&row), now)
        .await
        .context("record the folder scanned")?;
    tx.commit().await.context("commit the folder scanned")
}

/// Take away the paths that are not there, and what nothing names any
/// more. A file that went is kept where the person asked for that and its
/// bytes are held; one that is in the folder again, at any path, has not
/// gone.
async fn settle<S: InPlace>(
    pool: &SqlitePool,
    when: WhenDeletedUpstream,
    unread: Vec<String>,
    gone: Vec<DeletedRow<S>>,
    summary: &mut Summary,
) -> Result<()> {
    let Tables {
        paths,
        deleted,
        deleted_by_blake3,
        copies,
        paths_by_blake3,
        ..
    } = S::TABLES;
    let contents = S::Content::TABLE;
    let mut tx = pool.begin().await.context("begin settling what is gone")?;
    let ids: Vec<&str> = gone
        .iter()
        .map(|row| row.id.as_str())
        .chain(unread.iter().map(String::as_str))
        .collect();
    let ids = serde_json::to_string(&ids)?;
    for table in [paths.to_string(), format!("{paths}_bookkeeping")] {
        let sql = format!("DELETE FROM {table} WHERE id IN (SELECT value FROM json_each(?))");
        Sql::dynamic(sql_id!("etl.files.in_place.delete_paths_gone"), sql)
            .query()
            .bind(&ids)
            .execute(&mut *tx)
            .await
            .with_context(|| format!("delete the paths gone from {table}"))?;
    }

    if when.keeps() {
        bulk_upsert_entity_in_tx(&mut tx, &gone).await?;
        let back = format!(
            "DELETE FROM {deleted} WHERE id IN (SELECT id FROM {paths}) \
                OR blake3 IN (SELECT blake3 FROM {paths}) \
                OR blake3 NOT IN (SELECT name FROM {copies})"
        );
        run(
            &mut tx,
            Sql::dynamic(sql_id!("etl.files.in_place.delete_files_back"), back),
        )
        .await?;
    } else {
        let all = format!("DELETE FROM {deleted}");
        run(
            &mut tx,
            Sql::dynamic(sql_id!("etl.files.in_place.delete_kept_files"), all),
        )
        .await?;
    }
    let kept: i64 = Sql::dynamic(
        sql_id!("etl.files.in_place.count_kept_files"),
        format!("SELECT count(*) FROM {deleted}"),
    )
    .query_scalar()
    .fetch_one(&mut *tx)
    .await
    .context("count the files kept")?;
    summary.kept_deleted = kept as usize;

    let named = |hash: &str| {
        format!(
            "(EXISTS (SELECT 1 FROM {paths} p INDEXED BY {paths_by_blake3} WHERE p.blake3 = {hash}) \
              OR EXISTS (SELECT 1 FROM {deleted} d INDEXED BY {deleted_by_blake3} WHERE d.blake3 = {hash}))"
        )
    };
    let unnamed = format!(
        "DELETE FROM {contents} WHERE NOT {}",
        named(&format!("{contents}.blake3"))
    );
    summary.contents_removed = run(
        &mut tx,
        Sql::dynamic(
            sql_id!("etl.files.in_place.delete_contents_unnamed"),
            unnamed,
        ),
    )
    .await? as usize;
    let sidecar = format!(
        "DELETE FROM {contents}_bookkeeping WHERE NOT {}",
        named(&format!("{contents}_bookkeeping.id"))
    );
    run(
        &mut tx,
        Sql::dynamic(
            sql_id!("etl.files.in_place.delete_contents_unnamed_bookkeeping"),
            sidecar,
        ),
    )
    .await?;

    let keep = match when.keeps() {
        true => named(&format!("{copies}.name")),
        false => "0".to_string(),
    };
    let dropped: Vec<String> = Sql::dynamic(
        sql_id!("etl.files.in_place.delete_copies_unnamed"),
        format!("DELETE FROM {copies} WHERE NOT {keep} RETURNING name"),
    )
    .query_scalar()
    .fetch_all(&mut *tx)
    .await
    .context("delete the copies nothing names")?;
    summary.unneeded = dropped
        .into_iter()
        .map(|blake3| Unneeded {
            edge: copies.to_string(),
            key: blake3.clone(),
            blake3,
        })
        .collect();
    tx.commit().await.context("commit what is gone")
}

async fn run(tx: &mut Transaction<'_, Sqlite>, sql: Sql) -> Result<u64> {
    let named = sql.to_string();
    let done = sql.query().execute(&mut **tx).await;
    Ok(done.with_context(|| named)?.rows_affected())
}

#[cfg(test)]
#[path = "in_place_tests.rs"]
mod tests;
