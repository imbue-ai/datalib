//! An image uploaded to a merge request, which its body names by a path
//! from the root, is listed under its project when the merge request is
//! stored, and the download fetches it from the API as the source's own
//! file. An image on another host is listed as remote media and waits
//! for a person.

use std::collections::BTreeMap;
use std::path::Path;

use datalib_etl::control::DownloadControl;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_gitlab::ingest::schema_raw::GitlabAttachmentRow;
use datalib_etl_gitlab::ingest::uploads::Uploads;
use datalib_etl_gitlab::ingest::{db_path_for, fetch, uploads_client, FetchOptions, RawDb, BASE};
use datalib_etl_web::http::{HttpRequest, HttpResponse, HttpService, LatchkeySettings};
use datalib_etl_web::playback;
use datalib_etl_web::remote_media::{fetch_own, Options, Summary};
use datalib_etl_web::synthesize::write_fixture;
use datalib_remote_fetch::RemotePolicy;
use datalib_sql::{test_sql, Sql};
use serde_json::json;

use crate::interrupt::{tape, Edition};
use crate::support::*;

const SECRET: &str = "0123456789abcdef0123456789abcdef";
const CORE: &[u8] = b"\x89PNG not really the warp core";

async fn rows(raw: &Path, sql: Sql) -> Vec<(String, String)> {
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let rows = sql.query_as().fetch_all(db.pool()).await.unwrap();
    db.close().await;
    rows
}

async fn download(raw: &Path, pb: &Path) {
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let opts = FetchOptions {
        refresh_window_days: 0,
        ..FetchOptions::new(db.clone(), crate::tng_now())
    };
    playback::scope(pb, fetch(opts)).await.unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
}

async fn fetch_uploads(raw: &Path, pb: &Path) -> Summary {
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let control = DownloadControl::default();
    let client = uploads_client(&LatchkeySettings::default());
    let s = playback::scope(
        pb,
        fetch_own::<GitlabAttachmentRow>(
            Options {
                pool: db.pool(),
                cas: db.cas(),
                source_id: "gitlab",
                allows: &[],
                blob_size_limit_bytes: None,
                policy: RemotePolicy::default(),
                control: &control,
                sealer: None,
                now: datalib_time::IsoOffsetTimestamp::now_local(),
                kept: Default::default(),
            },
            &Uploads { client: &client },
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
async fn an_upload_is_fetched_from_the_api_and_another_host_waits() {
    let d = tempfile::tempdir().unwrap();
    let (raw, pb) = (d.path().join("raw"), tape(d.path(), Edition::Before));
    let mut detail = mr(1, "2369-04-12T00:00:00.000Z", "Safety protocols");
    detail["description"] = json!(format!("Warp field ![core](/uploads/{SECRET}/core.png)"));
    serve(&pb, &mr_url(1), detail);
    serve(
        &pb,
        &discussions_url(1),
        json!([discussion(
            "d1",
            "<img src=\"https://cdn.example/far.png\">",
            "2369-04-12T00:00:00.000Z"
        )]),
    );
    write_fixture(
        &pb,
        &HttpRequest::get(
            HttpService::Gitlab,
            format!("{BASE}/projects/{PID}/uploads/{SECRET}/core.png"),
        ),
        &HttpResponse {
            status: 200,
            headers: BTreeMap::from([(
                "content-type".to_string(),
                "application/octet-stream".to_string(),
            )]),
            body: CORE.to_vec(),
            duration_ms: 0,
        },
    )
    .unwrap();

    download(&raw, &pb).await;
    let mr = format!("{PROJECT}!1");
    let upload = format!("https://gitlab.com/{PROJECT}/uploads/{SECRET}/core.png");
    assert_eq!(
        rows(
            &raw,
            test_sql!("SELECT merge_request_id, url FROM gitlab_attachments WHERE blake3 IS NULL")
        )
        .await,
        [(mr.clone(), upload.clone())]
    );
    let remote =
        test_sql!("SELECT merge_request_id, url FROM gitlab_remote_media WHERE blake3 IS NULL");
    assert_eq!(
        rows(&raw, remote).await,
        [(mr, "https://cdn.example/far.png".to_string())]
    );

    let s = fetch_uploads(&raw, &pb).await;
    assert_eq!((s.owed, s.fetched, s.failed), (1, 1, 0));
    assert_eq!(
        rows(
            &raw,
            test_sql!("SELECT url, blake3 FROM gitlab_attachments")
        )
        .await,
        [(upload, blake3::hash(CORE).to_hex().to_string())]
    );
    let remote =
        test_sql!("SELECT merge_request_id, url FROM gitlab_remote_media WHERE blake3 IS NULL");
    assert_eq!(
        rows(&raw, remote).await.len(),
        1,
        "another host's image waits for a person to let it load"
    );
    assert_eq!(fetch_uploads(&raw, &pb).await.owed, 0);
}
