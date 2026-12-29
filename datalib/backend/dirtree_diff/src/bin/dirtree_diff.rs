//! `datalib-dirtree-diff` — diff two file_inventory scans into one HTML page.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use datalib_cli_help::Example;

use datalib_dirtree_diff::analyze::{explained_subtrees, pair_moves};
use datalib_dirtree_diff::model::{Diff, Entry, Inputs, SideInput};
use datalib_dirtree_diff::store::{self, SideSpec, Skip, Table};
use datalib_dirtree_diff::{analyze, parse_size, render};
use datalib_obs::{init as init_obs, ObsArgs};

const EXAMPLES: &[Example] = &[
    Example {
        what: "what changed in a folder between two scans on branches of one store",
        command: "datalib-dirtree-diff --left ~/scans/pictures.doltlite_db#2026-10-01 --right ~/scans/pictures.doltlite_db#2026-10-21 -o pictures.html",
    },
    Example {
        what: "compare a laptop's scan with a backup drive's, and keep the diff as JSON too",
        command: "datalib-dirtree-diff --left ~/scans/laptop.doltlite_db --right ~/scans/backup.doltlite_db --json diff.json",
    },
];

#[derive(Parser, Debug)]
#[command(
    name = "datalib-dirtree-diff",
    bin_name = "datalib-dirtree-diff",
    about = "Diff two file_inventory directory scans into one self-contained HTML page, \
             with moves detected via directory tree-hashes.",
    after_help = datalib_cli_help::render(EXAMPLES)
)]
struct Args {
    /// Left scan as PATH[#REF]; REF is a branch, HEAD~N, or a commit
    /// hash. Defaults to HEAD.
    #[arg(long)]
    left: SideSpec,

    /// Right scan as PATH[#REF].
    #[arg(long)]
    right: SideSpec,

    /// Where to write the page.
    #[arg(short, long, default_value = "dirtree_diff.html")]
    out: PathBuf,

    /// Also write the intermediate representation as JSON — the same
    /// structure the page is rendered from, and readable back into a
    /// `DiffResult`.
    #[arg(long)]
    json: Option<PathBuf>,

    /// Render every entry, including unchanged ones. Costs a full scan
    /// of both corpora; without it the page holds only changed paths
    /// plus their ancestor directories, derived from the diff alone.
    #[arg(long)]
    full_tree: bool,

    /// Report content duplicated WITHIN each tree, for entries at or
    /// above this size (4096, 64K, 1M, 2G). A directory counts as one
    /// entry, so a folder copied inside the same tree is a single
    /// finding. One full scan per side; 0 turns it off.
    #[arg(long, default_value = "1M", value_parser = parse_size)]
    dup_threshold: i64,

    /// Skip the corpus scan that separates "deleted outright" from
    /// "deleted here, identical bytes still elsewhere".
    #[arg(long)]
    no_copy_detection: bool,

    /// Keep the unified scratch database for inspection.
    #[arg(long)]
    keep_scratch: bool,

    #[command(flatten)]
    obs: ObsArgs,
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    let args = Args::parse();
    let _guard = init_obs(&args.obs, "dirtree-diff")?;

    for spec in [&args.left, &args.right] {
        if !spec.db.exists() {
            anyhow::bail!("no such database: {}", spec.db.display());
        }
    }

    // Resolve each ref inside its own file — the only database where a
    // ref name means anything — then read only through those pins.
    let left_pool = store::open_reader_on_main(&args.left.db).await?;
    let left_commit = store::resolve_ref(&left_pool, &args.left.reference).await?;
    left_pool.close().await;

    let right_pool = store::open_reader_on_main(&args.right.db).await?;
    let right_commit = store::resolve_ref(&right_pool, &args.right.reference).await?;
    right_pool.close().await;

    let same_file = std::fs::canonicalize(&args.left.db)? == std::fs::canonicalize(&args.right.db)?;
    let scratch = tempfile::tempdir().context("scratch dir")?;

    let pool = if same_file {
        // Both refs already share a chunk store; nothing to unify.
        store::open_reader_on_main(&args.left.db).await?
    } else {
        let unified = scratch.path().join("unified.doltlite_db");
        store::unify(&unified, &args.left.db, &args.right.db).await?
    };

    // Directories first. A directory's tree-hash covers its subtree,
    // so the `dirs` diff — a few percent of the rows — already says
    // which subtrees moved or were copied whole, and the `files` diff
    // can leave their interiors out.
    let mut diff = store::fetch_diff(
        &pool,
        Table::Dirs,
        &left_commit,
        &right_commit,
        &Skip::default(),
    )
    .await?;
    let (mut copies_right, mut copies_left) = (Default::default(), Default::default());
    if !args.no_copy_detection {
        let (want_right, want_left) = unmatched(&diff);
        copies_right = store::lookup_digests(&pool, &right_commit, &want_right).await?;
        copies_left = store::lookup_digests(&pool, &left_commit, &want_left).await?;
    }
    let skip = Skip::new(&explained_subtrees(&diff, &copies_right, &copies_left));
    tracing::info!(
        dir_rows = diff.removed.len() + diff.added.len() + diff.modified.len(),
        skipped_left = skip.left.len(),
        skipped_right = skip.right.len(),
        "directory-level diff read; leaving the explained subtrees out of the file diff"
    );

    let files = store::fetch_diff(&pool, Table::Files, &left_commit, &right_commit, &skip).await?;
    if !args.no_copy_detection {
        // Only digests the move pairing could not already account for
        // need the corpus scan.
        let (want_right, want_left) = unmatched(&files);
        copies_right.extend(store::lookup_digests(&pool, &right_commit, &want_right).await?);
        copies_left.extend(store::lookup_digests(&pool, &left_commit, &want_left).await?);
    }
    diff.removed.extend(files.removed);
    diff.added.extend(files.added);
    diff.modified.extend(files.modified);

    let inputs = Inputs {
        left: SideInput {
            db: args.left.db.canonicalize()?.display().to_string(),
            reference: args.left.reference.clone(),
            commit: left_commit.to_string(),
            full: if args.full_tree {
                Some(store::load_side(&pool, &left_commit).await?)
            } else {
                None
            },
            dup_candidates: store::duplicate_candidates(&pool, &left_commit, args.dup_threshold)
                .await?,
        },
        right: SideInput {
            db: args.right.db.canonicalize()?.display().to_string(),
            reference: args.right.reference.clone(),
            commit: right_commit.to_string(),
            full: if args.full_tree {
                Some(store::load_side(&pool, &right_commit).await?)
            } else {
                None
            },
            dup_candidates: store::duplicate_candidates(&pool, &right_commit, args.dup_threshold)
                .await?,
        },
        diff,
        copies_right,
        copies_left,
        dup_threshold: args.dup_threshold,
        copy_detection: !args.no_copy_detection,
        unified: !same_file,
    };
    pool.close().await;

    // Everything from here is pure.
    let result = analyze(&inputs);

    std::fs::write(&args.out, render::render(&result)?)
        .with_context(|| format!("write {}", args.out.display()))?;
    if let Some(path) = &args.json {
        std::fs::write(path, serde_json::to_string_pretty(&result)?)
            .with_context(|| format!("write {}", path.display()))?;
    }

    let s = &result.summary;
    // CLI summary to stdout: this binary is a pipe-friendly tool, so a
    // one-line machine-greppable summary on stdout is intentional (the
    // corpus-scan notices above go to the stderr log sink).
    #[allow(clippy::disallowed_macros)]
    {
        println!(
            "wrote {} — {} move(s) (+{} rolled up), {} modified, {} added, {} deleted, \
             {} deleted-with-copy-remaining; duplicates within each tree: {} group(s) left \
             ({} B), {} right ({} B)",
            args.out.display(),
            s.moves,
            s.rolled_up,
            s.modified,
            s.added,
            s.removed,
            s.removed_but_copy_remains,
            result.left.dup_groups.len(),
            result.left.dup_wasted,
            result.right.dup_groups.len(),
            result.right.dup_wasted,
        );
    }

    if args.keep_scratch {
        // Deliberately leaked: the caller asked to inspect it, so the
        // path has to outlive this process.
        let kept = scratch.keep();
        tracing::info!(path = %kept.display(), "scratch database kept");
    }
    Ok(())
}

/// The `(kind, digest)` pairs the move pairing left over on each side:
/// removed rows to look for on the right, added rows on the left.
#[allow(clippy::type_complexity)]
fn unmatched(diff: &Diff) -> (BTreeSet<(String, String)>, BTreeSet<(String, String)>) {
    let (_, residual_removed, residual_added) = pair_moves(diff);
    let key = |e: &Entry| (e.kind.clone(), e.digest.clone());
    (
        residual_removed.iter().map(key).collect(),
        residual_added.iter().map(key).collect(),
    )
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    #[test]
    fn the_help_examples_parse() {
        super::Args::command().debug_assert();
        datalib_cli_help::assert_examples_parse(super::Args::command(), super::EXAMPLES);
    }
}
