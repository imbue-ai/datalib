//! What one fetch brings back from a host: an image as its bytes and bare
//! media type, a redirect followed and a loop refused, and anything but
//! media within the size refused. A stand-in host on loopback plays the
//! sender's server, so the policy allows private addresses; the guard
//! itself is asserted in the crate's own tests.

use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect};
use axum::routing::get;
use axum::Router;
use datalib_remote_fetch::{
    fetch, fetch_revalidating, Refusal, RemotePolicy, Revalidated, Validators, MAX_BYTES,
};
use futures::StreamExt;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really a png";

const LOCAL: RemotePolicy = RemotePolicy {
    allow_private: true,
};

/// The sender's server: an image, a page, a redirect to the image, a
/// redirect chain that never ends, a missing file, a body too large
/// to be media, and an image that answers 304 to its own ETag.
async fn stand_in_remote() -> String {
    let app = Router::new()
        .route(
            "/pic.png",
            get(|| async { ([(header::CONTENT_TYPE, "image/png")], PNG) }),
        )
        .route(
            "/page.html",
            get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<p>hi</p>") }),
        )
        .route("/moved", get(|| async { Redirect::temporary("/pic.png") }))
        .route("/loop", get(|| async { Redirect::temporary("/loop") }))
        // A body with no end: the cap has to hold without a
        // Content-Length to judge by.
        .route(
            "/huge.png",
            get(|| async {
                let chunk = axum::body::Bytes::from(vec![0u8; 1 << 20]);
                let stream = futures::stream::repeat(chunk).map(Ok::<_, std::convert::Infallible>);
                (
                    [(header::CONTENT_TYPE, HeaderValue::from_static("image/png"))],
                    Body::from_stream(stream),
                )
                    .into_response()
            }),
        )
        .route("/missing.png", get(|| async { StatusCode::NOT_FOUND }))
        .route(
            "/tagged.png",
            get(|headers: HeaderMap| async move {
                let cache = [
                    (header::CACHE_CONTROL, "max-age=60"),
                    (header::ETAG, "\"v1\""),
                ];
                if headers
                    .get(header::IF_NONE_MATCH)
                    .is_some_and(|v| v == "\"v1\"")
                {
                    (StatusCode::NOT_MODIFIED, cache).into_response()
                } else {
                    (cache, [(header::CONTENT_TYPE, "image/png")], PNG).into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

#[tokio::test]
async fn an_image_comes_back_as_its_bytes_and_bare_media_type() {
    let base = stand_in_remote().await;
    let got = fetch(&format!("{base}/pic.png"), &LOCAL, MAX_BYTES)
        .await
        .unwrap();
    assert_eq!(got.content_type, "image/png");
    assert_eq!(got.body, PNG);
}

#[tokio::test]
async fn a_redirect_is_followed_and_a_loop_is_not() {
    let base = stand_in_remote().await;
    let got = fetch(&format!("{base}/moved"), &LOCAL, MAX_BYTES)
        .await
        .unwrap();
    assert_eq!(got.content_type, "image/png");
    assert_eq!(
        fetch(&format!("{base}/loop"), &LOCAL, MAX_BYTES)
            .await
            .err()
            .unwrap(),
        Refusal::TooManyRedirects
    );
}

#[tokio::test]
async fn anything_but_media_is_refused() {
    let base = stand_in_remote().await;
    assert_eq!(
        fetch(&format!("{base}/page.html"), &LOCAL, MAX_BYTES)
            .await
            .err()
            .unwrap(),
        Refusal::NotMedia("text/html".into())
    );
    assert_eq!(
        fetch(&format!("{base}/missing.png"), &LOCAL, MAX_BYTES)
            .await
            .err()
            .unwrap(),
        Refusal::UpstreamStatus(404)
    );
    assert_eq!(
        fetch(&format!("{base}/huge.png"), &LOCAL, MAX_BYTES)
            .await
            .err()
            .unwrap(),
        Refusal::TooLarge
    );
}

/// A copy whose ETag upstream still has comes back as unchanged, with the
/// headers that say for how long; any other copy gets the bytes again.
#[tokio::test]
async fn a_held_etag_upstream_still_has_is_answered_unchanged() {
    let url = format!("{}/tagged.png", stand_in_remote().await);
    let Revalidated::Changed(got, cache) =
        fetch_revalidating(&url, &LOCAL, MAX_BYTES, &Validators::default())
            .await
            .unwrap()
    else {
        panic!("nothing was held, so the bytes come back");
    };
    assert_eq!(got.body, PNG);
    assert_eq!(cache.etag.as_deref(), Some("\"v1\""));
    assert_eq!(cache.cache_control.as_deref(), Some("max-age=60"));

    let held = Validators {
        etag: cache.etag,
        last_modified: None,
    };
    let Revalidated::Unchanged(again) = fetch_revalidating(&url, &LOCAL, MAX_BYTES, &held)
        .await
        .unwrap()
    else {
        panic!("the held ETag is current");
    };
    assert_eq!(again.cache_control.as_deref(), Some("max-age=60"));

    let stale = Validators {
        etag: Some("\"v0\"".into()),
        last_modified: None,
    };
    assert!(matches!(
        fetch_revalidating(&url, &LOCAL, MAX_BYTES, &stale)
            .await
            .unwrap(),
        Revalidated::Changed(..)
    ));
}
