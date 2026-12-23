//! Walks an organized store through a raw store's own commits, in several
//! orders, and checks that it ends each time exactly where a store built
//! from nothing at that commit does. Point it at a copy of a raw store.

// Its report on stdout is what it is for.
#![allow(clippy::disallowed_macros)]

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, ensure, Context, Result};
use clap::Parser;
use datalib_etl::blob_cas;
use datalib_etl::doltlite_raw;
use datalib_etl_organize::{
    bring_up_to_date, run, Batch, Limits, Observer, Organized, Report, Source,
};
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_schema::providers::Provider;
use datalib_sql::{sql, sql_id, Sql};
use futures::{StreamExt as _, TryStreamExt as _};
use sqlx::Row as _;

#[derive(Parser, Clone)]
struct Args {
    /// Which source's functions to run.
    #[arg(long)]
    kind: String,
    /// The source's id, which every uuid is minted from.
    #[arg(long)]
    source_id: String,
    /// A copy of the raw store.
    #[arg(long)]
    raw: PathBuf,
    /// The commits to walk, oldest first, one hash to a line.
    #[arg(long)]
    commits: PathBuf,
    /// Where the organized stores go.
    #[arg(long)]
    work: PathBuf,
    /// Commits to check at, spread evenly, the last always one.
    #[arg(long, default_value_t = 8)]
    checks: usize,
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "forward,backward,shuffled,stopped"
    )]
    walks: Vec<String>,
    /// Stores built from nothing at once.
    #[arg(long, default_value_t = 4)]
    jobs: usize,
    /// Commits the `shuffled` walk visits, besides the checked ones: each
    /// jump compares two far-apart commits.
    #[arg(long, default_value_t = 60)]
    jumps: usize,
    /// Units a run of the `stopped` walk builds before it is cut off.
    #[arg(long, default_value_t = 500)]
    stop_after: usize,
}

fn source(args: &Args) -> Result<Source> {
    let id = args.source_id.as_str();
    Ok(match args.kind.as_str() {
        "baby_connect" => datalib_etl_baby_connect_render::organize::source(id, None),
        "calendar" => datalib_etl_calendar_render::organize::source(id),
        "claude_code" => datalib_etl_claude_code_render::organize::source(id),
        "discord" => {
            let files_in = blob_cas::step_of_store(&args.raw);
            datalib_etl_discord_render::organize::source(id, &files_in)
        }
        "email" => datalib_etl_email_render::organize::source(id),
        "slack" => datalib_etl_slack_render::organize::source(id),
        "markdown" => datalib_etl_markdown_render::organize::source(id),
        other => bail!("no source {other}"),
    })
}

/// Whether the source keeps its documents, beside what it is organized
/// into: one that does not yet writes its nodes to a table they share.
fn keeps_documents(source: &Source) -> bool {
    source.shared.is_empty()
}

/// Every table a store built from nothing must have too, as a row count
/// and a sum of its rows' hashes, which is the same in any order.
type Contents = BTreeMap<String, (usize, u128)>;

async fn contents(store: &Path, source: &Source) -> Result<Contents> {
    let file = match keeps_documents(source) {
        true => path_for(store),
        false => store.to_path_buf(),
    };
    let reader = doltlite_raw::open_reader(&file, None)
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

struct EveryUnits<'a> {
    store: &'a IndexedMarkdownStore,
    every: usize,
    since: usize,
}

#[async_trait::async_trait]
impl Observer for EveryUnits<'_> {
    fn batch(&mut self, batch: Batch) -> Result<bool> {
        self.since += batch.units;
        Ok(self.since >= self.every)
    }
    async fn seal(&mut self) -> Result<()> {
        self.since = 0;
        self.store.commit("part").map(drop)
    }
}

async fn organize(args: &Args, commit: &str, store: &Path, limits: Limits) -> Result<Report> {
    let source = source(args)?;
    let raw = doltlite_raw::open_reader(&args.raw, Some(commit))
        .await?
        .context("the raw store holds nothing")?;
    let report = if keeps_documents(&source) {
        let files = blob_cas::open_cas_for_render(&args.raw).await?;
        let documents = IndexedMarkdownStore::open(store, Provider::Test)?
            // Every store of the walks is as if made at one time.
            .with_now("2369-04-15T00:00:00+00:00");
        let organized = Organized::beside(&documents, &source).await?;
        let mut seals = EveryUnits {
            store: &documents,
            every: limits.commit_every,
            since: 0,
        };
        let files = files.as_ref();
        let report = bring_up_to_date(&source, &raw, files, &organized, limits, &mut seals).await;
        if report.as_ref().is_ok_and(|r| r.finished) {
            documents.commit("organize")?;
        }
        documents.close();
        report
    } else {
        let organized = Organized::open(store, &source).await?;
        let report = run(&source, &raw, &organized, limits).await;
        organized.close().await;
        report
    };
    raw.close().await;
    report.with_context(|| format!("organize at {commit}"))
}

/// Where one walk's store goes. A problem is filed under the step a tree
/// is of, its last two directories, so they are the same for each.
fn store_of(args: &Args, walk: &str) -> Result<PathBuf> {
    let dir = args.work.join(walk);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)?;
    }
    let tree = dir.join(&args.source_id);
    std::fs::create_dir_all(&tree)?;
    Ok(tree.join("organized"))
}

/// The order `walk` visits commits in, by position. Deterministic.
fn order(walk: &str, n: usize) -> Result<Vec<usize>> {
    Ok(match walk {
        "forward" | "stopped" => (0..n).collect(),
        "backward" => (0..n).rev().collect(),
        "shuffled" => {
            let mut out: Vec<usize> = (0..n).collect();
            out.sort_by_key(|i| *blake3::hash(format!("shuffle {i}").as_bytes()).as_bytes());
            out
        }
        other => bail!("no walk {other}"),
    })
}

async fn walk(
    args: Args,
    walk: String,
    commits: Vec<String>,
    fresh: BTreeMap<usize, Contents>,
) -> Result<()> {
    let source = source(&args)?;
    let store = store_of(&args, &walk)?;
    let started = Instant::now();
    let (mut wrong, mut checked, mut runs) = (Vec::new(), 0, 0);
    let mut slowest = (0, Report::default());
    let (mut units, mut changes, mut unfinished) = (0, 0, 0);
    let mut order = order(&walk, commits.len())?;
    if walk == "shuffled" {
        let mut left = args.jumps;
        order.retain(|i| {
            let jump = left > 0;
            left -= usize::from(jump);
            jump || fresh.contains_key(i)
        });
    }
    for (step, i) in order.into_iter().enumerate() {
        let stopping = walk == "stopped" && !fresh.contains_key(&i);
        let limits = Limits {
            stop_after: stopping.then_some(args.stop_after),
            // What is not committed when a run is cut off is lost, and the
            // next starts where this one did: commit, to leave it half done.
            commit_every: match stopping {
                true => 1,
                false => Limits::default().commit_every,
            },
            ..Limits::default()
        };
        let at = Instant::now();
        let report = organize(&args, &commits[i], &store, limits).await?;
        ensure!(stopping || report.finished, "a run did not finish");
        runs += 1;
        unfinished += usize::from(!report.finished);
        if step > 0 {
            units += report.units();
            changes += report.raw_changes;
            let ms = at.elapsed().as_millis();
            if ms > slowest.0 {
                slowest = (ms, report.clone());
            }
        }
        let Some(want) = fresh.get(&i) else { continue };
        checked += 1;
        let have = contents(&store, &source).await?;
        for (table, want) in want {
            let have = have.get(table).copied().unwrap_or_default();
            if have != *want {
                wrong.push(format!("{table} at {i}: {} rows, not {}", have.0, want.0));
            }
        }
    }
    println!(
        "{walk}: {runs} runs, {unfinished} cut off, {checked} checked, {} wrong; {changes} raw rows changed, {units} \
         units built after the first; {} ms in all, slowest {} ms ({} changes, {} units)",
        wrong.len(),
        started.elapsed().as_millis(),
        slowest.0,
        slowest.1.raw_changes,
        slowest.1.units(),
    );
    for w in &wrong {
        println!("  WRONG {w}");
    }
    ensure!(
        wrong.is_empty(),
        "{walk} ended somewhere a new store does not"
    );
    Ok(())
}

async fn from_nothing(args: Args, i: usize, commit: String) -> Result<(usize, Contents)> {
    let store = store_of(&args, &format!("fresh{i}"))?;
    let started = Instant::now();
    let report = organize(&args, &commit, &store, Limits::default()).await?;
    let took = started.elapsed().as_millis();
    let have = contents(&store, &source(&args)?).await?;
    let rows = |tables: [&str; 2]| {
        let held = tables.iter().find_map(|t| have.get(*t));
        held.map_or(0, |(n, _)| *n)
    };
    println!(
        "fresh {i}: {took} ms (owe {}, build {}, write {}), {} units, {} failed, {} statements, {} \
         MB read, {} nodes, {} filings, {} reads",
        report.owing_ms,
        report.building_ms,
        report.writing_ms,
        report.units(),
        report.failed,
        report.statements,
        report.bytes_read >> 20,
        rows(["datalib_nodes", "nodes"]),
        rows(["node_filings", "filings"]),
        rows(["organize_reads"; 2]),
    );
    Ok((i, have))
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    std::fs::create_dir_all(&args.work)?;
    let commits: Vec<String> = std::fs::read_to_string(&args.commits)?
        .lines()
        .map(str::to_string)
        .collect();
    ensure!(!commits.is_empty(), "no commits");
    let last = commits.len() - 1;
    let every = args.checks.clamp(1, commits.len());
    let at: Vec<usize> = (1..=every).map(|k| last * k / every).collect();

    let fresh: BTreeMap<usize, Contents> = futures::stream::iter(at)
        .map(|i| {
            let (args, commit) = (args.clone(), commits[i].clone());
            async move { tokio::spawn(from_nothing(args, i, commit)).await? }
        })
        .buffer_unordered(args.jobs)
        .try_collect()
        .await?;
    let walks: Vec<_> = args
        .walks
        .iter()
        .filter(|w| !w.is_empty())
        .map(|w| {
            tokio::spawn(walk(
                args.clone(),
                w.clone(),
                commits.clone(),
                fresh.clone(),
            ))
        })
        .collect();
    let mut failed = 0;
    for w in walks {
        if let Err(e) = w.await? {
            println!("{e:#}");
            failed += 1;
        }
    }
    ensure!(failed == 0, "{failed} walks failed");
    Ok(())
}
