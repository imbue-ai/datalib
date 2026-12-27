//! The `unified_grid_and_search_index` function: every source's render store, stacked into
//! the unified grid table at `unified_grid_and_search_index/unified_grid_and_search_index`,
//! then each searched source's documents into the search index's keyword
//! tables in the same file. It keeps the inference cache to the vectors a
//! chunk still names, and reports what search holds of each source.

use futures::future::BoxFuture;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use datalib_contacts::read::ContactsReader;
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_etl_render::grid_index::{
    build_grid_index_for, config_nodes, open_index, IndexProgress,
};
use datalib_search_index::Names;
use datalib_step_protocol::ConfigEntries;
use serde::Deserialize;

use crate::events::{Emitter, OutputClaim};
use crate::function::Function;
use crate::search_index::Naming;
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

/// What a config may say to `unified_grid_and_search_index`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    /// Sources kept out of search: in the grid, and not found by their
    /// words or their meaning. Every other source this step reads is
    /// searched.
    #[serde(default)]
    pub not_searched: Vec<String>,
    #[serde(default)]
    pub resolve_names: ResolveNames,
}

/// The name a message is indexed and embedded under where its record names
/// someone by handle alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveNames {
    /// None: words find what was said, `from:` finds who said it, and a
    /// name that changes moves nothing here.
    #[default]
    Off,
    /// The one on their card in that source. Words find them too, and a
    /// name that changes files its source's documents again.
    Source,
    /// The one of the contact a person linked them to, else as `Source`.
    ContactOrSource,
}

impl Params {
    pub fn from_json(params: serde_json::Value) -> Result<Params> {
        if params.is_null() {
            return Ok(Params::default());
        }
        serde_json::from_value(params).context("read unified_grid_and_search_index's params")
    }

    async fn naming(&self, data_root: &Path) -> Result<Naming> {
        Ok(match self.resolve_names {
            ResolveNames::Off => Naming::Nobody,
            ResolveNames::Source => Naming::BySource,
            ResolveNames::ContactOrSource => {
                let mut names = Names::default();
                if let Some(contacts) = ContactsReader::open(data_root).await? {
                    let named = contacts.names().await;
                    contacts.close().await;
                    names = named?.into_iter().collect();
                }
                Naming::ByContact(names)
            }
        })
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

    fn loaded(&self, source: &str, nodes: usize) {
        let from = format!("{source}/{}", datalib_etl::layout::RENDER_MARKDOWN_DIR);
        if self.inputs.contains(&from) {
            self.progress
                .metric(datalib_metrics::READ, &[("from", &from)], nodes as i64);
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
        let own = datalib_etl_render::grid_index::unread_stores(&summary);
        let filed = datalib_etl_render::grid_index::problem_filing::file(&pool, entries, own, now)
            .await
            .context("file the steps' problems under what they are about")?;
        tracing::info!(
            written = filed.written,
            removed = filed.removed,
            took_ms = started.elapsed().as_millis() as u64,
            "filed the problems no render files"
        );
    }

    datalib_etl_render::grid_index::close_index(pool).await?;

    let searched = params.searched(&sources);
    if params.resolve_names == ResolveNames::ContactOrSource {
        let contacts = datalib_contacts::store_path(Path::new(""));
        emitter
            .will_read_file(data_root, &contacts)
            .context("hash the contacts store")?;
    }
    let naming = params
        .naming(data_root)
        .await
        .context("read the contacts' names, for `params.resolve_names`")?;
    if !stop.requested() && crate::search_index::empty_if_all_owed(data_root, &searched).await? {
        tracing::info!("another version drew every document; emptied the keyword index");
    }
    for source in &searched {
        if stop.requested() {
            break;
        }
        // Its rows stay as they were, and so do its words; the step fails
        // for it once the other sources are done.
        if summary
            .sources_failed
            .iter()
            .any(|(failed, _)| failed == source)
        {
            continue;
        }
        let done =
            crate::search_index::update_keywords(data_root, source, &naming, &progress, stop)
                .await
                .with_context(|| format!("keyword-index {source}"))?;
        if done != crate::search_index::Done::default() {
            tracing::info!(
                source = %source,
                put = done.put,
                removed = done.removed,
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
        let documents = crate::search_index::documents(data_root).await?;
        progress.metric("search_documents", &[], documents as i64);
        progress.set_message(&summary_line(documents, searched.len()));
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
/// How many are embedded is each `embed`'s to say: they run after this.
fn summary_line(documents: usize, sources: usize) -> String {
    format!("{documents} documents in {sources} searched sources")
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
    let pool = datalib_pin::open_reader_on_main(&path).await?;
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
    use serde_json::json;
    use std::sync::{Arc, Mutex};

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

    /// The setting as a config spells it, and the names each spelling asks
    /// for: a contact's by any handle it holds.
    #[tokio::test]
    async fn the_config_says_whose_names_the_index_holds() {
        let td = tempfile::tempdir().unwrap();
        let said = |spelled: serde_json::Value| async {
            let params: Params = serde_json::from_value(spelled)?;
            params.naming(td.path()).await
        };
        assert!(matches!(said(json!({})).await, Ok(Naming::Nobody)));
        let by = |spelled: &str| said(json!({ "resolve_names": spelled }));
        assert!(matches!(by("off").await, Ok(Naming::Nobody)));
        assert!(matches!(by("source").await, Ok(Naming::BySource)));
        let refused = by("contacts").await.unwrap_err().to_string();
        assert!(refused.contains("`contact_or_source`"), "{refused}");
        // No contact was ever made: nobody is linked to one.
        let Naming::ByContact(names) = by("contact_or_source").await.unwrap() else {
            panic!("not by contact");
        };
        assert!(names.is_empty());

        let path = datalib_contacts::store_path(td.path());
        let contacts = datalib_contacts::Store::open(&path).await.unwrap();
        let riker = datalib_handle::Handle::discord("1702").unwrap();
        let made = contacts
            .create("Will Riker", std::slice::from_ref(&riker))
            .await;
        made.unwrap();
        contacts.close().await;
        let Naming::ByContact(names) = by("contact_or_source").await.unwrap() else {
            panic!("not by contact");
        };
        assert_eq!(names.get(riker.as_str()).unwrap(), "Will Riker");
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
            [REMOVING, SWEEPING, "0 documents in 2 searched sources"]
        );
    }

    /// The runner starts the step again for a contact only if it is told
    /// the step reads them, and before there is any.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_step_says_it_reads_the_contacts_when_it_does() {
        for (resolve_names, read) in [
            (ResolveNames::Source, json!(null)),
            (
                ResolveNames::ContactOrSource,
                json!({"datalib_curated/datalib_contacts/contacts.doltlite_db": null}),
            ),
        ] {
            let td = tempfile::tempdir().unwrap();
            let printed = Printed::default();
            let env = StepEnv {
                step: out_rel(),
                group: datalib_core::layout::UNIFIED_GRID_AND_SEARCH_INDEX_DIR.into(),
                group_type: None,
                diff_source_type: None,
                function: Function::UnifiedGridAndSearchIndex,
                inputs: Vec::new(),
            };
            let params = Params {
                resolve_names,
                ..Params::default()
            };
            let (emitter, stop) = (
                Emitter::to_writer("test".into(), printed.clone()),
                StopFlag::new(),
            );
            let run = run_with_config(td.path(), &env, &params, None, None, &emitter, &stop);
            emitter.outcome(&run.await.unwrap(), None);
            let printed = String::from_utf8(printed.0.lock().unwrap().clone()).unwrap();
            let last: serde_json::Value =
                serde_json::from_str(printed.lines().last().unwrap()).unwrap();
            assert_eq!(last["event"], "outcome");
            assert_eq!(last["read_files"], read);
        }
    }
}
