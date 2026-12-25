//! Integration coverage for the Claude Projects mirror.

use std::fs;
use std::time::Duration;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_claude::ingest::{db_path_for, fetch, FetchOptions, FetchSummary, RawDb};
use datalib_etl_claude::synthesize::ClaudeSynth;
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;
use serde_json::{json, Value};
use tempfile::tempdir;

use super::claude_render::rendered;

const ORG: &str = "org-a";
const PROJECT: &str = "proj-1";

fn conversations() -> Value {
    json!([{
        "uuid": "c1",
        "name": "First",
        "updated_at": "2025-01-02T00:00:00Z",
        "organization_uuid": ORG,
        "account": {"uuid": "acct-1"},
        "project": {"uuid": PROJECT},
        "chat_messages": [],
        "_source": {"via": "claude.ai/api", "org_uuid": ORG},
    }])
}

const OTHER_PROJECT: &str = "proj-2";

fn other_project() -> Value {
    json!({
        "uuid": OTHER_PROJECT,
        "name": "Holodeck Scratch",
        "creator": {"uuid": "acct-1", "full_name": "Jean-Luc Picard"},
        "created_at": "2025-01-01T00:00:00Z",
        "updated_at": "2025-01-01T00:00:00Z",
        "_source": {"org_uuid": ORG},
        "docs": [{
            "uuid": "doc-3",
            "file_name": "safeties.md",
            "content": "Leave them on.",
            "created_at": "2025-01-01T03:00:00Z",
        }],
    })
}

fn project(updated_at: &str) -> Value {
    json!({
        "uuid": PROJECT,
        "name": "Bridge Operations",
        "description": "Standing bridge-watch context.",
        "prompt_template": "Answer as an operations officer.",
        "creator": {"uuid": "acct-1", "full_name": "Jean-Luc Picard"},
        "created_at": "2025-01-01T00:00:00Z",
        "updated_at": updated_at,
        "_source": {"org_uuid": ORG, "org_name": "USS Enterprise"},
        "docs": [
            {
                "uuid": "doc-2",
                "file_name": "escalation.txt",
                "content": "Ops -> Tactical -> XO -> Captain.",
                "created_at": "2025-01-01T02:00:00Z",
            },
            {
                "uuid": "doc-1",
                "file_name": "hailing.md",
                "content": "# Hailing\n\nSubspace band 3.",
                "created_at": "2025-01-01T01:00:00Z",
            },
        ],
    })
}

fn seed(api: &std::path::Path, playback: &std::path::Path, project_updated_at: &str) {
    fs::create_dir_all(api.join("projects")).unwrap();
    fs::write(
        api.join("conversations.json"),
        serde_json::to_vec_pretty(&conversations()).unwrap(),
    )
    .unwrap();
    fs::write(
        api.join("users.json"),
        serde_json::to_vec_pretty(&json!([{"uuid": "acct-1"}])).unwrap(),
    )
    .unwrap();
    fs::write(
        api.join("projects").join("p1.json"),
        serde_json::to_vec_pretty(&project(project_updated_at)).unwrap(),
    )
    .unwrap();
    fs::write(
        api.join("projects").join("p2.json"),
        serde_json::to_vec_pretty(&other_project()).unwrap(),
    )
    .unwrap();
    ClaudeSynth::new(api).synthesize(playback).unwrap();
}

/// Opens the store, runs one download through it, and closes it before
/// returning. Every caller reads the store afterwards, and the file
/// takes one writer at a time.
async fn run(
    playback: &std::path::Path,
    raw: &std::path::Path,
    api: &std::path::Path,
    tweak: impl FnOnce(&mut FetchOptions),
) -> FetchSummary {
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let mut o = FetchOptions {
        export_dir: Some(api.to_path_buf()),
        refetch_newest_conversations: None,
        wait_between_requests: Duration::ZERO,
        conv_uuids: Vec::new(),
        projects: true,
        ..FetchOptions::new(db.clone())
    };
    tweak(&mut o);
    let s = playback::scope(playback, fetch(o)).await;
    // Committed the way the processor's `RawStoreSession::finish` does:
    // render pins HEAD, so an uncommitted row is invisible to it.
    db.commit_all("test").await.unwrap();
    db.close().await;
    s.unwrap()
}

/// `conv_uuids` scopes *conversations*. It used to short-circuit the
/// whole run before the project walk, so a targeted refetch mirrored no
/// projects at all — and `sync.projects` (default on) and an explicit
/// `sync.project_uuids` were both silently ignored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conv_uuids_scopes_conversations_not_projects() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_snapshot");
    let playback = d.path().join("playback");
    let raw = d.path().join("raw");
    fs::create_dir_all(&raw).unwrap();
    seed(&api, &playback, "2025-01-03T00:00:00Z");

    let s = run(&playback, &raw, &api, |o| {
        o.conv_uuids = vec!["c1".to_string()]
    })
    .await;
    assert_eq!(
        s.projects_fetched, 2,
        "a targeted chat refetch still mirrors projects"
    );
    assert_eq!(s.project_docs_fetched, 3, "and their knowledge docs");

    let made = rendered(&raw).await;
    assert_eq!(
        made.node("Project", PROJECT).name.as_deref(),
        Some("Bridge Operations"),
        "so the targeted conversation is in a project with a name"
    );

    // The two knobs are independent: `project_uuids` narrows the project
    // walk whether or not conversations are scoped.
    let raw2 = d.path().join("raw2");
    fs::create_dir_all(&raw2).unwrap();
    let s2 = run(&playback, &raw2, &api, |o| {
        o.conv_uuids = vec!["c1".to_string()];
        o.project_uuids = vec![PROJECT.to_string()];
    })
    .await;
    assert_eq!(
        s2.projects_fetched, 1,
        "an explicit project_uuids is honored, not swallowed by conv_uuids"
    );

    // And `projects = false` still switches it off in this mode.
    let raw3 = d.path().join("raw3");
    fs::create_dir_all(&raw3).unwrap();
    let s3 = run(&playback, &raw3, &api, |o| {
        o.conv_uuids = vec!["c1".to_string()];
        o.projects = false;
    })
    .await;
    assert_eq!(s3.projects_fetched, 0, "the off switch still works");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn round_trip_and_only_refetch_when_upstream_moves() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_snapshot");
    let playback = d.path().join("playback");
    let raw = d.path().join("raw");
    fs::create_dir_all(&raw).unwrap();
    seed(&api, &playback, "2025-01-03T00:00:00Z");

    // ── Run 1: cold ───────────────────────────────────────────────
    let s1 = run(&playback, &raw, &api, |_| {}).await;
    assert_eq!(s1.projects_fetched, 2, "cold run must store both projects");
    assert_eq!(
        s1.project_docs_fetched, 3,
        "cold run must store every project's docs"
    );
    assert_eq!(s1.projects_skipped, 0);
    assert_eq!(s1.project_docs_skipped, 0);

    // Its page: what it says of itself, then its documents by date, which
    // the fixture lists in another order.
    let made = rendered(&raw).await;
    let project = made.node("Project", PROJECT);
    assert_eq!(project.name.as_deref(), Some("Bridge Operations"));
    assert_eq!(project.author.as_deref(), Some("Jean-Luc Picard"));
    assert_eq!(
        project.parent_uuid.as_ref(),
        Some(&made.node("Claude Organization", ORG).uuid)
    );
    let page = &made.pages[&project.uuid];
    let mut rest = page.as_str();
    for part in [
        "Standing bridge-watch context.",
        "Custom instructions",
        "Answer as an operations officer.",
        "hailing.md",
        "# Hailing\n\nSubspace band 3.",
        "escalation.txt",
    ] {
        let at = rest.find(part);
        rest = &rest[at.unwrap_or_else(|| panic!("no {part:?} left in {page}"))..];
    }

    // ── Run 2: nothing moved upstream ─────────────────────────────
    let s2 = run(&playback, &raw, &api, |_| {}).await;
    assert_eq!(
        s2.projects_fetched, 0,
        "unchanged project metadata must not be rewritten"
    );
    assert_eq!(s2.projects_skipped, 2);
    assert_eq!(
        s2.project_docs_fetched, 0,
        "a fresh docs sweep marker must suppress the docs request"
    );
    assert_eq!(s2.project_docs_skipped, 2);

    // ── Run 3: upstream bumped `updated_at` ───────────────────────
    seed(&api, &playback, "2025-06-01T00:00:00Z");
    let s3 = run(&playback, &raw, &api, |_| {}).await;
    assert_eq!(
        s3.projects_fetched, 1,
        "only the project whose updated_at moved should be re-stored"
    );
    assert_eq!(
        s3.project_docs_fetched, 2,
        "changed project metadata must also re-pull its docs, since we \
         can't rely on updated_at moving for a doc-only edit"
    );
    assert_eq!(
        s3.projects_skipped, 1,
        "the untouched project must still be skipped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_uuids_bounds_the_walk() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_snapshot");
    let playback = d.path().join("playback");
    let raw = d.path().join("raw");
    fs::create_dir_all(&raw).unwrap();
    seed(&api, &playback, "2025-01-03T00:00:00Z");

    let s = run(&playback, &raw, &api, |o| {
        // Given as a paste-able URL to pin that the same
        // `normalize_id_token` treatment `conv_uuids` gets applies here.
        o.project_uuids = vec![format!("https://claude.ai/project/{PROJECT}")];
    })
    .await;
    assert_eq!(s.projects_fetched, 1, "only the named project is stored");
    assert_eq!(s.project_docs_fetched, 2, "and only its docs");

    let made = rendered(&raw).await;
    let projects = made.nodes.iter().filter(|n| n.kind == "Project");
    let uuids: Vec<&str> = projects.filter_map(|n| n.upstream_id.as_deref()).collect();
    assert_eq!(
        uuids,
        vec![PROJECT],
        "the excluded project must be absent from the store entirely"
    );
}

/// `sync.projects = false` is a real off switch, not a no-op: no
/// project row is written and no project request is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn projects_can_be_disabled() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_snapshot");
    let playback = d.path().join("playback");
    let raw = d.path().join("raw");
    fs::create_dir_all(&raw).unwrap();
    seed(&api, &playback, "2025-01-03T00:00:00Z");

    let s = run(&playback, &raw, &api, |o| o.projects = false).await;
    assert_eq!(s.projects_fetched, 0);
    assert_eq!(s.project_docs_fetched, 0);
    assert_eq!(s.errors, 0);

    // The conversation is still in it: a place with no name and no page.
    let made = rendered(&raw).await;
    let project = made.node("Project", PROJECT);
    assert_eq!((project.name.as_ref(), project.is_document), (None, false));
    assert_eq!(
        made.node("Chat", "c1").parent_uuid.as_ref(),
        Some(&project.uuid)
    );
}

/// An organization no stored project is in still has its name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_org_with_no_stored_project_is_named() {
    let d = tempdir().unwrap();
    let api = d.path().join("input_snapshot");
    let playback = d.path().join("playback");
    let raw = d.path().join("raw");
    fs::create_dir_all(&raw).unwrap();
    seed(&api, &playback, "2025-01-03T00:00:00Z");

    run(&playback, &raw, &api, |o| o.projects = false).await;

    let made = rendered(&raw).await;
    assert_eq!(
        made.node("Claude Organization", ORG).name.as_deref(),
        Some("USS Enterprise")
    );
}
