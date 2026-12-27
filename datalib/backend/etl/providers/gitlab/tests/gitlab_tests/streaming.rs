//! Render may start on each seal of a running download, so a seal has to
//! be a store it can read: every merge request in it whole, and a render
//! that reads them one seal after another writes each document once.
//! The processor runs as the step runs it, sealing at every point it
//! calls consistent.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use datalib_etl::checkpointer::Cadence;
use datalib_etl::control::DownloadControl;
use datalib_etl::doltlite_raw::content_commit_at_path;
use datalib_etl::download_metrics::DownloadMetrics;
use datalib_etl::processor::{PlanContext, RunCtx};
use datalib_etl::progress::{Progress, ProgressSink};
use datalib_etl_forge_render_common::organize::Forge;
use datalib_etl_gitlab::ingest::{db_path_for, RawDb};
use datalib_etl_gitlab::processor::plan_ingest;
use datalib_etl_gitlab_config::{GitlabApiSync, GitlabConfig};
use datalib_etl_gitlab_render::raw::GITLAB;
use datalib_etl_organize::Limits;
use datalib_etl_organize_replay::{contents, organize, rendered};
use datalib_etl_web::playback;

use crate::interrupt::{tape, Edition};
use crate::support::PROJECT;
use datalib_sql::test_sql;

const NOW: &str = "2369-04-15T00:00:00+00:00";
const LATER: &str = "2369-04-16T00:00:00+00:00";

struct Seals(Arc<Mutex<Vec<String>>>);

impl ProgressSink for Seals {
    fn checkpoint(&self, version: &str) {
        self.0.lock().unwrap().push(version.to_string());
    }
}

/// One run of the planned processor, sealing at every chance. Returns
/// the commit each seal published, and the one the run ended on. Fails
/// unless the processor says consumers may read it as it writes.
async fn ingest(raw: &Path, playback_tree: &Path, now: &str) -> Vec<String> {
    let mut config = GitlabConfig {
        api: Some(GitlabApiSync::default()),
        ..Default::default()
    };
    config.common.resolve_paths(raw.to_path_buf());
    let planned = plan_ingest(
        PlanContext {
            name: "gitlab".to_string(),
        },
        config,
    )
    .unwrap();
    assert_eq!(planned.len(), 1);
    let proc = &planned[0];
    assert!(
        proc.streams_output(),
        "the step tells the runner no consumer may start until the download ends"
    );
    let seals = Arc::new(Mutex::new(Vec::new()));
    let progress = Progress::new(Arc::new(Seals(seals.clone())));
    let control = DownloadControl {
        checkpoint_cadence: Some(Cadence {
            at_most_every: Duration::ZERO,
        }),
        ..Default::default()
    };
    let ctx = RunCtx::new(
        "gitlab",
        raw,
        now,
        &progress,
        &control,
        DownloadMetrics::new(),
    );
    playback::scope(playback_tree, proc.run(&ctx))
        .await
        .unwrap();
    let mut seals = std::mem::take(&mut *seals.lock().unwrap());
    let ended_on = content_commit_at_path(&db_path_for(raw))
        .await
        .unwrap()
        .expect("the run committed");
    if seals.last() != Some(&ended_on) {
        seals.push(ended_on);
    }
    seals
}

/// What one commit holds: each stored MR's row, by key, with how many
/// discussions it has, and the MRs whose sidecar says they are held.
async fn read_at(raw: &Path, commit: &str) -> (BTreeMap<String, usize>, HashSet<String>) {
    let db = RawDb::open_reader(&db_path_for(raw), Some(commit))
        .await
        .unwrap()
        .expect("every seal is readable");
    let mut mrs: BTreeMap<String, usize> = BTreeMap::new();
    let ids = test_sql!("SELECT id FROM merge_requests");
    for id in ids.query_scalar().fetch_all(db.pool()).await.unwrap() {
        mrs.insert(id, 0);
    }
    let on = test_sql!("SELECT project_full_path || '!' || mr_iid FROM discussions");
    let on: Vec<String> = on.query_scalar().fetch_all(db.pool()).await.unwrap();
    for key in on {
        *mrs.get_mut(&key)
            .unwrap_or_else(|| panic!("a discussion of {key}, with no such MR, at {commit}")) += 1;
    }
    let held: Vec<(String,)> =
        test_sql!("SELECT id FROM merge_requests_bookkeeping WHERE held_version IS NOT NULL")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    db.close().await;
    (mrs, held.into_iter().map(|(id,)| id).collect())
}

/// A merge request and its discussions land in one transaction, and a
/// seal comes only between transactions. So whichever seal a render starts
/// on, an MR is there with all it has, or not at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_seal_holds_each_merge_request_whole() {
    let d = tempfile::tempdir().unwrap();
    let raw = d.path().join("raw");
    std::fs::create_dir_all(&raw).unwrap();
    let pb = tape(d.path(), Edition::Before);
    let seals = ingest(&raw, &pb, NOW).await;

    let (mr1, mr2) = (format!("{PROJECT}!1"), format!("{PROJECT}!2"));
    let whole = BTreeMap::from([(mr1.clone(), 1), (mr2.clone(), 0)]);
    let mut sizes = Vec::new();
    for commit in &seals {
        let (mrs, held) = read_at(&raw, commit).await;
        for (key, discussions) in &mrs {
            assert_eq!(Some(discussions), whole.get(key), "{key} at {commit}");
        }
        let stored: HashSet<String> = mrs.keys().cloned().collect();
        assert_eq!(stored, held, "an MR's sidecar lands with it, at {commit}");
        sizes.push(mrs.len());
    }
    assert_eq!(sizes.last(), Some(&2), "the run ended with both: {sizes:?}");
    for size in [0, 1] {
        assert!(
            sizes.contains(&size),
            "a seal between the MRs is what this test is about: {sizes:?}"
        );
    }
}

/// One render after another, as the runner starts them on each seal, into
/// the store in `out`. Returns how many documents they wrote.
async fn render_each_seal(raw: &Path, out: &Path, seals: &[String]) -> usize {
    let (source, raw) = (source(), db_path_for(raw));
    let mut written = 0;
    for commit in seals {
        let report = organize(&source, &raw, commit, out, Limits::default());
        let report = report.await.unwrap();
        assert_eq!(report.failed, 0, "at {commit}");
        written += report.documents;
    }
    written
}

fn source() -> Forge {
    Forge {
        profile: &GITLAB,
        source_id: "gitlab".into(),
        files_in: "gitlab/ingest".into(),
    }
}

/// Render runs again on every seal, and only what a seal changed renders:
/// each document is written once however many render runs there are. A later
/// seal that changes one MR renders that MR again, with what it now has,
/// and leaves the others alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_on_every_seal_writes_each_document_once() {
    let d = tempfile::tempdir().unwrap();
    let (raw, out) = (d.path().join("raw"), d.path().join("rendered"));
    std::fs::create_dir_all(&raw).unwrap();

    let seals = ingest(&raw, &tape(d.path(), Edition::Before), NOW).await;
    let written = render_each_seal(&raw, &out, &seals).await;
    assert_eq!(written, 3, "two MRs and the account");

    let seals = ingest(&raw, &tape(d.path(), Edition::After), LATER).await;
    let written = render_each_seal(&raw, &out, &seals).await;
    assert_eq!(written, 2, "MR 3 is new, MR 1 has moved, MR 2 has not");

    let made = rendered(&source(), &raw).await.unwrap();
    let kept = contents(&out).await.unwrap();
    assert_eq!(kept["datalib_nodes"].0, made.nodes.len());
    let said = made.pages.into_values().collect::<String>();
    for want in ["Safety protocols, revised", "Looks good.", "Make it so."] {
        assert!(said.contains(want), "{want} is missing from {said}");
    }
}
