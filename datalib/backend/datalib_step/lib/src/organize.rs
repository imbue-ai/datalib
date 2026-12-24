//! The render step of a source that is a list of `organize` functions:
//! `datalib_etl_organize` decides what a run owes and keeps the store
//! right; this gives it the stores and says how far it is.

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{self, BlobCas};
use datalib_etl::checkpointer::Checkpointer;
use datalib_etl::doltlite_raw::{self, Reader as RawStore};
use datalib_etl::progress::Progress;
use datalib_etl_organize::{shape_hash, Batch, Limits, Observer, Report, Run, Source};
use datalib_etl_render::indexed_markdown::{blocking, IndexedMarkdownStore};
use datalib_schema::providers::Provider;
use datalib_schema::render_cursor::RenderCursorRow;
use serde_json::Value;

use crate::render::{
    download_problems, report_holdings, with_the_builds, RenderReport, RenderSource,
};

/// The key the source's version sits under in the stored params, so that a
/// store another version made is known without the raw one.
pub(crate) const VERSION_PARAM: &str = "_organize_version";

/// The key a hash of its `organize_` tables sits under, for the same
/// reason: they are made again, and filled again, by the next run.
pub(crate) const TABLES_PARAM: &str = "_organize_tables";

/// What every node of the source depends on besides its rows.
pub fn declared_params(source: &dyn Source) -> Value {
    let own = [
        ("organize".to_string(), Value::from(source.params())),
        (VERSION_PARAM.to_string(), Value::from(source.version())),
        (TABLES_PARAM.to_string(), Value::from(shape_hash(source))),
    ];
    with_the_builds(own.into_iter()).into()
}

struct Stores {
    raw: RawStore,
    files: Option<BlobCas>,
}

impl Stores {
    /// The raw store at `pin`, or at its last commit; none where nothing
    /// was ever downloaded.
    async fn open(raw_db: &std::path::Path, pin: Option<&str>) -> Result<Option<Self>> {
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
        page_size,
        raw_db,
        progress,
        ..
    } = run;
    let raw_db = raw_db.context("a source that is organized has a raw store")?;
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
    let limits = Limits {
        units: page_size.render_units,
        bytes: page_size.bytes as usize,
        ..Limits::default()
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
        stores.close().await;
        ran.map(|report| Some((report, commit)))
    });
    let ran: Option<(Report, String)> = match ran {
        Ok(ran) => ran,
        Err(e) => {
            store.close();
            return Err(e.context(format!("organize {name}")));
        }
    };
    let (docs, unsealed) = (sealing.docs, sealing.checkpointer.pending());
    let mut removed = 0;
    if let Some((report, raw_commit)) = &ran {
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
        let found = download_problems(&raw_db, Some(raw_commit))
            .with_context(|| format!("read the download's problems for {name}"))?;
        let step = datalib_store_meta::step_of(&raw_db)
            .with_context(|| format!("{} is in no step's tree", raw_db.display()))?;
        store
            .file_download_problems(&step, &found, |table, id| source.nodes_of_record(table, id))
            .with_context(|| format!("file the problems of {name}'s download"))?;
    }
    let mut summary = format!("render {name}: {docs} document(s)");
    if removed > 0 {
        summary.push_str(&format!(", {removed} removed upstream"));
    }
    store
        .commit(&summary)
        .with_context(|| format!("commit render store for {name}"))?;
    let problems = store.own_problem_counts()?;
    let holdings = store.holdings()?;
    let head = store.content_version()?;
    store.close();
    Ok(RenderReport {
        docs,
        removed,
        holdings,
        problems,
        head,
        unsealed,
    })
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
    raw_db: &std::path::Path,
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
    use crate::planned_source::Renders;
    use datalib_etl_organize::{text, Function, Output, Reader, Table, Units};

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
        static OLD: &[Function] = &[Function::new("log", Units::Rows(&RAW)).writes(&NARROW, &[])];
        static NEW: &[Function] = &[Function::new("log", Units::Rows(&RAW)).writes(&WIDE, &[])];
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
            let renders = Renders::Organize(Box::new(Logs(functions)));
            let owes = crate::render::another_version_rendered(root.path(), &renders).unwrap();
            assert_eq!(owes, owed);
        }
    }
}
