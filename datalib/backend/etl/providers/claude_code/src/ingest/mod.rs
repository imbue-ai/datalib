//! Claude Code's session store → doltlite: one transcript per `.jsonl`
//! file under the transcripts root, read the way every agent-session
//! source reads its files (`datalib_etl_agent_sessions`).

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

use self::parse::{agent_id_from_path, parse_transcript, ParsedTranscript};
use self::schema_raw::{full_ddl, RecordRow, TranscriptRow, CURSOR_SCOPE};

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), schema_raw::LADDER);

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The store this run writes into, opened and closed by the caller.
    /// A download never opens a store of its own: one writer per file
    /// (`datalib/backend/etl/README.md` § "One writer per file, by
    /// construction").
    pub db: RawDb,
    /// The transcripts root: `~/.claude/projects`, or wherever the
    /// config pointed.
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
    run_problems::collecting(&pool, &stop, &now, |found| read_transcripts(opts, found)).await
}

async fn read_transcripts(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let trees = [SessionTree {
        root: opts.input_path.clone(),
        scope: CURSOR_SCOPE.to_string(),
        rel_prefix: String::new(),
        optional: false,
    }];
    read_changed(
        opts.db.pool(),
        Some(opts.db.cas()),
        &opts.cache,
        &trees,
        &opts.progress,
        "claude_code",
        &found,
        |rel_path, text| {
            let parsed = parse_transcript(text, rel_path, agent_id_from_path(rel_path))?;
            Some(rows(&parsed))
        },
    )
    .await
}

fn rows(parsed: &ParsedTranscript) -> ParsedSession<TranscriptRow, RecordRow> {
    let transcript_id = parsed.transcript_id();
    let meta = &parsed.meta;
    let transcript = TranscriptRow {
        id_and_payload: WirePayload {
            id: transcript_id.clone(),
            payload: serde_json::to_string(meta).expect("meta serializes"),
        },
        session_id: parsed.session_id.clone(),
        agent_id: parsed.agent_id.clone(),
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
        .map(|r| {
            let mut raw = r.raw.clone();
            let moved = images::move_out(&transcript_id, &r.uuid, &mut raw);
            blobs.extend(moved.blobs);
            undecodable_images += moved.undecodable;
            RecordRow {
                id_and_payload: WirePayload {
                    id: r.uuid.clone(),
                    payload: raw.to_string(),
                },
                transcript_id: transcript_id.clone(),
            }
        })
        .collect();
    ParsedSession {
        transcript,
        remote_media: TranscriptMedia::of(&transcript_id, parsed.records.iter().map(|r| &r.raw)),
        records,
        blobs,
        counts: SessionCounts {
            records: parsed.records.len(),
            malformed_lines: parsed.stats.malformed,
            is_subagent: parsed.agent_id.is_some(),
            skipped: parsed.skipped.clone(),
            undecodable_images,
        },
    }
}
