//! The two verbs that give disk back (`docs/dev/step_protocol.md` §
//! Compact and collect). `--collect` runs `dolt_gc` on the step's store,
//! which deletes only chunks no commit reaches, so every commit stays
//! readable. `--compact` first folds the history of a render store, which
//! is rebuilt from what it reads, into one commit of the same tree, losing
//! the older commits; any other store it collects. The grid index still
//! names the commit it read until it next runs, and its readers find the
//! folded commit by the tree it recorded
//! (`doltlite_raw::open_reader_at_cursor`).
//! A raw store's history is the record of what upstream once held, and a
//! time-series store's commits are what its index points at, so neither is
//! ever folded. The grid index is plain SQLite with no history: either verb
//! rewrites it in order, without its free pages
//! (`grid_index::compact`).

use futures::future::BoxFuture;
use std::path::Path;

use anyhow::Result;
use datalib_dag::disk_space::space;
use datalib_source_common::byte_size::human_bytes;

use crate::events::{Emitter, OutputClaim};
use crate::function::Function;
use crate::source::StepEnv;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Collect,
    Compact,
}

pub fn run<'a>(
    env: &'a StepEnv,
    data_root: &'a Path,
    verb: Verb,
    emitter: &'a Emitter,
) -> BoxFuture<'a, Result<Vec<OutputClaim>>> {
    Box::pin(run_unboxed(env, data_root, verb, emitter))
}

async fn run_unboxed(
    env: &StepEnv,
    data_root: &Path,
    verb: Verb,
    emitter: &Emitter,
) -> Result<Vec<OutputClaim>> {
    if matches!(env.function, Function::UnifiedGridAndSearchIndex) {
        return compact_grid_index(env, data_root, emitter).await;
    }
    let Some(store) = crate::published::store(env, data_root) else {
        tracing::info!(step = %env.step, "no store of ours to shrink");
        return Ok(Vec::new());
    };
    let Ok(before) = std::fs::metadata(&store).map(|m| m.len()) else {
        tracing::info!(step = %env.step, "nothing written yet");
        return Ok(Vec::new());
    };
    // gc writes the compacted store beside the old one before it drops it.
    let free = space(&store)?.available;
    anyhow::ensure!(
        free > before,
        "shrinking {} needs about its size again in free disk, {}; {} is free",
        store.display(),
        human_bytes(before),
        human_bytes(free)
    );
    let folds = verb == Verb::Compact && matches!(env.function, Function::RenderMarkdown);
    let folded = if folds {
        datalib_etl::doltlite_raw::fold_history(&store).await?
    } else {
        None
    };
    if folded.is_none() {
        datalib_etl::doltlite_raw::collect_garbage(&store).await?;
    }
    let after = std::fs::metadata(&store)?.len();
    emitter.store_bytes(before, after);
    let size = (human_bytes(before), human_bytes(after));
    match folded {
        Some(f) => tracing::info!(
            step = %env.step,
            commits = f.commits_before,
            before = %size.0,
            after = %size.1,
            "folded the store's history into one commit and collected unused space"
        ),
        None => tracing::info!(
            step = %env.step,
            before = %size.0,
            after = %size.1,
            "collected unused space"
        ),
    }
    Ok(crate::published::claims(env, data_root).await)
}

/// The grid index has no history to fold or collect: either verb rewrites
/// it in order, without its free pages.
async fn compact_grid_index(
    env: &StepEnv,
    data_root: &Path,
    emitter: &Emitter,
) -> Result<Vec<OutputClaim>> {
    let index = datalib_core::layout::grid_index_db(data_root);
    let Ok(before) = std::fs::metadata(&index).map(|m| m.len()) else {
        tracing::info!(step = %env.step, "nothing written yet");
        return Ok(Vec::new());
    };
    // The copy is written beside the old file before it takes its place.
    let free = space(&index)?.available;
    anyhow::ensure!(
        free > before,
        "shrinking {} needs about its size again in free disk, {}; {} is free",
        index.display(),
        human_bytes(before),
        human_bytes(free)
    );
    datalib_etl_render::grid_index::compact(&index).await?;
    let after = std::fs::metadata(&index)?.len();
    emitter.store_bytes(before, after);
    tracing::info!(
        step = %env.step,
        before = %human_bytes(before),
        after = %human_bytes(after),
        "rewrote the grid index in order without its free pages"
    );
    Ok(crate::published::claims(env, data_root).await)
}
