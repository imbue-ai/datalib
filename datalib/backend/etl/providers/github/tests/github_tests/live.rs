// Integration test runs under cargo-test (no MultiProgress / no
// indicatif bars). Exempt from the workspace-wide ban on direct
// stderr/stdout writes defined in clippy.toml.
#![allow(clippy::disallowed_macros)]

//! Live GitHub single-PR download + render test.
//!
//! Not run by `bazel test`: every test here is named `live::<fn>`, and
//! the target skips that prefix. `bazel run //datalib/backend/etl/providers/github:github_live` runs
//! exactly these. Deliberately not `#[ignore]` — that flag is one bit
//! for the whole binary, and the snapshot `.update` targets already
//! use it.

use datalib_etl_forge_render_common::organize::Forge;
use datalib_etl_github::ingest::{self as github, parse_pr_ref, FetchOptions};
use datalib_etl_github_render::raw::GITHUB;
use datalib_etl_organize_replay::rendered;
use insta::assert_json_snapshot;
use serde_json::json;

const DEFAULT_TARGET_PR: &str = "imbue-ai/mngr#1650";

#[tokio::test(flavor = "multi_thread")]
async fn github_live_single_pr_snapshot() {
    let pr_ref = std::env::var("GITHUB_TEST_PR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_TARGET_PR.to_string());
    let (repo, num) = parse_pr_ref(&pr_ref).expect("parse pr ref");

    let tmp = tempfile::TempDir::with_prefix("github-live-")
        .expect("create tempdir")
        .keep();
    eprintln!("[test] downloading {repo}#{num} -> {}", tmp.display());

    let db = github::RawDb::open(&github::db_path_for(&tmp))
        .await
        .unwrap();
    let opts = FetchOptions {
        targets: vec![(repo.clone(), num)],
        ..FetchOptions::new(db.clone(), datalib_time::IsoOffsetTimestamp::now_local())
    };
    let r = github::fetch(opts).await;
    // Seal what `fetch` wrote before anything reads it, the way the
    // download step's `RawStoreSession::finish` does. `fetch` writes rows
    // but commits nothing, and the render-side loader below reads at a
    // pinned commit — so without this it sees an empty store.
    let sealed = datalib_etl::doltlite_raw::commit_run(db.pool(), "github_live: download").await;
    db.close().await;
    r.expect("github fetch failed");
    sealed.expect("seal the raw store");

    let source = Forge {
        profile: &GITHUB,
        source_id: "github_live".into(),
        files_in: "github_live/ingest".into(),
    };
    let made = rendered(&source, &tmp).await.expect("render failed");
    let documents = made.nodes.iter().filter(|n| n.kind == "GitHub PR");
    let documents: Vec<_> = documents.collect();
    let [pr] = documents[..] else {
        panic!("expected exactly one PR, not {}", documents.len());
    };
    let document_rendered = made.pages.contains_key(&pr.uuid);
    assert!(document_rendered, "no document rendered for {}", pr.uuid);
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
        "repo": repo,
        "pr_number": num,
        "has_title": pr.name.is_some(),
        "has_html_url": pr.source_url.is_some(),
        "state_known": made.pages[&pr.uuid].contains("\nstate: \""),
        "comment_count": pr.item_count.unwrap_or_default() - 1,
        "sections_present": sections.map(|(called, _)| called).collect::<Vec<_>>(),
        "document_rendered": document_rendered,
        "rows_emitted": !made.nodes.is_empty(),
    });

    insta::with_settings!({ sort_maps => true }, {
        assert_json_snapshot!("github_live_single_pr_snapshot", view);
    });
}
