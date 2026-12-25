//! Download configured TEI XML files from `PerseusDL/canonical-greekLit`
//! (master branch), each known by its file name.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use tracing::instrument;

use datalib_etl::control::DownloadControl;
use datalib_etl::download_problems::RecordProblem;
use datalib_etl::progress::Progress;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl_web::http::{latchkey_curl, HttpError, HttpRequest, HttpService};

use super::schema_raw::PERSEUS_FILES;
use super::{FetchSummary, RawDb};

/// `raw.githubusercontent.com` URL prefix for the canonical-greekLit
/// `data/` tree. Subpaths in [`PerseusSync::files`] are appended
/// verbatim, including any leading directory components.
pub const RAW_GITHUB_BASE: &str =
    "https://raw.githubusercontent.com/PerseusDL/canonical-greekLit/refs/heads/master/data";

/// The largest TEI file a download takes. The largest edition of
/// Thucydides is under 3 MiB.
pub const MAX_FILE_BYTES: u64 = 64 << 20;

/// Default fetch list when `github.files` is empty/omitted: every
/// published edition/translation of Thucydides' Histories in
/// PerseusDL's `tlg0003/tlg001/` tree, plus `__cts__.xml` (the CTS
/// metadata the render path reads for human-readable edition
/// titles). The Greek original (`perseus-grc2`) sits first.
pub const DEFAULT_FILES: &[&str] = &[
    "tlg0003/tlg001/__cts__.xml",
    "tlg0003/tlg001/tlg0003.tlg001.perseus-grc2.xml",
    "tlg0003/tlg001/tlg0003.tlg001.perseus-eng4.xml",
    "tlg0003/tlg001/tlg0003.tlg001.perseus-eng6.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-eng1.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-eng2.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-fre1.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-fre2.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-ger1.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-ger2.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-ger3.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-ger4.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-ita1.xml",
    "tlg0003/tlg001/tlg0003.tlg001.1st1K-lat2.xml",
];

pub struct GithubOptions {
    pub db: RawDb,
    /// Subpaths under `RAW_GITHUB_BASE`. Empty falls back to
    /// [`DEFAULT_FILES`].
    pub files: Vec<String>,
    /// The run's pinned now.
    pub now: String,
    pub progress: Progress,
    pub control: DownloadControl,
}

/// Every file is tried. One that does not come is a problem on it, and the
/// store keeps the bytes it held; a run in which none came fails.
#[instrument(skip_all)]
pub async fn fetch(opts: GithubOptions) -> Result<FetchSummary> {
    fetch_from(RAW_GITHUB_BASE, opts).await
}

async fn fetch_from(base: &str, opts: GithubOptions) -> Result<FetchSummary> {
    let now = datalib_time::parse_strict(&opts.now).context("parse the run's now")?;
    let (pool, stop) = (opts.db.pool().clone(), opts.control.stop.clone());
    run_problems::collecting(&pool, &stop, &now, |found| fetch_files(base, opts, found)).await
}

async fn fetch_files(base: &str, opts: GithubOptions, found: RunProblems) -> Result<FetchSummary> {
    let defaults = || DEFAULT_FILES.iter().map(|s| s.to_string()).collect();
    let files = match opts.files.is_empty() {
        true => defaults(),
        false => opts.files,
    };
    opts.progress.set_length(Some(files.len() as u64));
    let mut summary = FetchSummary::default();
    let mut last_failure = None;
    for subpath in &files {
        if opts.control.stop.requested() {
            found.cut_short();
            return Ok(summary);
        }
        opts.progress.inc(1);
        opts.progress.set_message(&format!("perseus: {subpath}"));
        let Some(name) = file_name(subpath) else {
            summary.failed += 1;
            found.record_failed(PERSEUS_FILES, subpath, "the entry names no file");
            continue;
        };
        match download(&request(&format!("{base}/{subpath}"))).await {
            Ok(bytes) => {
                opts.db.write_file(name, &bytes, None).await?;
                summary.fetched += 1;
                summary.bytes += bytes.len() as u64;
            }
            Err(Failed::TooLarge(said)) => {
                summary.skipped += 1;
                let too_large = RecordProblem::over_size_limit(PERSEUS_FILES, name, said);
                found.records_failed([too_large]);
            }
            Err(Failed::Other(said)) => {
                summary.failed += 1;
                found.record_failed(PERSEUS_FILES, name, &said);
                last_failure = Some(format!("{subpath}: {said}"));
            }
        }
    }
    found.records_tried_all(PERSEUS_FILES);
    if let Some(said) = last_failure.filter(|_| summary.fetched == 0) {
        anyhow::bail!("none of {} perseus files downloaded; {said}", files.len());
    }
    Ok(summary)
}

/// One file's request. A plain one: the TEI tree needs no credential,
/// and a plain request follows no redirect, speaks https only and stops
/// at [`MAX_FILE_BYTES`].
fn request(url: &str) -> HttpRequest {
    HttpRequest::get(HttpService::Github, url)
        .plain()
        .max_bytes(MAX_FILE_BYTES)
        .timeout(Duration::from_secs(300))
        .attempts(3)
}

enum Failed {
    TooLarge(String),
    Other(String),
}

async fn download(req: &HttpRequest) -> Result<Vec<u8>, Failed> {
    match latchkey_curl(req).await {
        Ok(resp) if (200..300).contains(&resp.status) => Ok(resp.body),
        Ok(resp) => Err(Failed::Other(format!("HTTP {}", resp.status))),
        Err(e @ HttpError::TooLarge { .. }) => Err(Failed::TooLarge(e.to_string())),
        Err(e) => Err(Failed::Other(e.to_string())),
    }
}

fn file_name(subpath: &str) -> Option<&str> {
    Path::new(subpath).file_name().and_then(|s| s.to_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl::raw_layout::entities_db;
    use datalib_etl_web::http::{fixture_key, HttpResponse};
    use datalib_etl_web::playback::{self, Playback};
    use datalib_sql::test_sql;

    const BASE: &str = "https://perseus.test/data";

    /// Tapes `status` and `body` as the answer to the request `fetch`
    /// makes for `subpath`.
    fn tape(root: &Path, subpath: &str, status: u16, body: &str) {
        let req = request(&format!("{BASE}/{subpath}"));
        let file = root.join(req.service.as_str()).join(fixture_key(&req));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let answer = HttpResponse {
            status,
            headers: Default::default(),
            body: body.into(),
            duration_ms: 0,
        };
        std::fs::write(file, serde_json::to_vec(&answer).unwrap()).unwrap();
    }

    async fn run(db: &RawDb, tapes: Playback, files: &[&str]) -> Result<FetchSummary> {
        let opts = GithubOptions {
            db: db.clone(),
            files: files.iter().map(|f| f.to_string()).collect(),
            now: "2369-04-15T09:00:00+00:00".into(),
            progress: Progress::noop(),
            control: DownloadControl::default(),
        };
        playback::scope(tapes, fetch_from(BASE, opts)).await
    }

    async fn held(db: &RawDb, name: &str) -> String {
        let blake3: String = test_sql!(
            "SELECT blake3 FROM perseus_files INDEXED BY perseus_files_by_name WHERE name = ?"
        )
        .query_scalar()
        .bind(name)
        .fetch_one(db.pool())
        .await
        .unwrap();
        let object = db.cas().get(&blake3).await.unwrap().unwrap();
        String::from_utf8(object.bytes).unwrap()
    }

    async fn problems(db: &RawDb) -> Vec<(String, String)> {
        test_sql!("SELECT reason, scope_key FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap()
    }

    /// A file that does not come costs that file: the ones after it are
    /// still fetched, a problem names it, and what the store held of it
    /// stands. A run that got nothing fails.
    #[tokio::test]
    async fn one_failed_file_costs_that_file_only() {
        let tapes = tempfile::tempdir().unwrap();
        tape(tapes.path(), "x/a.xml", 200, "<TEI>alpha</TEI>");
        tape(tapes.path(), "x/b.xml", 404, "404: Not Found");
        tape(tapes.path(), "x/c.xml", 200, "<TEI>gamma</TEI>");
        let dir = tempfile::tempdir().unwrap();
        let db = RawDb::open(&entities_db(dir.path())).await.unwrap();
        db.write_file("b.xml", b"<TEI>beta</TEI>", None)
            .await
            .unwrap();

        let playback = || Playback::at(tapes.path());
        let all = ["x/a.xml", "x/b.xml", "x/c.xml"];
        let got = run(&db, playback(), &all).await.unwrap();
        assert_eq!((got.fetched, got.failed), (2, 1));
        assert_eq!(held(&db, "c.xml").await, "<TEI>gamma</TEI>");
        assert_eq!(held(&db, "b.xml").await, "<TEI>beta</TEI>");
        let b = (
            "fetch_failed".to_string(),
            "perseus_files:b.xml".to_string(),
        );
        assert_eq!(problems(&db).await, [b]);

        let none = run(&db, playback(), &["x/b.xml"]).await.unwrap_err();
        assert!(
            format!("{none:#}").contains("x/b.xml: HTTP 404"),
            "{none:#}"
        );
        db.close().await;
    }

    /// A file larger than a download takes is a warning until it comes.
    #[tokio::test]
    async fn a_file_past_the_cap_is_a_warning_until_it_comes() {
        let tapes = tempfile::tempdir().unwrap();
        tape(tapes.path(), "a.xml", 200, "<TEI>alpha</TEI>");
        tape(
            tapes.path(),
            "b.xml",
            200,
            "<TEI>a beta far past the cap</TEI>",
        );
        let dir = tempfile::tempdir().unwrap();
        let db = RawDb::open(&entities_db(dir.path())).await.unwrap();
        let cap = "<TEI>alpha</TEI>".len() as u64;
        let capped = Playback::at(tapes.path()).max_bytes(cap);
        let got = run(&db, capped, &["a.xml", "b.xml"]).await.unwrap();
        assert_eq!((got.fetched, got.skipped), (1, 1));
        let b = (
            "over_size_limit".to_string(),
            "perseus_files:b.xml".to_string(),
        );
        assert_eq!(problems(&db).await, [b]);

        let whole = Playback::at(tapes.path());
        run(&db, whole, &["a.xml", "b.xml"]).await.unwrap();
        assert!(held(&db, "b.xml").await.contains("far past the cap"));
        assert!(problems(&db).await.is_empty());
        db.close().await;
    }

    #[test]
    fn default_files_include_grc_eng_and_cts() {
        // Spine-of-the-pipeline assertion: an empty `github` table
        // must fetch the Greek original, at least one English
        // translation, and the CTS metadata the render path reads
        // for edition titles.
        let default_basenames: Vec<&str> = DEFAULT_FILES
            .iter()
            .map(|s| file_name(s).unwrap())
            .collect();
        assert!(default_basenames.contains(&"tlg0003.tlg001.perseus-grc2.xml"));
        assert!(default_basenames.contains(&"tlg0003.tlg001.1st1K-eng1.xml"));
        assert!(default_basenames.contains(&"__cts__.xml"));
    }
}
