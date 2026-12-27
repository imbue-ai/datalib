//! Walks an organized store through a raw store's own commits, in several
//! orders, and checks that it ends each time exactly where a store built
//! from nothing at that commit does. Point it at a copy of a raw store.

// Its report on stdout is what it is for.
#![allow(clippy::disallowed_macros)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, ensure, Result};
use clap::Parser;
use datalib_etl::blob_cas;
use datalib_etl_organize::{Limits, Report, Source};
use datalib_etl_organize_replay::{contents, Contents};
use datalib_etl_timeseries_render::sensors::SensorSource;
use futures::{StreamExt as _, TryStreamExt as _};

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

/// What a source whose tools' results are cut shows of each: its config's
/// default.
const MAX_TOOL_RESULT_BYTES: usize = 16 * 1024;

fn source(args: &Args) -> Result<Box<dyn Source>> {
    let source_id = args.source_id.clone();
    Ok(match args.kind.as_str() {
        "airvisual" => Box::new(SensorSource {
            source_id,
            sensors: &datalib_etl_airvisual_render::sensors::SENSORS,
        }),
        "yolink" => Box::new(SensorSource {
            source_id,
            sensors: &datalib_etl_yolink_render::sensors::SENSORS,
        }),
        "apple_messages" => {
            Box::new(datalib_etl_apple_messages_render::organize::AppleMessages { source_id })
        }
        "apple_photos" => Box::new(
            datalib_etl_apple_photos_render::organize::ApplePhotos::of_store(
                source_id, None, &args.raw,
            )?,
        ),
        "lightroom" => Box::new(datalib_etl_lightroom_render::organize::Lightroom::of_store(
            source_id, None, None, &args.raw,
        )?),
        "calendar" => Box::new(datalib_etl_calendar_render::organize::Calendars { source_id }),
        "baby_connect" => Box::new(datalib_etl_baby_connect_render::organize::BabyConnect::new(
            source_id, None,
        )),
        "beeper" => Box::new(datalib_etl_beeper_render::organize::Beeper {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
            networks: None,
        }),
        "contacts" => Box::new(datalib_etl_contacts_render::organize::Contacts {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "email" => Box::new(datalib_etl_email_render::organize::Email {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
            outlink: None,
            only_labels: BTreeSet::new(),
        }),
        "chatgpt" => Box::new(datalib_etl_chatgpt_render::organize::Chatgpt {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "claude" => Box::new(datalib_etl_claude_render::organize::Claude {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
            max_project_doc_bytes: None,
        }),
        "claude_code" => {
            let files_in = blob_cas::step_of_store(&args.raw);
            let shown = MAX_TOOL_RESULT_BYTES;
            Box::new(datalib_etl_claude_code_render::organize::ClaudeCode::new(
                source_id, files_in, shown,
            ))
        }
        "codex" => {
            let files_in = blob_cas::step_of_store(&args.raw);
            let shown = MAX_TOOL_RESULT_BYTES;
            Box::new(datalib_etl_codex_render::organize::Codex::new(
                source_id, files_in, shown,
            ))
        }
        "discord" => Box::new(datalib_etl_discord_render::organize::Discord {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "garmin" => Box::new(datalib_etl_garmin_render::organize::Garmin { source_id }),
        "github" => Box::new(datalib_etl_forge_render_common::organize::Forge {
            profile: &datalib_etl_github_render::raw::GITHUB,
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "gitlab" => Box::new(datalib_etl_forge_render_common::organize::Forge {
            profile: &datalib_etl_gitlab_render::raw::GITLAB,
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "google_chat" => Box::new(datalib_etl_google_chat_render::organize::GoogleChat {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "facebook" => Box::new(datalib_etl_facebook_render::organize::Facebook::of_store(
            source_id,
            blob_cas::step_of_store(&args.raw),
            &args.raw,
        )?),
        "google_drive" => Box::new(datalib_etl_google_drive_render::organize::GoogleDrive {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "google_takeout" => Box::new(datalib_etl_google_takeout_render::organize::Takeout {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "granola" => Box::new(datalib_etl_granola_render::organize::Granola {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "notion" => Box::new(datalib_etl_notion_render::organize::Notion {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "linkedin" => Box::new(datalib_etl_linkedin_render::organize::Linkedin { source_id }),
        "markdown" => Box::new(datalib_etl_markdown_render::organize::Markdown {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "gpx" => Box::new(datalib_etl_gpx_render::organize::GpxTracks {
            source_id,
            grain: datalib_etl_gpx_render::processor::grain(&Default::default())?,
        }),
        "pdf" => Box::new(datalib_etl_pdf_render::organize::Pdf { source_id }),
        "signal" => Box::new(datalib_etl_signal_render::organize::Signal {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "todoist" => Box::new(datalib_etl_todoist_render::organize::Todoist { source_id }),
        "whatsapp" => Box::new(datalib_etl_whatsapp_render::organize::Whatsapp {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "slack" => Box::new(datalib_etl_slack_render::organize::Slack {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        "sms_backup_restore" => Box::new(datalib_etl_sms_backup_restore_render::organize::Sms {
            source_id,
            files_in: blob_cas::step_of_store(&args.raw),
        }),
        other => bail!("no source {other}"),
    })
}

async fn organize(args: &Args, commit: &str, store: &Path, limits: Limits) -> Result<Report> {
    let source = source(args)?;
    datalib_etl_organize_replay::organize(&*source, &args.raw, commit, store, limits).await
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
        let have = contents(&store).await?;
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
    let have = contents(&store).await?;
    let rows = |table: &str| have.get(table).map_or(0, |(n, _)| *n);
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
        rows("datalib_nodes"),
        rows("node_filings"),
        rows("organize_reads"),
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
