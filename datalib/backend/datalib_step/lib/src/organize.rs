//! The render step of a source that is a list of `organize` functions:
//! `datalib_etl_organize` decides what a run owes and keeps the store
//! right; this gives it the stores and says how far it is.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{self, BlobCas};
use datalib_etl::checkpointer::Checkpointer;
use datalib_etl::doltlite_raw::{self, Reader as RawStore};
use datalib_etl::progress::Progress;
use datalib_etl_organize::{shape_hash, Batch, Limits, Observer, Report, Run, Source};
use datalib_etl_render::indexed_markdown::{blocking, schema_hash, IndexedMarkdownStore};
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::render_cursor::RenderCursorRow;
use datalib_sql::sql;
use serde_json::{Map, Value};

use crate::render::{report_holdings, RenderReport, RenderSource};

/// What every node of a source depends on besides its rows, by the key it is
/// stored under: a run whose params are not the stored ones makes every node
/// again. The first is a person's, and the rest are the build's.
const OWN_PARAM: &str = "organize";
/// The source's version.
const VERSION_PARAM: &str = "_organize_version";
/// A hash of its `organize_` tables.
const TABLES_PARAM: &str = "_organize_tables";
/// A hash of the render store's own tables.
const STORE_SCHEMA_PARAM: &str = "_store_schema";
/// What a handle normalizes to.
const HANDLE_RULES_PARAM: &str = "_handle_rules";
/// What the shared writers put on every source's pages.
const SHARED_RULES_PARAM: &str = "_shared_render_rules";

pub fn declared_params(source: &dyn Source) -> Value {
    let mut params = params_of(source.params(), source.version());
    params[TABLES_PARAM] = shape_hash(source).into();
    params
}

/// What a render with these settings, at this version, declares.
pub(crate) fn params_of(own: String, version: u32) -> Value {
    let params = [
        (OWN_PARAM, Value::from(own)),
        (VERSION_PARAM, Value::from(version)),
        (STORE_SCHEMA_PARAM, Value::from(schema_hash())),
        (
            HANDLE_RULES_PARAM,
            Value::from(datalib_handle::RULES_VERSION),
        ),
        (
            SHARED_RULES_PARAM,
            Value::from(datalib_etl_render::SHARED_RULES_VERSION),
        ),
    ];
    let params = params.map(|(key, value)| (key.to_string(), value));
    params.into_iter().collect::<Map<_, _>>().into()
}

/// The params that differ between `stored` and `declared`, by key.
fn changed_params(stored: &str, declared: &Value) -> Vec<String> {
    let stored: Map<String, Value> = serde_json::from_str(stored).unwrap_or_default();
    let empty = Map::new();
    let declared = declared.as_object().unwrap_or(&empty);
    let keys: BTreeSet<&String> = stored.keys().chain(declared.keys()).collect();
    keys.into_iter()
        .filter(|key| stored.get(*key) != declared.get(*key))
        .cloned()
        .collect()
}

/// Whether another build made what is under `rendered_root`, so that the next
/// run makes all of it again, which nothing else would say is owed. A param a
/// person changed is the runner's to notice.
pub fn another_build_made(rendered_root: &Path, declared: &Value) -> Result<bool> {
    let Some(store) = IndexedMarkdownStore::open_for_reading(rendered_root, None)? else {
        return Ok(false);
    };
    let cursor = store.cursor();
    store.close();
    let changed = cursor?.map(|c| changed_params(&c.params, declared));
    Ok(changed.is_some_and(|changed| changed.iter().any(|key| key != OWN_PARAM)))
}

/// What the raw store says its download could not do, as its reader sees it.
async fn download_problems(raw: &RawStore) -> Result<Vec<ProblemRow>> {
    let rows = sql!(
        "datalib_step.organize.read_download_problems",
        "SELECT * FROM problems ORDER BY problem_uuid"
    )
    .query()
    .fetch_all(raw.pool())
    .await
    .context("read the raw store's problems")?;
    rows.iter().map(ProblemRow::from_row).collect()
}

struct Stores {
    raw: RawStore,
    files: Option<BlobCas>,
}

impl Stores {
    /// The raw store at `pin`, or at its last commit; none where nothing
    /// was ever downloaded.
    async fn open(raw_db: &Path, pin: Option<&str>) -> Result<Option<Self>> {
        if !raw_db.exists() {
            return Ok(None);
        }
        let raw = doltlite_raw::open_reader(raw_db, pin).await;
        let raw = raw.with_context(|| format!("open {}", raw_db.display()))?;
        let Some(raw) = raw else { return Ok(None) };
        let files = match blob_cas::open_cas_for_render(raw_db).await {
            Ok(files) => files,
            Err(e) => {
                raw.close().await;
                return Err(e.context(format!("open the blob store beside {}", raw_db.display())));
            }
        };
        Ok(Some(Stores { raw, files }))
    }

    async fn close(self) {
        self.raw.close().await;
        if let Some(files) = self.files {
            files.close().await;
        }
    }
}

/// Seals the store as often as its cadence says, and reports each seal.
struct Sealing<'a> {
    name: &'a str,
    store: &'a IndexedMarkdownStore,
    progress: &'a Progress,
    checkpointer: Checkpointer,
    units: usize,
    docs: usize,
}

#[async_trait::async_trait]
impl Observer for Sealing<'_> {
    fn owed(&mut self, units: usize) {
        self.progress.set_length(Some((self.units + units) as u64));
    }

    fn batch(&mut self, batch: Batch) -> Result<bool> {
        self.units += batch.units;
        self.docs += batch.documents;
        self.progress.inc(batch.units as u64);
        if batch.documents > 0 {
            self.progress
                .metric("documents_rendered_total", &[], self.docs as i64);
        }
        self.checkpointer.wrote(batch.nodes.len() as u64);
        Ok(self.checkpointer.should_seal())
    }

    async fn seal(&mut self) -> Result<()> {
        let summary = format!(
            "render {}: checkpoint at {} document(s)",
            self.name, self.docs
        );
        let sealed = self.store.commit(&summary)?;
        let rows = self.checkpointer.pending();
        self.checkpointer.sealed();
        if let Some(hash) = sealed {
            self.progress
                .checkpoint_rows(&self.store.tree_of(&hash)?, rows);
        }
        report_holdings(self.progress, self.store.holdings()?);
        Ok(())
    }
}

pub fn organize_source(source: &dyn Source, run: RenderSource) -> Result<RenderReport> {
    let started = std::time::Instant::now();
    let RenderSource {
        name,
        provider,
        rendered_root,
        now,
        cadence,
        limits,
        raw_db,
        progress,
    } = run;
    let declared = declared_params(source).to_string();
    let store = IndexedMarkdownStore::open(&rendered_root, provider)
        .map(|s| s.with_now(&now))
        .with_context(|| format!("open render store for {name}"))?;
    let mut sealing = Sealing {
        name: &name,
        store: &store,
        progress: &progress,
        checkpointer: Checkpointer::new(cadence),
        units: 0,
        docs: 0,
    };
    let ran = blocking(async {
        let Some(stores) = Stores::open(&raw_db, None).await? else {
            return Ok(None);
        };
        let run = Run {
            source,
            params: &declared,
            raw: &stores.raw,
            raw_db: &raw_db,
            blobs: stores.files.as_ref(),
            store: &store,
            limits,
        };
        let ran = run.bring_up_to_date(&mut sealing).await;
        let commit = stores.raw.pin().commit().to_string();
        let found = download_problems(&stores.raw).await;
        stores.close().await;
        anyhow::Ok(Some((ran?, commit, found?)))
    });
    let ran: Option<(Report, String, Vec<ProblemRow>)> = match ran {
        Ok(ran) => ran,
        Err(e) => {
            store.close();
            return Err(e.context(format!("organize {name}")));
        }
    };
    let (docs, unsealed) = (sealing.docs, sealing.checkpointer.pending());
    let mut removed = 0;
    if let Some((report, raw_commit, found)) = &ran {
        removed = report.documents_removed;
        log(&name, report, started.elapsed());
        let stored = store.cursor()?;
        // Its row says when, so it is written only when it says more.
        if report.moved || stored.is_none_or(|c| c.params != declared) {
            let stamp = datalib_time::split_stamp(&now);
            store.write_cursor(&RenderCursorRow {
                source_id: name.clone(),
                raw_commit: raw_commit.clone(),
                params: declared,
                rendered_at_utc: stamp.utc,
                tz_offset: stamp.tz_offset,
            })?;
        }
        // Last, so under nodes this store still holds.
        let step = datalib_store_meta::step_of(&raw_db)
            .with_context(|| format!("{} is in no step's tree", raw_db.display()))?;
        store
            .file_download_problems(&step, found, |table, id| source.nodes_of_record(table, id))
            .with_context(|| format!("file the problems of {name}'s download"))?;
    }
    let mut summary = format!("render {name}: {docs} document(s)");
    if removed > 0 {
        summary.push_str(&format!(", {removed} removed upstream"));
    }
    RenderReport::of(store, &summary, docs, removed, unsealed)
}

fn log(name: &str, report: &Report, took: std::time::Duration) {
    let units: Vec<String> = report
        .built
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(function, n)| format!("{n} {function}"))
        .collect();
    tracing::info!(
        source = name,
        everything_because = report.everything_because,
        raw_changes = report.raw_changes,
        units = units.join(", "),
        failed = report.failed,
        nodes = report.nodes,
        documents = report.documents,
        removed = report.documents_removed,
        owing_ms = report.owing_ms as u64,
        building_ms = report.building_ms as u64,
        writing_ms = report.writing_ms as u64,
        "organized in {:.1}s",
        took.as_secs_f64(),
    );
}

struct Handing<'a> {
    on_batch: &'a mut (dyn FnMut(Batch) -> Result<()> + Send),
}

#[async_trait::async_trait]
impl Observer for Handing<'_> {
    fn batch(&mut self, batch: Batch) -> Result<bool> {
        (self.on_batch)(batch)?;
        Ok(false)
    }
    async fn seal(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Hand `on_batch` what `source` makes, at the raw commit `pin`, of the
/// units a row that differs at `since` names. They are built in a store of
/// their own, which is thrown away.
pub(crate) fn made_at(
    source: &dyn Source,
    raw_db: &Path,
    pin: &str,
    since: &str,
    on_batch: &mut (dyn FnMut(Batch) -> Result<()> + Send),
) -> Result<()> {
    let scratch = tempfile::tempdir().context("make a directory for one side of a diff")?;
    let tree = scratch.path().join(source.id()).join("side");
    // It holds no row but these nodes', so its provider names nothing kept.
    let store = IndexedMarkdownStore::open(&tree, Provider::Test)?;
    let ran = blocking(async {
        let stores = Stores::open(raw_db, Some(pin)).await?;
        let stores = stores.with_context(|| format!("{} is empty", raw_db.display()))?;
        let run = Run {
            source,
            params: "",
            raw: &stores.raw,
            raw_db,
            blobs: stores.files.as_ref(),
            store: &store,
            limits: Limits::default(),
        };
        let ran = run.changed_since(since, &mut Handing { on_batch }).await;
        stores.close().await;
        ran.map(drop)
    });
    store.close();
    ran
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{commit, Bridge};
    use datalib_etl_organize::{text, Function, Output, Reader, Table, Units};
    use datalib_etl_render::grid_index::{build_grid_index, open_index};
    use datalib_etl_render::indexed_markdown::path_for;
    use datalib_sql::{test_sql_id, Sql};

    static RAW: Table = Table {
        name: "logs",
        key: "id",
        columns: &[],
    };
    static NARROW: Table = Table {
        name: "organize_logs",
        key: "id",
        columns: &[text("ship")],
    };
    static WIDE: Table = Table {
        name: "organize_logs",
        key: "id",
        columns: &[text("ship"), text("stardate")],
    };

    struct Logs(&'static [Function]);

    #[async_trait::async_trait]
    impl Source for Logs {
        fn id(&self) -> &str {
            "logs"
        }
        fn version(&self) -> u32 {
            1
        }
        fn raw(&self) -> Vec<&'static Table> {
            vec![&RAW]
        }
        fn functions(&self) -> &'static [Function] {
            self.0
        }
        async fn build(&self, _: &str, _: &str, _: &Reader) -> Result<Output> {
            Ok(Output::default())
        }
    }

    /// Nothing else says so: the tables are the engine's own, not the
    /// store's ladder's, and a source whose raw rows never change again
    /// would keep the old ones for good.
    #[test]
    fn a_store_whose_organize_tables_another_build_declared_owes_a_run() {
        static OLD: &[Function] = &[Function::new("log", Units::Rows(&RAW)).writes(&NARROW)];
        static NEW: &[Function] = &[Function::new("log", Units::Rows(&RAW)).writes(&WIDE)];
        let root = tempfile::tempdir().unwrap();
        let store = IndexedMarkdownStore::open(root.path(), Provider::Test).unwrap();
        store
            .write_cursor(&RenderCursorRow {
                source_id: "logs".into(),
                raw_commit: "c1".into(),
                params: declared_params(&Logs(OLD)).to_string(),
                rendered_at_utc: "2371-01-01T00:00:00.000000Z".into(),
                tz_offset: None,
            })
            .unwrap();
        store.commit("test").unwrap();
        store.close();
        for (functions, owed) in [(OLD, false), (NEW, true)] {
            let owes = another_build_made(root.path(), &declared_params(&Logs(functions))).unwrap();
            assert_eq!(owes, owed);
        }
    }

    async fn run(root: &Path) -> RenderReport {
        let source = crate::bridge::run_in(root);
        let ran = tokio::task::spawn_blocking(move || organize_source(&Bridge, source));
        ran.await.unwrap().unwrap()
    }

    fn raw_db(root: &Path) -> std::path::PathBuf {
        crate::bridge::run_in(root).raw_db
    }

    const SENT: &str = "INSERT INTO messages VALUES ('m1', 'bridge', 'Engage.')";

    /// Every download commits a `sync_runs` row, so a raw store's head moves
    /// on every sync. A render that then moved its own version would run
    /// everything downstream again with nothing to do.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_with_nothing_to_build_moves_no_version() {
        let root = tempfile::tempdir().unwrap();
        let raw = raw_db(root.path());
        commit(&raw, &[SENT]).await;
        let first = run(root.path()).await.head;
        assert!(first.is_some());
        assert_eq!(run(root.path()).await.head, first, "the same raw commit");
        commit(
            &raw,
            &[
                "CREATE TABLE noted (id TEXT)",
                "INSERT INTO noted VALUES ('x')",
            ],
        )
        .await;
        assert_eq!(
            run(root.path()).await.head,
            first,
            "a raw commit of nothing it reads"
        );
    }

    /// Spelled any other way, the index would run once more on every sync,
    /// for a commit it had already read at the seal.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_reports_its_head_as_the_store_spells_it() {
        let root = tempfile::tempdir().unwrap();
        commit(&raw_db(root.path()), &[SENT]).await;
        let report = run(root.path()).await;
        let store = path_for(&crate::bridge::run_in(root.path()).rendered_root);
        let head = doltlite_raw::content_version_at_path(&store).await.unwrap();
        let claims = crate::render::claims("bridge/render_markdown", &report);
        assert_eq!(claims[0].version, head.expect("the run committed"));
    }

    /// Whatever the raw rows did, the index a pass over each run leaves holds
    /// what the store does.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_index_follows_every_run() {
        let root = tempfile::tempdir().unwrap();
        let (raw, rendered) = (raw_db(root.path()), crate::bridge::run_in(root.path()));
        let index = datalib_core::layout::grid_index_db(root.path());
        let index = open_index(&index).await.unwrap();
        // The index files what the store has at the top under the source's node.
        const NODES: &str = "SELECT json_array(uuid, document_uuid, preview, item_count, \
            (SELECT uuid FROM datalib_nodes p WHERE p.uuid = n.parent_uuid AND p.source_id = 'bridge')) \
            FROM datalib_nodes n WHERE source_id = 'bridge' ORDER BY uuid";
        for (changes, nodes) in [
            (vec![SENT], 2),
            (
                vec!["INSERT INTO messages VALUES ('m2', 'bridge', 'Hold.'), ('m3', 'sickbay', 'Next.')"],
                5,
            ),
            (vec!["UPDATE messages SET says = 'Belay that.' WHERE id = 'm2'"], 5),
            (vec!["UPDATE messages SET chat_id = 'sickbay' WHERE id = 'm1'"], 5),
            (vec!["DELETE FROM messages WHERE chat_id = 'bridge'"], 3),
            (vec!["DELETE FROM messages", "INSERT INTO messages VALUES ('m2', 'bridge', 'Again.')"], 2),
            (vec!["DELETE FROM messages"], 0),
        ] {
            commit(&raw, &changes).await;
            run(root.path()).await;
            build_grid_index(&index, root.path(), |_: &str| {}, None)
                .await
                .unwrap();
            let store = path_for(&rendered.rendered_root);
            let store = doltlite_raw::open_reader(&store, None).await.unwrap().unwrap();
            let read = |pool: sqlx::SqlitePool| async move {
                let nodes = Sql::dynamic(test_sql_id!(), NODES);
                nodes.query_scalar::<String>().fetch_all(&pool).await.unwrap()
            };
            let made = read(store.pool().clone()).await;
            store.close().await;
            assert_eq!(made.len(), nodes, "{changes:?}: {made:?}");
            assert_eq!(read(index.clone()).await, made, "after {changes:?}");
        }
        index.close().await;
    }
}
