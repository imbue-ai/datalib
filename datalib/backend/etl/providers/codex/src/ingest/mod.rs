//! Codex's session store → doltlite: one thread per `.jsonl` rollout
//! under `sessions/` and `archived_sessions/` in the Codex home, read
//! the way every agent-session source reads its files
//! (`datalib_etl_agent_sessions`). Each directory keeps its own
//! checkpoint scope.

pub mod images;
pub mod parse;
pub mod schema_raw;

use std::path::PathBuf;

use anyhow::Result;

use datalib_etl::control::DownloadControl;
use datalib_etl::doltlite_raw::WirePayload;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl_agent_sessions::{
    read_changed, ParsedSession, SessionCounts, SessionTree, TranscriptMedia,
};
use datalib_etl_files::fingerprint_cache::FingerprintCache;

pub use datalib_etl_agent_sessions::{
    FetchSummary, RECORD_BLOBS_PROJECTION, REF_KEY, REMOTE_MEDIA,
};
use datalib_etl_codex_config::SESSION_DIRS;

use self::parse::{parse_rollout, record_id, ParsedRollout};
use self::schema_raw::{cursor_scope, full_ddl, RecordRow, TranscriptRow};

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), schema_raw::LADDER);

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The store this run writes into, opened and closed by the caller.
    /// A download never opens a store of its own: one writer per file
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    /// The Codex home: `~/.codex`, or wherever the config pointed.
    pub input_path: PathBuf,
    pub cache: FingerprintCache,
    pub progress: Progress,
    pub control: DownloadControl,
    /// The run's now, which every stamp this download writes says.
    pub now: datalib_time::IsoOffsetTimestamp,
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let now = opts.now.clone();
    run_problems::collecting(&pool, &stop, &now, |found| read_rollouts(opts, found)).await
}

async fn read_rollouts(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let trees: Vec<SessionTree> = SESSION_DIRS
        .iter()
        .map(|dir| SessionTree {
            root: opts.input_path.join(dir),
            scope: cursor_scope(dir),
            rel_prefix: format!("{dir}/"),
            // Only an older Codex made it.
            optional: *dir == "archived_sessions",
        })
        .collect();
    read_changed(
        opts.db.pool(),
        Some(opts.db.cas()),
        &opts.cache,
        &trees,
        &opts.progress,
        "codex",
        &found,
        |rel_path, text| {
            let parsed = parse_rollout(text, rel_path)?;
            Some(rows(&parsed))
        },
    )
    .await
}

fn rows(parsed: &ParsedRollout) -> ParsedSession<TranscriptRow, RecordRow> {
    let meta = &parsed.meta;
    let transcript = TranscriptRow {
        id_and_payload: WirePayload {
            id: parsed.thread_id.clone(),
            payload: serde_json::to_string(meta).expect("meta serializes"),
        },
        parent_thread_id: meta.parent_thread_id.clone(),
        cwd: meta.cwd.clone(),
        git_branch: meta.git_branch.clone(),
        title: meta.title.clone(),
        started_at: meta.started_at.clone(),
        updated_at: meta.updated_at.clone(),
        rel_path: meta.rel_path.clone(),
    };
    let mut blobs = Vec::new();
    let mut undecodable_images = 0;
    let records = parsed
        .records
        .iter()
        .map(|l| {
            let id = record_id(&parsed.thread_id, l.line_no);
            let mut raw = l.raw.clone();
            let moved = images::move_out(&parsed.thread_id, &id, &mut raw);
            blobs.extend(moved.blobs);
            undecodable_images += moved.undecodable;
            RecordRow {
                id_and_payload: WirePayload {
                    id,
                    payload: raw.to_string(),
                },
                transcript_id: parsed.thread_id.clone(),
                line_no: l.line_no,
            }
        })
        .collect();
    ParsedSession {
        transcript,
        remote_media: TranscriptMedia::of(&parsed.thread_id, parsed.records.iter().map(|r| &r.raw)),
        records,
        blobs,
        counts: SessionCounts {
            records: parsed.records.len(),
            malformed_lines: parsed.stats.malformed,
            is_subagent: meta.parent_thread_id.is_some(),
            skipped: parsed.skipped.clone(),
            undecodable_images,
        },
    }
}
