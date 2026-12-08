//! The download every agent-session source shares — claude_code and
//! codex. An agent keeps one `.jsonl` file per session and appends to
//! it while the session is open, so a sync re-reads the files whose
//! content changed since the last one and `stat`s the rest. A file that
//! vanishes keeps its rows: the agent deletes old sessions on its own
//! schedule, and outliving that is half the point of a mirror.

pub mod blobs;
pub mod remote_media;

use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use datalib_problems::{Outcome, Problem, Reason};
use serde::Serialize;
use sqlx::{Sqlite, SqlitePool, Transaction};

use datalib_etl::blob_cas::{BlobCas, CasEdgeRow as _};
use datalib_etl::bulk::{bulk_upsert_entity_in_tx, BulkUpsertable};
use datalib_etl::progress::{Progress, RunBar};
use datalib_etl::run_problems::RunProblems;
use datalib_etl_files::file_changes_scan;
use datalib_etl_files::file_checkpoint;
use datalib_etl_files::fingerprint_cache::FingerprintCache;

pub use blobs::{
    move_stored_images, ImageRung, MovedImages, RecordBlobRow, SessionBlob,
    RECORD_BLOBS_PROJECTION, REF_KEY,
};
pub use remote_media::{RecordRemoteMediaRow, TranscriptMedia, REMOTE_MEDIA};

/// The two tables every agent-session raw store keeps: `transcripts`,
/// one row per session file, and `records`, one per line it keeps from
/// that file, which a render's diff groups into render units by
/// `records.transcript_id`.
pub const DATA_TABLES: &[&str] = &["transcripts", "records"];

/// The index a store whose record ids do not start with their
/// transcript's id reads a transcript's records by.
pub const RECORDS_TRANSCRIPT: &str = "records_transcript";

pub const RECORDS_BY_TRANSCRIPT: &str =
    "CREATE INDEX IF NOT EXISTS records_transcript ON records(transcript_id)";

/// An agent-session raw store's DDL, given its two tables' own and the
/// indexes its records are read by.
pub fn raw_ddl(transcripts: String, records: String, records_indexes: Vec<String>) -> Vec<String> {
    let mut ddl = vec![transcripts, records];
    ddl.extend(records_indexes);
    ddl.push(file_checkpoint::INGESTED_FILES_DDL.to_string());
    ddl.extend(RecordRemoteMediaRow::all_ddl());
    ddl.push(datalib_etl::doltlite_raw::bookkeeping_ddl_for(
        RecordRemoteMediaRow::TABLE,
    ));
    ddl
}

/// One directory of session files, and the checkpoint scope its reads
/// are stamped under.
pub struct SessionTree {
    pub root: PathBuf,
    pub scope: String,
    /// Put in front of a file's path under `root` to make the path the
    /// rows keep: `""` when there is one tree, the directory's name when
    /// there are several.
    pub rel_prefix: String,
    /// Whether the agent may simply not have made this directory, so its
    /// absence is nothing to report.
    pub optional: bool,
}

/// What one session file held, as far as the run's summary cares.
pub struct SessionCounts {
    pub records: usize,
    pub malformed_lines: usize,
    pub is_subagent: bool,
    /// [`SkippedLines::summary`]: what the file's problem row says.
    pub skipped: Option<String>,
    /// Inline images whose base64 did not decode, left in their record
    /// as written.
    pub undecodable_images: usize,
}

/// The lines of one session file a parser stepped over.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SkippedLines {
    count: usize,
    first: Option<(usize, &'static str)>,
    last: Option<usize>,
}

impl SkippedLines {
    pub fn skip(&mut self, line_no: usize, why: &'static str) {
        self.count += 1;
        self.first.get_or_insert((line_no, why));
        self.last = Some(line_no);
    }

    /// `None` when nothing but the file's last line was skipped: a
    /// session open right now has a half-written last line, and the read
    /// after the agent finishes it keeps it.
    pub fn summary(&self, last_line_no: usize) -> Option<String> {
        let torn = usize::from(self.last == Some(last_line_no));
        let count = self.count - torn;
        let (line, why) = self.first.filter(|_| count > 0)?;
        let noun = if count == 1 { "line" } else { "lines" };
        Some(format!(
            "{count} {noun} could not be used; first: line {line}, {why}"
        ))
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct FetchSummary {
    /// Session files the scan saw.
    pub files: usize,
    /// Of those, the ones read this run (new or changed).
    pub files_read: usize,
    /// Files that parsed as a session, or a subagent's part of one.
    pub transcripts: usize,
    pub subagents: usize,
    pub records: usize,
    /// Inline images moved into the blob store.
    pub images: usize,
    pub malformed_lines: usize,
    /// Files that parsed as nothing: nothing in them named a session.
    pub not_transcripts: usize,
    pub unreadable: usize,
}

impl FetchSummary {
    /// The step's one-line run summary.
    pub fn line(&self) -> String {
        format!(
            "files={} read={} transcripts={} subagents={} records={} images={} \
             malformed_lines={} not_transcripts={} unreadable={}",
            self.files,
            self.files_read,
            self.transcripts,
            self.subagents,
            self.records,
            self.images,
            self.malformed_lines,
            self.not_transcripts,
            self.unreadable,
        )
    }
}

type FileProblem = (Outcome, Problem);

/// One session file's rows, as a provider's parser makes them.
pub struct ParsedSession<T, R> {
    pub transcript: T,
    pub records: Vec<R>,
    /// The bytes the records no longer carry, by the refs they now name.
    pub blobs: Vec<SessionBlob>,
    pub remote_media: TranscriptMedia,
    pub counts: SessionCounts,
}

/// Whether a path under one tree is one this run had no way to read.
type Unseen = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// File bytes read between writes. Rows are written as the files are
/// read, so the step's count of files moves through the write too and a
/// run holds one batch of rows rather than the whole tree's.
const BATCH_BYTES: u64 = 64 * 1024 * 1024;

/// Rows read and not yet written, and how many files they came from.
struct Batch<T, R> {
    transcripts: Vec<T>,
    records: Vec<R>,
    blobs: Vec<SessionBlob>,
    remote_media: Vec<TranscriptMedia>,
    files: u64,
    bytes: u64,
}

impl<T: BulkUpsertable, R: BulkUpsertable> Batch<T, R> {
    fn new() -> Self {
        Self {
            transcripts: Vec::new(),
            records: Vec::new(),
            blobs: Vec::new(),
            remote_media: Vec::new(),
            files: 0,
            bytes: 0,
        }
    }

    async fn write(
        &mut self,
        tx: &mut Transaction<'_, Sqlite>,
        cas: Option<&BlobCas>,
        bar: &RunBar,
    ) -> Result<()> {
        if !self.blobs.is_empty() {
            let cas = cas.context("a session carried images and this store keeps no blob store")?;
            blobs::store(cas, tx, &self.blobs).await?;
        }
        bulk_upsert_entity_in_tx(tx, &self.transcripts).await?;
        bulk_upsert_entity_in_tx(tx, &self.records).await?;
        for media in &self.remote_media {
            datalib_etl::remote_media::list::<RecordRemoteMediaRow>(
                tx,
                &media.transcript_id,
                &media.urls,
                true,
            )
            .await?;
        }
        bar.did(self.files);
        *self = Self::new();
        Ok(())
    }
}

/// What a file's stamp says it could not use: lines its parser stepped
/// over, and bytes that were not UTF-8, read as U+FFFD so one stray byte
/// costs its line's text rather than the whole file.
fn file_problem(
    lossy: bool,
    skipped: Option<String>,
    undecodable_images: usize,
) -> Option<FileProblem> {
    let outcome = if skipped.is_some() {
        Outcome::Dropped
    } else {
        Outcome::Nulled
    };
    let undecodable = (undecodable_images > 0).then(|| {
        format!("{undecodable_images} image(s) whose base64 did not decode are kept as written")
    });
    let detail: Vec<String> = lossy
        .then(|| "bytes that are not UTF-8 were replaced".to_string())
        .into_iter()
        .chain(skipped)
        .chain(undecodable)
        .collect();
    (!detail.is_empty()).then(|| {
        (
            outcome,
            Problem::record(Reason::Undeserializable, &detail.join("; ")),
        )
    })
}

/// Read every changed `.jsonl` under `trees`, hand each to `parse`
/// with the path its rows keep, and write the rows it makes, the bytes
/// it moved out of them into `cas`. `parse` returns `None` when the
/// file is not a session.
///
/// A file that could not be read is left unstamped, so the next run
/// tries it again. One that was read is stamped whether or not it was a
/// session: a file that names no session will not start naming one.
/// Every row and stamp is written in one transaction.
///
/// A tree that is not a directory fails the run only when nothing has
/// been read from any tree yet; otherwise what is stored stands and the
/// tree is a `listing:` problem.
///
/// Every run walks every tree and re-reads every file it could not read
/// before, so an unreadable file's row stands only where this run could
/// not look: under an entry a walk could not read, or a tree that is gone.
#[allow(clippy::too_many_arguments)]
pub async fn read_changed<T: BulkUpsertable, R: BulkUpsertable>(
    pool: &SqlitePool,
    cas: Option<&BlobCas>,
    cache: &FingerprintCache,
    trees: &[SessionTree],
    progress: &Progress,
    provider: &str,
    found: &RunProblems,
    mut parse: impl FnMut(&str, &str) -> Option<ParsedSession<T, R>>,
) -> Result<FetchSummary> {
    let mut summary = FetchSummary::default();
    let mut unseen: Vec<(String, Unseen)> = Vec::new();
    let mut missing = Vec::new();
    let mut stored = 0;
    let mut listed = Vec::new();
    for tree in trees {
        if !tree.root.is_dir() && tree.optional {
            continue;
        }
        let prev = file_checkpoint::load_cursor(pool, &tree.scope).await?;
        stored += prev.len();
        if !tree.root.is_dir() {
            missing.push(tree);
            continue;
        }
        let listing = file_changes_scan::list(
            cache,
            &tree.root,
            &file_changes_scan::ScanOptions {
                progress: progress.clone(),
                ..Default::default()
            },
            |p| p.extension().is_some_and(|e| e == "jsonl"),
        )
        .await?;
        listing.report_problems(found, &tree.scope);
        if !listing.errors.is_empty() {
            unseen.push((tree.rel_prefix.clone(), Box::new(listing.unseen())));
        }
        summary.files += listing.files.len();
        listed.push((tree, listing, prev));
    }
    if let Some(first) = missing.first() {
        if stored == 0 && summary.files == 0 {
            bail!("{} is not a directory", first.root.display());
        }
    }

    let changes: Vec<_> = listed
        .iter()
        .map(|(tree, listing, prev)| (*tree, listing.changes_since(prev, |_| true)))
        .collect();
    let to_read: usize = changes.iter().map(|(_, c)| c.to_read().len()).sum();
    let bar = RunBar::new(progress, to_read as u64);
    let mut tx = pool
        .begin()
        .await
        .with_context(|| format!("begin {provider} tx"))?;
    let mut batch = Batch::<T, R>::new();
    for (tree, changes) in &changes {
        for &f in changes.to_read() {
            batch.files += 1;
            let rel_path = format!("{}{}", tree.rel_prefix, f.rel);
            let read = match changes.read_if_changed(f).await {
                Ok(Some(read)) => read,
                Ok(None) => continue,
                Err(e) => {
                    summary.unreadable += 1;
                    found.record_failed("transcripts", &rel_path, e.root_cause().to_string());
                    continue;
                }
            };
            batch.bytes += read.bytes.len() as u64;
            let text = String::from_utf8_lossy(&read.bytes);
            let lossy = matches!(text, std::borrow::Cow::Owned(_));
            summary.files_read += 1;
            let problem = match parse(&rel_path, &text) {
                None => {
                    summary.not_transcripts += 1;
                    None
                }
                Some(session) => {
                    let counts = session.counts;
                    summary.transcripts += 1;
                    summary.records += counts.records;
                    summary.images += session.blobs.len();
                    summary.malformed_lines += counts.malformed_lines;
                    if counts.is_subagent {
                        summary.subagents += 1;
                    }
                    batch.transcripts.push(session.transcript);
                    batch.records.extend(session.records);
                    batch.blobs.extend(session.blobs);
                    batch.remote_media.push(session.remote_media);
                    file_problem(lossy, counts.skipped, counts.undecodable_images)
                }
            };
            file_checkpoint::record_file_with_problem(
                &mut tx,
                &tree.scope,
                &read.file,
                problem,
                found.now(),
            )
            .await?;
            bar.doing(&format!(
                "{provider}: {} transcripts / {} records ({} of {} files read)",
                summary.transcripts, summary.records, summary.files_read, summary.files,
            ));
            if batch.bytes >= BATCH_BYTES {
                batch.write(&mut tx, cas, &bar).await?;
            }
        }
    }
    batch.write(&mut tx, cas, &bar).await?;
    for (tree, changes) in &changes {
        for rel in changes.gone() {
            file_checkpoint::delete_file_stamp(&mut tx, &tree.scope, rel).await?;
        }
    }
    tx.commit()
        .await
        .with_context(|| format!("commit {provider} tx"))?;
    for (_, listing, _) in &listed {
        listing.finish().await?;
    }

    for tree in missing {
        unseen.push((tree.rel_prefix.clone(), Box::new(|_| true)));
        found.listing(
            &tree.scope,
            format!(
                "{} is not a directory; what was read from it before is kept",
                tree.root.display()
            ),
        );
    }
    found.records_tried_all_but("transcripts", move |id| {
        unseen
            .iter()
            .any(|(rel_prefix, unseen)| id.strip_prefix(rel_prefix.as_str()).is_some_and(unseen))
    });
    Ok(summary)
}
