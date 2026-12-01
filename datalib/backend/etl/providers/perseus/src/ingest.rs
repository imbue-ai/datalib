//! Download configured TEI XML files from `PerseusDL/canonical-greekLit`
//! (master branch) to `<input_path>/<basename>`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use tracing::instrument;

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl_web::http::{latchkey_curl, HttpError, HttpRequest, HttpService};
use datalib_problems::{Outcome, Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_step_problems::{Ended, StepFile};
use datalib_step_protocol::Covered;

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

#[derive(Debug, Clone, Default)]
pub struct FetchOptions {
    /// Directory the basenames land in: the source's ingest tree,
    /// which the render step reads unless its `common.input_path`
    /// names another. Its `problems.sqlite` holds the files that were
    /// too large to take.
    pub out_dir: PathBuf,
    /// Subpaths under `RAW_GITHUB_BASE`. Empty falls back to
    /// [`DEFAULT_FILES`].
    pub files: Vec<String>,
    /// The run's pinned now, which stamps the problems.
    pub now: String,
    pub progress: Progress,
    pub control: DownloadControl,
}

#[derive(Debug, Default)]
pub struct FetchSummary {
    pub fetched: usize,
    pub skipped: usize,
    pub bytes: u64,
    pub requests: u64,
}

/// Every file is tried, and the ones that came keep their new bytes. A
/// file larger than [`MAX_FILE_BYTES`] is a warning in the ingest tree's
/// `problems.sqlite`, its earlier copy kept; any other file that would
/// not download fails the run at the end, naming it.
#[instrument(skip_all, fields(out_dir = %opts.out_dir.display()))]
pub async fn fetch(opts: FetchOptions) -> Result<FetchSummary> {
    fetch_from(RAW_GITHUB_BASE, opts).await
}

async fn fetch_from(base: &str, opts: FetchOptions) -> Result<FetchSummary> {
    let files: Vec<String> = if opts.files.is_empty() {
        DEFAULT_FILES.iter().map(|s| s.to_string()).collect()
    } else {
        opts.files.clone()
    };

    std::fs::create_dir_all(&opts.out_dir)
        .with_context(|| format!("mkdir -p {}", opts.out_dir.display()))?;

    opts.progress.set_length(Some(files.len() as u64));
    let mut summary = FetchSummary::default();
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut too_large: Vec<ProblemRow> = Vec::new();

    for subpath in &files {
        opts.progress.inc(1);
        let Some(basename) = basename(subpath) else {
            failed.push((subpath.clone(), "the entry has no basename".into()));
            continue;
        };
        let dest = opts.out_dir.join(basename);
        opts.progress.set_message(&format!("perseus: {subpath}"));

        summary.requests += 1;
        match download(&request(&format!("{base}/{subpath}")), &dest).await {
            Ok(bytes) => {
                summary.fetched += 1;
                summary.bytes += bytes;
            }
            Err(Failed::TooLarge(said)) => {
                summary.skipped += 1;
                too_large.push(too_large_row(subpath, &said));
            }
            Err(Failed::Other(said)) => failed.push((subpath.clone(), said)),
        }
    }

    let failed_subpaths: Vec<String> = failed.iter().map(|(s, _)| s.clone()).collect();
    let ended = if failed.is_empty() {
        Ended::Succeeded
    } else {
        Ended::Short
    };
    keep_problems(&opts.out_dir, &opts.now, too_large, failed_subpaths, ended).await?;

    if !failed.is_empty() {
        let lines: Vec<String> = failed.iter().map(|(s, e)| format!("{s}: {e}")).collect();
        anyhow::bail!(
            "{} of {} perseus files did not download (the rest did, and any \
             earlier copy of these is left as it was):\n{}",
            failed.len(),
            files.len(),
            lines.join("\n")
        );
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

/// The body lands beside `dest` and is renamed over it, so a file that
/// does not arrive whole leaves the last good copy.
async fn download(req: &HttpRequest, dest: &Path) -> Result<u64, Failed> {
    let resp = match latchkey_curl(req).await {
        Ok(resp) => resp,
        Err(e @ HttpError::TooLarge { .. }) => return Err(Failed::TooLarge(e.to_string())),
        Err(e) => return Err(Failed::Other(e.to_string())),
    };
    if !(200..300).contains(&resp.status) {
        return Err(Failed::Other(format!("HTTP {}", resp.status)));
    }
    let part = part_path(dest);
    let written = std::fs::write(&part, &resp.body)
        .with_context(|| format!("write {}", part.display()))
        .and_then(|()| {
            std::fs::rename(&part, dest)
                .with_context(|| format!("rename {} -> {}", part.display(), dest.display()))
        });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&part);
        return Err(Failed::Other(format!("{e:#}")));
    }
    Ok(resp.body.len() as u64)
}

fn too_large_row(subpath: &str, said: &str) -> ProblemRow {
    let scope = format!("file:{subpath}");
    ProblemRow::new(
        datalib_problems::step_source(),
        Stage::Fetch,
        Scope::Entity(&scope),
        None,
        Outcome::Ok,
        Problem::explained(Reason::OverSizeLimit, None, said).severity(Severity::Warning),
        None,
    )
}

/// Writes this run's too-large files to the ingest tree's
/// `problems.sqlite` and clears the rows of every file that came this
/// run. A file that failed some other way keeps its row.
async fn keep_problems(
    out_dir: &Path,
    now: &str,
    rows: Vec<ProblemRow>,
    failed: Vec<String>,
    ended: Ended,
) -> Result<()> {
    let (Some(parent), Some(step_dir)) = (out_dir.parent(), out_dir.file_name()) else {
        anyhow::bail!("{} has no parent folder", out_dir.display());
    };
    let step_dir = step_dir.to_string_lossy();
    if rows.is_empty() && !datalib_step_problems::file_of(parent, &step_dir).exists() {
        return Ok(());
    }
    let mut file = StepFile::open(parent, &step_dir, datalib_time::split_stamp(now)).await?;
    if let Err(e) = file.record(rows).await {
        file.finish(&[], ended).await?;
        return Err(e);
    }
    let covered = Covered::Files {
        under: String::new(),
        all_but: Some(failed),
    };
    file.finish(&[covered], ended).await?;
    Ok(())
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

fn basename(subpath: &str) -> Option<&str> {
    Path::new(subpath).file_name().and_then(|s| s.to_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_web::http::{fixture_key, HttpResponse};
    use datalib_etl_web::playback::{self, Playback};

    const BASE: &str = "https://perseus.test/data";
    const NOW: &str = "2369-04-15T09:00:00+00:00";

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

    fn options(out_dir: &Path, files: &[&str]) -> FetchOptions {
        FetchOptions {
            out_dir: out_dir.to_path_buf(),
            files: files.iter().map(|f| f.to_string()).collect(),
            now: NOW.into(),
            ..Default::default()
        }
    }

    async fn problems(out_dir: &Path) -> Vec<ProblemRow> {
        datalib_step_problems::read(&out_dir.join(datalib_step_problems::FILE_NAME))
            .await
            .unwrap()
    }

    #[test]
    fn basename_strips_directories() {
        assert_eq!(basename("a/b/c.xml"), Some("c.xml"));
        assert_eq!(basename("c.xml"), Some("c.xml"));
        assert_eq!(basename(""), None);
        assert_eq!(basename("/"), None);
    }

    /// A file that would not download costs that file: the ones after it
    /// are still fetched, the run fails naming it, and the copy an
    /// earlier run left of it is kept.
    #[tokio::test]
    async fn one_failed_file_costs_that_file_only() {
        let tapes = tempfile::tempdir().unwrap();
        tape(tapes.path(), "a.xml", 200, "<TEI>alpha</TEI>");
        tape(tapes.path(), "b.xml", 404, "404: Not Found");
        tape(tapes.path(), "c.xml", 200, "<TEI>gamma</TEI>");
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("ingest");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("b.xml"), "<TEI>the last good beta</TEI>").unwrap();

        let err = playback::scope(
            tapes.path(),
            fetch_from(BASE, options(&out, &["a.xml", "b.xml", "c.xml"])),
        )
        .await
        .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("1 of 3") && msg.contains("b.xml: HTTP 404"),
            "{msg}"
        );
        assert_eq!(
            std::fs::read_to_string(out.join("c.xml")).unwrap(),
            "<TEI>gamma</TEI>",
            "the file after the failure was still fetched"
        );
        assert_eq!(
            std::fs::read_to_string(out.join("b.xml")).unwrap(),
            "<TEI>the last good beta</TEI>",
            "a failed download does not touch the last good copy"
        );
        assert!(!out.join("b.xml.part").exists());
    }

    /// A file larger than a download takes is a warning naming it, not a
    /// failed run; its earlier copy is kept, and the warning goes once
    /// the file comes.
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
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("ingest");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("b.xml"), "<TEI>old beta</TEI>").unwrap();
        let cap = "<TEI>alpha</TEI>".len() as u64;

        let summary = playback::scope(
            Playback::at(tapes.path()).max_bytes(cap),
            fetch_from(BASE, options(&out, &["a.xml", "b.xml"])),
        )
        .await
        .unwrap();
        assert_eq!((summary.fetched, summary.skipped), (1, 1));
        assert_eq!(
            std::fs::read_to_string(out.join("b.xml")).unwrap(),
            "<TEI>old beta</TEI>"
        );
        let rows = problems(&out).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = &rows[0];
        assert_eq!(
            (row.reason, row.severity, row.scope_key.as_str()),
            (Reason::OverSizeLimit, Severity::Warning, "file:b.xml")
        );
        assert!(row.sample.contains("perseus.test/data/b.xml"), "{row:?}");

        playback::scope(
            tapes.path(),
            fetch_from(BASE, options(&out, &["a.xml", "b.xml"])),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(out.join("b.xml")).unwrap(),
            "<TEI>a beta far past the cap</TEI>"
        );
        assert_eq!(problems(&out).await, vec![]);
    }

    #[test]
    fn default_files_include_grc_eng_and_cts() {
        // Spine-of-the-pipeline assertion: an empty `github` table
        // must fetch the Greek original, at least one English
        // translation, and the CTS metadata the render path reads
        // for edition titles.
        let default_basenames: Vec<&str> =
            DEFAULT_FILES.iter().map(|s| basename(s).unwrap()).collect();
        assert!(default_basenames.contains(&"tlg0003.tlg001.perseus-grc2.xml"));
        assert!(default_basenames.contains(&"tlg0003.tlg001.1st1K-eng1.xml"));
        assert!(default_basenames.contains(&"__cts__.xml"));
    }
}
