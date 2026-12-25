use super::*;

use datalib_sql::{test_sql, test_sql_id, Sql};

async fn open() -> (tempfile::TempDir, InferenceCache) {
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    (dir, cache)
}

fn h(s: &str) -> String {
    s.to_string()
}

/// `v` as the cache keeps it and reads it back: unit length, halved.
fn kept(v: &[f32]) -> Vec<f32> {
    crate::half::unit_half(v)
        .unwrap()
        .iter()
        .map(|x| crate::half::to_f32(*x))
        .collect()
}

/// The tables and the shape they were made in are one commit. Apart,
/// a second step opening the file between them found tables with no
/// shape recorded and emptied the file. Refusing the shape stands in
/// for that step without a race: the open fails, and leaves no table.
#[tokio::test]
async fn the_tables_and_their_shape_are_written_together() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let pool = crate::file::open(&path, &[], WAIT).await.unwrap();
    Sql::dynamic(test_sql_id!(), datalib_store_meta::DDL)
        .query()
        .execute(&pool)
        .await
        .unwrap();
    test_sql!(
        "CREATE TRIGGER refuse_shape BEFORE INSERT ON _datalib_meta \
         WHEN NEW.key = 'schema_hash' \
         BEGIN SELECT RAISE(ABORT, 'this test refuses the shape'); END"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let err = InferenceCache::open(&path).await.err().expect("refused");
    assert!(format!("{err:#}").contains("refuses the shape"), "{err:#}");
    let pool = crate::file::open(&path, &[], WAIT).await.unwrap();
    let tables: Vec<String> = test_sql!(
        "SELECT name FROM sqlite_master WHERE type = 'table' \
         AND name NOT LIKE 'sqlite_%' AND name <> '_datalib_meta'"
    )
    .query_scalar()
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    assert!(
        tables.is_empty(),
        "tables with no shape recorded: {tables:?}"
    );
}

#[tokio::test]
async fn a_vector_is_found_under_its_model_and_hash_only() {
    let (_dir, cache) = open().await;
    cache
        .put("gemma", &[(h("a"), vec![3.0, -4.0])])
        .await
        .unwrap();
    assert_eq!(
        cache
            .missing("gemma", &[h("a"), h("b"), h("b")])
            .await
            .unwrap(),
        [h("b")]
    );
    assert_eq!(cache.missing("other", &[h("a")]).await.unwrap(), [h("a")]);
    let got = cache.get("gemma", &[h("a"), h("b")]).await.unwrap();
    assert_eq!(got, HashMap::from([(h("a"), kept(&[3.0, -4.0]))]));
}

/// A vector of zeros is held, so it is not embedded again, but takes no
/// slot in the file: no query is near it.
#[tokio::test]
async fn a_vector_of_zeros_is_held_in_no_slot() {
    let (dir, cache) = open().await;
    cache
        .put(
            "gemma",
            &[(h("z"), vec![0.0, 0.0]), (h("a"), vec![1.0, 0.0])],
        )
        .await
        .unwrap();
    assert!(cache.missing("gemma", &[h("z")]).await.unwrap().is_empty());
    let got = cache.get("gemma", &[h("z"), h("a")]).await.unwrap();
    assert_eq!(got[&h("z")], [0.0, 0.0]);
    assert_eq!(got[&h("a")], [1.0, 0.0]);
    let file = vector_file::path(&dir.path().join("cache.sqlite"), "gemma", 1);
    assert_eq!(std::fs::metadata(file).unwrap().len(), 4, "one slot");
}

/// A hash given twice in one batch keeps its last vector, and one cached
/// again gets a new slot.
#[tokio::test]
async fn the_last_vector_given_for_a_hash_is_kept() {
    let (_dir, cache) = open().await;
    cache
        .put(
            "gemma",
            &[(h("a"), vec![1.0, 0.0]), (h("a"), vec![0.0, 1.0])],
        )
        .await
        .unwrap();
    assert_eq!(
        cache.get("gemma", &[h("a")]).await.unwrap()[&h("a")],
        [0.0, 1.0]
    );
    cache
        .put("gemma", &[(h("a"), vec![1.0, 0.0])])
        .await
        .unwrap();
    assert_eq!(
        cache.get("gemma", &[h("a")]).await.unwrap()[&h("a")],
        [1.0, 0.0]
    );
}

/// Vectors of another length than the file's are refused, not laid in
/// slots of the wrong width.
#[tokio::test]
async fn a_vector_of_another_length_is_refused() {
    let (_dir, cache) = open().await;
    cache
        .put("gemma", &[(h("a"), vec![1.0, 0.0])])
        .await
        .unwrap();
    let e = cache.put("gemma", &[(h("b"), vec![1.0, 0.0, 0.0])]).await;
    assert!(format!("{:#}", e.unwrap_err()).contains("of 2"));
    let e = cache
        .put("gemma", &[(h("c"), vec![1.0]), (h("d"), vec![1.0, 0.0])])
        .await;
    assert!(e.is_err());
}

/// An append whose commit never came leaves bytes no row names past
/// the committed end: the next append cuts them off, and every vector
/// reads back as it was put.
#[tokio::test]
async fn an_append_never_committed_is_cut_off_by_the_next() {
    let (dir, cache) = open().await;
    let path = dir.path().join("cache.sqlite");
    cache
        .put("gemma", &[(h("a"), vec![1.0, 0.0])])
        .await
        .unwrap();
    let at = vector_file::read(&mut cache.pool.acquire().await.unwrap(), "gemma")
        .await
        .unwrap()
        .unwrap();
    vector_file::append(&path, "gemma", &at, &[7, 7, 7, 7]).unwrap();
    let file = vector_file::path(&path, "gemma", 1);
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 12, "set up");
    cache
        .put("gemma", &[(h("b"), vec![0.0, 1.0])])
        .await
        .unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().len(), 8);
    let got = cache.get("gemma", &[h("a"), h("b")]).await.unwrap();
    assert_eq!(got[&h("a")], [1.0, 0.0]);
    assert_eq!(got[&h("b")], [0.0, 1.0]);
}

#[tokio::test]
async fn the_cache_outlives_its_process() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let cache = InferenceCache::open(&path).await.unwrap();
    cache.put("gemma", &[(h("a"), vec![0.5])]).await.unwrap();
    cache.close().await;
    let cache = InferenceCache::open(&path).await.unwrap();
    assert!(cache.missing("gemma", &[h("a")]).await.unwrap().is_empty());
    assert_eq!(cache.get("gemma", &[h("a")]).await.unwrap()[&h("a")], [1.0]);
}

/// Opening the cache deletes a vectors file it does not name: one a
/// compaction wrote and never committed.
#[tokio::test]
async fn an_open_deletes_the_vectors_files_the_cache_does_not_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let cache = InferenceCache::open(&path).await.unwrap();
    cache.put("gemma", &[(h("a"), vec![0.5])]).await.unwrap();
    cache.close().await;
    std::fs::write(vector_file::path(&path, "gemma", 2), b"half written").unwrap();
    let cache = InferenceCache::open(&path).await.unwrap();
    assert!(!vector_file::path(&path, "gemma", 2).exists());
    assert!(vector_file::path(&path, "gemma", 1).exists());
    cache.close().await;
}

async fn plan(cache: &InferenceCache, sql: &str, binds: &[&str]) -> Vec<String> {
    // `sql` is one of this crate's own constant statements.
    let explain = Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"));
    let mut query = explain.query_as::<(i64, i64, i64, String)>();
    for bind in binds {
        query = query.bind(*bind);
    }
    query
        .fetch_all(&cache.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(_, _, _, detail)| detail)
        .collect()
}

/// Whether a vector is held is asked by its key, never by reading the
/// table: an embed asks it of every chunk of a source.
#[tokio::test]
async fn whether_a_vector_is_held_is_asked_by_its_key() {
    let (_dir, cache) = open().await;
    for (sql, binds) in [
        (HELD_SQL, ["gemma", "[]"]),
        (crate::chunked::OWED_SQL, ["mail", "gemma"]),
    ] {
        let plan = plan(&cache, sql.as_str(), &binds).await;
        assert!(
            plan.iter().any(|d| d.starts_with("SEARCH v")
                && d.contains("USING PRIMARY KEY (model=? AND hash=?)")),
            "{plan:?}"
        );
        assert!(plan.iter().all(|d| !d.starts_with("SCAN v")), "{plan:?}");
    }
}

async fn pragma(cache: &InferenceCache, name: &str) -> String {
    // `name` is one of the pragmas below.
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT CAST({name} AS TEXT) FROM pragma_{name}"),
    );
    sql.query_scalar().fetch_one(&cache.pool).await.unwrap()
}

/// A cache at `path` holding one vector, under "a", in SQLite's
/// default 4 KB pages as an earlier build wrote it; and that vector as
/// the cache keeps it.
async fn in_small_pages(path: &Path) -> Vec<f32> {
    let cache = InferenceCache::open(path).await.unwrap();
    let vector: Vec<f32> = (0..768).map(|i| i as f32).collect();
    cache
        .put("gemma", &[(h("a"), vector.clone())])
        .await
        .unwrap();
    for sql in [
        test_sql!("PRAGMA journal_mode = DELETE"),
        test_sql!("PRAGMA page_size = 4096"),
        test_sql!("VACUUM"),
        test_sql!("PRAGMA journal_mode = WAL"),
    ] {
        sql.query().execute(&cache.pool).await.unwrap();
    }
    assert_eq!(pragma(&cache, "page_size").await, "4096", "set up");
    cache.close().await;
    assert!(needs_rewrite(path).await.unwrap(), "set up");
    kept(&vector)
}

async fn holds_in_large_pages(path: &Path, vector: Vec<f32>) {
    assert!(!needs_rewrite(path).await.unwrap());
    let cache = InferenceCache::open(path).await.unwrap();
    assert_eq!(pragma(&cache, "page_size").await, PAGE_SIZE.to_string());
    assert_eq!(pragma(&cache, "journal_mode").await, "wal");
    let got = cache.get("gemma", &[h("a")]).await.unwrap();
    assert_eq!(got, HashMap::from([(h("a"), vector)]));
    cache.close().await;
}

#[tokio::test]
async fn a_cache_in_small_pages_is_rewritten_keeping_every_vector() {
    let dir = tempfile::tempdir().unwrap();
    for opened_as_its_owner in [false, true] {
        let path = dir
            .path()
            .join(format!("{opened_as_its_owner}"))
            .join("cache.sqlite");
        let vector = in_small_pages(&path).await;
        if opened_as_its_owner {
            InferenceCache::open(&path).await.unwrap().close().await;
        } else {
            rewrite(&path).await.unwrap();
        }
        holds_in_large_pages(&path, vector).await;
    }
}

/// The search app opens the cache at launch, beside the prepare pass
/// that rewrites it, and holds it for as long as it reads. It refuses
/// small pages before it reads, so the rewrite finds no one there: a
/// rewrite that waited for the app to close never ran.
#[tokio::test]
async fn a_reader_refuses_small_pages_and_leaves_them_to_be_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let (index, path) = (dir.path().join("db.sqlite"), dir.path().join("c.sqlite"));
    crate::store::Index::open(&index)
        .await
        .unwrap()
        .close()
        .await;
    let vector = in_small_pages(&path).await;

    let e = crate::Reader::open(&index, &path).await.err().unwrap();
    let refused = datalib_store_meta::other_shape(&e).expect("for its pages");
    assert_eq!(refused.step.as_deref(), Some(CACHE_STEP));

    rewrite_within(&path, Duration::ZERO).await.unwrap();
    let reader = crate::Reader::open(&index, &path).await.unwrap();
    reader.expect("the index is started").close().await;
    holds_in_large_pages(&path, vector).await;
}

/// Another connection that has the file open fails the rewrite, which
/// says so and leaves the cache as it was; once it has gone, the
/// rewrite goes through.
#[tokio::test]
async fn a_rewrite_fails_while_another_connection_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let vector = in_small_pages(&path).await;
    let reader = crate::read::connect(&path).await.unwrap();
    let held: i64 = test_sql!("SELECT count(*) FROM vectors")
        .query_scalar()
        .fetch_one(&reader)
        .await
        .unwrap();
    assert_eq!(held, 1, "the reader reads the cache");

    let e = rewrite_within(&path, Duration::ZERO).await;
    let e = format!("{:#}", e.unwrap_err());
    assert!(e.contains("needs no other connection open"), "{e}");
    assert!(needs_rewrite(&path).await.unwrap());

    reader.close().await;
    rewrite_within(&path, Duration::ZERO).await.unwrap();
    holds_in_large_pages(&path, vector).await;
}

/// A cache at `path` as a build before the vectors file left it: each
/// row of `vectors` holding the model's 32-bit vector, the keys' index
/// beside them, and its chunks filed.
async fn before_the_vectors_file(path: &Path, rows: &[(&str, &str, Vec<f32>)]) {
    let pool = crate::file::open(path, &[], WAIT).await.unwrap();
    let ddl: Vec<&str> = DDL_BEFORE_THE_FILE
        .iter()
        .copied()
        .chain(crate::chunked::DDL_BEFORE_KEYS)
        .chain([KEYS_BEFORE_THE_FILE])
        .collect();
    crate::file::keep_in_shape(
        &pool,
        path,
        StoreKind::InferenceCache,
        &before_the_file(),
        &ddl,
        crate::chunked::TABLES,
    )
    .await
    .unwrap();
    for (model, hash, v) in rows {
        let blob: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        test_sql!("INSERT INTO vectors (model, hash, vector) VALUES (?, ?, ?)")
            .query()
            .bind(model)
            .bind(hash)
            .bind(blob)
            .execute(&pool)
            .await
            .unwrap();
    }
    test_sql!(
        "INSERT INTO search_chunked (source_id, document_uuid, text_hash_blake3, text_version) \
         VALUES ('mail', 'd', 'h', 1)"
    )
    .query()
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

/// The shapes this file says a cache from before the vectors file was
/// in are the ones those builds recorded: were either to drift, the
/// cache would be emptied instead of moved.
#[test]
fn the_shape_before_the_file_is_the_one_libraries_hold() {
    let before = before_the_file();
    assert_eq!(
        before.tables,
        "819354133eed18be9605e86cc206456aecbf3859ed4dde8722162cc048f748e6"
    );
    assert_eq!(
        before.indexes.as_deref(),
        Some("a734a41a1eed7219995f70a3cd12a289f1b309e544159b56d8e427dfe42bffed")
    );
}

/// A cache from before the vectors file is moved into one when opened:
/// every vector of the model is kept, each bit for bit what search held
/// of it, a vector of zeros held in no slot; its chunks are kept, since
/// only the keys' index left its indexes; and the 32-bit copy is gone.
#[tokio::test]
async fn a_cache_from_before_the_file_moves_every_vector_into_it() {
    let dir = tempfile::tempdir().unwrap();
    for opened_as_its_owner in [false, true] {
        let path = dir
            .path()
            .join(format!("{opened_as_its_owner}"))
            .join("cache.sqlite");
        let model = MODEL_BEFORE_KEYS.to_string();
        let vectors: Vec<(String, Vec<f32>)> = (0..CONVERT_PAGE as usize + 3)
            .map(|i| {
                let v: Vec<f32> = (0..4)
                    .map(|j| ((i * 7 + j * 3) % 11) as f32 - 5.0)
                    .collect();
                (format!("h{i:05}"), v)
            })
            .collect();
        let mut rows: Vec<(&str, &str, Vec<f32>)> = vectors
            .iter()
            .map(|(hash, v)| (model.as_str(), hash.as_str(), v.clone()))
            .collect();
        rows.push((model.as_str(), "zeros", vec![0.0; 4]));
        rows.push(("another", "wider", vec![1.0; 6]));
        before_the_vectors_file(&path, &rows).await;
        assert!(needs_rewrite(&path).await.unwrap(), "set up");

        let index = dir.path().join(format!("{opened_as_its_owner}.db.sqlite"));
        crate::store::Index::open(&index)
            .await
            .unwrap()
            .close()
            .await;
        let e = crate::Reader::open(&index, &path).await.err().unwrap();
        assert!(
            datalib_store_meta::other_shape(&e).is_some(),
            "refused, not read"
        );

        if opened_as_its_owner {
            InferenceCache::open(&path).await.unwrap().close().await;
        } else {
            rewrite(&path).await.unwrap();
        }
        assert!(!needs_rewrite(&path).await.unwrap());
        let cache = InferenceCache::open(&path).await.unwrap();
        assert!(
            cache.chunked(&model, "mail").await.unwrap().is_empty(),
            "its chunks are cut again by node"
        );
        let mut hashes: Vec<String> = vectors.iter().map(|(h, _)| h.clone()).collect();
        hashes.push(h("zeros"));
        let got = cache.get(&model, &hashes).await.unwrap();
        for (hash, v) in &vectors {
            assert_eq!(got[hash], kept(v), "{hash}");
        }
        assert_eq!(got[&h("zeros")], [0.0; 4]);
        assert_eq!(
            cache.missing("another", &[h("wider")]).await.unwrap(),
            [h("wider")],
            "another length is left behind"
        );
        let file = vector_file::path(&path, &model, 1);
        let want = vectors.len() as u64 * 4 * 2;
        assert_eq!(std::fs::metadata(file).unwrap().len(), want);
        let columns: Vec<String> = test_sql!("SELECT name FROM pragma_table_info('vectors')")
            .query_scalar()
            .fetch_all(&cache.pool)
            .await
            .unwrap();
        assert_eq!(columns, ["model", "hash", "slot"]);
        let indexes: Vec<String> =
            test_sql!("SELECT name FROM sqlite_master WHERE name = 'vectors_keys'")
                .query_scalar()
                .fetch_all(&cache.pool)
                .await
                .unwrap();
        assert!(indexes.is_empty(), "{indexes:?}");
        cache.close().await;
        crate::Reader::open(&index, &path)
            .await
            .unwrap()
            .unwrap()
            .close()
            .await;
    }
}

/// The shapes this file says a cache with one vectors file was in are the
/// ones those builds recorded: were either to drift, the cache would be
/// emptied, or its chunks cut again, instead of named for their model.
#[test]
fn the_shape_before_keys_is_the_one_libraries_hold() {
    let before = before_keys();
    assert_eq!(
        before.tables,
        "e0b868ef2cfff1ca443975a59d03022ef485f9eb27d0f4575c7957bd224cf977"
    );
    assert_eq!(
        before.indexes.as_deref(),
        Some("a5f73c54f7fe968230289e832a534f47aafaacec54e1c43233bac46266d631cf")
    );
}

/// A cache at `path` as a build with one vectors file for every model left
/// it, made the way those builds made it from a cache before the file:
/// `rows`' vectors in `vectors.1.f16`, and document `d` of `mail` cut
/// into one chunk, named by `rows`' first hash.
async fn with_one_file(path: &Path, rows: &[(&str, &str, Vec<f32>)]) {
    before_the_vectors_file(path, rows).await;
    let pool = crate::file::open(path, &[], WAIT).await.unwrap();
    assert!(convert(&pool, path).await.unwrap(), "set up");
    test_sql!(
        "INSERT INTO search_chunks \
         (doc_id, seq, start_byte, end_byte, first_section, last_section, hash) \
         SELECT doc_id, 0, 0, 5, 0, 0, ? FROM search_chunked WHERE document_uuid = 'd'"
    )
    .query()
    .bind(rows[0].1)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    assert!(vector_file::path_before_keys(path, 1).exists(), "set up");
}

/// A cache with one vectors file names it, and every chunk, for the one
/// model those builds embedded with: every vector reads back as it was,
/// from a file named for its model, the old name gone; the chunks, filed
/// by their place in the whole document, are dropped to be cut again by
/// node; and another model's vector, which their sweep deleted, is gone. A file left at the new name by an
/// interruption is replaced.
#[tokio::test]
async fn a_cache_with_one_file_names_it_for_its_model() {
    let dir = tempfile::tempdir().unwrap();
    for opened_as_its_owner in [false, true] {
        let path = dir
            .path()
            .join(format!("{opened_as_its_owner}"))
            .join("cache.sqlite");
        let model = MODEL_BEFORE_KEYS;
        let vectors: Vec<(String, Vec<f32>)> = (0..5)
            .map(|i| (format!("h{i}"), vec![i as f32 + 1.0, -1.0, 2.0, 0.5]))
            .collect();
        let mut rows: Vec<(&str, &str, Vec<f32>)> = vectors
            .iter()
            .map(|(hash, v)| (model, hash.as_str(), v.clone()))
            .collect();
        rows.push(("another", "same length", vec![1.0; 4]));
        with_one_file(&path, &rows).await;
        std::fs::write(
            vector_file::path(&path, model, 1),
            b"left by an interruption",
        )
        .unwrap();
        assert!(needs_rewrite(&path).await.unwrap(), "set up");

        let index = dir.path().join(format!("{opened_as_its_owner}.db.sqlite"));
        crate::store::Index::open(&index)
            .await
            .unwrap()
            .close()
            .await;
        let e = crate::Reader::open(&index, &path).await.err().unwrap();
        assert!(
            datalib_store_meta::other_shape(&e).is_some(),
            "refused, not read"
        );

        if opened_as_its_owner {
            InferenceCache::open(&path).await.unwrap().close().await;
        } else {
            rewrite(&path).await.unwrap();
        }
        assert!(!needs_rewrite(&path).await.unwrap());
        assert!(!vector_file::path_before_keys(&path, 1).exists());
        // Another model's vector keeps its bytes in an unnamed slot
        // until the file is compacted.
        assert_eq!(
            std::fs::metadata(vector_file::path(&path, model, 1))
                .unwrap()
                .len(),
            (vectors.len() as u64 + 1) * 4 * 2
        );
        let cache = InferenceCache::open(&path).await.unwrap();
        let hashes: Vec<String> = vectors.iter().map(|(h, _)| h.clone()).collect();
        let got = cache.get(model, &hashes).await.unwrap();
        for (hash, v) in &vectors {
            assert_eq!(got[hash], kept(v), "{hash}");
        }
        assert_eq!(
            cache.missing("another", &[h("same length")]).await.unwrap(),
            [h("same length")]
        );
        assert!(
            cache.chunked(model, "mail").await.unwrap().is_empty(),
            "its chunks are cut again by node"
        );
        cache.close().await;
        crate::Reader::open(&index, &path)
            .await
            .unwrap()
            .unwrap()
            .close()
            .await;
    }
}

/// A cache holding `a`, then marked as reshaped by `version`: its
/// recorded tables are no longer this build's.
async fn reshaped_by(version: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let cache = InferenceCache::open(&path).await.unwrap();
    cache.put("gemma", &[(h("a"), vec![0.5])]).await.unwrap();
    test_sql!("UPDATE _datalib_meta SET value = 'another' WHERE key = 'schema_hash'")
        .query()
        .execute(&cache.pool)
        .await
        .unwrap();
    test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = 'datalib_version'")
        .query()
        .bind(version)
        .execute(&cache.pool)
        .await
        .unwrap();
    cache.close().await;
    (dir, path)
}

async fn vectors_held(path: &Path) -> i64 {
    let pool = crate::file::open(path, &[], WAIT).await.unwrap();
    let n = test_sql!("SELECT count(*) FROM vectors")
        .query_scalar()
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    n
}

/// An older build opening a cache a newer line reshaped refuses it,
/// naming the build that wrote it, and keeps every vector: emptying
/// it would cost the library every embedding.
#[tokio::test]
async fn a_cache_a_newer_line_reshaped_is_refused_and_kept() {
    let (_dir, path) = reshaped_by("99.0.0").await;
    let err = match InferenceCache::open(&path).await {
        Ok(_) => panic!("a cache a newer line wrote was opened"),
        Err(e) => e,
    };
    let newer = err
        .chain()
        .find_map(|e| e.downcast_ref::<datalib_store_meta::NewerBuild>())
        .unwrap_or_else(|| panic!("not refused as newer: {err:#}"));
    assert_eq!(newer.wrote, "99.0.0");
    assert_eq!(vectors_held(&path).await, 1);
    assert!(vector_file::path(&path, "gemma", 1).exists());
}

/// A cache an older line wrote in another shape is still emptied and
/// made again in this build's, its vectors file with it.
#[tokio::test]
async fn a_cache_an_older_line_wrote_in_another_shape_is_emptied() {
    let (_dir, path) = reshaped_by("0.0.1").await;
    let cache = InferenceCache::open(&path).await.unwrap();
    assert_eq!(cache.missing("gemma", &[h("a")]).await.unwrap(), [h("a")]);
    assert!(!vector_file::path(&path, "gemma", 1).exists());
    cache.close().await;
}

/// The vectors' shape is the one every library's cache records: a
/// change to [`DDL`] moves this hash, and opening a cache in another
/// shape empties it, which costs a library every embedding it holds.
#[test]
fn the_vectors_shape_is_the_one_libraries_hold() {
    assert_eq!(
        datalib_store_meta::schema_hash(DDL),
        "ca47549be34e7e444458cef73af0da25a7722ce5ecda9f8fbfe43d5445e31b0f"
    );
}

/// An open's cleanup beside a compaction that has written the next
/// generation and not yet committed it leaves that file alone: it waits
/// for the compaction's write lock, here refused at once, and after the
/// commit deletes only the generation replaced. Read without the lock, it
/// deleted the file being written, and the compaction then committed a
/// generation whose file was gone.
#[tokio::test]
async fn an_open_beside_a_compaction_keeps_its_uncommitted_file() {
    let (dir, cache) = open().await;
    let path = dir.path().join("cache.sqlite");
    cache
        .put("gemma", &[(h("a"), vec![1.0, 0.0])])
        .await
        .unwrap();
    let at = vector_file::read(&mut cache.pool.acquire().await.unwrap(), "gemma")
        .await
        .unwrap()
        .unwrap();

    let compaction = crate::file::open(&path, &[], WAIT).await.unwrap();
    let mut tx = compaction.begin_with("BEGIN IMMEDIATE").await.unwrap();
    std::fs::copy(
        vector_file::path(&path, "gemma", 1),
        vector_file::path(&path, "gemma", 2),
    )
    .unwrap();
    let next = Committed {
        generation: 2,
        ..at
    };
    vector_file::write(&mut tx, "gemma", &next).await.unwrap();

    // Refused the write lock at once rather than waiting for it.
    let impatient = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .busy_timeout(Duration::ZERO),
        )
        .await
        .unwrap();
    let e = remove_unnamed_files(&impatient, &path).await.unwrap_err();
    assert!(format!("{e:#}").contains("locked"), "{e:#}");
    assert!(
        vector_file::path(&path, "gemma", 2).exists(),
        "the file being written"
    );

    tx.commit().await.unwrap();
    compaction.close().await;
    remove_unnamed_files(&impatient, &path).await.unwrap();
    impatient.close().await;
    assert!(
        !vector_file::path(&path, "gemma", 1).exists(),
        "the generation replaced"
    );
    assert_eq!(
        cache.get("gemma", &[h("a")]).await.unwrap()[&h("a")],
        [1.0, 0.0]
    );
    cache.close().await;
}

/// The vectors every library held before keys, EmbeddingGemma 300M's, are
/// kept beside the pinned model's until the two are compared: were their
/// model off the sweep's list, the migration would rename their file only
/// for the next sweep to delete it.
#[test]
fn the_model_before_keys_is_kept_beside_the_pinned_one() {
    let kept = crate::kept_models();
    assert_ne!(kept[0], MODEL_BEFORE_KEYS, "the pinned model is a new one");
    assert!(kept.iter().any(|k| k == MODEL_BEFORE_KEYS), "{kept:?}");
}

/// The indexes a cache from before images records: were this to drift, a
/// library's cache would lose its chunks, and every document would be cut
/// again, instead of gaining the image table beside them.
#[test]
fn the_shape_before_images_is_the_one_libraries_hold() {
    assert_eq!(before_images().tables, shape().tables);
    assert_eq!(
        before_images().indexes.as_deref(),
        Some("ac6867c8def69334aeb8333f38343cc2bbef6dae1459ecbb2e35242fbc9f5b9f")
    );
}

/// A cache from before images, made as those builds made it, keeps its
/// vectors and gains the image table; its chunks, filed by their place in
/// the whole document, are dropped to be cut again by node.
#[tokio::test]
async fn a_cache_from_before_images_keeps_its_vectors_and_gains_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let pool = crate::file::open(&path, &[], WAIT).await.unwrap();
    let ddl: Vec<&str> = DDL
        .iter()
        .chain(&crate::chunked::DDL_BEFORE_NODES)
        .copied()
        .collect();
    crate::file::keep_in_shape(
        &pool,
        &path,
        StoreKind::InferenceCache,
        &before_images(),
        &ddl,
        crate::chunked::TABLES,
    )
    .await
    .unwrap();
    let model = crate::model_key();
    test_sql!(
        "INSERT INTO search_chunked (doc_id, model, source_id, document_uuid, \
         text_hash_blake3, text_version) VALUES (1, ?, 'mail', 'd', 'h', 1)"
    )
    .query()
    .bind(&model)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let cache = InferenceCache::open(&path).await.unwrap();
    assert!(cache.chunked(&model, "mail").await.unwrap().is_empty());
    assert!(cache.images(&model, "mail").await.unwrap().is_empty());
    let meta = datalib_store_meta::read(&cache.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(meta.shape(), shape());
    cache.close().await;
}

/// The indexes a cache from before nodes records, its chunks filed by
/// their place in the whole document: were this to drift, a library's
/// cache would lose its pictures too, and every `embed_images` would read
/// them all again.
#[test]
fn the_shape_before_nodes_is_the_one_libraries_hold() {
    assert_eq!(before_nodes().tables, shape().tables);
    assert_eq!(
        before_nodes().indexes.as_deref(),
        Some("ac647246551c9202ac7b8380f599158a4b2089532500d1d20cd163b62ab675f9")
    );
}

/// A cache from before nodes keeps its vectors and its filed pictures;
/// its chunks are dropped, to be cut again by node.
#[tokio::test]
async fn a_cache_from_before_nodes_keeps_its_vectors_and_pictures() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let pool = crate::file::open(&path, &[], WAIT).await.unwrap();
    let ddl: Vec<&str> = DDL
        .iter()
        .chain(&crate::chunked::DDL_BEFORE_NODES)
        .chain(&crate::images::DDL)
        .copied()
        .collect();
    crate::file::keep_in_shape(
        &pool,
        &path,
        StoreKind::InferenceCache,
        &before_nodes(),
        &ddl,
        crate::chunked::TABLES,
    )
    .await
    .unwrap();
    let model = crate::model_key();
    for sql in [
        test_sql!(
            "INSERT INTO search_chunked (doc_id, model, source_id, document_uuid, \
             text_hash_blake3, text_version) VALUES (1, ?, 'mail', 'd', 'h', 1)"
        ),
        test_sql!(
            "INSERT INTO search_images (model, source_id, node_uuid, picture, document_uuid, \
             render, hash, not_embedded) VALUES (?, 'mail', 'n', '', 'd', 'r', 'p', NULL)"
        ),
    ] {
        sql.query().bind(&model).execute(&pool).await.unwrap();
    }
    pool.close().await;
    let cache = InferenceCache::open(&path).await.unwrap();
    cache.put(&model, &[(h("a"), vec![1.0])]).await.unwrap();
    cache.close().await;

    let cache = InferenceCache::open(&path).await.unwrap();
    assert!(cache.chunked(&model, "mail").await.unwrap().is_empty());
    assert_eq!(cache.images(&model, "mail").await.unwrap().len(), 1);
    assert!(cache.missing(&model, &[h("a")]).await.unwrap().is_empty());
    let meta = datalib_store_meta::read(&cache.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(meta.shape(), shape());
    cache.close().await;
}

/// The indexes a cache that counts no discards records: were this to
/// drift, a library's cache would lose its chunks and pictures, and every
/// document would be cut and every picture read again.
#[test]
fn the_shape_before_discards_is_the_one_libraries_hold() {
    assert_eq!(before_discards().tables, shape().tables);
    assert_eq!(
        before_discards().indexes.as_deref(),
        Some("4967d7da22f5ed5f69c87efeea3c4c225f8af79e5cbc840851ad3c47451b6586")
    );
}

/// A cache at `path` as a build that counted no discards left it, holding
/// one cut document and one vector.
async fn before_it_counted_discards(path: &Path, model: &str) {
    let pool = crate::file::open(path, &[], WAIT).await.unwrap();
    let ddl: Vec<&str> = DDL
        .iter()
        .chain(&crate::chunked::DDL)
        .chain(&crate::images::DDL)
        .copied()
        .collect();
    crate::file::keep_in_shape(
        &pool,
        path,
        StoreKind::InferenceCache,
        &before_discards(),
        &ddl,
        &["search_chunked", "search_cut_nodes", "search_chunks"],
    )
    .await
    .unwrap();
    test_sql!(
        "INSERT INTO search_chunked (doc_id, model, source_id, document_uuid, \
         text_hash_blake3, text_version) VALUES (1, ?, 'mail', 'd', 'h', 1)"
    )
    .query()
    .bind(model)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

#[tokio::test]
async fn a_cache_that_counted_no_discards_keeps_everything_filed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cache.sqlite");
    let model = crate::model_key();
    before_it_counted_discards(&path, &model).await;
    let cache = InferenceCache::open(&path).await.unwrap();
    assert_eq!(cache.chunked(&model, "mail").await.unwrap().len(), 1);
    let meta = datalib_store_meta::read(&cache.pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(meta.shape(), shape());
    cache.close().await;
}

/// An upgrade that empties the chunk tables leaves every vector unnamed
/// until its source is cut again. A sweep once one source was cut, as a
/// sync stopped part way leaves it, deleted every other source's vectors.
#[tokio::test]
async fn a_library_part_cut_again_keeps_the_vectors_it_has_not_reached() {
    let dir = tempfile::tempdir().unwrap();
    let cache = InferenceCache::open(&dir.path().join("cache.sqlite"))
        .await
        .unwrap();
    let model = crate::model_key();
    let not_reached = h("chat's");
    cache
        .put(&model, &[(not_reached.clone(), vec![1.0])])
        .await
        .unwrap();
    let doc = crate::IndexDoc {
        source_id: "mail".into(),
        document_uuid: "d".into(),
        key: crate::IndexKey::drawn_now("h"),
        title: "Planning".into(),
        head: None,
        context: String::new(),
        sections: vec![crate::IndexSection {
            order_key: "0".into(),
            parts: Vec::new(),
            uuid: Some("m".into()),
            text: "lunch on friday".into(),
            lead: None,
        }],
    };
    let cut = crate::ChunkedDoc::cut(&doc, &crate::chunk::four_bytes_a_token).unwrap();
    cache.file_chunks(&model, &[cut]).await.unwrap();
    assert_eq!(cache.sweep(std::slice::from_ref(&model)).await.unwrap(), 0);
    assert!(cache
        .missing(&model, &[not_reached])
        .await
        .unwrap()
        .is_empty());
    cache.close().await;
}
