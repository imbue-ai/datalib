//! Two-run tests for owed files: a file is an edge without bytes from the
//! moment its message is stored, and every run fetches the edges without
//! bytes from the stored message, which the second run never lists again.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use datalib_etl::blob_cas::blake3_hex;
use datalib_etl_slack::ingest::{db_path_for, FetchOptions, RawDb, MESSAGES_PER_PAGE};
use datalib_etl_slack::recorded::{record_call, History};
use datalib_etl_web::http::{HttpRequest, HttpResponse, HttpService};
use datalib_etl_web::owed_files::SizeLimit;
use datalib_etl_web::synthesize::write_fixture;
use serde_json::{json, Value};

use crate::support::{fetch_into, record_general, Tree};
use datalib_sql::test_sql;

const TS: &str = "1735689600.000100";
const FILE_ID: &str = "F_DELTA_SHIELD";
const URL: &str = "https://files.slack.com/files-pri/T1-F_DELTA_SHIELD/download/delta_shield.png";
const BYTES: &[u8] = b"\x89PNG not really a delta shield";

fn message_with_file() -> Value {
    json!({
        "ts": TS,
        "user": "U1",
        "text": "The insignia for the away team briefing",
        "files": [{
            "id": FILE_ID,
            "name": "delta_shield.png",
            "mimetype": "image/png",
            "size": BYTES.len(),
            "url_private_download": URL,
        }],
    })
}

fn serve_file(playback: &Path, status: u16, body: &[u8]) {
    write_fixture(
        playback,
        &HttpRequest::get(HttpService::Slack, URL),
        &HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: body.to_vec(),
            duration_ms: 0,
        },
    )
    .unwrap();
}

/// Run 1's world: `#general` holding the one message with a file.
fn first_world(file_status: u16) -> Tree {
    let t = Tree::new();
    record_general(&t.api);
    History::cold("C1")
        .record(&t.api, json!([message_with_file()]))
        .unwrap();
    t.serve();
    serve_file(&t.playback, file_status, BYTES);
    t
}

/// Run 1's world where the walk fails after its first page: the page
/// names a next one, and nothing serves it.
fn first_world_failing_after_the_first_page(file_status: u16) -> Tree {
    let t = Tree::new();
    record_general(&t.api);
    record_call(
        &t.api,
        "conversations.history",
        json!({
            "channel": "C1",
            "include_all_metadata": "true",
            "inclusive": "true",
            "limit": MESSAGES_PER_PAGE,
            "oldest": datalib_etl_slack::recorded::DEFAULT_SINCE_TS,
        }),
        json!({
            "ok": true,
            "messages": [message_with_file()],
            "has_more": true,
            "response_metadata": {"next_cursor": "page2"},
        }),
    )
    .unwrap();
    t.serve();
    serve_file(&t.playback, file_status, BYTES);
    t
}

/// Run 2's world: the forward walk resumes after the stored message and
/// finds nothing. Nothing else is served, so a run that lists the
/// message again fails its channel.
fn second_world() -> Tree {
    let t = Tree::new();
    record_general(&t.api);
    History {
        inclusive: false,
        ..History::from("C1", TS)
    }
    .record(&t.api, json!([]))
    .unwrap();
    t.serve();
    serve_file(&t.playback, 200, BYTES);
    t
}

#[derive(Debug, PartialEq)]
struct Attachment {
    blake3: Option<String>,
    /// `(severity, reason)` of its fetch problem, if it has one.
    problem: Option<(String, String)>,
    bytes: Option<Vec<u8>>,
}

async fn attachment(out: &Path) -> Attachment {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let (blake3, severity, reason): (Option<String>, Option<String>, Option<String>) = test_sql!(
        "SELECT a.blake3, p.severity, p.reason FROM slack_attachments a \
             LEFT JOIN problems p ON p.scope_key = 'slack_attachments:' || a.id \
             WHERE a.file_id = ?"
    )
    .query_as()
    .bind(FILE_ID)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let bytes = match &blake3 {
        Some(h) => db.cas().get(h).await.unwrap().map(|o| o.bytes),
        None => None,
    };
    db.close().await;
    Attachment {
        blake3,
        problem: severity.zip(reason),
        bytes,
    }
}

fn landed() -> Attachment {
    Attachment {
        blake3: Some(blake3_hex(BYTES)),
        problem: None,
        bytes: Some(BYTES.to_vec()),
    }
}

async fn run(playback: &Path, out: &Path, limit: Option<u64>) -> usize {
    run_limited(playback, out, SizeLimit::bytes(limit)).await
}

async fn run_limited(playback: &Path, out: &Path, size_limit: SizeLimit) -> usize {
    let summary = fetch_into(playback, out, |o| FetchOptions {
        media: true,
        size_limit,
        ..o
    })
    .await
    .unwrap();
    summary.messages
}

/// A file whose download failed is fetched on the next run, although
/// no walk lists its message again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_download_is_retried_without_relisting_its_message() {
    let t = first_world(500);
    run(&t.playback, &t.out, None).await;
    let first = attachment(&t.out).await;
    assert_eq!(first.blake3, None);
    assert_eq!(
        first.problem,
        Some(("error".to_string(), "fetch_failed".to_string())),
        "a file that never landed is dropped, not stale"
    );

    let second = second_world();
    assert_eq!(
        run(&second.playback, &t.out, None).await,
        0,
        "the message is not listed again"
    );
    assert_eq!(attachment(&t.out).await, landed());
}

/// A file skipped for being over the size limit is fetched once the
/// limit is raised, without a re-walk of the channel.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raised_size_limit_fetches_a_skipped_file_without_a_rewalk() {
    let t = first_world(200);
    run(&t.playback, &t.out, Some(4)).await;
    let first = attachment(&t.out).await;
    assert_eq!(first.blake3, None);
    assert_eq!(
        first.problem,
        Some(("warning".to_string(), "over_size_limit".to_string()))
    );

    let second = second_world();
    assert_eq!(
        run(&second.playback, &t.out, None).await,
        0,
        "the message is not listed again"
    );
    assert_eq!(attachment(&t.out).await, landed());
}

/// A file skipped for being over the size limit is fetched once a person
/// asks for it, while the limit stays as it was and nothing is walked
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_a_person_asked_for_is_fetched_over_the_limit() {
    let t = first_world(200);
    run(&t.playback, &t.out, Some(4)).await;
    assert_eq!(
        attachment(&t.out).await.problem,
        Some(("warning".to_string(), "over_size_limit".to_string()))
    );

    let second = second_world();
    let asked = SizeLimit {
        bytes: Some(4),
        asked_for: Arc::new(HashSet::from([FILE_ID.to_string()])),
    };
    assert_eq!(
        run_limited(&second.playback, &t.out, asked).await,
        0,
        "the message is not listed again"
    );
    assert_eq!(attachment(&t.out).await, landed());
}

/// A file recorded as a failed fetch that today's limit would skip is
/// re-judged, and its problem says so: the shape a store written before
/// size skips had their own reason is left in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_file_over_todays_limit_is_reclassified_as_a_skip() {
    let t = first_world(500);
    run(&t.playback, &t.out, None).await;

    let second = second_world();
    run(&second.playback, &t.out, Some(4)).await;
    let after = attachment(&t.out).await;
    assert_eq!(after.blake3, None);
    assert_eq!(
        after.problem,
        Some(("warning".to_string(), "over_size_limit".to_string()))
    );
}

/// An older build stamped a failed file fetch as fetched, so its edge
/// read as held and was never asked for again: its `fetch_failed` row
/// stayed for good. An edge with no bytes is owed whatever its sidecar
/// says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_stamped_fetched_without_bytes_is_still_owed() {
    let t = first_world(500);
    run(&t.playback, &t.out, None).await;
    let db = RawDb::open(&db_path_for(&t.out)).await.unwrap();
    test_sql!("UPDATE slack_attachments_bookkeeping SET fetched_at_utc = last_attempt_at_utc")
        .query()
        .execute(db.pool())
        .await
        .unwrap();
    datalib_etl::doltlite_raw::commit_run(db.pool(), "an older build's stamp")
        .await
        .unwrap();
    db.close().await;

    let second = second_world();
    run(&second.playback, &t.out, Some(4)).await;
    assert_eq!(
        attachment(&t.out).await.problem,
        Some(("warning".to_string(), "over_size_limit".to_string()))
    );
}

/// A channel whose walk fails partway still fetches the files of the
/// messages it stored, on that run and on the next, whose walk of what
/// is under the first page fails too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_channel_that_fails_partway_still_records_its_attachments() {
    let t = first_world_failing_after_the_first_page(500);
    run(&t.playback, &t.out, None).await;
    let first = attachment(&t.out).await;
    assert_eq!(
        first.problem,
        Some(("error".to_string(), "fetch_failed".to_string()))
    );

    let second = second_world();
    run(&second.playback, &t.out, None).await;
    assert_eq!(attachment(&t.out).await, landed());
}

async fn history_problems(out: &Path) -> i64 {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let n = test_sql!("SELECT COUNT(*) FROM problems WHERE scope_key LIKE 'listing:%history%'")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    db.close().await;
    n
}

/// Turning `media` on fetches the files of the messages already stored,
/// from the store: no channel is walked again. It used to take a walk of
/// every channel from `since`, repeated on every run until one had no
/// failed channel. The second world serves no such walk, so one would be
/// a `listing:` row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turning_media_on_fetches_the_files_of_stored_messages_without_a_rewalk() {
    let t = first_world(200);
    fetch_into(&t.playback, &t.out, |o| o).await.unwrap();
    assert_eq!(
        attachment(&t.out).await,
        Attachment {
            blake3: None,
            problem: None,
            bytes: None,
        },
        "with media off the file is listed, not fetched, and that is no problem"
    );

    let second = second_world();
    assert_eq!(run(&second.playback, &t.out, None).await, 0);
    assert_eq!(attachment(&t.out).await, landed());
    assert_eq!(history_problems(&t.out).await, 0);
}

const LATER_TS: &str = "1735689700.000200";

fn later_message_with_the_same_file() -> Value {
    let mut m = message_with_file();
    m["ts"] = json!(LATER_TS);
    m["text"] = json!("The same insignia, posted again");
    m
}

/// Every edge to the file, with its hash.
async fn edges(out: &Path) -> Vec<(String, Option<String>)> {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let rows = test_sql!("SELECT id, blake3 FROM slack_attachments WHERE file_id = ? ORDER BY id")
        .query_as()
        .bind(FILE_ID)
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    rows
}

/// One file on two messages in one batch is fetched once, and both edges
/// take the key the CAS stored its bytes under: the second edge has no
/// bytes of its own to be named by.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_file_on_two_messages_in_a_batch_is_fetched_once_for_both() {
    let t = Tree::new();
    record_general(&t.api);
    History::cold("C1")
        .record(
            &t.api,
            json!([later_message_with_the_same_file(), message_with_file()]),
        )
        .unwrap();
    t.serve();
    serve_file(&t.playback, 200, BYTES);

    let summary = fetch_into(&t.playback, &t.out, |o| FetchOptions { media: true, ..o })
        .await
        .unwrap();
    assert_eq!(
        summary.media.get("downloaded"),
        Some(&1),
        "{:?}",
        summary.media
    );
    let edges = edges(&t.out).await;
    assert_eq!(edges.len(), 2);
    for (id, blake3) in &edges {
        assert_eq!(blake3.as_deref(), Some(blake3_hex(BYTES).as_str()), "{id}");
    }
}

/// A file a later run meets on a new message is not fetched again: its
/// bytes are held, under the key an earlier run's edge records. Nothing
/// serves the file in the later world, so a fetch would fail the edge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_already_held_is_not_fetched_for_a_new_message() {
    let t = first_world(200);
    run(&t.playback, &t.out, None).await;
    assert_eq!(attachment(&t.out).await, landed());

    let later = Tree::new();
    record_general(&later.api);
    History {
        inclusive: false,
        ..History::from("C1", TS)
    }
    .record(&later.api, json!([later_message_with_the_same_file()]))
    .unwrap();
    later.serve();

    let summary = fetch_into(&later.playback, &t.out, |o| FetchOptions {
        media: true,
        ..o
    })
    .await
    .unwrap();
    // Counts of zero are left out: nothing downloaded, one edge held.
    assert_eq!(
        summary.media,
        [("skipped".to_string(), 1)].into_iter().collect(),
        "{:?}",
        summary.media
    );
    let edges = edges(&t.out).await;
    assert_eq!(edges.len(), 2);
    for (id, blake3) in &edges {
        assert_eq!(blake3.as_deref(), Some(blake3_hex(BYTES).as_str()), "{id}");
    }
}
