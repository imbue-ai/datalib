// Integration test runs under cargo-test (no MultiProgress / no
// indicatif bars). Exempt from the workspace-wide ban on direct
// stderr/stdout writes defined in clippy.toml.
#![allow(clippy::disallowed_macros)]

//! Live GitLab single-MR download + render test.
//!
//! Not run by `bazel test`: every test here is named `live::<fn>`, and
//! the target skips that prefix. `bazel run //datalib/backend/etl/providers/gitlab:gitlab_live` runs
//! exactly these. Deliberately not `#[ignore]` — that flag is one bit
//! for the whole binary, and the snapshot `.update` targets already
//! use it.

use datalib_etl_forge_render_common::organize::Forge;
use datalib_etl_gitlab::ingest::{self as gitlab, parse_mr_ref, FetchOptions};
use datalib_etl_gitlab_render::raw::GITLAB;
use datalib_etl_organize_replay::rendered;
use insta::assert_json_snapshot;
use serde_json::json;

const DEFAULT_TARGET_MR: &str = "generally-intelligent/generally_intelligent!7643";

#[tokio::test(flavor = "multi_thread")]
async fn gitlab_live_single_mr_snapshot() {
    let mr_ref = std::env::var("GITLAB_TEST_MR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_TARGET_MR.to_string());
    let (proj, iid) = parse_mr_ref(&mr_ref).expect("parse mr ref");

    let tmp = tempfile::TempDir::with_prefix("gitlab-live-")
        .expect("create tempdir")
        .keep();
    eprintln!("[test] downloading {proj}!{iid} -> {}", tmp.display());

    let db = gitlab::RawDb::open(&gitlab::db_path_for(&tmp))
        .await
        .unwrap();
    let opts = FetchOptions {
        targets: vec![(proj.clone(), iid)],
        ..FetchOptions::new(db.clone(), datalib_time::IsoOffsetTimestamp::now_local())
    };
    let r = gitlab::fetch(opts).await;
    // Seal what `fetch` wrote before anything reads it, the way the
    // download step's `RawStoreSession::finish` does. `fetch` writes rows
    // but commits nothing, and the render-side loader below reads at a
    // pinned commit — so without this it sees an empty store.
    let sealed = datalib_etl::doltlite_raw::commit_run(db.pool(), "gitlab_live: download").await;
    db.close().await;
    r.expect("gitlab fetch failed");
    sealed.expect("seal the raw store");

    let source = Forge {
        profile: &GITLAB,
        source_id: "gitlab_live".into(),
        files_in: "gitlab_live/ingest".into(),
    };
    let made = rendered(&source, &tmp).await.expect("render failed");
    let documents = made.nodes.iter().filter(|n| n.kind == "GitLab MR");
    let documents: Vec<_> = documents.collect();
    let [mr] = documents[..] else {
        panic!("expected exactly one MR, not {}", documents.len());
    };
    let document_rendered = made.pages.contains_key(&mr.uuid);
    assert!(document_rendered, "no document rendered for {}", mr.uuid);
    let part = |name: &str| {
        let mut nodes = made.nodes.iter();
        nodes.any(|n| n.kind == "Part" && n.name.as_deref() == Some(name))
    };
    let sections = [
        ("Review", "Reviews"),
        ("General", "General discussion"),
        ("Inline", "Inline comments"),
    ];
    let sections = sections.into_iter().filter(|(_, name)| part(name));

    let view = json!({
        "project": proj,
        "mr_iid": iid,
        "has_title": mr.name.is_some(),
        "has_web_url": mr.source_url.is_some(),
        "state_known": made.pages[&mr.uuid].contains("\nstate: \""),
        "note_count": mr.item_count.unwrap_or_default() - 1,
        "sections_present": sections.map(|(called, _)| called).collect::<Vec<_>>(),
        "document_rendered": document_rendered,
        "rows_emitted": !made.nodes.is_empty(),
    });

    insta::with_settings!({ sort_maps => true }, {
        assert_json_snapshot!("gitlab_live_single_mr_snapshot", view);
    });
}
