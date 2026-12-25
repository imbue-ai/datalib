//! The inference cache: a chunk's vector under the model that made it and
//! the hash of the prompt it was shown (`chunk::chunk_hash`). A model is a
//! pure function, so an entry is never wrong, only unused; it lives in a
//! file of its own so that rebuilding the index, or the grid index it may
//! join, never throws a day of embedding away. The `vectors` table knows
//! no document: the chunks filed beside it (`chunked.rs`) name the
//! hashes, and search joins from them to here. The vectors themselves are
//! in their model's vectors file beside it (`vector_file.rs`); a row names
//! its slot there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use datalib_sql::{sql, sql_id, Sql};
use datalib_store_meta::{Shape, StoreKind};
use sqlx::sqlite::{SqliteConnection, SqlitePool};

use crate::vector_file::{self, Committed, Mapped};

/// `slot` is the vector's place in its model's vectors file; NULL for a
/// vector of zeros, which no query is near and which no slot holds.
const DDL: [&str; 2] = [VECTORS_DDL, vector_file::DDL];

/// The tables as builds with one vectors file for every model made them
/// ([`key_by_model`]).
pub(crate) const DDL_BEFORE_KEYS: [&str; 2] = [VECTORS_DDL, vector_file::DDL_BEFORE_KEYS];

const VECTORS_DDL: &str = "CREATE TABLE IF NOT EXISTS vectors (
        model TEXT NOT NULL,
        hash TEXT NOT NULL,
        slot INTEGER,
        PRIMARY KEY (model, hash)
    ) WITHOUT ROWID";

/// The one model any build before [`key_by_model`] embedded with, which
/// that build's one vectors file and its chunks are therefore of:
/// EmbeddingGemma 300M as `search_index::key_of` names it.
pub(crate) const MODEL_BEFORE_KEYS: &str =
    "embeddinggemma-300M-Q8_0.gguf@b5ce9d77a3fc4b3b39ccb5643c36777911cc4eb46a66962eadfa3f5f60490d63";

/// The `vectors` table as every build before the vectors file made it,
/// each row holding the model's 32-bit vector, and the index of its keys
/// those builds kept beside it. A cache in this shape is moved into the
/// file ([`convert`]), never emptied: its vectors cost hours of embedding.
pub(crate) const DDL_BEFORE_THE_FILE: [&str; 1] = ["CREATE TABLE IF NOT EXISTS vectors (
        model TEXT NOT NULL,
        hash TEXT NOT NULL,
        vector BLOB NOT NULL,
        PRIMARY KEY (model, hash)
    ) WITHOUT ROWID"];
pub(crate) const KEYS_BEFORE_THE_FILE: &str =
    "CREATE INDEX IF NOT EXISTS vectors_keys ON vectors (model, hash)";

/// Of a model's vectors, the hashes held among a bound JSON array of them.
const HELD_SQL: Sql = sql!(
    "search_index.cache.list_held_hashes",
    "SELECT hash FROM vectors WHERE model = ? \
                          AND hash IN (SELECT value FROM json_each(?))"
);

/// How many hashes go into one statement's bound JSON array.
const BATCH: usize = 10_000;

/// How many rows one page of the move into the vectors file reads.
const CONVERT_PAGE: i64 = 4_096;

/// The cache's page size. A WITHOUT ROWID table keeps at most about a
/// sixteenth of a page of a row in its leaf (under 1 KB of SQLite's
/// default 4 KB), so at 4 KB each 3 KB vector the table held before the
/// vectors file spilled onto an overflow page of its own. The file's
/// header records it, so it is part of the shape a reader asks for
/// ([`require`]) though not of [`shape`], and moving it keeps every row.
pub const PAGE_SIZE: i64 = 16_384;

/// How long the cache's writer waits for another connection to close.
const WAIT: Duration = Duration::from_secs(60);

/// What every source's `embed` writes, so any one brings it up to date.
pub(crate) const CACHE_STEP: &str = "<source>/embed";

/// The cache's shape. Its tables are the vectors' rows and the vectors
/// file's: a change to them empties the cache, and every source's `embed`
/// embeds again. What can be made again without them, the chunks and the
/// images filed beside the vectors, is its `indexes`: a change to those
/// drops the chunk and image tables alone, and each `embed` cuts its
/// documents again and each `embed_images` reads its pictures again,
/// finding their vectors by their hashes.
pub fn shape() -> Shape {
    let filed = crate::chunked::DDL
        .iter()
        .chain(&crate::images::DDL)
        .chain([&crate::chunked::DISCARDED_DDL]);
    Shape {
        tables: datalib_store_meta::schema_hash(DDL),
        indexes: Some(datalib_store_meta::schema_hash(filed.copied())),
        versions: datalib_store_meta::Versions::default(),
    }
}

/// The shape of a cache that does not count what is discarded
/// ([`count_discards`]).
pub(crate) fn before_discards() -> Shape {
    let filed = crate::chunked::DDL.iter().chain(&crate::images::DDL);
    Shape {
        indexes: Some(datalib_store_meta::schema_hash(filed.copied())),
        ..shape()
    }
}

/// The shape of a cache from before images, its chunks named for their
/// model ([`add_images`]).
pub(crate) fn before_images() -> Shape {
    Shape {
        indexes: Some(datalib_store_meta::schema_hash(
            crate::chunked::DDL_BEFORE_NODES,
        )),
        ..shape()
    }
}

/// The shape of a cache whose chunks are filed by their place in the
/// whole document, not by node ([`cut_by_node`]).
pub(crate) fn before_nodes() -> Shape {
    let filed = crate::chunked::DDL_BEFORE_NODES
        .iter()
        .chain(&crate::images::DDL);
    Shape {
        indexes: Some(datalib_store_meta::schema_hash(filed.copied())),
        ..shape()
    }
}

/// The shape of a cache from before the vectors file.
pub(crate) fn before_the_file() -> Shape {
    let remade = crate::chunked::DDL_BEFORE_KEYS
        .iter()
        .copied()
        .chain([KEYS_BEFORE_THE_FILE]);
    Shape {
        tables: datalib_store_meta::schema_hash(DDL_BEFORE_THE_FILE),
        indexes: Some(datalib_store_meta::schema_hash(remade)),
        versions: datalib_store_meta::Versions::default(),
    }
}

/// The shape of a cache with one vectors file for every model, its chunks
/// naming no model.
pub(crate) fn before_keys() -> Shape {
    Shape {
        tables: datalib_store_meta::schema_hash(DDL_BEFORE_KEYS),
        indexes: Some(datalib_store_meta::schema_hash(
            crate::chunked::DDL_BEFORE_KEYS,
        )),
        versions: datalib_store_meta::Versions::default(),
    }
}

/// Refuses the cache at `path`, open as `pool`, unless it is in this
/// build's shape, pages included. Every reader asks before it reads, so
/// none holds the file while [`rewrite`] needs it to itself.
pub(crate) async fn require(path: &Path, pool: &SqlitePool) -> Result<()> {
    let meta = datalib_store_meta::read(pool).await?;
    datalib_store_meta::require(path, Some(CACHE_STEP), meta.as_ref(), &shape())?;
    if page_size(&mut *pool.acquire().await?).await? == PAGE_SIZE {
        return Ok(());
    }
    Err(anyhow::Error::new(datalib_store_meta::OtherShape {
        store: path.to_path_buf(),
        have: meta.map(|m| m.shape()),
        want: shape(),
        step: Some(CACHE_STEP.to_string()),
    }))
}

/// Whether the cache at `path` is one [`rewrite`] has work on: its vectors
/// still in its table, from before the vectors file, or in one file that
/// names no model, or its pages of another size than this build writes.
pub async fn needs_rewrite(path: &Path) -> Result<bool> {
    let pool = crate::read::connect(path).await?;
    let asked = async {
        let mut conn = pool.acquire().await?;
        let meta = datalib_store_meta::read_in(&mut conn).await?;
        let before = meta.is_some_and(|m| {
            m.schema_hash == before_the_file().tables || m.schema_hash == before_keys().tables
        });
        anyhow::Ok(before || page_size(&mut conn).await? != PAGE_SIZE)
    }
    .await;
    pool.close().await;
    asked
}

/// Moves the vectors of a cache from before the vectors file into one,
/// names that file and the chunks for their model, and rewrites the cache
/// in [`PAGE_SIZE`] pages, keeping every vector. The caller is the
/// cache's one writer.
pub async fn rewrite(path: &Path) -> Result<()> {
    rewrite_within(path, WAIT).await
}

async fn rewrite_within(path: &Path, wait: Duration) -> Result<()> {
    let pool = crate::file::open(path, &[], WAIT)
        .await
        .with_context(|| format!("open the inference cache at {}", path.display()))?;
    let rewritten = async {
        convert(&pool, path).await?;
        key_by_model(&pool, path).await?;
        to_page_size(&pool, wait).await
    }
    .await;
    pool.close().await;
    rewritten.with_context(|| format!("rewrite {}", path.display()))
}

/// When the cache at `path` is in the shape from before the vectors file,
/// moves every vector into the file in one transaction: read in key
/// order, scaled to unit length and halved as search compares them, given
/// a slot each. The other model's vectors of another length, which the
/// sweep would delete, are left behind. Returns whether it moved any. It
/// leaves the cache in the shape [`key_by_model`] moves next.
async fn convert(pool: &SqlitePool, path: &Path) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let before = before_the_file();
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    let Some(meta) = meta.filter(|m| m.schema_hash == before.tables) else {
        tx.rollback().await?;
        return Ok(false);
    };
    let started = Instant::now();
    let (moved, left) = move_into_file(&mut tx, path).await?;
    // The chunk tables did not move with the vectors: only the keys'
    // index left the recorded indexes.
    let indexes = if meta.index_hash == before.indexes {
        before_keys().indexes
    } else {
        meta.index_hash.clone()
    };
    let now = Shape {
        tables: before_keys().tables,
        indexes,
        versions: datalib_store_meta::Versions::default(),
    };
    datalib_store_meta::write_in(&mut tx, StoreKind::InferenceCache, &now).await?;
    tx.commit()
        .await
        .context("commit the vectors moved into their file")?;
    // The table's pages are free now; this hands them back to the disk
    // without the whole-file copy a `VACUUM` makes.
    sql!(
        "search_index.cache.free_pages_after_the_move",
        "PRAGMA incremental_vacuum"
    )
    .query()
    .execute(pool)
    .await?;
    tracing::info!(
        moved,
        left_of_another_length = left,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "moved the inference cache's vectors into the vectors file"
    );
    Ok(true)
}

/// The move [`convert`] makes, on its transaction. Returns how many
/// vectors moved, and how many of another length were left behind.
async fn move_into_file(conn: &mut SqliteConnection, path: &Path) -> Result<(u64, u64)> {
    sql!(
        "search_index.cache.set_aside_vectors_before_the_file",
        "ALTER TABLE vectors RENAME TO vectors_before_the_file"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    for stmt in DDL_BEFORE_KEYS {
        // Audited: one of this file's constants.
        Sql::dynamic(
            sql_id!("search_index.cache.create_table_for_the_file"),
            stmt,
        )
        .query()
        .execute(&mut *conn)
        .await?;
    }
    let width: Option<i64> = sql!(
        "search_index.cache.read_width_before_the_file",
        "SELECT length(vector) FROM vectors_before_the_file \
          ORDER BY model <> ? LIMIT 1"
    )
    .query_scalar()
    .bind(MODEL_BEFORE_KEYS)
    .fetch_optional(&mut *conn)
    .await?;
    let (mut moved, mut left) = (0u64, 0u64);
    if let Some(width) = width {
        let dim = usize::try_from(width / 4)?;
        let at = Committed {
            generation: 1,
            dim,
            slots: 0,
        };
        let file_path = vector_file::path_before_keys(path, at.generation);
        let file = std::fs::File::create(&file_path)
            .with_context(|| format!("create {}", file_path.display()))?;
        let mut out = std::io::BufWriter::new(&file);
        let mut after = (String::new(), String::new());
        loop {
            let rows: Vec<(String, String, Vec<u8>)> = sql!(
                "search_index.cache.page_vectors_before_the_file",
                "SELECT model, hash, vector FROM vectors_before_the_file \
                  WHERE (model, hash) > (?, ?) ORDER BY model, hash LIMIT ?"
            )
            .query_as()
            .bind(&after.0)
            .bind(&after.1)
            .bind(CONVERT_PAGE)
            .fetch_all(&mut *conn)
            .await
            .context("read the vectors kept before the vectors file")?;
            let Some((model, hash, _)) = rows.last() else {
                break;
            };
            after = (model.clone(), hash.clone());
            let mut named: Vec<serde_json::Value> = Vec::with_capacity(rows.len());
            for (model, hash, blob) in &rows {
                if blob.len() != dim * 4 {
                    left += 1;
                    continue;
                }
                let v = from_blob(blob)?;
                let slot = match crate::half::unit_half(&v) {
                    Some(halves) => {
                        for h in halves {
                            std::io::Write::write_all(&mut out, &h.to_le_bytes())?;
                        }
                        moved += 1;
                        Some(moved - 1)
                    }
                    None => None,
                };
                named.push(serde_json::json!([model, hash, slot]));
            }
            sql!(
                "search_index.cache.insert_moved_vectors",
                "INSERT INTO vectors (model, hash, slot) \
                 SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?)"
            )
            .query()
            .bind(serde_json::Value::Array(named).to_string())
            .execute(&mut *conn)
            .await?;
        }
        std::io::Write::flush(&mut out)?;
        drop(out);
        file.sync_data()
            .with_context(|| format!("sync {}", file_path.display()))?;
        sql!(
            "search_index.cache.write_the_one_file_before_keys",
            "INSERT INTO vector_file (id, generation, dim, committed_slots) VALUES (1, ?, ?, ?)"
        )
        .query()
        .bind(at.generation)
        .bind(i64::try_from(dim)?)
        .bind(i64::try_from(moved)?)
        .execute(&mut *conn)
        .await?;
    }
    sql!(
        "search_index.cache.drop_vectors_before_the_file",
        "DROP TABLE vectors_before_the_file"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok((moved, left))
}

/// When the cache at `path` is in the shape with one vectors file for every
/// model, names that file and every chunk for [`MODEL_BEFORE_KEYS`], the
/// one model those builds embedded with, in one transaction: the file is
/// linked under its model's name before the commit and its old name
/// removed after it, so neither an interruption nor a failed commit loses
/// it. A vector of another model, which the sweep of every such build
/// deleted, is deleted. Chunk tables in another shape than those builds
/// wrote are left for [`crate::file::keep_in_shape`] to make again.
/// Returns whether it moved the cache.
pub(crate) async fn key_by_model(pool: &SqlitePool, path: &Path) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let before = before_keys();
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    let Some(meta) = meta.filter(|m| m.schema_hash == before.tables) else {
        tx.rollback().await?;
        return Ok(false);
    };
    let one: Option<(i64, i64, i64)> = sql!(
        "search_index.cache.read_the_one_file_before_keys",
        "SELECT generation, dim, committed_slots FROM vector_file WHERE id = 1"
    )
    .query_as()
    .fetch_optional(&mut *tx)
    .await
    .context("read the one vectors file")?;
    for sql in [
        sql!(
            "search_index.cache.drop_the_one_file_before_keys",
            "DROP TABLE vector_file"
        ),
        // Audited: the statement is `vector_file::DDL`; `sql!` takes a literal.
        Sql::dynamic(
            sql_id!("search_index.cache.create_files_by_model"),
            vector_file::DDL,
        ),
    ] {
        sql.query().execute(&mut *tx).await?;
    }
    let others = sql!(
        "search_index.cache.delete_vectors_of_other_models_before_keys",
        "DELETE FROM vectors WHERE model <> ?"
    )
    .query()
    .bind(MODEL_BEFORE_KEYS)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let mut linked = None;
    if let Some((generation, dim, slots)) = one {
        let at = Committed {
            generation,
            dim: usize::try_from(dim)?,
            slots: u64::try_from(slots)?,
        };
        vector_file::write(&mut tx, MODEL_BEFORE_KEYS, &at).await?;
        let (from, to) = (
            vector_file::path_before_keys(path, generation),
            vector_file::path(path, MODEL_BEFORE_KEYS, generation),
        );
        match std::fs::remove_file(&to) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("remove {}", to.display())),
        }
        match std::fs::hard_link(&from, &to) {
            Ok(()) => linked = Some(from),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && at.slots == 0 => {}
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("link {} as {}", from.display(), to.display()))
            }
        }
    }
    let indexes = if meta.index_hash == before.indexes {
        key_chunks(&mut tx).await?;
        before_images().indexes
    } else {
        meta.index_hash.clone()
    };
    let now = Shape {
        tables: shape().tables,
        indexes,
        versions: datalib_store_meta::Versions::default(),
    };
    datalib_store_meta::write_in(&mut tx, StoreKind::InferenceCache, &now).await?;
    tx.commit()
        .await
        .context("commit the vectors file and chunks named for their model")?;
    if let Some(from) = linked {
        std::fs::remove_file(&from).with_context(|| format!("remove {}", from.display()))?;
    }
    tracing::info!(
        model = MODEL_BEFORE_KEYS,
        deleted_of_other_models = others,
        "named the inference cache's vectors file and chunks for their model"
    );
    Ok(true)
}

/// Remakes `search_chunked` with each row's model, [`MODEL_BEFORE_KEYS`],
/// keeping every `doc_id`, so `search_chunks` keeps naming its rows.
async fn key_chunks(conn: &mut SqliteConnection) -> Result<()> {
    for sql in [
        sql!(
            "search_index.cache.drop_chunked_by_source_before_keys",
            "DROP INDEX IF EXISTS search_chunked_by_source"
        ),
        sql!(
            "search_index.cache.set_aside_chunked_before_keys",
            "ALTER TABLE search_chunked RENAME TO search_chunked_before_keys"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    for stmt in crate::chunked::DDL_BEFORE_NODES {
        // Audited: one of `chunked.rs`'s constants.
        Sql::dynamic(sql_id!("search_index.cache.create_chunks_by_model"), stmt)
            .query()
            .execute(&mut *conn)
            .await?;
    }
    sql!(
        "search_index.cache.copy_chunked_with_model",
        "INSERT INTO search_chunked \
         (doc_id, model, source_id, document_uuid, text_hash_blake3, text_version) \
         SELECT doc_id, ?, source_id, document_uuid, text_hash_blake3, text_version \
           FROM search_chunked_before_keys"
    )
    .query()
    .bind(MODEL_BEFORE_KEYS)
    .execute(&mut *conn)
    .await
    .context("name every cut document's model")?;
    sql!(
        "search_index.cache.drop_chunked_before_keys",
        "DROP TABLE search_chunked_before_keys"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// When the cache at `path` is in the shape from before images, makes
/// the image table beside its chunks and records the shape
/// [`cut_by_node`] moves next. Returns whether
/// it moved the cache.
pub(crate) async fn add_images(pool: &SqlitePool) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let before = before_images();
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    if !meta.is_some_and(|m| m.shape() == before) {
        tx.rollback().await?;
        return Ok(false);
    }
    for stmt in crate::images::DDL {
        // Audited: every statement is one of this crate's constants.
        Sql::dynamic(sql_id!("search_index.cache.create_images_table"), stmt)
            .query()
            .execute(&mut *tx)
            .await?;
    }
    datalib_store_meta::write_in(&mut tx, StoreKind::InferenceCache, &before_nodes()).await?;
    tx.commit().await.context("commit the image table")?;
    tracing::info!("made the inference cache's image table beside its chunks");
    Ok(true)
}

/// When the cache's chunks are filed by their place in the whole
/// document ([`before_nodes`]), drops the chunk tables and makes them
/// again by node, recording the shape [`count_discards`] moves next, in
/// one transaction. The
/// vectors and the filed pictures stay: each `embed` cuts its documents
/// again, and the prompts it cuts are the ones it cut before, so it
/// embeds nothing. Returns whether it moved the cache.
pub(crate) async fn cut_by_node(pool: &SqlitePool) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    if !meta.is_some_and(|m| m.shape() == before_nodes()) {
        tx.rollback().await?;
        return Ok(false);
    }
    for sql in [
        sql!(
            "search_index.cache.drop_chunks_before_nodes",
            "DROP TABLE IF EXISTS search_chunks"
        ),
        sql!(
            "search_index.cache.drop_chunked_by_source_before_nodes",
            "DROP INDEX IF EXISTS search_chunked_by_source"
        ),
        sql!(
            "search_index.cache.drop_chunked_before_nodes",
            "DROP TABLE IF EXISTS search_chunked"
        ),
    ] {
        sql.query().execute(&mut *tx).await?;
    }
    for stmt in crate::chunked::DDL {
        // Audited: one of `chunked.rs`'s constants.
        Sql::dynamic(sql_id!("search_index.cache.create_chunks_by_node"), stmt)
            .query()
            .execute(&mut *tx)
            .await?;
    }
    datalib_store_meta::write_in(&mut tx, StoreKind::InferenceCache, &before_discards()).await?;
    tx.commit()
        .await
        .context("commit the chunk tables by node")?;
    tracing::info!("made the inference cache's chunk tables by node; every embed cuts again");
    Ok(true)
}

/// When the cache does not count what is discarded
/// ([`before_discards`]), makes the table that does and records this
/// build's shape. Everything filed stays. Returns whether it moved the
/// cache.
pub(crate) async fn count_discards(pool: &SqlitePool) -> Result<bool> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let meta = datalib_store_meta::read_in(&mut tx).await?;
    if !meta.is_some_and(|m| m.shape() == before_discards()) {
        tx.rollback().await?;
        return Ok(false);
    }
    // Audited: one of `chunked.rs`'s constants.
    Sql::dynamic(
        sql_id!("search_index.cache.create_discarded_table"),
        crate::chunked::DISCARDED_DDL,
    )
    .query()
    .execute(&mut *tx)
    .await?;
    datalib_store_meta::write_in(&mut tx, StoreKind::InferenceCache, &shape()).await?;
    tx.commit().await.context("commit the discarded table")?;
    tracing::info!("the inference cache counts what is discarded");
    Ok(true)
}

async fn page_size(conn: &mut SqliteConnection) -> Result<i64> {
    sql!("search_index.cache.read_page_size", "PRAGMA page_size")
        .query_scalar()
        .fetch_one(conn)
        .await
        .context("read the page size")
}

/// The page size moves only by a `VACUUM` outside WAL mode.
async fn to_page_size(pool: &SqlitePool, wait: Duration) -> Result<()> {
    let mut conn = pool.acquire().await?;
    let have = page_size(&mut conn).await?;
    if have == PAGE_SIZE {
        return Ok(());
    }
    let started = Instant::now();
    leave_wal(&mut conn, wait).await?;
    // `VACUUM` copies the file through a temporary database, which goes
    // to disk: this connection keeps its temporaries in memory otherwise.
    let rewrite = async {
        // Audited: `PAGE_SIZE` is a number.
        let page_size = Sql::dynamic(
            sql_id!("search_index.cache.set_page_size"),
            format!("PRAGMA page_size = {PAGE_SIZE}"),
        );
        page_size.query().execute(&mut *conn).await?;
        for sql in [
            sql!(
                "search_index.cache.vacuum_temp_on_disk",
                "PRAGMA temp_store = FILE"
            ),
            sql!("search_index.cache.vacuum_to_page_size", "VACUUM"),
        ] {
            sql.query().execute(&mut *conn).await?;
        }
        anyhow::Ok(())
    }
    .await;
    for sql in [
        sql!(
            "search_index.cache.vacuum_temp_back_in_memory",
            "PRAGMA temp_store = MEMORY"
        ),
        sql!(
            "search_index.cache.set_journal_mode_after_vacuum",
            "PRAGMA journal_mode = WAL"
        ),
    ] {
        sql.query().execute(&mut *conn).await?;
    }
    rewrite?;
    let now = page_size(&mut conn).await?;
    if now != PAGE_SIZE {
        bail!("the inference cache is in {now}-byte pages after rewriting it in {PAGE_SIZE}");
    }
    tracing::info!(
        from = have,
        to = now,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "rewrote the inference cache in larger pages"
    );
    Ok(())
}

/// SQLite refuses to leave WAL, without asking the busy handler, while any
/// other connection has the file open, an idle one included. A reader that
/// is about to refuse the file holds it for a moment ([`require`]).
async fn leave_wal(conn: &mut SqliteConnection, wait: Duration) -> Result<()> {
    const RETRY: Duration = Duration::from_millis(100);
    let deadline = Instant::now() + wait;
    loop {
        match sql!(
            "search_index.cache.leave_wal_mode",
            "PRAGMA journal_mode = DELETE"
        )
        .query_scalar::<String>()
        .fetch_one(&mut *conn)
        .await
        {
            Ok(mode) if mode.eq_ignore_ascii_case("delete") => return Ok(()),
            Ok(mode) => bail!("SQLite kept the inference cache in {mode} mode"),
            Err(e) if is_busy(&e) && Instant::now() < deadline => {
                tokio::time::sleep(RETRY).await;
            }
            Err(e) => {
                return Err(e).context("leave WAL mode, which needs no other connection open")
            }
        }
    }
}

/// Whether SQLite answered `SQLITE_BUSY`, in any of its extended forms.
fn is_busy(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .and_then(|code| code.parse::<i32>().ok())
        .is_some_and(|code| code & 0xff == libsqlite3_sys::SQLITE_BUSY)
}

/// Deletes every vectors file the cache at `path` does not name, under
/// the write lock, which a compaction holds from before it writes the
/// next generation until it commits it: a file found unnamed under the
/// lock is one a writer that stopped left, or a model's the sweep forgot,
/// never one being written.
pub(crate) async fn remove_unnamed_files(pool: &SqlitePool, path: &Path) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let named: Vec<(String, i64)> = vector_file::read_all(&mut tx)
        .await?
        .into_iter()
        .map(|(model, at)| (model, at.generation))
        .collect();
    vector_file::remove_others(path, &named);
    tx.rollback().await?;
    Ok(())
}

pub struct InferenceCache {
    pub(crate) pool: SqlitePool,
    pub(crate) path: PathBuf,
}

impl InferenceCache {
    pub async fn open(path: &Path) -> Result<InferenceCache> {
        let pool = crate::file::open(path, &[], WAIT)
            .await
            .with_context(|| format!("open the inference cache at {}", path.display()))?;
        let ddl: Vec<&str> = DDL
            .iter()
            .chain(&crate::chunked::DDL)
            .chain(&crate::images::DDL)
            .chain([&crate::chunked::DISCARDED_DDL])
            .copied()
            .collect();
        let remade: Vec<&str> = crate::chunked::TABLES
            .iter()
            .chain(crate::images::TABLES)
            .copied()
            .collect();
        let set_up = async {
            convert(&pool, path).await?;
            key_by_model(&pool, path).await?;
            add_images(&pool).await?;
            cut_by_node(&pool).await?;
            count_discards(&pool).await?;
            crate::file::keep_in_shape(
                &pool,
                path,
                StoreKind::InferenceCache,
                &shape(),
                &ddl,
                &remade,
            )
            .await?;
            to_page_size(&pool, WAIT).await?;
            remove_unnamed_files(&pool, path).await
        };
        if let Err(e) = set_up.await {
            pool.close().await;
            return Err(e).with_context(|| format!("set up {}", path.display()));
        }
        Ok(InferenceCache {
            pool,
            path: path.to_path_buf(),
        })
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    /// Of `hashes`, the ones `model` has no vector for, each once, in the
    /// order given.
    pub async fn missing(&self, model: &str, hashes: &[String]) -> Result<Vec<String>> {
        let mut held = std::collections::HashSet::new();
        for batch in hashes.chunks(BATCH) {
            let found: Vec<String> = HELD_SQL
                .query_scalar()
                .bind(model)
                .bind(serde_json::to_string(batch)?)
                .fetch_all(&self.pool)
                .await
                .context("read the cached hashes")?;
            held.extend(found);
        }
        let mut seen = std::collections::HashSet::new();
        Ok(hashes
            .iter()
            .filter(|h| !held.contains(*h) && seen.insert(h.as_str()))
            .cloned()
            .collect())
    }

    /// Caches `vectors` under `model`, each scaled to unit length and in
    /// half precision: appended to the model's vectors file and synced,
    /// then their rows and the file's new length committed in one
    /// transaction. A
    /// hash given twice keeps its last vector; a hash cached before gets a
    /// new slot, and its old one goes unused.
    pub async fn put(&self, model: &str, vectors: &[(String, Vec<f32>)]) -> Result<()> {
        let Some((_, first)) = vectors.first() else {
            return Ok(());
        };
        let dim = first.len();
        if let Some((hash, v)) = vectors.iter().find(|(_, v)| v.len() != dim) {
            bail!(
                "vectors of {dim} and {} values in one batch ({hash})",
                v.len()
            );
        }
        let mut last: HashMap<&str, usize> = HashMap::new();
        for (i, (hash, _)) in vectors.iter().enumerate() {
            last.insert(hash, i);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let at = match vector_file::read(&mut tx, model).await? {
            Some(at) if at.dim == dim || at.slots == 0 => Committed { dim, ..at },
            Some(at) => bail!("vectors of {dim} values for a vectors file of {}", at.dim),
            None => Committed {
                generation: 1,
                dim,
                slots: 0,
            },
        };
        let mut values: Vec<u16> = Vec::new();
        let mut named: Vec<serde_json::Value> = Vec::with_capacity(last.len());
        let mut slot = at.slots;
        for (i, (hash, v)) in vectors.iter().enumerate() {
            if last[hash.as_str()] != i {
                continue;
            }
            let placed = crate::half::unit_half(v).map(|halves| {
                values.extend(halves);
                slot += 1;
                slot - 1
            });
            named.push(serde_json::json!([hash, placed]));
        }
        let (path, of, cut_to) = (self.path.clone(), model.to_string(), at);
        tokio::task::spawn_blocking(move || vector_file::append(&path, &of, &cut_to, &values))
            .await
            .context("the append to the vectors file panicked")??;
        sql!(
            "search_index.cache.upsert_vector_slots",
            "INSERT OR REPLACE INTO vectors (model, hash, slot) \
             SELECT ?, value ->> 0, value ->> 1 FROM json_each(?)"
        )
        .query()
        .bind(model)
        .bind(serde_json::Value::Array(named).to_string())
        .execute(&mut *tx)
        .await?;
        vector_file::write(&mut tx, model, &Committed { slots: slot, ..at }).await?;
        tx.commit().await.context("commit the vectors")
    }

    /// The vectors of `hashes` under `model`, as the cache keeps them:
    /// unit length, in half precision, read back as f32. A vector of
    /// zeros reads back as zeros.
    pub async fn get(&self, model: &str, hashes: &[String]) -> Result<HashMap<String, Vec<f32>>> {
        let mut tx = self.pool.begin().await?;
        let Some(at) = vector_file::read(&mut tx, model).await? else {
            return Ok(HashMap::new());
        };
        let mapped = Mapped::open(&self.path, model, &at)?;
        let mut out = HashMap::new();
        for batch in hashes.chunks(BATCH) {
            let rows: Vec<(String, Option<i64>)> = sql!(
                "search_index.cache.read_slots_by_hash",
                "SELECT hash, slot FROM vectors WHERE model = ? \
                   AND hash IN (SELECT value FROM json_each(?))"
            )
            .query_as()
            .bind(model)
            .bind(serde_json::to_string(batch)?)
            .fetch_all(&mut *tx)
            .await
            .context("read cached vectors")?;
            for (hash, slot) in rows {
                let v = match slot {
                    Some(slot) => mapped
                        .slot(u32::try_from(slot)?)?
                        .iter()
                        .map(|h| crate::half::to_f32(*h))
                        .collect(),
                    None => vec![0.0; at.dim],
                };
                out.insert(hash, v);
            }
        }
        tx.commit().await?;
        Ok(out)
    }

    /// When fewer than half the slots of `model`'s vectors file are named,
    /// writes the next generation of it with only the named ones, ordered
    /// by source and document so that each document's chunks sit
    /// together, then commits every row's new slot and the new file in one
    /// transaction, and deletes the old file. A reader that still has it
    /// mapped keeps reading it. Returns the generation written, if any.
    pub(crate) async fn compact(&self, model: &str) -> Result<Option<i64>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(at) = vector_file::read(&mut tx, model).await? else {
            return Ok(None);
        };
        let named: i64 = sql!(
            "search_index.cache.count_named_slots",
            "SELECT count(*) FROM vectors WHERE model = ? AND slot IS NOT NULL"
        )
        .query_scalar()
        .bind(model)
        .fetch_one(&mut *tx)
        .await?;
        let named = u64::try_from(named)?;
        if named * 2 >= at.slots {
            return Ok(None);
        }
        let order: Vec<i64> = sql!(
            "search_index.cache.list_slots_by_document",
            "SELECT v.slot FROM vectors v \
               LEFT JOIN (SELECT c.hash, d.source_id, \
                                 MIN(d.doc_id * 4294967296 + c.seq) AS k \
                            FROM search_chunks c \
                            JOIN search_cut_nodes n ON n.node_id = c.node_id \
                            JOIN search_chunked d ON d.doc_id = n.doc_id \
                           WHERE d.model = ?1 \
                           GROUP BY c.hash) f ON f.hash = v.hash \
              WHERE v.model = ?1 AND v.slot IS NOT NULL \
              ORDER BY f.source_id IS NULL, f.source_id, f.k, v.slot"
        )
        .query_scalar()
        .bind(model)
        .fetch_all(&mut *tx)
        .await
        .context("order the named slots")?;
        let order: Vec<u32> = order
            .into_iter()
            .map(u32::try_from)
            .collect::<Result<_, _>>()?;
        let next = at.generation + 1;
        let (path, of, slots) = (self.path.clone(), model.to_string(), order.clone());
        tokio::task::spawn_blocking(move || {
            let from = Mapped::open(&path, &of, &at)?;
            vector_file::copy_slots(&from, &path, &of, next, &slots)
        })
        .await
        .context("the copy into the next vectors file panicked")??;
        for sql in [
            sql!(
                "search_index.cache.make_moved_slots",
                "CREATE TEMP TABLE IF NOT EXISTS moved \
                 (old INTEGER PRIMARY KEY, new INTEGER NOT NULL)"
            ),
            sql!(
                "search_index.cache.empty_moved_slots",
                "DELETE FROM temp.moved"
            ),
        ] {
            sql.query().execute(&mut *tx).await?;
        }
        for (n, batch) in order.chunks(BATCH).enumerate() {
            let pairs: Vec<[usize; 2]> = batch
                .iter()
                .enumerate()
                .map(|(i, old)| [*old as usize, n * BATCH + i])
                .collect();
            sql!(
                "search_index.cache.record_moved_slots",
                "INSERT INTO temp.moved (old, new) \
                 SELECT value ->> 0, value ->> 1 FROM json_each(?)"
            )
            .query()
            .bind(serde_json::to_string(&pairs)?)
            .execute(&mut *tx)
            .await?;
        }
        sql!(
            "search_index.cache.move_every_slot",
            "UPDATE vectors SET slot = (SELECT new FROM temp.moved m WHERE m.old = vectors.slot) \
              WHERE model = ? AND slot IS NOT NULL"
        )
        .query()
        .bind(model)
        .execute(&mut *tx)
        .await
        .context("move every vector to its new slot")?;
        sql!(
            "search_index.cache.drop_moved_slots",
            "DROP TABLE temp.moved"
        )
        .query()
        .execute(&mut *tx)
        .await?;
        let now = Committed {
            generation: next,
            dim: at.dim,
            slots: named,
        };
        vector_file::write(&mut tx, model, &now).await?;
        tx.commit()
            .await
            .context("commit the compacted vectors file")?;
        vector_file::remove_older(&self.path, model, next);
        tracing::info!(
            model,
            generation = next,
            kept = named,
            dropped = at.slots - named,
            "compacted the vectors file"
        );
        Ok(Some(next))
    }
}

fn from_blob(blob: &[u8]) -> Result<Vec<f32>> {
    let (words, rest) = blob.as_chunks::<4>();
    if !rest.is_empty() {
        bail!("a cached vector of {} bytes, not whole f32s", blob.len());
    }
    Ok(words.iter().map(|w| f32::from_le_bytes(*w)).collect())
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
