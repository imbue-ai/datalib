//! `GET /data/<group>/<function>/blob/<hash>[/part/<hash>]` — a step's
//! blob store row, or a part of an email stored there, by the address a
//! page links it with; `…/ref/<edge>/<ref>`, a key; and `POST
//! /api/data/held`, which keys a page names are held.

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use datalib_http::router;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::Path;
use tower::ServiceExt;

use crate::support::{state, TEST_TOKEN};
use datalib_sql::test_sql;

pub(crate) const CONFIG: &str = r#"
[[groups]]
id = "pdfs"
type = "pdf"

[[steps]]
id = "pdfs/ingest"
command = "datalib-step run ingest pdf"
"#;

/// Writes `<tree>/blobs.sqlite` the way the contract says a step does,
/// and returns each row's hash.
pub(crate) async fn blob_store(tree: &Path, rows: &[(Option<&str>, &[u8])]) -> Vec<String> {
    std::fs::create_dir_all(tree).unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(tree.join(datalib_blob_store::BLOBS_DB))
                .create_if_missing(true),
        )
        .await
        .unwrap();
    datalib_blob_store::make(&pool).await.unwrap();
    let mut hashes = Vec::new();
    for (content_type, bytes) in rows {
        let hash = blake3::hash(bytes).to_hex().to_string();
        test_sql!(
            "INSERT INTO cas_objects (blake3, size_bytes, content_type, bytes) VALUES (?, ?, ?, ?)"
        )
        .query()
        .bind(&hash)
        .bind(bytes.len() as i64)
        .bind(content_type)
        .bind(*bytes)
        .execute(&pool)
        .await
        .unwrap();
        hashes.push(hash);
    }
    pool.close().await;
    hashes
}

async fn get(app: &axum::Router, uri: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("x-datalib-token", TEST_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

/// Files `hash` under the key `(edge, r)` in the blob store under `tree`.
async fn hold(tree: &Path, edge: &str, r: &str, hash: &str) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(SqliteConnectOptions::new().filename(tree.join(datalib_blob_store::BLOBS_DB)))
        .await
        .unwrap();
    test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES (?, ?, ?)")
        .query()
        .bind(edge)
        .bind(r)
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
}

/// What `POST /api/data/held` answers for `addresses`.
async fn held(app: &axum::Router, addresses: &[&str]) -> Vec<String> {
    let resp = app
        .clone()
        .oneshot(
            Request::post("/api/data/held")
                .header("x-datalib-token", TEST_TOKEN)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "addresses": addresses }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&body).unwrap();
    answer["held"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect()
}

fn header_of(resp: &axum::response::Response, name: header::HeaderName) -> Option<&str> {
    resp.headers().get(name).and_then(|v| v.to_str().ok())
}

/// A row comes back as its bytes and type, for the browser to keep: an
/// address never names other bytes.
#[tokio::test]
async fn a_steps_blob_comes_back_by_its_address() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let hashes = blob_store(
        &td.path().join("pdfs/ingest"),
        &[(Some("application/pdf"), b"%PDF-1.7 captain's log")],
    )
    .await;
    let app = router(state(td.path()).await);

    let resp = get(
        &app,
        &datalib_blob_store::address("pdfs/ingest", &hashes[0]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        header_of(&resp, header::CONTENT_TYPE),
        Some("application/pdf")
    );
    assert_eq!(
        header_of(&resp, header::CACHE_CONTROL),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(
        header_of(&resp, header::X_CONTENT_TYPE_OPTIONS),
        Some("nosniff")
    );
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(&body[..], b"%PDF-1.7 captain's log");
}

/// A render-only source declares no `ingest` step, but its pages still
/// link the blob store in its `ingest` tree; the group being the
/// config's is what lets the route read it.
#[tokio::test]
async fn a_render_only_sources_blobs_are_served() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(
        td.path().join("config.toml"),
        r#"
[[groups]]
id = "pdfs"
type = "pdf"

[[steps]]
id = "pdfs/render_markdown"
command = "datalib-step run render_markdown pdf"
reads = "pinned"
"#,
    )
    .unwrap();
    let hashes = blob_store(&td.path().join("pdfs/ingest"), &[(None, b"kept")]).await;
    let app = router(state(td.path()).await);

    let resp = get(
        &app,
        &datalib_blob_store::address("pdfs/ingest", &hashes[0]),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

/// The path is looked up, never opened as given: a store under a tree
/// that is not one of the config's groups, a kind this build does not
/// know, and a key that is not a hash are all "not found".
#[tokio::test]
async fn only_a_groups_store_is_read() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let kept = blob_store(&td.path().join("pdfs/ingest"), &[(None, b"kept")]).await;
    let stray = blob_store(&td.path().join("system/runs"), &[(None, b"stray")]).await;
    let app = router(state(td.path()).await);

    for uri in [
        datalib_blob_store::address("system/runs", &stray[0]),
        datalib_blob_store::address("pdfs/render_markdown", &kept[0]),
        format!("/data/pdfs/..%2E/blob/{}", kept[0]),
        format!("/data/pdfs/ingest/bytes/{}", kept[0]),
        format!("/data/pdfs/ingest/blob/{}", kept[0].to_uppercase()),
        "/data/pdfs/ingest/blob/..%2F..%2Fsystem%2Fapi-token".to_string(),
        datalib_blob_store::address("pdfs/ingest", &blake3::hash(b"never").to_hex()),
    ] {
        assert_eq!(
            get(&app, &uri).await.status(),
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
}

/// The router decodes `%2F` inside one path segment, so a function can
/// arrive holding a `/`: it must be one folder name, or the path climbs
/// out of the group to any file named `blobs.sqlite`.
#[tokio::test]
async fn a_function_cannot_climb_out_of_its_group() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let kept = blob_store(&td.path().join("pdfs/ingest"), &[(None, b"kept")]).await;
    let stray = blob_store(&td.path().join("system/runs"), &[(None, b"stray")]).await;
    let app = router(state(td.path()).await);

    for uri in [
        format!(
            "/data/pdfs/ingest%2F..%2F..%2Fsystem%2Fruns/blob/{}",
            stray[0]
        ),
        format!("/data/pdfs/..%2F..%2Fsystem%2Fruns/blob/{}", stray[0]),
        format!("/data/pdfs/ingest%2F.%2F/blob/{}", kept[0]),
        format!("/data/pdfs/Ingest/blob/{}", kept[0]),
    ] {
        assert_eq!(
            get(&app, &uri).await.status(),
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
}

/// An attachment is whatever a sender wrote: an HTML page or an SVG gets
/// the sandbox that runs nothing, and script goes out as plain bytes.
#[tokio::test]
async fn an_attachment_cannot_run_in_the_apps_origin() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let hashes = blob_store(
        &td.path().join("pdfs/ingest"),
        &[
            (Some("text/html"), b"<script>alert(1)</script>"),
            (Some("application/javascript"), b"alert(1)"),
        ],
    )
    .await;
    let app = router(state(td.path()).await);

    let html = get(
        &app,
        &datalib_blob_store::address("pdfs/ingest", &hashes[0]),
    )
    .await;
    assert_eq!(html.status(), StatusCode::OK);
    assert!(
        header_of(&html, header::CONTENT_SECURITY_POLICY).is_some_and(|c| c.starts_with("sandbox")),
        "{:?}",
        html.headers()
    );
    let js = get(
        &app,
        &datalib_blob_store::address("pdfs/ingest", &hashes[1]),
    )
    .await;
    assert_eq!(
        header_of(&js, header::CONTENT_TYPE),
        Some("application/octet-stream")
    );
}

const EML: &[u8] = b"From: Beverly Crusher <crusher@enterprise.example>\r\n\
To: Jean-Luc Picard <picard@enterprise.example>\r\n\
Subject: Scan results\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b\"\r\n\
\r\n\
--b\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<script>alert(1)</script>\r\n\
--b\r\n\
Content-Type: image/png\r\n\
Content-Disposition: attachment; filename=\"scan.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--b--\r\n";

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

fn hash_of(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// A part of a stored email comes back by the hash of its decoded bytes,
/// typed as the email says, with the response headers a row gets.
#[tokio::test]
async fn a_part_of_a_stored_email_comes_back_with_its_type() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let hashes = blob_store(
        &td.path().join("pdfs/ingest"),
        &[(Some("message/rfc822"), EML)],
    )
    .await;
    let app = router(state(td.path()).await);

    let resp = get(
        &app,
        &datalib_blob_store::part_address("pdfs/ingest", &hashes[0], &hash_of(PNG)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header_of(&resp, header::CONTENT_TYPE), Some("image/png"));
    assert_eq!(
        header_of(&resp, header::CACHE_CONTROL),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(
        header_of(&resp, header::X_CONTENT_TYPE_OPTIONS),
        Some("nosniff")
    );
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(&body[..], PNG);
}

/// A JMAP download stored each `.eml` as Fastmail typed it,
/// `text/plain; charset=utf-8`, so the app served the whole email as text
/// and answered "not found" for every attachment and inline image in it.
/// The email raw store's ladder types every `.eml` as a message
/// (`BlobCas::retype`, the call its rung makes), and then the email's
/// parts are served by its key, and the email itself as a download: the
/// server shows no `message/rfc822` inline.
#[tokio::test]
async fn a_part_of_an_email_a_jmap_download_stored_is_served_once_it_is_typed() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let tree = td.path().join("pdfs/ingest");
    let hashes = blob_store(&tree, &[(Some("text/plain; charset=utf-8"), EML)]).await;
    hold(&tree, "email_blobs", "BM1", &hashes[0]).await;
    let app = router(state(td.path()).await);
    let whole = datalib_blob_store::ref_address("pdfs/ingest", "email_blobs", "BM1");
    let part =
        datalib_blob_store::ref_part_address("pdfs/ingest", "email_blobs", "BM1", &hash_of(PNG));

    let before = get(&app, &whole).await;
    assert_eq!(
        header_of(&before, header::CONTENT_TYPE),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(get(&app, &part).await.status(), StatusCode::NOT_FOUND);

    let cas = datalib_etl::blob_cas::BlobCas::open(&tree.join(datalib_blob_store::BLOBS_DB))
        .await
        .unwrap();
    assert_eq!(cas.retype(&hashes, "message/rfc822").await.unwrap(), 1);
    cas.close().await;

    let after = get(&app, &whole).await;
    assert_eq!(
        header_of(&after, header::CONTENT_TYPE),
        Some("application/octet-stream")
    );
    let resp = get(&app, &part).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(header_of(&resp, header::CONTENT_TYPE), Some("image/png"));
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(&body[..], PNG);
}

/// A part the email does not have, a row that is not an email though it
/// holds one's bytes, and anything after the hash but `part/<hash>` are
/// all "not found".
#[tokio::test]
async fn only_a_part_an_email_has_is_found() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    // An email's bytes typed as a PDF; one byte longer, so its own row.
    let not_an_email = [EML, b"\r\n"].concat();
    let hashes = blob_store(
        &td.path().join("pdfs/ingest"),
        &[
            (Some("message/rfc822"), EML),
            (Some("application/pdf"), &not_an_email),
        ],
    )
    .await;
    let app = router(state(td.path()).await);
    let (eml, pdf, png) = (&hashes[0], &hashes[1], hash_of(PNG));

    for uri in [
        datalib_blob_store::part_address("pdfs/ingest", eml, &hash_of(b"never")),
        datalib_blob_store::part_address("pdfs/ingest", pdf, &png),
        format!("/data/pdfs/ingest/blob/{eml}/part"),
        format!("/data/pdfs/ingest/blob/{eml}/part/"),
        format!("/data/pdfs/ingest/blob/{eml}/parts/{png}"),
        format!("/data/pdfs/ingest/blob/{eml}/part/{png}/"),
        format!("/data/pdfs/ingest/blob/{eml}/part/{png}/part/{png}"),
        format!("/data/pdfs/ingest/blob/{eml}/part/{}", png.to_uppercase()),
        format!("/data/pdfs/ingest/blob/{eml}/part/..%2F..%2Fsystem%2Fapi-token"),
        format!("/data/pdfs/ingest/blob/{}/part/{png}", &eml[1..]),
    ] {
        assert_eq!(
            get(&app, &uri).await.status(),
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
}

/// An HTML part is whatever its sender wrote: it gets the sandbox that
/// runs nothing, as an HTML row does.
#[tokio::test]
async fn an_html_part_cannot_run_in_the_apps_origin() {
    let td = tempfile::tempdir().unwrap();
    std::fs::write(td.path().join("config.toml"), CONFIG).unwrap();
    let hashes = blob_store(
        &td.path().join("pdfs/ingest"),
        &[(Some("message/rfc822"), EML)],
    )
    .await;
    let app = router(state(td.path()).await);

    let html = get(
        &app,
        &datalib_blob_store::part_address(
            "pdfs/ingest",
            &hashes[0],
            &hash_of(b"<script>alert(1)</script>"),
        ),
    )
    .await;
    assert_eq!(html.status(), StatusCode::OK);
    assert_eq!(
        header_of(&html, header::CONTENT_TYPE),
        Some("text/html; charset=utf-8")
    );
    assert!(
        header_of(&html, header::CONTENT_SECURITY_POLICY).is_some_and(|c| c.starts_with("sandbox")),
        "{:?}",
        html.headers()
    );
}

/// A key a document names answers "not found" until its bytes land and
/// then answers them, under the same address: the document never changes.
/// A ref that holds `/` is one encoded segment; the answer is asked again
/// each time, since a fetch can land, or replace the bytes, at any moment.
#[tokio::test]
async fn a_key_answers_its_bytes_once_they_land() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("config.toml"), CONFIG).unwrap();
    let tree = root.path().join("pdfs/ingest");
    let hashes = blob_store(&tree, &[(Some("image/png"), b"\x89PNG shield")]).await;
    let app = router(state(root.path()).await);
    let slot = "https://files.example/ws/9c/shield.png";
    let address = datalib_blob_store::ref_address("pdfs/ingest", "notion_attachments", slot);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(SqliteConnectOptions::new().filename(tree.join(datalib_blob_store::BLOBS_DB)))
        .await
        .unwrap();

    let before = get(&app, &address).await;
    assert_eq!(
        before.status(),
        StatusCode::NOT_FOUND,
        "nothing is held yet"
    );
    assert_eq!(header_of(&before, header::CACHE_CONTROL), Some("no-store"));
    let outside = root.path().join("no-such-group/ingest");
    let outside_hash = blob_store(&outside, &[(Some("image/png"), b"\x89PNG shield")]).await;
    hold(&outside, "notion_attachments", slot, &outside_hash[0]).await;
    let elsewhere =
        datalib_blob_store::ref_address("no-such-group/ingest", "notion_attachments", slot);
    let asked = [
        address.as_str(),
        elsewhere.as_str(),
        "/data/pdfs/ingest/blob/x",
    ];
    assert!(held(&app, &asked).await.is_empty(), "nothing is held yet");

    test_sql!("INSERT INTO refs (edge, ref, blake3) VALUES (?, ?, ?)")
        .query()
        .bind("notion_attachments")
        .bind(slot)
        .bind(&hashes[0])
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let after = get(&app, &address).await;
    assert_eq!(after.status(), StatusCode::OK);
    assert_eq!(header_of(&after, header::CONTENT_TYPE), Some("image/png"));
    assert_eq!(
        header_of(&after, header::CACHE_CONTROL),
        Some("private, no-cache")
    );
    let body = axum::body::to_bytes(after.into_body(), 1 << 20)
        .await
        .unwrap();
    assert_eq!(&body[..], b"\x89PNG shield");
    assert_eq!(
        held(&app, &asked).await,
        std::slice::from_ref(&address),
        "the key now held, as the page wrote it; not one in a tree no group of the config has"
    );

    for other in [
        datalib_blob_store::ref_address("pdfs/ingest", "slack_attachments", slot),
        "/data/pdfs/ingest/ref/notion_attachments".to_string(),
        "/data/pdfs/ingest/ref/Notion/x".to_string(),
    ] {
        assert_eq!(
            get(&app, &other).await.status(),
            StatusCode::NOT_FOUND,
            "{other}"
        );
    }
}
