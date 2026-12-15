//! The `unified_grid_and_search_index` function: every source's render store, stacked into
//! the unified grid table at `unified_grid_and_search_index/unified_grid_and_search_index`,
//! then each searched source's documents into the search index's keyword
//! tables in the same file. It keeps the inference cache to the vectors a
//! chunk still names, and reports what search holds of each source.

use futures::future::BoxFuture;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_etl_render::grid_index::{
    build_grid_index_for, config_nodes, open_index, IndexProgress,
};
use datalib_schema::problems::{metric_label, Severity, METRIC};
use datalib_step_protocol::ConfigEntries;
use serde::Deserialize;

use crate::events::{Emitter, OutputClaim};
use crate::function::Function;
use crate::source::StepEnv;

/// The one tree this step writes, `unified_grid_and_search_index/unified_grid_and_search_index`, as the
/// applet that reads it resolves it from the data root.
pub fn out_rel() -> String {
    format!(
        "{}/{}",
        datalib_core::layout::UNIFIED_GRID_AND_SEARCH_INDEX_DIR,
        datalib_core::layout::INDEX_STEP_DIR
    )
}

/// The step's status during each pass after the sources' keywords.
const REMOVING: &str = "search index: removing sources no longer searched";
const SWEEPING: &str = "search index: deleting vectors no longer used";
const COUNTING: &str = "search index: counting each source's documents";

/// What a config may say to `unified_grid_and_search_index`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    /// Sources kept out of search: in the grid, and not found by their
    /// words or their meaning. Every other source this step reads is
    /// searched.
    #[serde(default)]
    pub not_searched: Vec<String>,
}

impl Params {
    pub fn from_json(params: serde_json::Value) -> Result<Params> {
        if params.is_null() {
            return Ok(Params::default());
        }
        serde_json::from_value(params).context("read unified_grid_and_search_index's params")
    }

    /// `sources` less the ones kept out of search.
    fn searched(&self, sources: &[String]) -> Vec<String> {
        sources
            .iter()
            .filter(|s| !self.not_searched.contains(s))
            .cloned()
            .collect()
    }
}

/// The inputs whose render store this step indexes: not a source's
/// time-series or occurrences step, which a config an older build wrote
/// names here for their problems; a reader finds those in the steps' own
/// stores.
fn render_inputs(inputs: &[String]) -> Vec<String> {
    inputs
        .iter()
        .filter(|input| {
            let function = input.rsplit_once('/').map_or("", |(_, f)| f);
            !matches!(
                Function::parse(function),
                Some(Function::RenderTimeSeries | Function::RenderOccurrences)
            )
        })
        .cloned()
        .collect()
}

/// The load's status line, and how far it has read each source's render
/// store, as `read{from=<that render step>}`: the runner takes it off the
/// queue it keeps for this step from that render. The pass's own queue is
/// in bytes of text (`queued_bytes`, `done_bytes_total`), which the Queue
/// and ETA cells read while it runs.
struct Loading<'a> {
    progress: &'a Progress,
    inputs: &'a [String],
}

impl IndexProgress for Loading<'_> {
    fn message(&self, msg: &str) {
        self.progress.set_message(msg);
    }

    fn loaded(&self, source: &str, documents: usize) {
        let from = format!("{source}/{}", datalib_etl::layout::RENDER_MARKDOWN_DIR);
        if self.inputs.contains(&from) {
            self.progress
                .metric(datalib_metrics::READ, &[("from", &from)], documents as i64);
        }
    }

    /// Said where the Sources card shows it, and counted, so a row whose
    /// queue stands still while the indexes are made reads as working,
    /// not stalled.
    fn search_indexes_built(&self, built: usize, of: usize) {
        self.progress
            .set_message(&datalib_etl_render::grid_index::building_search_indexes(
                built, of,
            ));
        self.progress
            .metric("search_indexes_built", &[], built as i64);
    }

    fn bytes(&self, done: i64, total: i64) {
        self.progress
            .metric(datalib_metrics::QUEUED_BYTES, &[], total - done);
        self.progress.metric(datalib_metrics::DONE_BYTES, &[], done);
    }
}

/// The step. It needs no embedding model: its keyword pass is SQLite's
/// FTS5, and each source's `embed` cuts the chunks the model reads.
pub fn run<'a>(
    data_root: &'a Path,
    env: &'a StepEnv,
    params: &'a Params,
    now: Option<&'a str>,
    emitter: &'a Emitter,
    stop: &'a StopFlag,
) -> BoxFuture<'a, Result<Vec<OutputClaim>>> {
    Box::pin(async move {
        let entries = ConfigEntries::from_env().map_err(anyhow::Error::msg)?;
        run_with_config(data_root, env, params, entries.as_ref(), now, emitter, stop).await
    })
}

/// The step over the config `entries` names. Handed none (an entry without
/// `config_entries = true`, or a run by hand), it leaves the config's rows
/// as they are.
pub(crate) async fn run_with_config(
    data_root: &Path,
    env: &StepEnv,
    params: &Params,
    entries: Option<&ConfigEntries>,
    now: Option<&str>,
    emitter: &Emitter,
    stop: &StopFlag,
) -> Result<Vec<OutputClaim>> {
    let db_path = datalib_core::layout::grid_index_db(data_root);
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pool = open_index(&db_path).await?;

    // The stores to read come from the graph, not from a directory scan:
    // the same rule the search step follows, so the two indexes agree on
    // what a source is.
    let render_inputs = render_inputs(&env.inputs);
    let sources = crate::index_steps::groups_from_inputs(&render_inputs);
    tracing::debug!(sources = %sources.join(", "), "the render stores the graph names");
    let progress = emitter.progress();
    let loading = || Loading {
        progress: &progress,
        inputs: &render_inputs,
    };
    let mut config_rows = 0;
    if let Some(entries) = entries {
        config_rows += config_nodes::write(&pool, entries, &loading())
            .await
            .context("write the config's groups and steps as rows")?;
    }
    let summary = build_grid_index_for(&pool, data_root, &sources, loading(), now, stop)
        .await
        .context("stack the per-source render stores")?;
    tracing::info!(
        // `read` is the one that says whether the cursors are working:
        // it is how many documents were pulled out of the per-source
        // stores at all, and on a steady-state run it should be 0.
        read = summary.documents_read,
        loaded = summary.documents_loaded,
        removed = summary.documents_removed,
        rows = summary.rows_inserted,
        problem_groups_read = summary.problems.groups_read,
        problems_put = summary.problems.rows_put,
        problems_removed = summary.problems.rows_removed,
        "the index is built"
    );

    // What this pass did, not a running total: the next pass reports
    // its own, so each is a gauge, and its name says which pass.
    for (name, n) in [
        ("last_pass_documents_read", summary.documents_read),
        ("last_pass_documents_loaded", summary.documents_loaded),
        ("last_pass_documents_removed", summary.documents_removed),
        ("last_pass_rows_inserted", summary.rows_inserted),
        ("last_pass_search_terms_written", summary.terms_written),
        (
            "last_pass_search_indexes_remade",
            summary.search_indexes_remade,
        ),
    ] {
        progress.metric(name, &[], n as i64);
    }
    if let Some(entries) = entries {
        config_rows += config_nodes::drop_gone(&pool, entries)
            .await
            .context("delete the rows of groups and steps the config no longer has")?;
        progress.metric("last_pass_config_rows_changed", &[], config_rows as i64);
    }
    // After the config's rows, which a problem about a run is under.
    if !stop.requested() {
        let started = Instant::now();
        let filed = datalib_etl_render::grid_index::problem_filing::file(&pool, entries)
            .await
            .context("file the steps' problems under what they are about")?;
        tracing::info!(
            written = filed.written,
            removed = filed.removed,
            took_ms = started.elapsed().as_millis() as u64,
            "filed the problems no render files"
        );
    }

    // The problems the index recorded itself, the way every step reports
    // what it found: what the Manage row for the index shows.
    let counts = datalib_etl_render::grid_index::own_problem_counts(&pool).await?;
    for severity in [Severity::Error, Severity::Warning] {
        progress.metric(
            METRIC,
            &[metric_label(severity)],
            counts.get(&severity).copied().unwrap_or(0),
        );
    }

    datalib_etl_render::grid_index::close_index(pool).await?;

    let searched = params.searched(&sources);
    if !stop.requested() && crate::search_index::empty_if_all_owed(data_root, &searched).await? {
        tracing::info!("another version drew every document; emptied the keyword index");
    }
    for source in &searched {
        if stop.requested() {
            break;
        }
        let done = crate::search_index::update_keywords(data_root, source, &progress, stop)
            .await
            .with_context(|| format!("keyword-index {source}"))?;
        progress.metric(
            "search_index_unsettled",
            &[("source", source.as_str())],
            done.left_for_next_pass as i64,
        );
        if done != crate::search_index::Done::default() {
            tracing::info!(
                source = %source,
                put = done.put,
                removed = done.removed,
                unsettled = done.left_for_next_pass,
                "the source's keywords are done"
            );
        }
    }
    if !stop.requested() {
        let started = Instant::now();
        progress.set_message(REMOVING);
        let dropped = crate::search_index::keep_searched(data_root, &searched).await?;
        tracing::info!(
            dropped,
            took_ms = started.elapsed().as_millis() as u64,
            "documents of sources no longer searched left the search index"
        );
        // No embed runs beside this step: each reads it, off disk, so the
        // runner keeps this step waiting while one does.
        let started = Instant::now();
        progress.set_message(SWEEPING);
        let swept = crate::search_index::sweep(data_root, &searched).await?;
        tracing::info!(
            swept,
            took_ms = started.elapsed().as_millis() as u64,
            "vectors no chunk names left the inference cache"
        );
        let started = Instant::now();
        progress.set_message(COUNTING);
        let held = datalib_search_index::holdings(data_root, &searched).await?;
        tracing::info!(
            sources = held.len(),
            took_ms = started.elapsed().as_millis() as u64,
            "counted what search holds of each source"
        );
        for h in &held {
            let labels = [("source", h.source.as_str())];
            progress.metric("search_documents", &labels, h.documents as i64);
            progress.metric(
                "search_documents_not_embedded",
                &labels,
                h.not_embedded as i64,
            );
        }
        progress.set_message(&holdings_summary(&held));
    }

    // The version, whether or not this pass changed anything: a pass that
    // moved nothing must still report the version it left, or the runner
    // takes it as new.
    let version = version(data_root).await?;

    // Every other source is sealed by now; this one is still a failure,
    // and the Manage row should say so.
    if !summary.sources_failed.is_empty() {
        let failed: Vec<String> = summary
            .sources_failed
            .iter()
            .map(|(source, why)| format!("{source}: {why}"))
            .collect();
        anyhow::bail!(
            "indexed every other source, but could not read {}:\n{}",
            summary.sources_failed.len(),
            failed.join("\n")
        );
    }

    match version {
        Some(version) => Ok(vec![OutputClaim {
            path: out_rel(),
            version,
            rows: None,
        }]),
        None => Ok(vec![]),
    }
}

/// The step's one-line account of what search holds.
fn holdings_summary(held: &[datalib_search_index::Holding]) -> String {
    let documents: usize = held.iter().map(|h| h.documents).sum();
    let left: usize = held.iter().map(|h| h.not_embedded).sum();
    format!(
        "{documents} documents in {} searched sources; {left} not embedded",
        held.len()
    )
}

/// What the step has published: the grid's generation, which the builder
/// raises once per source that moved, and the search index's, which every
/// keyword write raises. Each embed reads this step, so a keyword change
/// alone must move it too. `None` before the grid has a file.
pub async fn version(data_root: &Path) -> Result<Option<String>> {
    let path = datalib_core::layout::grid_index_db(data_root);
    if !path.is_file() {
        return Ok(None);
    }
    let pool = datalib_pin::open_reader(&path).await?;
    let grid = datalib_pin::generation(&pool).await;
    pool.close().await;
    let Some(grid) = grid? else {
        return Ok(None);
    };
    let reader = datalib_search_index::Reader::open(
        &path,
        &datalib_core::layout::inference_cache_db(data_root),
    )
    .await?;
    let search = match reader {
        Some(reader) => {
            let generation = reader.generation().await;
            reader.close().await;
            Some(generation?)
        }
        None => None,
    };
    Ok(Some(match search {
        Some(search) => format!("{grid}+search{search}"),
        None => grid,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// What the step's Manage row says about the whole search index.
    #[test]
    fn the_summary_adds_up_every_source() {
        let h = |source: &str, documents, not_embedded| datalib_search_index::Holding {
            source: source.to_string(),
            documents,
            not_embedded,
        };
        assert_eq!(
            holdings_summary(&[h("mail", 12, 0), h("notes", 3, 7)]),
            "15 documents in 2 searched sources; 7 not embedded"
        );
    }

    #[derive(Clone, Default)]
    struct Printed(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Printed {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Guards an upgrade whose sweep ran for half an hour under the status
    /// the last source's keyword pass had set.
    #[tokio::test(flavor = "multi_thread")]
    async fn each_pass_after_the_keywords_has_a_status_of_its_own() {
        let td = tempfile::tempdir().unwrap();
        let printed = Printed::default();
        let env = StepEnv {
            step: out_rel(),
            group: datalib_core::layout::UNIFIED_GRID_AND_SEARCH_INDEX_DIR.into(),
            group_type: None,
            diff_source_type: None,
            function: Function::UnifiedGridAndSearchIndex,
            inputs: vec![
                "sickbay/render_markdown".into(),
                "ten-forward/render_markdown".into(),
            ],
        };
        run_with_config(
            td.path(),
            &env,
            &Params::default(),
            None,
            None,
            &Emitter::to_writer("test".into(), printed.clone()),
            &StopFlag::new(),
        )
        .await
        .unwrap();

        let printed = String::from_utf8(printed.0.lock().unwrap().clone()).unwrap();
        let said: Vec<String> = printed
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .filter(|e| e["event"] == "progress_message")
            .map(|e| e["msg"].as_str().unwrap().to_string())
            .collect();
        let keywords = said
            .iter()
            .rposition(|m| m == "search index: keywords for ten-forward")
            .unwrap_or_else(|| panic!("no keyword pass in {said:#?}"));
        assert_eq!(
            said[keywords + 1..],
            [
                REMOVING,
                SWEEPING,
                COUNTING,
                "0 documents in 2 searched sources; 0 not embedded"
            ]
        );
    }
}
