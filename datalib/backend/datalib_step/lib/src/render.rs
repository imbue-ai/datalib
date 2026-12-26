//! The render step: gives [`crate::organize`] one source, the tree the
//! step id names and the raw store its input names, and reports what came of
//! it as the step protocol says.

use futures::future::BoxFuture;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_organize::Limits;
use datalib_etl_render::indexed_markdown::{Holdings, IndexedMarkdownStore};
use datalib_etl_render::problem::Severity;

use crate::events::{Emitter, OutputClaim};
use crate::planned_source::{PlannedSource, Processors};
use crate::source::StepEnv;

#[allow(clippy::too_many_arguments)]
pub fn run<'a>(
    planned: PlannedSource,
    env: &'a StepEnv,
    raw_rel: &'a str,
    data_root: &'a Path,
    now: &'a str,
    emitter: &'a Emitter,
    control: &'a datalib_etl::control::DownloadControl,
) -> BoxFuture<'a, Result<Vec<OutputClaim>>> {
    Box::pin(run_unboxed(
        planned, env, raw_rel, data_root, now, emitter, control,
    ))
}

async fn run_unboxed(
    planned: PlannedSource,
    env: &StepEnv,
    raw_rel: &str,
    data_root: &Path,
    now: &str,
    emitter: &Emitter,
    control: &datalib_etl::control::DownloadControl,
) -> Result<Vec<OutputClaim>> {
    // A render store is a doltlite store, and a consumer that pins a commit
    // reads a stable view of it while this step keeps writing. That is P2
    // in `datalib/backend/dag/README.md` §"What a sink owes its consumers",
    // and it is what lets `unified_grid_and_search_index` start before this
    // finishes. Said before any work, so the runner knows by the time the
    // first checkpoint arrives.
    emitter.declare_streams_output(true);
    let PlannedSource {
        name,
        source_type,
        processors,
        raw_path,
        ..
    } = planned;
    let progress = emitter.progress();
    // Counted out here because the count is async and `blocking()`
    // cannot drive a future from inside the `spawn_blocking` thread below.
    let item_table = match source_type.item_table() {
        Some(t) => Some((
            t,
            crate::items::count(data_root, raw_rel, t)
                .await
                .with_context(|| format!("count {name}'s {t}"))?,
        )),
        None => None,
    };
    let source = RenderSource {
        name: name.clone(),
        provider: env.provider()?,
        rendered_root: data_root.join(&env.step),
        now: now.to_string(),
        cadence: control.checkpoint_cadence.unwrap_or_default(),
        limits: limits(),
        raw_db: datalib_etl::doltlite_raw::db_path_for(&raw_path),
        progress: progress.clone(),
    };
    // The store's calls block, so it runs on a thread that may.
    let report = tokio::task::spawn_blocking(move || match processors {
        Processors::Render(renders) => crate::organize::organize_source(&*renders, source),
        Processors::RenderAll(renders) => crate::all_at_once::render(&*renders, source),
        Processors::Ingest(_) | Processors::Kept => {
            anyhow::bail!("the render driver was handed a source's download processors")
        }
    })
    .await
    .context("render task panicked")??;

    tracing::info!(
        docs = report.docs,
        removed = report.removed,
        "docs (re)rendered"
    );
    progress.metric("documents_removed_total", &[], report.removed as i64);
    // The last word on what the source holds, at the end of the run: one
    // that deleted more than it wrote leaves the checkpoints' last
    // number too high, and this is the one that stands between runs.
    match item_table {
        None => report_holdings(&progress, report.holdings),
        Some((_, Some(rows))) => report_holdings(
            &progress,
            Holdings {
                items: rows,
                ..report.holdings
            },
        ),
        // Before its first download, or a mirrored library with no such
        // table: nothing counted, so no count is reported.
        Some((table, None)) => {
            tracing::info!(table, "no {table} table to count items in");
            progress.metric(datalib_metrics::DOCUMENTS, &[], report.holdings.documents);
        }
    }
    if report.removed > 0 {
        progress.set_message(&format!(
            "{} document(s) dropped — their source is gone upstream",
            report.removed
        ));
    }
    // Say out loud what the sink holds. A problem store nothing ever
    // reads is indistinguishable from one that is empty because
    // everything is fine — and the more dangerous of those two reads as
    // success. These are whole-store counts, not this-run counts: a
    // problem on what this run did not build is still current. They leave
    // out the download's, filed beside render's own.
    let of = |s| report.problems.get(&s).copied().unwrap_or(0);
    let (errors, warnings) = (of(Severity::Error), of(Severity::Warning));
    if errors + warnings > 0 {
        tracing::debug!(
            source = %name,
            errors,
            warnings,
            "rows this source could not fully project \
             (see `problem_nodes` in its indexed_markdown.doltlite_db)"
        );
        progress.set_message(&format!(
            "{errors} error(s) and {warnings} warning(s) rendering this source"
        ));
    }
    Ok(claims(&env.step, &report))
}

/// The Manage screen's Documents and Items, as one pair so they never
/// disagree about which moment they describe.
pub fn report_holdings(progress: &Progress, h: Holdings) {
    progress.metric(datalib_metrics::DOCUMENTS, &[], h.documents);
    progress.metric(datalib_metrics::ITEMS, &[], h.items);
}

/// What a render reports: its store's content version, the hash of its
/// HEAD's tree. A run that rewrote nothing reports the same string, and it
/// is spelled as each seal spells its commit's tree, so finishing on the
/// commit last sealed moves nothing downstream. Without doltlite there is nothing content-derived
/// to vouch for, and every success reads as new.
pub fn claims(step: &str, report: &RenderReport) -> Vec<OutputClaim> {
    report
        .head
        .iter()
        .map(|h| OutputClaim {
            path: step.to_string(),
            version: h.clone(),
            rows: Some(report.unsealed),
        })
        .collect()
}

/// The config's `DATALIB_STEP_RENDER_PAGES` over the engine's defaults.
/// One the step cannot read is logged and the defaults stand.
fn limits() -> Limits {
    const ENV: &str = datalib_env::DATALIB_STEP_RENDER_PAGES;
    let defaults = Limits::default();
    let Ok(raw) = std::env::var(ENV) else {
        return defaults;
    };
    match decode_render_pages(&raw) {
        Some((units, megabytes)) => Limits {
            units: units.unwrap_or(defaults.units),
            bytes: megabytes.map_or(defaults.bytes, |mb| mb << 20),
            ..defaults
        },
        None => {
            tracing::warn!(raw = %raw, "{ENV} is not readable; using the defaults");
            defaults
        }
    }
}

/// `<units>,<MB>`, either side empty for the engine's default. `None` for
/// anything this build cannot read, a zero included.
fn decode_render_pages(s: &str) -> Option<(Option<usize>, Option<usize>)> {
    let (units, megabytes) = s.trim().split_once(',')?;
    let side = |v: &str| match v.trim() {
        "" => Some(None),
        n => n.parse::<usize>().ok().filter(|n| *n > 0).map(Some),
    };
    Some((side(units)?, side(megabytes)?))
}

/// One source's render, as the core takes it: everything the step shell
/// resolved from its environment, and nothing the step protocol knows.
pub struct RenderSource {
    pub name: String,
    /// What the rows the store writes itself, its problems', are of.
    pub provider: datalib_schema::providers::Provider,
    /// The tree the store lives under — `<data_root>/<group>/render_markdown`.
    pub rendered_root: PathBuf,
    /// The run-pinned instant every stamp this render writes carries.
    pub now: String,
    /// The user's latency/history dial, the same one downloads take.
    pub cadence: datalib_etl::checkpointer::Cadence,
    /// How much is built at once.
    pub limits: Limits,
    /// The raw store it is made from, which may not be there yet.
    pub raw_db: PathBuf,
    pub progress: Progress,
}

/// What a render left behind, for the shell to report.
pub struct RenderReport {
    /// Documents written.
    pub docs: usize,
    pub removed: usize,
    /// What the store holds afterwards: what the source has, not what
    /// this run did.
    pub holdings: Holdings,
    /// Whole-store counts by severity of the problems render found,
    /// the download's copied rows left out.
    pub problems: HashMap<Severity, i64>,
    /// The store's HEAD after the final commit. `None` without doltlite.
    pub head: Option<String>,
    /// Rows the final commit sealed beyond the last checkpoint — the
    /// last segment of a consumer's queue.
    pub unsealed: u64,
}

impl RenderReport {
    /// Seals `store` with what is left to seal, and says what it now holds.
    pub(crate) fn of(
        store: IndexedMarkdownStore,
        summary: &str,
        docs: usize,
        removed: usize,
        unsealed: u64,
    ) -> Result<Self> {
        store
            .commit(summary)
            .with_context(|| format!("commit {}", store.path().display()))?;
        let report = RenderReport {
            docs,
            removed,
            holdings: store.holdings()?,
            problems: store.own_problem_counts()?,
            head: store.content_version()?,
            unsealed,
        };
        store.close();
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_pages_read_either_side_or_neither() {
        assert_eq!(decode_render_pages("200,16"), Some((Some(200), Some(16))));
        assert_eq!(decode_render_pages(" 200, "), Some((Some(200), None)));
        assert_eq!(decode_render_pages(",16"), Some((None, Some(16))));
        for unreadable in ["", "200", "0,16", "200,0", "many,16"] {
            assert_eq!(decode_render_pages(unreadable), None, "{unreadable:?}");
        }
    }
}
