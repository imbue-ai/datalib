//! The Granola download driven end to end through HTTP playback, on the
//! TNG tapes in [`crate::tape`].

use std::path::Path;

use datalib_etl::doltlite_raw::commit_run;
use datalib_etl::upstream::Upstream;
use datalib_etl_granola::ingest::{self, db_path_for, FetchSummary, RawDb};
use datalib_etl_granola_config::GranolaSync;
use datalib_etl_web::playback;
use datalib_sql::{test_sql_id, Sql};
use serde_json::Value;

use crate::tape::{self, Edition, ENGINEERING, FARPOINT, HOLODECK, READY_ROOM};

async fn run(store: &Path, tape: &Path, edition: Edition) -> anyhow::Result<FetchSummary> {
    run_with(store, tape, edition, GranolaSync::default()).await
}

async fn run_with(
    store: &Path,
    tape: &Path,
    edition: Edition,
    sync: GranolaSync,
) -> anyhow::Result<FetchSummary> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let r = playback::scope(
        tape,
        ingest::fetch(ingest::FetchOptions {
            sync,
            now: Some(edition.now()),
            ..ingest::FetchOptions::new(db.clone())
        }),
    )
    .await;
    commit_run(db.pool(), "test").await.unwrap();
    db.close().await;
    r
}

async fn payload(store: &Path, table: &str, id: &str) -> Option<Value> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    // Audited: `table` is a name this test wrote.
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT json(payload) FROM \"{table}\" WHERE id = ?"),
    );
    let p: Option<Option<String>> = sql
        .query_scalar()
        .bind(id)
        .fetch_optional(db.pool())
        .await
        .unwrap();
    db.close().await;
    p.flatten().map(|p| serde_json::from_str(&p).unwrap())
}

async fn ids(store: &Path, table: &str) -> Vec<String> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    // Audited: `table` is a name this test wrote.
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT id FROM \"{table}\" ORDER BY id"),
    );
    let v: Vec<String> = sql.query_scalar().fetch_all(db.pool()).await.unwrap();
    db.close().await;
    v
}

fn transcript_text(t: &Value) -> String {
    t["pages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["transcript"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_sync_mirrors_every_meeting_of_yours_and_its_transcript() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    let s = run(&store, &t, Edition::Before).await.unwrap();
    assert_eq!(
        (
            s.pages,
            s.listed,
            s.out_of_scope,
            s.owed,
            s.fetched,
            s.failed
        ),
        (2, 2, 1, 2, 2, 0),
        "{s:?}"
    );
    // The account, two listing pages, two meetings, two transcript pages.
    assert_eq!(s.requests, 7, "{s:?}");
    let mut want = vec![FARPOINT.to_string(), ENGINEERING.to_string()];
    want.sort();
    assert_eq!(ids(&store, "meetings").await, want);
    assert!(
        payload(&store, "meetings", HOLODECK).await.is_none(),
        "a colleague's workspace note"
    );

    let farpoint = payload(&store, "meetings", FARPOINT).await.unwrap();
    let element = farpoint["meeting"].as_str().unwrap();
    assert!(
        element.starts_with(&format!("<meeting id=\"{FARPOINT}\"")),
        "{element}"
    );
    assert!(element.ends_with("</meeting>"), "{element}");
    assert!(
        element.contains("&lt;Bandi&gt;"),
        "kept as Granola wrote it: {element}"
    );

    let transcript = payload(&store, "transcripts", FARPOINT).await.unwrap();
    assert_eq!(transcript["pages"].as_array().unwrap().len(), 2);
    assert_eq!(
        transcript_text(&transcript),
        tape::FARPOINT_LINES.join("\n\n")
    );
    assert!(
        payload(&store, "transcripts", ENGINEERING).await.is_none(),
        "no transcript, so none was asked for"
    );

    let account = payload(&store, "account", tape::PICARD).await.unwrap();
    assert_eq!(account["email"], tape::PICARD);
    assert!(account.get("sign_out_url").is_none(), "{account}");
    assert!(account.get("current_time").is_none(), "volatile: {account}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_run_lists_and_fetches_nothing_it_holds() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    run(&store, &t, Edition::Before).await.unwrap();
    let s = run(&store, &t, Edition::Before).await.unwrap();
    assert_eq!((s.listed, s.owed, s.fetched), (2, 0, 0), "{s:?}");
    assert_eq!(s.requests, 3, "the account and the two pages: {s:?}");
}

/// A week on: the summary Granola edited is fetched again, the new
/// meeting comes, and the transcript Granola has since deleted is the
/// copy the store held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_run_fetches_what_moved_and_keeps_a_deleted_transcript() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    run(
        &store,
        &tape::tape(d.path(), Edition::Before),
        Edition::Before,
    )
    .await
    .unwrap();
    let s = run(
        &store,
        &tape::tape(d.path(), Edition::After),
        Edition::After,
    )
    .await
    .unwrap();
    assert_eq!(
        (s.listed, s.owed, s.fetched, s.failed),
        (3, 2, 2, 0),
        "{s:?}"
    );

    let farpoint = payload(&store, "meetings", FARPOINT).await.unwrap();
    assert!(
        farpoint["meeting"]
            .as_str()
            .unwrap()
            .contains("Riker to lead the away team"),
        "the edited summary"
    );
    let transcript = payload(&store, "transcripts", FARPOINT).await.unwrap();
    assert_eq!(
        transcript_text(&transcript),
        tape::FARPOINT_LINES.join("\n\n")
    );
    assert!(payload(&store, "meetings", READY_ROOM).await.is_some());
    assert!(payload(&store, "transcripts", READY_ROOM).await.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_notes_bring_a_colleagues_meeting() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::tape(d.path(), Edition::Before);
    let store = d.path().join("store");
    let s = run_with(
        &store,
        &t,
        Edition::Before,
        GranolaSync {
            workspace_notes: true,
            ..GranolaSync::default()
        },
    )
    .await;
    // The tape has no answer for the holodeck meeting's transcript, so
    // that meeting fails; that it was asked for is the point.
    let s = s.unwrap();
    assert_eq!((s.listed, s.out_of_scope, s.owed), (3, 0, 3), "{s:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_credential_fails_the_run_as_a_sign_in() {
    let d = tempfile::tempdir().unwrap();
    let t = tape::refused(d.path());
    let store = d.path().join("store");
    let e = run(&store, &t, Edition::Before).await.unwrap_err();
    assert_eq!(
        Upstream::in_chain(&e),
        Some(Upstream::CredentialRefused),
        "{e:#}"
    );
    assert!(
        format!("{e:#}").contains("latchkey auth browser granola-mcp"),
        "{e:#}"
    );
}
