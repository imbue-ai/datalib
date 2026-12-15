//! Fastmail (JMAP): a downloaded `.eml` is stored as a message, whatever
//! type the server answered it with, so a picture inside it can be read
//! back by its part hash; and one an older build stored as text is typed
//! as a message by the raw store's ladder.

use datalib_etl::doltlite_raw as dr;
use datalib_etl_email::ingest::db::{write_eml_edges_in_tx, RawDb};
use datalib_etl_email::ingest::schema_raw::EmlBlobRow;
use datalib_sql::test_sql;
use serde_json::json;

use crate::jmap_tape::{eml_answer, Account, Tape, HOST};
use crate::support::Mirror;

/// A PNG's signature and header, 64 by 64, and the same in base64.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x40\0\0\0\x40\x08\x02\0\0\0";
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAA=";

fn with_a_picture() -> Vec<u8> {
    format!(
        "Message-ID: <M1@enterprise.starfleet>\r\n\
         Date: Tue, 1 Sep 2026 10:00:00 +0000\r\n\
         From: data@enterprise.starfleet\r\n\
         Subject: Spot\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\
         \r\n\
         --b\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\
         \r\n\
         A portrait of Spot.\r\n\
         --b\r\n\
         Content-Type: image/png; name=\"spot.png\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         \r\n\
         {PNG_BASE64}\r\n\
         --b--\r\n"
    )
    .into_bytes()
}

/// Fastmail answers a `.eml` download `text/plain; charset=utf-8`. The
/// download once stored that type, and the blob store reads a part only
/// from a row typed as a message, so no picture in a Fastmail mailbox
/// could be read back (embed_images reported every one missing).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_picture_in_a_fastmail_eml_is_read_back_by_its_part_hash() {
    let m = Mirror::new();
    let tape = Tape::new(&m.playback);
    let a = Account::new(&[("MB1", "Inbox")], &[("M1", &["MB1"])]);
    tape.serve(&a);
    tape.blob("M1", eml_answer(with_a_picture()));
    m.sync(json!({ "jmap": { "hostname": HOST } }))
        .await
        .expect("sync");

    let part = blake3::hash(PNG).to_hex().to_string();
    let message = datalib_blob_store::read_ref(&m.cas_path(), "email_blobs", "BM1", None)
        .await
        .unwrap()
        .expect("the .eml is held under its blob id");
    assert_eq!(message.content_type.as_deref(), Some("message/rfc822"));
    let picture = datalib_blob_store::read_ref(&m.cas_path(), "email_blobs", "BM1", Some(&part))
        .await
        .unwrap()
        .expect("the picture inside the .eml");
    assert_eq!(picture.bytes, PNG);
    assert_eq!(picture.content_type.as_deref(), Some("image/png"));
}

/// What a JMAP download stored before: an `.eml` typed `text/plain`. The
/// raw store's eighteenth rung types every `.eml` an edge names as a
/// message, and nothing else, so its picture is read without a download.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ladder_types_an_eml_stored_as_text_as_a_message() {
    const AS_FASTMAIL_SENT_IT: &str = "text/plain; charset=utf-8";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("entities.doltlite_db");
    let cas_path = datalib_etl::blob_cas::cas_path_for(&path);
    let db = RawDb::open(&path).await.unwrap();
    let eml = db
        .cas()
        .put(&with_a_picture(), Some(AS_FASTMAIL_SENT_IT))
        .await
        .unwrap();
    let note = db
        .cas()
        .put(b"Captain's log, supplemental.", Some(AS_FASTMAIL_SENT_IT))
        .await
        .unwrap();
    let mut edge = EmlBlobRow::new("M1", "BM1");
    edge.blake3 = Some(eml.clone());
    let mut tx = db.pool().begin().await.unwrap();
    write_eml_edges_in_tx(&mut tx, &[edge]).await.unwrap();
    tx.commit().await.unwrap();
    test_sql!("UPDATE _datalib_meta SET value = '17' WHERE key = 'schema_version'")
        .query()
        .execute(db.pool())
        .await
        .unwrap();
    dr::commit_run(db.pool(), "a JMAP download stored a .eml as text")
        .await
        .unwrap();
    db.close().await;
    let part = blake3::hash(PNG).to_hex().to_string();
    assert_eq!(
        datalib_blob_store::read_part(&cas_path, &eml, &part)
            .await
            .unwrap(),
        None,
        "typed as text, the .eml is not taken apart"
    );

    RawDb::open(&path)
        .await
        .expect("the eighteenth rung carries it")
        .close()
        .await;

    let picture = datalib_blob_store::read_part(&cas_path, &eml, &part)
        .await
        .unwrap()
        .expect("the picture inside the .eml");
    assert_eq!(picture.bytes, PNG);
    let note = datalib_blob_store::read(&cas_path, &note).await.unwrap();
    assert_eq!(
        note.and_then(|n| n.content_type).as_deref(),
        Some(AS_FASTMAIL_SENT_IT),
        "a blob no .eml edge names keeps its type"
    );
}
