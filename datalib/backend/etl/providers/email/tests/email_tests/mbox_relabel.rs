//! A relabeled mbox message: Gmail writes its labels into the `.eml`
//! (`X-Gmail-Labels`), so the same email comes back with other bytes. The
//! email keeps one `.eml` edge, the new one, and its remote images are
//! read once more and then left alone.

use std::path::Path;
use std::time::Duration;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_email::ingest::db::RawDb;
use datalib_etl_email::ingest::mbox;
use datalib_etl_email::ingest::remote_images::list;
use datalib_sql::test_sql;

const EMAIL_ID: &str = "19b8d627a801a2b0";

fn one_message(labels: &str) -> String {
    format!(
        "From 1853466712473707184@xxx Mon Jan 05 09:00:00 +0000 2026\n\
         X-GM-THRID: 1853466712473707184\n\
         X-Gmail-Labels: {labels}\n\
         Message-Id: <shield-001@enterprise.starfleet>\n\
         From: Jean-Luc Picard <picard@enterprise.starfleet>\n\
         To: Geordi La Forge <laforge@enterprise.starfleet>\n\
         Subject: The new shield\n\
         Date: Mon, 5 Jan 2026 09:00:00 +0000\n\
         Content-Type: text/html; charset=utf-8\n\
         \n\
         <p>Make it so.</p><img src=\"https://starfleet.example/shield.png\">\n"
    )
}

/// One mbox run into the store at `db_path`, committed, then the remote
/// image listing the processor runs after it, which must end.
async fn sync(db_path: &Path, mbox_path: &Path) -> usize {
    let db = RawDb::open(db_path).await.unwrap();
    mbox::fetch(mbox::FetchOptions {
        input_path: mbox_path.to_path_buf(),
        account_config: mbox::MboxAccountConfig {
            account_id: Some("enterprise".to_string()),
            ..Default::default()
        },
        ..mbox::FetchOptions::new(db.clone())
    })
    .await
    .expect("mbox fetch");
    let scanned = tokio::time::timeout(Duration::from_secs(60), list(&db))
        .await
        .expect("listing the remote images ends")
        .unwrap();
    datalib_etl::doltlite_raw::commit_run(db.pool(), "test: mbox fetch")
        .await
        .unwrap();
    db.commit_all("test").await.unwrap();
    db.close().await;
    scanned
}

async fn edges_of_the_email(db_path: &Path) -> (Vec<(String, Option<String>)>, i64) {
    let db = RawDb::open(db_path).await.unwrap();
    let edges: Vec<(String, Option<String>)> =
        test_sql!("SELECT id, blake3 FROM email_blobs WHERE email_id = ? ORDER BY id")
            .query_as()
            .bind(EMAIL_ID)
            .fetch_all(db.pool())
            .await
            .unwrap();
    let stamps: i64 =
        test_sql!("SELECT count(*) FROM email_blobs_bookkeeping WHERE id LIKE ? || '#%'")
            .query_scalar()
            .bind(EMAIL_ID)
            .fetch_one(db.pool())
            .await
            .unwrap();
    db.close().await;
    (edges, stamps)
}

/// Guards the second `.eml` edge a relabel left behind: every reader that
/// did not join `emails` saw both, and the remote-image listing read the
/// old `.eml` and the new one in turn without end.
#[tokio::test(flavor = "multi_thread")]
async fn a_relabeled_mbox_message_keeps_one_eml_edge() {
    let dir = tempfile::tempdir().unwrap();
    let mbox_path = dir.path().join("one.mbox");
    let db_path = dir.path().join("e.doltlite_db");

    std::fs::write(&mbox_path, one_message("Inbox")).unwrap();
    assert_eq!(sync(&db_path, &mbox_path).await, 1);
    let (before, _) = edges_of_the_email(&db_path).await;
    assert_eq!(before.len(), 1, "{before:?}");

    std::fs::write(&mbox_path, one_message("Inbox,Starred")).unwrap();
    assert_eq!(
        sync(&db_path, &mbox_path).await,
        1,
        "the new .eml is read once"
    );
    let (after, stamps) = edges_of_the_email(&db_path).await;
    assert_eq!(after.len(), 1, "one edge, the new one: {after:?}");
    assert_ne!(after[0], before[0], "the edge names the new bytes");
    assert!(after[0].1.is_some(), "and holds them: {after:?}");
    assert_eq!(stamps, 1, "the old edge's sidecar row went with it");

    assert_eq!(
        sync(&db_path, &mbox_path).await,
        0,
        "an unchanged mbox reads nothing again"
    );
}
