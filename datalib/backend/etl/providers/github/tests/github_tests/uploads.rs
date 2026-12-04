//! An image uploaded to a pull request is listed when the pull request
//! is stored, and the download fetches it as the source's own file,
//! through the signed copy GitHub's HTML of the same body names. An image
//! on another host is listed as remote media and waits for a person.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use datalib_etl::control::DownloadControl;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_github::ingest::schema_raw::GithubAttachmentRow;
use datalib_etl_github::ingest::uploads::{Uploads, FULL_JSON};
use datalib_etl_github::ingest::{db_path_for, uploads_client, RawDb, BASE};
use datalib_etl_web::http::{HttpRequest, HttpResponse, HttpService, LatchkeySettings};
use datalib_etl_web::playback;
use datalib_etl_web::remote_media::{fetch_own, Options, Summary};
use datalib_etl_web::synthesize::{json_response, write_fixture};
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::test_sql;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::support::*;

const UUID: &str = "0f1e2d3c-4b5a-4968-8778-695a4b3c2d1e";
const SHOT: &[u8] = b"\x89PNG not really the viewscreen";

/// A host on this machine answering every request with [`SHOT`], and
/// counting them.
async fn stand_in_host() -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let _ = conn.read(&mut buf).await;
            counted.fetch_add(1, Ordering::SeqCst);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                SHOT.len()
            );
            let _ = conn.write_all(head.as_bytes()).await;
            let _ = conn.write_all(SHOT).await;
        }
    });
    (port, asked)
}

/// The tape's answer for `url`, with `body` its pull request's
/// description.
fn with_body(pb: &std::path::Path, url: &str, body: &str) {
    let tape: HttpResponse =
        serde_json::from_slice(&std::fs::read(tape_of(pb, url)).unwrap()).unwrap();
    let mut pr: Value = serde_json::from_slice(&tape.body).unwrap();
    pr["body"] = json!(body);
    let req = HttpRequest::get(HttpService::Github, url);
    write_fixture(pb, &req, &json_response(&pr)).unwrap();
}

/// What GitHub answers for `url` asked as [`FULL_JSON`].
fn as_html(pb: &std::path::Path, url: &str, answer: Value) {
    let req = HttpRequest::get(HttpService::Github, url).header("Accept", FULL_JSON);
    write_fixture(pb, &req, &json_response(&answer)).unwrap();
}

async fn fetch_uploads(out: &std::path::Path, pb: &std::path::Path, port: u16) -> Summary {
    let db = RawDb::open(&db_path_for(out)).await.unwrap();
    let control = DownloadControl::default();
    let client = uploads_client(&LatchkeySettings::default());
    let s = playback::scope(
        pb,
        fetch_own::<GithubAttachmentRow>(
            Options {
                pool: db.pool(),
                cas: db.cas(),
                source_id: "github",
                allows: &[],
                blob_size_limit_bytes: None,
                policy: RemotePolicy {
                    allow_private: true,
                },
                control: &control,
                sealer: None,
                now: datalib_time::IsoOffsetTimestamp::now_local(),
                kept: Default::default(),
            },
            &Uploads::signed_at(&client, &format!("http://127.0.0.1:{port}/")),
        ),
    )
    .await
    .unwrap();
    datalib_etl::doltlite_raw::commit_run(db.pool(), "test: uploads")
        .await
        .unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    s
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_is_fetched_through_its_signed_copy_and_another_host_waits() {
    let d = tempfile::tempdir().unwrap();
    let (out, pb) = (d.path().join("out"), tape(d.path(), &[1]));
    let upload = format!("https://github.com/user-attachments/assets/{UUID}");
    let pr_url = format!("{BASE}/repos/{REPO}/pulls/1");
    with_body(
        &pb,
        &pr_url,
        &format!("Warp field ![shot]({upload}) ![far](https://cdn.example/far.png)"),
    );
    let (port, asked) = stand_in_host().await;
    let signed = format!("http://127.0.0.1:{port}/1701/74656-{UUID}.png?jwt=a.b&amp;c=d");
    as_html(
        &pb,
        &pr_url,
        json!({"body_html": format!(r#"<p><img src="{signed}" alt="shot"></p>"#)}),
    );
    for path in ["issues/1/comments", "pulls/1/reviews", "pulls/1/comments"] {
        as_html(
            &pb,
            &format!("{BASE}/repos/{REPO}/{path}?per_page=100"),
            json!([]),
        );
    }

    run(&out, &pb, |o| o).await.unwrap();
    let pr = format!("{REPO}#1");
    assert_eq!(
        query(
            &out,
            test_sql!("SELECT pull_request_id, url FROM github_attachments WHERE blake3 IS NULL")
        )
        .await,
        [(pr.clone(), upload.clone())]
    );
    let remote =
        test_sql!("SELECT pull_request_id, url FROM github_remote_media WHERE blake3 IS NULL");
    assert_eq!(
        query(&out, remote).await,
        [(pr.clone(), "https://cdn.example/far.png".to_string())]
    );

    let s = fetch_uploads(&out, &pb, port).await;
    assert_eq!((s.owed, s.fetched, s.failed), (1, 1, 0));
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        query(
            &out,
            test_sql!("SELECT url, blake3 FROM github_attachments")
        )
        .await,
        [(upload, blake3::hash(SHOT).to_hex().to_string())]
    );
    let remote =
        test_sql!("SELECT pull_request_id, url FROM github_remote_media WHERE blake3 IS NULL");
    assert_eq!(
        query(&out, remote).await.len(),
        1,
        "another host's image waits for a person to let it load"
    );

    let again = fetch_uploads(&out, &pb, port).await;
    assert_eq!(again.owed, 0, "an upload held is not fetched again");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}
