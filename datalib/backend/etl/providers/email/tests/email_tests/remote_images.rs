//! An email's remote image a person let load is fetched once into the
//! source's own blob store, where its key resolves; an image nobody let
//! load is never asked for. The rendered email names every image by its
//! key, held or not.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use app_schema::remote_media::allow::RemoteMediaAllowRow;
use app_schema::remote_media::media::RemoteMediaRow as KeptRow;
use app_schema::remote_media::{AllowScope, Kept};
use datalib_blob_store::{held_refs, ref_address};
use datalib_etl::blob_cas::{cas_path_for, edges_of, step_of_store, sync_refs, BlobCas, Since};
use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_email::ingest::db::{db_path_for, RawDb};
use datalib_etl_email::ingest::remote_images::{list, unheld_threads};
use datalib_etl_email::ingest::schema_raw::{RemoteMediaRow, REMOTE_MEDIA};
use datalib_etl_email_render::render::parse::open;
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::pages::PageSize;
use datalib_etl_render::section::join;
use datalib_etl_web::remote_media::{fetch_allowed, Options};
use datalib_remote_fetch::RemotePolicy;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SHIELD: &[u8] = b"\x89PNG not really a delta shield";

/// A host on this machine answering `/shield.png` with an image and
/// counting the requests for each path.
async fn stand_in_host() -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (shield, pixel) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (s, p) = (shield.clone(), pixel.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut conn, _)) = listener.accept().await else {
                return;
            };
            let mut buf = vec![0u8; 4096];
            let n = conn.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_string();
            let body: &[u8] = if head.starts_with("GET /shield.png") {
                s.fetch_add(1, Ordering::SeqCst);
                SHIELD
            } else {
                p.fetch_add(1, Ordering::SeqCst);
                b"GIF89a"
            };
            let content_type = if body == SHIELD {
                "image/png"
            } else {
                "image/gif"
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = conn.write_all(reply.as_bytes()).await;
            let _ = conn.write_all(body).await;
        }
    });
    (port, shield, pixel)
}

fn allow(scope: AllowScope, key: &str) -> RemoteMediaAllowRow {
    RemoteMediaAllowRow {
        allow_uuid: format!("{}:{key}", scope.as_str()),
        scope: scope.as_str().to_string(),
        key: key.to_string(),
        created_at_utc: String::new(),
        tz_offset: None,
    }
}

/// One run's remote-image pass, as the email processor runs it:
/// `(emails read, owed, fetched)`.
async fn pass(
    db_path: &std::path::Path,
    allows: Vec<RemoteMediaAllowRow>,
) -> (usize, usize, usize) {
    pass_keeping(db_path, allows, Kept::default()).await
}

/// [`pass`] in a root where the server's retired proxy had kept `kept`.
async fn pass_keeping(
    db_path: &std::path::Path,
    allows: Vec<RemoteMediaAllowRow>,
    kept: Kept,
) -> (usize, usize, usize) {
    let db = RawDb::open(db_path).await.unwrap();
    let control = DownloadControl::default();
    let scanned = list(&db, &Progress::noop()).await.unwrap();
    let threads = unheld_threads(&db, "star-trek-mbox").await.unwrap();
    let s = fetch_allowed::<RemoteMediaRow>(
        Options {
            pool: db.pool(),
            cas: db.cas(),
            source_id: "star-trek-mbox",
            allows: &allows,
            blob_size_limit_bytes: None,
            policy: RemotePolicy {
                allow_private: true,
            },
            control: &control,
            sealer: None,
            kept: Arc::new(kept),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        },
        |email_id: &str| threads.get(email_id).cloned(),
    )
    .await
    .unwrap();
    datalib_etl::doltlite_raw::commit_run(db.pool(), "test: remote images")
        .await
        .unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    (scanned, s.owed, s.fetched)
}

/// One email loading `shield` and `pixel`, downloaded into a store.
async fn one_email(
    dir: &std::path::Path,
    shield: &str,
    pixel: &str,
) -> (tempfile::TempDir, std::path::PathBuf) {
    let mbox_path = dir.join("one.mbox");
    std::fs::write(
        &mbox_path,
        format!(
            "From picard@enterprise.starfleet Mon Jan 05 09:00:00 +0100 2026\n\
             Message-Id: <shield-001@enterprise.starfleet>\n\
             From: Jean-Luc Picard <picard@enterprise.starfleet>\n\
             To: Geordi La Forge <laforge@enterprise.starfleet>\n\
             Subject: The new shield\n\
             Date: Mon, 5 Jan 2026 09:00:00 +0100\n\
             Content-Type: text/html; charset=utf-8\n\
             \n\
             <p>Make it so.</p><img src=\"{shield}\" alt=\"shield\">\
             <img src=\"{pixel}\" width=1 height=1>\n"
        ),
    )
    .unwrap();
    crate::jmap_mbox::fetch_into_tmp(mbox_path).await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_image_a_person_let_load_is_fetched_once_and_its_key_resolves() {
    let (port, shield_hits, pixel_hits) = stand_in_host().await;
    let shield = format!("http://127.0.0.1:{port}/shield.png");
    let pixel = format!("http://127.0.0.1:{port}/pixel.gif");
    let dir = tempfile::tempdir().unwrap();
    let (_tmp, db_path) = one_email(dir.path(), &shield, &pixel).await;

    let nobody_asked = pass(&db_path, Vec::new()).await;
    assert_eq!(nobody_asked, (1, 0, 0));

    let first = pass(&db_path, vec![allow(AllowScope::Url, &shield)]).await;
    assert_eq!(first, (0, 1, 1));
    let again = pass(&db_path, vec![allow(AllowScope::Url, &shield)]).await;
    assert_eq!(again, (0, 0, 0));
    assert_eq!(
        shield_hits.load(Ordering::SeqCst),
        1,
        "the host is asked once"
    );
    assert_eq!(
        pixel_hits.load(Ordering::SeqCst),
        0,
        "nobody let the pixel load"
    );

    let store = open(&db_path_for(&db_path), RawRange::cold(), &[])
        .expect("open")
        .expect("a committed store");
    let (docs, _) = crate::jmap_mbox::render_paged(&store, PageSize::DEFAULT);
    store.close();
    let md = join(&docs[0].sections);
    let step = step_of_store(&db_path_for(&db_path));
    let key = |url: &str| ref_address(&step, REMOTE_MEDIA, url);
    assert!(md.contains(&key(&shield)), "the image names its key:\n{md}");
    assert!(
        md.contains(&key(&pixel)),
        "so does the pixel, not held:\n{md}"
    );
    assert!(
        !md.contains("http://127.0.0.1"),
        "and neither names the sender's host:\n{md}"
    );

    // This test commits without a seal, so it fills the keys as the next
    // `--prepare` would.
    let cas_path = cas_path_for(&db_path_for(&db_path));
    let raw = datalib_etl::doltlite_raw::open_bare(&db_path_for(&db_path))
        .await
        .unwrap();
    let cas = BlobCas::open(&cas_path).await.unwrap();
    let edges = edges_of(&raw).await.unwrap();
    sync_refs(&raw, cas.pool(), &edges, Since::Everything)
        .await
        .unwrap();
    cas.close().await;
    raw.close().await;

    let held = held_refs(
        &cas_path,
        &[(REMOTE_MEDIA, &shield), (REMOTE_MEDIA, &pixel)],
    )
    .await
    .unwrap();
    assert_eq!(
        held,
        [(REMOTE_MEDIA.to_string(), shield.clone())],
        "the image's key resolves, the pixel's does not"
    );
}

/// What the proxy kept of one URL: its row, naming `sha256` under `dir`.
fn kept_one(dir: &std::path::Path, url: &str, sha256: String) -> Kept {
    let row = KeptRow {
        url: url.to_string(),
        sha256,
        content_type: "image/png".into(),
        byte_size: 26,
        fetched_at_utc: "2369-04-12T00:00:00.000000+00:00".into(),
        tz_offset: Some("+00:00".into()),
    };
    Kept {
        dir: dir.to_path_buf(),
        by_url: [(url.to_string(), row)].into(),
    }
}

/// The server's proxy kept an image a person let load before the source
/// fetched remote media itself; the host may have deleted it since. The
/// download takes the kept copy and never asks the host, though the email
/// spells the URL otherwise than the proxy, which keyed it as `url::Url`
/// writes it.
#[tokio::test(flavor = "multi_thread")]
async fn an_image_the_retired_proxy_kept_is_taken_from_its_copy() {
    let (port, shield_hits, _) = stand_in_host().await;
    let written = format!("HTTP://127.0.0.1:{port}/shield.png");
    let shield = format!("http://127.0.0.1:{port}/shield.png");
    let pixel = format!("http://127.0.0.1:{port}/pixel.gif");
    let dir = tempfile::tempdir().unwrap();
    let (_tmp, db_path) = one_email(dir.path(), &written, &pixel).await;
    let kept_dir = tempfile::tempdir().unwrap();
    let sha256 = "5e".repeat(32);
    let as_it_was: &[u8] = b"\x89PNG the shield as it was";
    std::fs::write(kept_dir.path().join(&sha256), as_it_was).unwrap();
    let kept = kept_one(kept_dir.path(), &shield, sha256);

    let allows = vec![allow(AllowScope::Url, &written)];
    assert_eq!(pass_keeping(&db_path, allows, kept).await, (1, 1, 1));
    assert_eq!(
        shield_hits.load(Ordering::SeqCst),
        0,
        "the host is never asked"
    );

    let db = RawDb::open(&db_path).await.unwrap();
    let blake3: Option<String> =
        datalib_sql::test_sql!("SELECT blake3 FROM email_remote_media WHERE name = ?")
            .query_scalar()
            .bind(&written)
            .fetch_one(db.pool())
            .await
            .unwrap();
    let held = db.cas().get(&blake3.expect("held")).await.unwrap();
    db.close().await;
    assert_eq!(held.expect("in the CAS").bytes, as_it_was, "the kept bytes");
}

/// A kept copy that is there but cannot be read is the download's failure,
/// owed again next run, rather than a reason to ask the host.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_copy_that_cannot_be_read_fails_without_asking_the_host() {
    let (port, shield_hits, _) = stand_in_host().await;
    let shield = format!("http://127.0.0.1:{port}/shield.png");
    let pixel = format!("http://127.0.0.1:{port}/pixel.gif");
    let dir = tempfile::tempdir().unwrap();
    let (_tmp, db_path) = one_email(dir.path(), &shield, &pixel).await;
    let kept_dir = tempfile::tempdir().unwrap();
    let sha256 = "5e".repeat(32);
    std::fs::create_dir(kept_dir.path().join(&sha256)).unwrap();
    let kept = kept_one(kept_dir.path(), &shield, sha256);

    let allows = vec![allow(AllowScope::Url, &shield)];
    assert_eq!(pass_keeping(&db_path, allows, kept).await, (1, 1, 0));
    assert_eq!(
        shield_hits.load(Ordering::SeqCst),
        0,
        "the host is not asked"
    );
}

/// A kept row whose file is gone kept nothing, as on a root whose kept
/// files were deleted: the download asks the host, as for any URL it owes.
#[tokio::test(flavor = "multi_thread")]
async fn a_kept_row_whose_file_is_gone_is_fetched_from_its_host() {
    let (port, shield_hits, _) = stand_in_host().await;
    let shield = format!("http://127.0.0.1:{port}/shield.png");
    let pixel = format!("http://127.0.0.1:{port}/pixel.gif");
    let dir = tempfile::tempdir().unwrap();
    let (_tmp, db_path) = one_email(dir.path(), &shield, &pixel).await;
    let kept_dir = tempfile::tempdir().unwrap();
    let kept = kept_one(kept_dir.path(), &shield, "5e".repeat(32));

    let allows = vec![allow(AllowScope::Url, &shield)];
    assert_eq!(pass_keeping(&db_path, allows, kept).await, (1, 1, 1));
    assert_eq!(shield_hits.load(Ordering::SeqCst), 1, "the host is asked");

    let db = RawDb::open(&db_path).await.unwrap();
    let blake3: Option<String> =
        datalib_sql::test_sql!("SELECT blake3 FROM email_remote_media WHERE name = ?")
            .query_scalar()
            .bind(&shield)
            .fetch_one(db.pool())
            .await
            .unwrap();
    let held = db.cas().get(&blake3.expect("held")).await.unwrap();
    db.close().await;
    assert_eq!(held.expect("in the CAS").bytes, SHIELD, "the host's bytes");
}

/// Every batch of the listing costs what the first does. Each one used to
/// start again from the first email and walk past every email already
/// read, so a first sync of a large mailbox took the square of its size.
#[tokio::test(flavor = "multi_thread")]
async fn each_batch_of_the_listing_starts_where_the_last_one_ended() {
    let dir = tempfile::tempdir().unwrap();
    let mbox_path = dir.path().join("many.mbox");
    let messages: String = (0..1200)
        .map(|i| {
            format!(
                "From picard@enterprise.starfleet Mon Jan 05 09:00:00 +0100 2026\n\
                 Message-Id: <log-{i:04}@enterprise.starfleet>\n\
                 From: Jean-Luc Picard <picard@enterprise.starfleet>\n\
                 To: Data <data@enterprise.starfleet>\n\
                 Subject: Captain's log {i}\n\
                 Date: Mon, 5 Jan 2026 09:00:00 +0100\n\
                 Content-Type: text/html; charset=utf-8\n\
                 \n\
                 <p>Stardate {i}.</p>\n\n"
            )
        })
        .collect();
    std::fs::write(&mbox_path, messages).unwrap();
    let (tmp, db_path) = crate::jmap_mbox::fetch_into_tmp(mbox_path).await;

    let recording = datalib_sql_work::record_under(tmp.path());
    let db = RawDb::open(&db_path).await.unwrap();
    let scanned = list(&db, &Progress::noop()).await.unwrap();
    db.close().await;
    let steps: Vec<u64> = recording
        .take()
        .into_iter()
        .filter(|r| r.sql.contains("email.remote_images.list_unread_emls"))
        .map(|r| r.work.vm_steps)
        .collect();

    assert_eq!(scanned, 1200);
    assert_eq!(
        steps.len(),
        7,
        "six batches of 200 and one empty: {steps:?}"
    );
    let (first, last) = (steps[0], steps[5]);
    assert!(
        last < first * 2,
        "the sixth batch walked no more than the first: {steps:?}"
    );
}
