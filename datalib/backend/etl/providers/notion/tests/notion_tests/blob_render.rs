//! A page links an upload by its key in the blob store, and the key names
//! the bytes the store holds.

use datalib_etl::blob_cas::{self, BlobCas, CasEdgeRow as _, Since};
use datalib_etl::doltlite_raw;
use datalib_etl_notion::ingest::db::{PageMarkdownUpsert, PageUpsert, RawDb};
use datalib_etl_notion::ingest::schema_raw::NotionAttachmentRow;
use tempfile::tempdir;

use crate::support::*;

const SLOT: &str = "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/9c/viewscreen.png";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_upload_is_linked_by_its_key_which_resolves() {
    let d = tempdir().unwrap();
    let store = d.path().join("s.doltlite_db");
    let db = RawDb::open(&store).await.unwrap();
    let now = datalib_time::IsoOffsetTimestamp::now_local();
    let page = PageUpsert::from_object(&page(BRIDGE, EDITED)).unwrap();
    // As the fetcher stores it: the body with its link already the
    // unsigned slot, and the slot listed as an attachment.
    let body = PageMarkdownUpsert {
        id: BRIDGE.into(),
        markdown: format!("![main viewer]({SLOT})\n"),
        ..Default::default()
    };
    let bytes = b"\x89PNG\r\n\x1a\nviewscreen";
    let blake3 = db.cas().put(bytes, Some("image/png")).await.unwrap();
    let edge = NotionAttachmentRow::pk_recipe(BRIDGE, SLOT);
    let mut tx = db.pool().begin().await.unwrap();
    db.store_pages(&mut tx, &[page], &now).await.unwrap();
    let slots = [SLOT.to_string()];
    db.store_body(&mut tx, &body, &slots, true).await.unwrap();
    db.store_blob(&mut tx, &edge, &blake3).await.unwrap();
    tx.commit().await.unwrap();
    doltlite_raw::commit_run(db.pool(), "test").await.unwrap();
    db.close().await;

    let made = rendered(&store).await;
    let md = &made.pages[&page_uuid(BRIDGE)];
    let key = datalib_blob_store::ref_address("notion/ingest", "notion_attachments", SLOT);
    assert!(md.contains(&format!("![main viewer]({key})")), "{md}");
    assert!(!md.contains(SLOT), "not at the upstream slot: {md}");

    // This fixture commits without a seal, so it fills the keys as the
    // next `--prepare` would.
    let raw = doltlite_raw::open_bare(&store).await.unwrap();
    let cas_path = blob_cas::cas_path_for(&store);
    let cas = BlobCas::open(&cas_path).await.unwrap();
    let edges = blob_cas::edges_of(&raw).await.unwrap();
    let synced = blob_cas::sync_refs(&raw, cas.pool(), &edges, Since::Everything).await;
    synced.unwrap();
    cas.close().await;
    raw.close().await;
    let held = datalib_blob_store::read_ref(&cas_path, "notion_attachments", SLOT, None).await;
    let held = held.unwrap().expect("the key resolves");
    assert_eq!(blob_cas::blake3_hex(&held.bytes), blake3);
}
