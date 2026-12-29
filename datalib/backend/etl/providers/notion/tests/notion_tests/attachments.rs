//! A file's bytes come through a signed link that lives about an hour,
//! from a host that may be slow. A link that expired is read again, and a
//! file that will not come is one `problems` row: the files after it, and
//! the comments, are fetched all the same.

use std::path::{Path, PathBuf};
use std::time::Duration;

use datalib_etl::stop::StopFlag;
use datalib_etl_notion::ingest::RawDb;
use datalib_etl_web::http::{HttpRequest, HttpResponse, HttpService};
use datalib_etl_web::playback::{Asked, Playback};
use datalib_etl_web::retry::{self, RetryGuard};
use datalib_etl_web::synthesize::write_fixture;
use datalib_sql::test_sql;
use serde_json::json;
use tempfile::{tempdir, TempDir};

use crate::support::*;

const HOLE: &str = "1701d000-0000-4000-8000-0000000000a1";

fn slot(name: &str) -> String {
    format!("https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/{name}")
}

fn signed(name: &str, signature: &str) -> String {
    format!("{}?X-Amz-Signature={signature}", slot(name))
}

fn serve_file(tape: &Path, url: &str, status: u16) {
    let answer = HttpResponse {
        status,
        headers: [("content-type".to_string(), "image/png".to_string())].into(),
        body: format!("\u{89}PNG {status} {url}").into_bytes(),
        duration_ms: 0,
    };
    let request = HttpRequest::get(HttpService::Notion, url).plain();
    write_fixture(tape, &request, &answer).unwrap();
}

fn file_row(page: &str, name: &str) -> (String, String) {
    row(
        &format!("notion_attachments:{page}#{}", slot(name)),
        "error",
    )
}

async fn is_held(store: &Path, name: &str) -> bool {
    let db = RawDb::open(store).await.unwrap();
    let held = db.blake3_of_slot(&slot(name)).await.unwrap();
    db.close().await;
    held.is_some()
}

async fn what_the_problem_says(store: &Path) -> String {
    let db = RawDb::open(store).await.unwrap();
    let said = test_sql!("SELECT sample FROM problems")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    db.close().await;
    said
}

/// The same workspace read twice: at first every link is signed `old`,
/// which the file host refuses, and asked again every link is signed `new`.
struct Expired {
    dir: TempDir,
    asked: Asked,
}

impl Expired {
    fn tape(&self, signature: &str) -> PathBuf {
        self.dir.path().join(signature)
    }

    fn store(&self) -> PathBuf {
        self.dir.path().join("s.doltlite_db")
    }

    fn new(new_link_answers: u16, serve_bodies: impl Fn(&Path, &str)) -> Self {
        let e = Expired {
            dir: tempdir().unwrap(),
            asked: Asked::default(),
        };
        for (signature, status) in [("old", 403), ("new", new_link_answers)] {
            let tape = e.tape(signature);
            serve_workspace(&tape, &[SICKBAY]);
            serve_object(&tape, SICKBAY, EDITED);
            serve_comment_list(&tape, SICKBAY, json!([comment("c1", SICKBAY, None)]));
            serve_bodies(&tape, signature);
            serve_file(&tape, &signed("chart.png", signature), status);
        }
        e
    }

    async fn run(&self) {
        let playback = Playback::at(self.tape("old"))
            .moves_to(self.tape("new"), "X-Amz-Signature=old")
            .asked(self.asked.clone());
        run_with(playback, &self.store(), |o| o).await.unwrap();
    }
}

/// The regression: every body is read before any file, which takes hours
/// in a large workspace, so the links the bodies carried had expired. The
/// host refused each one, and the run gave up on files with none fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_that_expired_is_read_again_from_its_page() {
    let e = Expired::new(200, |tape, signature| {
        let link = signed("chart.png", signature);
        serve_body(tape, SICKBAY, &format!("![chart]({link})\n"), false);
    });
    e.run().await;
    assert_eq!(problems(&e.store()).await, vec![]);
    assert!(is_held(&e.store(), "chart.png").await);
}

/// A file inside a subtree Notion left out of the body is not in the
/// body's own answer. Read again without the subtree, the page seemed to
/// have dropped the file, and its edge was deleted unfetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_inside_a_subtree_left_out_is_read_again_too() {
    let e = Expired::new(200, |tape, signature| {
        let hole = format!(
            "<unknown url=\"https://www.notion.so/x#{}\"/>",
            HOLE.replace('-', "")
        );
        serve_body(tape, SICKBAY, &format!("Log\n{hole}\n"), true);
        let link = signed("chart.png", signature);
        serve_body(tape, HOLE, &format!("![chart]({link})\n"), false);
    });
    e.run().await;
    assert_eq!(problems(&e.store()).await, vec![]);
    assert!(is_held(&e.store(), "chart.png").await);
}

/// A file refused under a fresh link too is refused for good this run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_refused_under_a_fresh_link_is_a_problem_and_asked_for_no_more() {
    let e = Expired::new(403, |tape, signature| {
        let link = signed("chart.png", signature);
        serve_body(tape, SICKBAY, &format!("![chart]({link})\n"), false);
    });
    e.run().await;
    assert_eq!(
        problems(&e.store()).await,
        vec![file_row(SICKBAY, "chart.png")]
    );
    assert_eq!(e.asked.count("chart.png"), 2, "once under each link");
}

/// Pages in the order their files are fetched, each with one file and one
/// comment, run under a guard that gives up after `failures` in a row.
async fn run_with_slow_files(
    dir: &Path,
    pages: &[(&str, &str)],
    failures: u64,
) -> (PathBuf, StopFlag) {
    let (tape, store) = (dir.join("tape"), dir.join("s.doltlite_db"));
    let ids: Vec<&str> = pages.iter().map(|(id, _)| *id).collect();
    serve_workspace(&tape, &ids);
    for (id, file) in pages {
        serve_object(&tape, id, EDITED);
        let link = signed(file, "abc");
        serve_body(&tape, id, &format!("![file]({link})\n"), false);
        serve_comment_list(&tape, id, json!([comment(&format!("c-{file}"), id, None)]));
        serve_file(&tape, &link, 200);
    }
    let (stop, fast) = (StopFlag::new(), Duration::from_millis(1));
    let an_hour = Duration::from_secs(3600);
    let guard = RetryGuard::new(an_hour, failures, fast, fast, stop.clone());
    let playback = Playback::at(&tape).times_out("holodeck-recording");
    retry::scope(guard, run_with(playback, &store, |o| o))
        .await
        .unwrap();
    (store, stop)
}

/// The regression: a file that could not arrive in the default sixty
/// seconds was asked for until the retry guard gave up on Notion, which
/// skipped every file after it and all the comments. The next run met the
/// same file first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_never_arrives_costs_only_itself() {
    let d = tempdir().unwrap();
    let pages = [(BRIDGE, "holodeck-recording.mov"), (SICKBAY, "chart.png")];
    let (store, stop) = run_with_slow_files(d.path(), &pages, 20).await;
    assert_eq!(
        problems(&store).await,
        vec![file_row(BRIDGE, "holodeck-recording.mov")]
    );
    assert_eq!(stop.gave_up(), None);
    assert!(is_held(&store, "chart.png").await);
    assert_eq!(stored_comments(&store).await.len(), 2);
    let said = what_the_problem_says(&store).await;
    assert!(said.contains("timed out after 300000ms"), "{said}");
}

/// Each try of a file that does not arrive counts toward the guard's
/// limits, so a few such files one after another reached them though
/// Notion was answering.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn several_files_that_never_arrive_do_not_end_the_run() {
    let d = tempdir().unwrap();
    let pages = [
        (BRIDGE, "holodeck-recording-1.mov"),
        (SICKBAY, "holodeck-recording-2.mov"),
        (HOLODECK, "holodeck-recording-3.mov"),
        (TEN_FORWARD, "chart.png"),
    ];
    let (store, stop) = run_with_slow_files(d.path(), &pages, 5).await;
    assert_eq!(
        problems(&store).await,
        vec![
            file_row(BRIDGE, "holodeck-recording-1.mov"),
            file_row(SICKBAY, "holodeck-recording-2.mov"),
            file_row(HOLODECK, "holodeck-recording-3.mov"),
        ]
    );
    assert_eq!(stop.gave_up(), None);
    assert!(is_held(&store, "chart.png").await);
    assert_eq!(stored_comments(&store).await.len(), 4);
}
