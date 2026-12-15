//! Google Drive → doltlite, for the account's Docs, Sheets and Slides.
//!
//! One listing names every file at its Drive `version`. A file is owed
//! when the store does not hold it at that version (`owed::owed` over
//! `files`), and capturing it fetches, in one go: its revision list, its
//! comments, its native JSON, the images that JSON points at, and the
//! configured exports. A capture that fails anywhere is owed again next
//! run, whole. Nothing is pruned: a file that leaves the listing (trashed,
//! unshared, deleted) keeps every row and capture it had, since this is a
//! backup.
//!
//! After the captures, every stored revision of a listed Doc or Sheet is
//! owed its export in each `revision_exports` format, fetched once
//! through the revision's export link (`revision_exports`).
//!
//! Each kind's owed files are fetched by an `owed::drain` loop of their
//! own, all kinds at once, because each kind's native API is signed by its
//! own latchkey service: a missing `google-sheets` sign-in ends the Sheets
//! and leaves the Docs and Slides to finish.

pub mod api;
pub mod db;
pub mod schema_raw;
pub mod shape;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result};
use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use datalib_etl::control::DownloadControl;
use datalib_etl::doltlite_raw::{self as dr, WirePayload};
use datalib_etl::download_problems::DownloadProblem;
use datalib_etl::progress::Progress;
use datalib_etl::raw_store::Sealer;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl_google_drive_config::{ExportFormat, FileKind, GoogleDriveApi};
use datalib_etl_web::http::{LatchkeySettings, ShownUrl};
use datalib_etl_web::owed::{self, BatchError, Fetcher, Listed, Loop, Outcome};

pub use db::{db_path_for, RawDb};
use db::{Body, Capture, HeldImages, Part, Places, RevisionExport, Split};
use schema_raw::*;

/// One file's images fetched at once. A deck can hold a hundred, at about
/// half a second each.
const IMAGES_AT_ONCE: usize = 6;

pub struct FetchOptions {
    /// The store this run writes into, opened and closed by the caller.
    pub db: RawDb,
    pub latchkey: LatchkeySettings,
    pub api: GoogleDriveApi,
    pub progress: Progress,
    pub control: DownloadControl,
    pub sealer: Option<Sealer>,
    /// The run's now, which every stamp this download writes says.
    pub now: datalib_time::IsoOffsetTimestamp,
}

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct FetchSummary {
    pub listed: usize,
    /// Folders listed, My Drive's root among them.
    pub folders: usize,
    pub drives: usize,
    /// Shortcuts listed, whatever they point at.
    pub shortcuts: usize,
    pub owed: usize,
    pub captured: usize,
    pub failed: usize,
    /// Owed files a stop or a give-up left for the next run.
    pub left: usize,
    pub exports: usize,
    pub exports_declined: usize,
    pub images: usize,
    /// Images a capture took from a stored capture of the same revision
    /// instead of fetching them again.
    pub images_held: usize,
    /// Captured files whose two revision listings named different
    /// revisions.
    pub revision_listings_disagreed: usize,
    /// Old revisions' exports fetched this run.
    pub revision_exports: usize,
    /// Revisions Drive no longer has the content of.
    pub revision_exports_gone: usize,
}

impl FetchSummary {
    pub fn line(&self) -> String {
        format!(
            "listed={} folders={} drives={} shortcuts={} owed={} captured={} failed={} left={} exports={} \
             exports_declined={} images={} images_held={} \
             revision_listings_disagreed={} revision_exports={} revision_exports_gone={}",
            self.listed,
            self.folders,
            self.drives,
            self.shortcuts,
            self.owed,
            self.captured,
            self.failed,
            self.left,
            self.exports,
            self.exports_declined,
            self.images,
            self.images_held,
            self.revision_listings_disagreed,
            self.revision_exports,
            self.revision_exports_gone,
        )
    }
}

pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    let sealer = opts.sealer.clone();
    let now = opts.now.clone();
    run_problems::collecting_sealed(&pool, &stop, sealer.as_ref(), &now, |found| {
        walk(opts, found)
    })
    .await
}

/// The run's summary goes in its `sync_runs` row, beside what it changed
/// in each table, so a run that fetched nothing says so.
async fn walk(opts: FetchOptions, found: RunProblems) -> Result<FetchSummary> {
    let mut summary = FetchSummary::default();
    let result = walk_files(&opts, &found, &mut summary).await;
    found.summarize_run(&summary);
    result.map(|()| summary)
}

async fn walk_files(
    opts: &FetchOptions,
    found: &RunProblems,
    summary: &mut FetchSummary,
) -> Result<()> {
    opts.progress.set_message("google_drive: listing files");
    let entries = list(opts, found).await?;
    summary.listed = entries.len();

    opts.progress.set_message("google_drive: listing folders");
    let places = list_places(opts, &entries, found).await?;
    summary.folders = places.folders.len();
    summary.drives = places.drives.len();
    summary.shortcuts = places.shortcuts;
    db::store_places(opts.db.pool(), &places, found.now()).await?;

    let mut by_kind: HashMap<FileKind, Vec<Value>> = HashMap::new();
    for entry in entries {
        let kind = entry
            .get("mimeType")
            .and_then(Value::as_str)
            .and_then(api::kind_of_mime);
        match kind {
            Some(kind) if opts.api.kinds.contains(&kind) => {
                by_kind.entry(kind).or_default().push(entry)
            }
            _ => {}
        }
    }

    let listed_ids: HashMap<FileKind, HashSet<String>> = by_kind
        .iter()
        .map(|(kind, entries)| {
            let ids = entries.iter().filter_map(|e| str_of(e, "id")).collect();
            (*kind, ids)
        })
        .collect();

    let mut kinds = Vec::new();
    for kind in opts.api.kinds.iter().copied() {
        if opts.control.stop.requested() {
            break;
        }
        let entries = by_kind.remove(&kind).unwrap_or_default();
        let listed: Vec<Listed> = entries.iter().filter_map(listed_of).collect();
        let owed = owed::owed(opts.db.pool(), FILES, listed).await?;
        summary.owed += owed.len();
        if owed.is_empty() {
            continue;
        }
        let owed_ids: Vec<&str> = owed.iter().map(|l| l.key.as_str()).collect();
        let held = opts.db.held_images(&owed_ids).await?;
        let captures = Captures {
            kind,
            exports: opts.api.exports.for_kind(kind),
            latchkey: &opts.latchkey,
            db: &opts.db,
            progress: &opts.progress,
            stop: &opts.control.stop,
            now: found.now(),
            entries: entries
                .into_iter()
                .filter_map(|e| Some((str_of(&e, "id")?, e)))
                .collect(),
            exports_done: AtomicUsize::new(0),
            exports_declined: AtomicUsize::new(0),
            held,
            images: AtomicUsize::new(0),
            images_held: AtomicUsize::new(0),
            revision_listings_disagreed: AtomicUsize::new(0),
        };
        kinds.push((captures, owed));
    }
    opts.progress.set_length(Some(summary.owed as u64));

    // One `owed::drain` loop per kind, run at the same time, so the slowest
    // file of one kind holds up no file of another.
    let drains = kinds.iter().map(|(captures, owed)| async move {
        let l = Loop {
            pool: opts.db.pool(),
            table: FILES,
            phase: api::kind_info(captures.kind).latchkey_service,
            stop: &opts.control.stop,
            found,
            sealer: opts.sealer.as_ref(),
            batch: 1,
            concurrency: 4,
            flush: 8,
            flush_bytes: 0,
            failures_in_a_row: 10,
        };
        owed::drain(&l, owed.clone(), captures).await
    });
    let drained = futures::future::join_all(drains).await;
    for ((captures, _), drained) in kinds.iter().zip(drained) {
        let drained = drained?;
        summary.captured += drained.got;
        summary.failed += drained.failed;
        summary.left += drained.left;
        summary.exports += captures.exports_done.load(Ordering::Relaxed);
        summary.exports_declined += captures.exports_declined.load(Ordering::Relaxed);
        summary.images += captures.images.load(Ordering::Relaxed);
        summary.images_held += captures.images_held.load(Ordering::Relaxed);
        summary.revision_listings_disagreed +=
            captures.revision_listings_disagreed.load(Ordering::Relaxed);
    }

    for kind in opts.api.kinds.iter().copied() {
        if opts.control.stop.requested() {
            break;
        }
        let empty = HashSet::new();
        let files = listed_ids.get(&kind).unwrap_or(&empty);
        export_revisions(opts, found, summary, kind, files).await?;
    }
    Ok(())
}

/// Fetch the configured exports of every stored revision of `kind`'s
/// listed files that the store does not hold yet. A file no longer
/// listed is left alone: its links would only answer that it is gone.
async fn export_revisions(
    opts: &FetchOptions,
    found: &RunProblems,
    summary: &mut FetchSummary,
    kind: FileKind,
    files: &HashSet<String>,
) -> Result<()> {
    // A deck's export link ignores `revision=` and always exports the
    // deck as it is now (measured in every format), so a deck's old
    // revisions have no copy to fetch.
    if kind == FileKind::Presentation {
        return Ok(());
    }
    let formats = opts.api.revision_exports.for_kind(kind);
    if formats.is_empty() || files.is_empty() {
        return Ok(());
    }
    let info = api::kind_info(kind);
    let mut wanted: HashMap<String, Wanted> = HashMap::new();
    let mut listed = Vec::new();
    for revision in opts.db.revisions_of_kind(info.mime_type).await? {
        if !files.contains(&revision.file_id) {
            continue;
        }
        for format in formats {
            let Some(url) = api::export_link(kind, *format, &revision.export_links) else {
                continue;
            };
            let (mime, ext) = api::export_type(kind, *format);
            let drive_id = revision.drive_id().with_context(|| {
                format!(
                    "revision {} is not keyed by its file {}",
                    revision.id, revision.file_id
                )
            })?;
            let part = revision_export_part(&revision.file_id, drive_id, ext);
            let id = format!("{}#{part}", revision.id);
            listed.push(Listed::new(id.clone(), None::<String>));
            wanted.insert(
                id,
                Wanted {
                    revision_id: revision.id.clone(),
                    part,
                    url,
                    content_type: mime.to_string(),
                },
            );
        }
    }
    let owed = owed::owed(opts.db.pool(), REVISION_EXPORTS, listed).await?;
    if owed.is_empty() {
        return Ok(());
    }
    opts.progress
        .set_message(&format!("google_drive: {} old revisions", owed.len()));
    opts.progress.set_length(Some(owed.len() as u64));
    let fetcher = RevisionExports {
        latchkey: &opts.latchkey,
        db: &opts.db,
        progress: &opts.progress,
        stop: &opts.control.stop,
        now: found.now(),
        wanted,
        gone: AtomicUsize::new(0),
    };
    let drained = owed::drain(
        &Loop {
            pool: opts.db.pool(),
            table: REVISION_EXPORTS,
            phase: "revision exports",
            stop: &opts.control.stop,
            found,
            sealer: opts.sealer.as_ref(),
            batch: 1,
            concurrency: 4,
            flush: 8,
            flush_bytes: 64 << 20,
            failures_in_a_row: 10,
        },
        owed,
        &fetcher,
    )
    .await?;
    let gone = fetcher.gone.load(Ordering::Relaxed);
    summary.revision_exports += drained.got - gone;
    summary.revision_exports_gone += gone;
    summary.failed += drained.failed;
    summary.left += drained.left;
    Ok(())
}

/// What an owed revision export is fetched from and stored as.
struct Wanted {
    revision_id: String,
    part: String,
    url: String,
    content_type: String,
}

struct RevisionExports<'a> {
    latchkey: &'a LatchkeySettings,
    db: &'a RawDb,
    progress: &'a Progress,
    stop: &'a datalib_etl::stop::StopFlag,
    now: &'a datalib_time::IsoOffsetTimestamp,
    wanted: HashMap<String, Wanted>,
    gone: AtomicUsize,
}

#[async_trait]
impl Fetcher<RevisionExport> for RevisionExports<'_> {
    async fn fetch(
        &self,
        batch: Vec<Listed>,
    ) -> std::result::Result<Vec<owed::Fetched<RevisionExport>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let Some(w) = self.wanted.get(&listed.key) else {
                out.push(owed::Fetched {
                    listed,
                    outcome: Outcome::Failed("owed but not wanted".to_string()),
                });
                continue;
            };
            let export = |bytes| RevisionExport {
                id: listed.key.clone(),
                revision_id: w.revision_id.clone(),
                part: w.part.clone(),
                content_type: w.content_type.clone(),
                bytes,
            };
            let outcome = match api::get_revision_export(&w.url, self.latchkey).await {
                Ok(bytes) => Outcome::Got(export(Some(bytes))),
                Err(e) if api::is_not_found(&e) => {
                    self.gone.fetch_add(1, Ordering::Relaxed);
                    not_kept(
                        export(None),
                        datalib_problems::Reason::NotFound,
                        "Drive no longer has this revision's content",
                    )
                }
                Err(e) if api::is_too_large(&e) => not_kept(
                    export(None),
                    datalib_problems::Reason::OverSizeLimit,
                    &format!("{e:#}"),
                ),
                Err(e) if api::is_service(&e) => return Err(BatchError::Terminal(e)),
                Err(e) if self.stop.requested() => return Err(BatchError::Batch(e)),
                Err(e) => Outcome::Failed(format!("{e:#}")),
            };
            self.progress.inc(1);
            out.push(owed::Fetched { listed, outcome });
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[owed::Fetched<RevisionExport>],
    ) -> Result<()> {
        let exports: Vec<&RevisionExport> = batch
            .iter()
            .filter_map(|f| match &f.outcome {
                Outcome::Got(e) | Outcome::Unusable(e, ..) => Some(e),
                _ => None,
            })
            .collect();
        db::store_revision_exports(tx, self.db.cas(), &exports, self.now).await
    }

    fn weight(&self, content: &RevisionExport) -> usize {
        content.bytes.as_ref().map_or(0, Vec::len)
    }
}

/// Every file the config asks for, as Drive's listing entry. A listing
/// cut short is a problem, not a failure: nothing is pruned to it, so a
/// partial listing only captures less this run.
async fn list(opts: &FetchOptions, found: &RunProblems) -> Result<Vec<Value>> {
    let lk = &opts.latchkey;
    let named = opts.api.wanted_file_ids();
    if !named.is_empty() {
        let mut out = Vec::new();
        let mut missing = Vec::new();
        for id in named {
            match api::get_json(&api::file_url(&id), lk).await {
                Ok(entry) => out.push(entry),
                Err(e) if api::is_service(&e) => return Err(e),
                Err(e) if api::is_not_found(&e) => missing.push(DownloadProblem::not_found(
                    "file_ids",
                    &id,
                    format!("{e:#}"),
                )),
                Err(e) => missing.push(DownloadProblem::forbidden(
                    "file_ids",
                    &id,
                    format!("{e:#}"),
                )),
            }
        }
        found.config(missing);
        return Ok(out);
    }

    let mut out = Vec::new();
    let mut page: Option<String> = None;
    loop {
        if opts.control.stop.requested() {
            break;
        }
        let url = api::list_url(&opts.api.kinds, opts.api.owned_only, page.as_deref());
        let v = match api::get_json(&url, lk).await {
            Ok(v) => v,
            Err(e) if api::is_service(&e) => return Err(e),
            Err(e) => {
                found.listing("files", format!("{e:#}"));
                break;
            }
        };
        if v.get("incompleteSearch").and_then(Value::as_bool) == Some(true) {
            found.listing(
                "files",
                "Drive said this listing is incomplete; files it left out are not captured",
            );
        }
        let (files, next) = api::page_items(&v, "files").context("list files")?;
        out.extend(files);
        match next {
            Some(token) => page = Some(token),
            None => break,
        }
    }
    Ok(out)
}

/// Every folder and shared drive the account can see, as Drive lists
/// them, and the folders each listed file is in, its own and those of the
/// shortcuts that point at it. The listing is the content, so nothing is
/// owed; a listing cut short is a problem, and the next run lists them
/// all again. A shortcut listing cut short would take a file out of the
/// folders its missing shortcuts are in, so that run changes no file's
/// folders.
async fn list_places(opts: &FetchOptions, files: &[Value], found: &RunProblems) -> Result<Places> {
    let (lk, stop) = (&opts.latchkey, &opts.control.stop);
    let (mut folders, _) = listing(
        api::folders_url,
        "files",
        "folders",
        IN_A_FOLDER_LEFT_OUT,
        opts,
        found,
    )
    .await?;
    if !stop.requested() {
        match api::get_json(&api::root_url(), lk).await {
            Ok(root) => folders.push(root),
            Err(e) if api::is_service(&e) => return Err(e),
            Err(e) => found.listing("folders", format!("My Drive's root: {e:#}")),
        }
    }
    let (drives, _) = listing(
        api::drives_url,
        "drives",
        "drives",
        IN_A_FOLDER_LEFT_OUT,
        opts,
        found,
    )
    .await?;
    let (shortcuts, all_shortcuts) = listing(
        api::shortcuts_url,
        "files",
        "shortcuts",
        "no file's folders were changed this run",
        opts,
        found,
    )
    .await?;
    let file_parents = if all_shortcuts {
        let by_target = shape::shortcuts_by_target(&shortcuts);
        files
            .iter()
            .filter_map(|f| shape::file_parents(f, &by_target))
            .collect()
    } else {
        Vec::new()
    };
    Ok(Places {
        folders: folders.iter().map(shape::order_file_entry).collect(),
        drives,
        file_parents,
        shortcuts: shortcuts.len(),
    })
}

const IN_A_FOLDER_LEFT_OUT: &str = "a file in a folder it left out sits higher up the tree";

/// Every page of a listing whose answer is the content, and whether it
/// came whole. One that fails partway keeps what came, with a problem
/// under `scope`; `if_incomplete` says what Drive's own "incomplete"
/// costs.
async fn listing(
    url: impl Fn(Option<&str>) -> String,
    key: &str,
    scope: &str,
    if_incomplete: &str,
    opts: &FetchOptions,
    found: &RunProblems,
) -> Result<(Vec<Value>, bool)> {
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    let mut whole = true;
    loop {
        if opts.control.stop.requested() {
            whole = false;
            break;
        }
        let v = match api::get_json(&url(page.as_deref()), &opts.latchkey).await {
            Ok(v) => v,
            Err(e) if api::is_service(&e) => return Err(e),
            Err(e) => {
                found.listing(scope, format!("{e:#}"));
                whole = false;
                break;
            }
        };
        if v.get("incompleteSearch").and_then(Value::as_bool) == Some(true) {
            found.listing(
                scope,
                format!("Drive said this listing is incomplete; {if_incomplete}"),
            );
            whole = false;
        }
        let (items, next) = api::page_items(&v, key).with_context(|| format!("list {scope}"))?;
        out.extend(items);
        match next {
            Some(token) => page = Some(token),
            None => break,
        }
    }
    Ok((out, whole))
}

fn listed_of(entry: &Value) -> Option<Listed> {
    Some(Listed::new(
        str_of(entry, "id")?,
        Some(str_of(entry, "version")?),
    ))
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// The fetcher for one kind's owed files.
struct Captures<'a> {
    kind: FileKind,
    exports: &'a [ExportFormat],
    latchkey: &'a LatchkeySettings,
    db: &'a RawDb,
    progress: &'a Progress,
    stop: &'a datalib_etl::stop::StopFlag,
    now: &'a datalib_time::IsoOffsetTimestamp,
    entries: HashMap<String, Value>,
    /// Read before the drain: a fetch must not wait on the store's one
    /// connection, which a flush can hold while this fetch is not polled.
    held: HeldImages,
    exports_done: AtomicUsize,
    exports_declined: AtomicUsize,
    images: AtomicUsize,
    images_held: AtomicUsize,
    revision_listings_disagreed: AtomicUsize,
}

#[async_trait]
impl Fetcher<Capture> for Captures<'_> {
    async fn fetch(
        &self,
        batch: Vec<Listed>,
    ) -> std::result::Result<Vec<owed::Fetched<Capture>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let outcome = match self.capture(&listed).await {
                Ok(outcome) => outcome,
                Err(e) if api::is_service(&e) => return Err(BatchError::Terminal(e)),
                Err(e) if self.stop.requested() => return Err(BatchError::Batch(e)),
                Err(e) => Outcome::Failed(format!("{e:#}")),
            };
            self.progress.inc(1);
            out.push(owed::Fetched { listed, outcome });
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[owed::Fetched<Capture>],
    ) -> Result<()> {
        let captures: Vec<&Capture> = batch
            .iter()
            .filter_map(|f| match &f.outcome {
                Outcome::Got(c) | Outcome::Unusable(c, ..) => Some(c),
                _ => None,
            })
            .collect();
        db::store_captures(tx, &captures, self.now).await
    }
}

impl Captures<'_> {
    async fn capture(&self, listed: &Listed) -> Result<Outcome<Capture>> {
        let id = listed.key.as_str();
        let version = listed.version.as_deref().unwrap_or_default();
        let entry = self
            .entries
            .get(id)
            .with_context(|| format!("file {id} was owed but not listed"))?;
        self.progress
            .set_message(&format!("google_drive: file {id}"));
        let lk = self.latchkey;

        let can = |capability: &str| {
            entry
                .pointer(&format!("/capabilities/{capability}"))
                .and_then(Value::as_bool)
                != Some(false)
        };
        let native_url = api::native_url(self.kind, id, can("canComment"));
        let (revisions, comments, native_bytes) = tokio::try_join!(
            self.revisions(id, can("canReadRevisions")),
            paged(|token| api::comments_url(id, token), "comments", lk),
            api::get_bytes(&native_url, lk),
        )?;

        // A Sheet's native JSON can run to 100 MB, and parsing and packing
        // it on this thread would stall every other fetch the drain polls.
        let shape::StrippedNative {
            links,
            revision_id: native_revision_id,
            gzipped,
        } = tokio::task::spawn_blocking(move || shape::strip_native(&native_bytes))
            .await
            .context("strip the native JSON")?
            .with_context(|| format!("parse the native JSON of {id}"))?;
        let mut parts = vec![Part {
            name: native_part(id),
            body: Body::Held(
                self.stash(gzipped, Some(NATIVE_CONTENT_TYPE.to_string()))
                    .await?,
            ),
        }];

        // Google signs an image link afresh on every read, so the link
        // cannot say whether we hold the image; the revision can.
        let mut wanted: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        let mut held_at: Vec<(String, Option<&str>)> = Vec::new();
        for (pointer, url) in &links {
            let name = image_part(id, pointer);
            let held = native_revision_id
                .as_deref()
                .and_then(|revision| self.held.get(id, revision, &name));
            if held.is_some() {
                self.images_held.fetch_add(1, Ordering::Relaxed);
            } else if seen.insert(url.as_str()) {
                wanted.push((pointer.clone(), url.clone()));
            }
            held_at.push((name, held));
        }
        // An image past the size cap, or on a host that is not Google's,
        // is left out, and the rest kept.
        let fetched: HashMap<String, Image> = futures::stream::iter(wanted)
            .map(|(pointer, url)| async move {
                let Some(req) = api::image_request(&url) else {
                    return anyhow::Ok((url, Image::NotGoogles));
                };
                let (bytes, content_type) = match api::get_image(req).await {
                    Ok(got) => got,
                    Err(e) if api::is_too_large(&e) => return anyhow::Ok((url, Image::TooLarge)),
                    Err(e) => return Err(e.context(format!("image at {pointer}"))),
                };
                self.images.fetch_add(1, Ordering::Relaxed);
                anyhow::Ok((url, Image::Stashed(self.stash(bytes, content_type).await?)))
            })
            .buffer_unordered(IMAGES_AT_ONCE)
            .try_collect()
            .await?;
        let mut lost = Vec::new();
        for ((name, held), (pointer, url)) in held_at.into_iter().zip(&links) {
            let body = match held {
                Some(blake3) => Body::Held(blake3.to_string()),
                None => match &fetched[url.as_str()] {
                    Image::Stashed(blake3) => Body::Held(blake3.clone()),
                    Image::TooLarge => {
                        lost.push(LeftOut::ImageTooLarge {
                            pointer: pointer.clone(),
                        });
                        Body::Declined
                    }
                    Image::NotGoogles => {
                        lost.push(LeftOut::ImageNotOnGoogle {
                            pointer: pointer.clone(),
                            link: ShownUrl::new(api::HTTP_SERVICE, url).to_string(),
                        });
                        Body::Declined
                    }
                },
            };
            parts.push(Part { name, body });
        }

        // An owner can turn off download for those who may not edit, and
        // then Drive refuses every export (`cannotExportFile`).
        let may_download = can("canDownload");
        let (mut too_large, mut not_allowed): (Vec<&str>, Vec<&str>) = (Vec::new(), Vec::new());
        for format in self.exports {
            let (mime, ext) = api::export_type(self.kind, *format);
            let got = if may_download {
                api::get_bytes(&api::export_url(id, mime), lk).await
            } else {
                Err(api::ApiError::ExportNotAllowed("canDownload is false".into()).into())
            };
            let body = match got {
                Ok(bytes) => {
                    self.exports_done.fetch_add(1, Ordering::Relaxed);
                    Body::Held(self.stash(bytes, Some(mime.to_string())).await?)
                }
                Err(e) if api::is_export_too_large(&e) => {
                    self.exports_declined.fetch_add(1, Ordering::Relaxed);
                    too_large.push(ext);
                    Body::Declined
                }
                Err(e) if api::is_export_not_allowed(&e) => {
                    self.exports_declined.fetch_add(1, Ordering::Relaxed);
                    not_allowed.push(ext);
                    Body::Declined
                }
                Err(e) => return Err(e),
            };
            parts.push(Part {
                name: export_part(id, ext),
                body,
            });
        }

        let capture = Capture {
            file: split(
                id.to_string(),
                &shape::order_file_entry(entry),
                FILE_VOLATILE_PATHS,
                |p| FileRow { id_and_payload: p },
            )?,
            row: Split {
                row: CaptureRow {
                    id: CaptureRow::id_for(id, version),
                    file_id: id.to_string(),
                    version: version.to_string(),
                    modified_time: str_of(entry, "modifiedTime"),
                    head_revision_id: revisions.last().and_then(|r| str_of(r, "id")),
                },
                volatile: shape::capture_volatile(&links, native_revision_id.as_deref()),
            },
            revisions: children(id, &revisions, REVISION_VOLATILE_PATHS, |p| RevisionRow {
                id_and_payload: p,
                file_id: id.to_string(),
            })?,
            comments: children(id, &comments, COMMENT_VOLATILE_PATHS, |p| CommentRow {
                id_and_payload: p,
                file_id: id.to_string(),
            })?,
            parts,
        };
        if !too_large.is_empty() {
            lost.push(LeftOut::ExportTooLarge(too_large));
        }
        if !not_allowed.is_empty() {
            lost.push(LeftOut::ExportNotAllowed(not_allowed));
        }
        Ok(match lost.is_empty() {
            true => Outcome::Got(capture),
            false => Outcome::Unusable(
                capture,
                datalib_problems::Outcome::Nulled,
                lost.iter().map(LeftOut::problem).collect(),
            ),
        })
    }

    /// Drive's first listing after a quiet spell can leave out a file's
    /// oldest revision, and one made right after has it
    /// (docs/dev/plans/google_drive.md), so a capture lists twice, in
    /// turn, and keeps both.
    async fn revisions(&self, id: &str, can_read: bool) -> Result<Vec<Value>> {
        if !can_read {
            return Ok(Vec::new());
        }
        let lk = self.latchkey;
        let first = paged(|token| api::revisions_url(id, token), "revisions", lk).await?;
        let second = paged(|token| api::revisions_url(id, token), "revisions", lk).await?;
        let (revisions, disagreed) = shape::union_of_listings(&first, &second);
        if !disagreed.is_empty() {
            self.revision_listings_disagreed
                .fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                file = id,
                revisions = %disagreed.join(","),
                "two listings of this file's revisions disagreed; keeping every revision either named"
            );
        }
        Ok(revisions)
    }

    /// Put fetched bytes in the CAS now and keep their hash, so a capture
    /// never holds a whole file's images at once (one Doc's ran to 334 MB).
    /// The write runs as a task of its own: the drain stops polling this
    /// fetch while it writes a flush, and a fetch holding the CAS's one
    /// connection then would deadlock that flush.
    async fn stash(&self, bytes: Vec<u8>, content_type: Option<String>) -> Result<String> {
        let cas = self.db.cas().clone();
        tokio::spawn(async move { cas.put(&bytes, content_type.as_deref()).await })
            .await
            .context("write a fetched part to the CAS")?
    }
}

/// What became of one image link a capture wanted.
enum Image {
    /// In the CAS, under this hash.
    Stashed(String),
    TooLarge,
    /// On a host that is not one of Google's content hosts: never asked.
    NotGoogles,
}

/// A part a capture holds no bytes for. The native JSON and every other
/// part are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LeftOut<'a> {
    /// Google would not export this version in these formats: past its
    /// 10 MB export limit.
    ExportTooLarge(Vec<&'a str>),
    /// Nor in these: the owner turned off download for those who may
    /// not edit (`cannotExportFile`).
    ExportNotAllowed(Vec<&'a str>),
    /// An image larger than one plain request takes.
    ImageTooLarge { pointer: String },
    /// An image whose link is not on one of Google's hosts, never asked
    /// for; `link` is its scheme, host and path.
    ImageNotOnGoogle { pointer: String, link: String },
}

/// The rule [`LeftOut::ImageNotOnGoogle`] is filed under.
const GOOGLE_HOSTS_ONLY: &str = "google_hosts_only";

impl LeftOut<'_> {
    /// Its problem. Images left out for one cause share an id, and the
    /// store folds them into one row that counts them.
    fn problem(&self) -> datalib_problems::Problem {
        use datalib_problems::{Problem, Reason};
        match self {
            LeftOut::ExportTooLarge(formats) => Problem::explained(
                Reason::OverSizeLimit,
                None,
                &format!(
                    "Google declined to export this version as {} (over its 10 MB export limit)",
                    formats.join(", ")
                ),
            ),
            LeftOut::ExportNotAllowed(formats) => Problem::explained(
                Reason::Forbidden,
                None,
                &format!(
                    "Google does not let this account export it as {} (its owner turned off \
                     download for viewers and commenters)",
                    formats.join(", ")
                ),
            ),
            LeftOut::ImageTooLarge { pointer } => Problem::explained(
                Reason::OverSizeLimit,
                None,
                "an image larger than one download takes was left out",
            )
            .at(pointer.as_str()),
            LeftOut::ImageNotOnGoogle { pointer, link } => Problem::lossy_explained(
                GOOGLE_HOSTS_ONLY,
                None,
                &format!(
                    "an image on a host that is not docs.google.com or googleusercontent.com \
                     was left out: {link}"
                ),
            )
            .at(pointer.as_str()),
        }
    }
}

/// A revision's export that holds no bytes, and why.
fn not_kept(
    export: RevisionExport,
    reason: datalib_problems::Reason,
    why: &str,
) -> Outcome<RevisionExport> {
    Outcome::Unusable(
        export,
        datalib_problems::Outcome::Dropped,
        vec![datalib_problems::Problem::explained(reason, None, why)],
    )
}

/// Every item of a paged Drive list.
async fn paged(
    url: impl Fn(Option<&str>) -> String,
    key: &str,
    lk: &LatchkeySettings,
) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut page: Option<String> = None;
    loop {
        let v = api::get_json(&url(page.as_deref()), lk).await?;
        let (items, next) = api::page_items(&v, key).with_context(|| format!("list {key}"))?;
        out.extend(items);
        match next {
            Some(token) => page = Some(token),
            None => return Ok(out),
        }
    }
}

fn split<R>(
    id: String,
    payload: &Value,
    volatile: &[dr::VolatilePath],
    row: impl Fn(WirePayload) -> R,
) -> Result<Split<R>> {
    let (base, volatile) = dr::split_volatile(payload, volatile);
    Ok(Split {
        row: row(WirePayload {
            id,
            payload: serde_json::to_string(&base)?,
        }),
        volatile,
    })
}

/// A file's revisions or comments as rows keyed `{file}#{their id}`.
/// An item without an id cannot be keyed, and is left out.
fn children<R>(
    file_id: &str,
    items: &[Value],
    volatile: &[dr::VolatilePath],
    row: impl Fn(WirePayload) -> R,
) -> Result<Vec<Split<R>>> {
    items
        .iter()
        .filter_map(|item| Some((str_of(item, "id")?, item)))
        .map(|(child, item)| split(format!("{file_id}#{child}"), item, volatile, &row))
        .collect()
}
