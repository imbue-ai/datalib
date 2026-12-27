//! Holds a source to what [`datalib_etl_organize`] promises: however its
//! raw rows changed, the store a run brings up to date is the one a run
//! from nothing makes. [`World`] is that for a source's own tests, on rows
//! a test makes up, and [`Followed`] on a raw store a download fills;
//! `main.rs` walks a real raw store's history.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use async_trait::async_trait;
use datalib_etl::download_problems::ProblemKey;
use datalib_etl::{blob_cas, doltlite_raw};
use datalib_etl_organize::{Batch, Limits, Observer, Report, Run, Source};
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_sql::{sql, sql_id, Sql};
use datalib_sql_work::{record_under, Ran, Recording};
use futures::TryStreamExt as _;
use sqlx::{Row as _, SqlitePool};

/// Every table a store built from nothing must have too, as a row count
/// and a sum of its rows' hashes, which is the same in any order.
pub type Contents = BTreeMap<String, (usize, u128)>;

pub async fn contents(store: &Path) -> Result<Contents> {
    let reader = doltlite_raw::open_reader(&path_for(store), None)
        .await?
        .context("the organized store holds nothing")?;
    let tables: Vec<String> = sql!(
        "organize_replay.list_tables",
        "SELECT name FROM sqlite_master WHERE type = 'table' \
           AND name NOT IN ('organize_raw_cursor', '_datalib_meta')"
    )
    .query_scalar()
    .fetch_all(reader.pool())
    .await?;
    let mut out = Contents::new();
    for table in tables {
        // Audited: every name is one of the store's own.
        let text = format!("SELECT * FROM \"{table}\"");
        let statement = Sql::dynamic(sql_id!("organize_replay.list_rows"), text);
        let mut rows = statement.query().fetch(reader.pool());
        let (mut n, mut sum) = (0, 0u128);
        while let Some(row) = rows.try_next().await? {
            n += 1;
            let mut hash = blake3::Hasher::new();
            for i in 0..row.columns().len() {
                match row.try_get::<Option<Vec<u8>>, _>(i) {
                    Ok(Some(v)) => hash.update(&v),
                    Ok(None) => hash.update(b"\0null"),
                    Err(_) => match row.try_get::<String, _>(i) {
                        Ok(v) => hash.update(v.as_bytes()),
                        Err(_) => hash.update(&row.try_get::<i64, _>(i)?.to_le_bytes()),
                    },
                };
                hash.update(b"\0|");
            }
            let half = hash.finalize().as_bytes()[..16].try_into()?;
            sum = sum.wrapping_add(u128::from_le_bytes(half));
        }
        drop(rows);
        out.insert(table, (n, sum));
    }
    reader.close().await;
    Ok(out)
}

struct EveryBatch<'a>(&'a IndexedMarkdownStore);

#[async_trait]
impl Observer for EveryBatch<'_> {
    fn batch(&mut self, _: Batch) -> Result<bool> {
        Ok(true)
    }
    async fn seal(&mut self) -> Result<()> {
        self.0.commit("organize: part").map(drop)
    }
}

/// Bring the store up to date and commit it, every batch on the way too:
/// one that is stopped is left half done.
pub async fn commit(run: &Run<'_>) -> Result<Report> {
    let report = run.bring_up_to_date(&mut EveryBatch(run.store)).await?;
    if report.finished {
        run.store.commit("organize")?;
    }
    Ok(report)
}

/// Bring `store` to what `source` makes of the raw store at the commit `at`.
pub async fn organize(
    source: &dyn Source,
    raw: &Path,
    at: &str,
    store: &Path,
    limits: Limits,
) -> Result<Report> {
    let files = blob_cas::open_cas_for_render(raw).await?;
    let raw_db = raw;
    let raw = doltlite_raw::open_reader(raw_db, Some(at))
        .await?
        .context("the raw store holds nothing")?;
    let store = IndexedMarkdownStore::open(store, Provider::Test)?
        // Every store that is compared is as if made at one time.
        .with_now("2369-04-15T00:00:00+00:00");
    let run = Run {
        source,
        params: &source.params(),
        raw: &raw,
        raw_db,
        blobs: files.as_ref(),
        store: &store,
        limits,
    };
    let report = commit(&run).await;
    store.close();
    if let Some(files) = files {
        files.close().await;
    }
    raw.close().await;
    report.with_context(|| format!("organize at {at}"))
}

/// What a source makes of a whole raw store: each document as its page
/// reads, by uuid, and every node.
pub struct Rendered {
    pub pages: BTreeMap<String, String>,
    pub nodes: Vec<DatalibNode>,
}

impl Rendered {
    /// The node of `kind` of the record upstream calls `id`.
    pub fn node(&self, kind: &str, id: &str) -> &DatalibNode {
        let mut found = self.nodes.iter();
        let found = found.find(|n| n.kind == kind && n.upstream_id.as_deref() == Some(id));
        found.unwrap_or_else(|| panic!("no {kind} of {id}"))
    }
}

/// What `source` makes of the raw store under `raw`, a step's directory.
pub async fn rendered(source: &dyn Source, raw: &Path) -> Result<Rendered> {
    let raw = doltlite_raw::db_path_for(raw);
    let reader = doltlite_raw::open_reader(&raw, None).await?;
    let reader = reader.context("the raw store holds nothing")?;
    let at = reader.pin().commit().to_string();
    reader.close().await;
    let out = tempfile::tempdir()?;
    organize(source, &raw, &at, out.path(), Limits::default()).await?;
    let store = IndexedMarkdownStore::open_for_reading(out.path(), None)?;
    let store = store.context("no store was made")?;
    let pages = store.document_texts()?;
    store.close();
    let reader = doltlite_raw::open_reader(&path_for(out.path()), None).await?;
    let reader = reader.context("no store was made")?;
    let nodes = sql!(
        "organize_replay.list_nodes",
        "SELECT * FROM datalib_nodes ORDER BY document_uuid, uuid"
    );
    let nodes = nodes.query_as().fetch_all(reader.pool()).await?;
    reader.close().await;
    Ok(Rendered { pages, nodes })
}

/// The store organized from a raw store, and brought up to date with it
/// each time that has a new commit.
pub struct Followed<S> {
    dir: tempfile::TempDir,
    source: S,
    raw: PathBuf,
}

impl<S: Source> Followed<S> {
    /// Of the raw store in `raw`, a step's directory.
    pub fn new(source: S, raw: &Path) -> Self {
        Followed {
            dir: tempfile::tempdir().expect("a directory"),
            source,
            raw: doltlite_raw::db_path_for(raw),
        }
    }

    fn store(&self) -> PathBuf {
        self.dir.path().join("tng/organized")
    }

    /// Organize what the raw store holds now, and list what is in the tree,
    /// each node as `kind name < parent` and each filing as `name @ place`.
    /// Panics unless the store is the one a run from nothing makes.
    pub async fn catch_up(&self) -> BTreeSet<String> {
        self.brought_up().await.expect("the change organized")
    }

    async fn raw_commit(&self) -> Result<String> {
        let reader = doltlite_raw::open_reader(&self.raw, None).await?;
        let reader = reader.context("the raw store has no commit")?;
        let commit = reader.pin().commit().to_string();
        reader.close().await;
        Ok(commit)
    }

    async fn brought_up(&self) -> Result<BTreeSet<String>> {
        let commit = self.raw_commit().await?;
        let fresh = tempfile::tempdir()?;
        // A problem names the step a store's tree is of, its last two
        // directories, so they are the same for both.
        let fresh = fresh.path().join("tng/organized");
        for store in [&self.store(), &fresh] {
            std::fs::create_dir_all(store.parent().expect("tng"))?;
            let limits = Limits::default();
            let report = organize(&self.source, &self.raw, &commit, store, limits).await?;
            assert_eq!(report.failed, 0, "a unit would not build");
        }
        let (kept, fresh) = (contents(&self.store()).await?, contents(&fresh).await?);
        assert_eq!(kept, fresh, "not what a run from nothing makes");
        let reader = doltlite_raw::open_reader(&path_for(&self.store()), None).await?;
        let reader = reader.context("the store holds nothing")?;
        let tree: Vec<String> = sql!(
            "organize_replay.list_tree",
            "SELECT n.kind || ' ' || coalesce(n.name, n.upstream_id) || \
                    CASE WHEN n.parent_uuid IS NULL THEN '' \
                         ELSE ' < ' || coalesce(p.name, 'nothing held') END \
               FROM datalib_nodes n LEFT JOIN datalib_nodes p ON p.uuid = n.parent_uuid \
              UNION ALL \
             SELECT n.name || ' @ ' || coalesce(p.name, 'nothing held') \
               FROM node_filings f JOIN datalib_nodes n ON n.uuid = f.node_uuid \
               LEFT JOIN datalib_nodes p ON p.uuid = f.under_uuid"
        )
        .query_scalar()
        .fetch_all(reader.pool())
        .await?;
        reader.close().await;
        Ok(tree.into_iter().collect())
    }

    /// Every answer the store holds, as `what it says -> what it answers`.
    pub async fn replies(&self) -> BTreeSet<String> {
        let reader = doltlite_raw::open_reader(&path_for(&self.store()), None).await;
        let reader = reader.expect("the store opens").expect("a store");
        let found: Vec<String> = sql!(
            "organize_replay.list_replies",
            "SELECT a.text || ' -> ' || b.text FROM edges e \
               JOIN sections a ON a.uuid = e.src_anchor_uuid \
               JOIN sections b ON b.uuid = e.dst_anchor_uuid \
              WHERE e.kind = (SELECT kind FROM edge_kinds WHERE name = 'reply_to')"
        )
        .query_scalar()
        .fetch_all(reader.pool())
        .await
        .expect("the store reads");
        reader.close().await;
        found.into_iter().collect()
    }

    /// Every link the store holds: the document it is in and the place in
    /// it, and the document and place it goes to.
    pub async fn links(&self) -> BTreeSet<[String; 4]> {
        let reader = doltlite_raw::open_reader(&path_for(&self.store()), None).await;
        let reader = reader.expect("the store opens").expect("a store");
        let found: Vec<(String, String, String, String)> = sql!(
            "organize_replay.list_links",
            "SELECT src_document_uuid, coalesce(src_anchor_uuid, ''), \
                    dst_document_uuid, coalesce(dst_anchor_uuid, '') FROM edges \
              WHERE kind = (SELECT kind FROM edge_kinds WHERE name = 'link')"
        )
        .query_as()
        .fetch_all(reader.pool())
        .await
        .expect("the store reads");
        reader.close().await;
        found.into_iter().map(|(a, b, c, d)| [a, b, c, d]).collect()
    }

    /// What the source could not do, each as `reason of what it is about`.
    pub async fn problems(&self) -> BTreeSet<String> {
        let reader = doltlite_raw::open_reader(&path_for(&self.store()), None).await;
        let reader = reader.expect("the store opens").expect("a store");
        let found: Vec<String> = sql!(
            "organize_replay.list_problems",
            "SELECT problem ->> 'reason' || ' of ' || scope_key FROM organize_problems"
        )
        .query_scalar()
        .fetch_all(reader.pool())
        .await
        .expect("the store reads");
        reader.close().await;
        found.into_iter().collect()
    }

    /// The name of the node over the problem of a download that could not
    /// fetch `record` of `table`. It is filed in the store, so call this last.
    pub async fn filed_under(&self, table: &str, record: &str) -> String {
        let row = ProblemRow::new(
            self.source.id(),
            Stage::Fetch,
            Scope::Entity(ProblemKey::record(table, record).as_str()),
            None,
            Severity::Error,
            Problem::record(Reason::FetchFailed, "HTTP 503"),
        );
        let found = [row.stamped(None, "2369-04-15T00:00:00Z", None)];
        let store = IndexedMarkdownStore::open(&self.store(), Provider::Test);
        let store = store.expect("the store opens");
        let names = |table: &str, record: &str| self.source.nodes_of_record(table, record);
        let filed = store.file_download_problems("tng/ingest", &found, names);
        filed.expect("the problem is filed");
        store.commit("file").expect("the store commits");
        store.close();
        let reader = doltlite_raw::open_reader(&path_for(&self.store()), None).await;
        let reader = reader.expect("the store opens").expect("a store");
        let under: Option<String> = sql!(
            "organize_replay.find_what_a_problem_is_under",
            "SELECT over.name FROM problem_nodes p \
               JOIN datalib_nodes n ON n.uuid = p.uuid \
               LEFT JOIN datalib_nodes over ON over.uuid = n.parent_uuid \
              WHERE p.step_id = 'tng/ingest'"
        )
        .query_scalar()
        .fetch_one(reader.pool())
        .await
        .expect("the store reads");
        reader.close().await;
        under.unwrap_or_else(|| "nothing held".to_string())
    }

    /// The one text column `sql` reads of the store.
    pub async fn read(&self, sql: Sql) -> Vec<String> {
        let reader = doltlite_raw::open_reader(&path_for(&self.store()), None).await;
        let reader = reader.expect("the store opens").expect("a store");
        let found = sql.query_scalar().fetch_all(reader.pool()).await;
        reader.close().await;
        found.expect("the store reads")
    }

    /// The document `uuid` as its page reads.
    pub fn page(&self, uuid: &str) -> String {
        let store = IndexedMarkdownStore::open_for_reading(&self.store(), None);
        let store = store.expect("the store opens").expect("a store");
        let text = store.document_text(uuid).expect("the store reads");
        store.close();
        text.unwrap_or_else(|| panic!("no document {uuid}"))
    }
}

/// A source, a raw store a test fills, and the store organized from it.
pub struct World<S> {
    followed: Followed<S>,
    raw: SqlitePool,
    /// The raw store's.
    dir: tempfile::TempDir,
}

impl<S> std::ops::Deref for World<S> {
    type Target = Followed<S>;
    fn deref(&self) -> &Followed<S> {
        &self.followed
    }
}

impl<S: Source> World<S> {
    /// An empty raw store with the tables `ddl` makes.
    pub async fn new(source: S, ddl: &[String]) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let ddl: Vec<&str> = ddl.iter().map(String::as_str).collect();
        let raw = doltlite_raw::open(&doltlite_raw::db_path_for(dir.path()), &ddl).await;
        World {
            raw: raw.expect("a raw store"),
            followed: Followed::new(source, dir.path()),
            dir,
        }
    }

    /// The raw step's directory.
    pub fn raw_dir(&self) -> &Path {
        self.dir.path()
    }

    /// Put `bytes` in the raw step's blob store, for a row to name by the
    /// hash this gives.
    pub async fn keep(&self, bytes: &[u8], content_type: &str) -> String {
        let blobs = blob_cas::BlobCas::open(&blob_cas::cas_path_for(&self.followed.raw)).await;
        let blobs = blobs.expect("a blob store");
        let hash = blobs.put(bytes, Some(content_type)).await;
        blobs.close().await;
        hash.expect("the bytes are kept")
    }

    /// Commit `statements`, and [`Followed::catch_up`].
    pub async fn after(&self, statements: &[&str]) -> BTreeSet<String> {
        self.commit(statements).await;
        self.catch_up().await
    }

    async fn commit(&self, statements: &[&str]) {
        for s in statements {
            let statement = Sql::dynamic(sql_id!("organize_replay.change_raw_rows"), *s).raw();
            let done = statement.execute(&self.raw).await;
            done.unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        let committed = doltlite_raw::commit_run(&self.raw, "change").await;
        committed.expect("the change committed");
    }

    /// Commit `statements`, and every statement it takes to follow them.
    async fn work_of(&self, statements: &[&str]) -> Vec<Ran> {
        self.commit(statements).await;
        let at = self.followed.raw_commit().await.expect("a commit");
        let kept = self.followed.store();
        std::fs::create_dir_all(kept.parent().expect("tng")).expect("a directory");
        let recorded = [self.raw_dir(), self.followed.dir.path()].map(record_under);
        let limits = Limits::default();
        let report = organize(&self.source, &self.followed.raw, &at, &kept, limits).await;
        assert_eq!(report.expect("the change organized").failed, 0);
        recorded.iter().flat_map(Recording::take).collect()
    }
}

/// What reads every node of a changed document, by design, to say when it
/// began and ended and who took part: what may grow where a test makes the
/// changed document itself longer.
pub const ADDS_UP: &[&str] = &[
    "etl.render.sums.read_ends",
    "etl.render.sums.read_people",
    "etl.render.sums.read_first_words",
];

/// Holds a source to doing no more for `change` where its raw store holds
/// more: each statement is counted in SQLite's own steps
/// ([`datalib_sql_work::grew`]), so a busy machine cannot fail it. `held`
/// makes the rows of the `i`th thing the store held before, and only the
/// statements named in `may_grow` may do more.
pub async fn costs_the_same_in_a_larger_store<S: Source>(
    [small, large]: [World<S>; 2],
    held: impl Fn(usize) -> Vec<String>,
    change: &[String],
    may_grow: &[&str],
) {
    let change: Vec<&str> = change.iter().map(String::as_str).collect();
    let mut work = Vec::new();
    for (world, n) in [(small, 20), (large, 400)] {
        let held: Vec<String> = (0..n).flat_map(&held).collect();
        let held: Vec<&str> = held.iter().map(String::as_str).collect();
        world.work_of(&held).await;
        work.push(world.work_of(&change).await);
    }
    let mut grew = datalib_sql_work::grew(&work[0], &work[1]);
    grew.retain(|line| !may_grow.iter().any(|name| line.contains(name)));
    assert!(
        grew.is_empty(),
        "these statements did more in a larger store:\n{}",
        grew.join("\n")
    );
}

/// `page` says each of `parts`, each after the one before it.
pub fn in_order(page: &str, parts: &[&str]) {
    let mut rest = page;
    for part in parts {
        let at = rest.find(part);
        let at = at.unwrap_or_else(|| panic!("no {part:?} left in:\n{page}"));
        rest = &rest[at + part.len()..];
    }
}
