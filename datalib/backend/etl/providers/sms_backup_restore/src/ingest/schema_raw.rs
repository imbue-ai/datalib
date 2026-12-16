//! Raw-store schema for the "SMS Backup & Restore" provider.

use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl::read_marks::ReadMarkRow;
use datalib_etl_macros::{CasEdgeRow, WirePayloadRow};
use datalib_sql::{sql, sql_id, Sql};
use uuid::Uuid;

/// Entity tables — each gets a paired `<table>_bookkeeping` sidecar.
pub const DATA_TABLES: &[&str] = &["sms_messages", "sms_calls"];

/// Per-provider CAS edge tables. A reset empties them with every other
/// table of the store (`doltlite_raw::reset_store`); the blob bytes are
/// in `blobs.sqlite` beside it, which a reset does not touch.
pub const EDGE_TABLES: &[&str] = &["sms_attachments"];

/// The prefix of every file-cursor scope this provider owns
/// (`ingest::SCOPE`).
pub const CURSOR_SCOPE_PREFIX: &str = "sms_backup_restore/";

fn sms_ns() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"sms-backup-restore.datalib")
}

pub fn ns_id(recipe: &str) -> String {
    Uuid::new_v5(&sms_ns(), recipe.as_bytes())
        .as_hyphenated()
        .to_string()
}

/// The first 8 hex characters of the blake3 of `s`: what tells apart two
/// messages a recipe's other parts leave alike.
pub fn hash8(s: &str) -> String {
    blake3::hash(s.as_bytes()).to_hex()[..8].to_string()
}

/// `sms_messages` — one row per text (`<sms>`) or multimedia (`<mms>`)
/// message. Promoted columns drive the render-side grouping/sorting
/// without cracking the JSON.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "sms_messages")]
pub struct SmsMessageRow {
    pub id_and_payload: WirePayload,
    /// Channel key — the normalized other-party phone number. A group
    /// MMS's `~`-joined address normalizes to every member's digits run
    /// together.
    pub conversation_key: Option<String>,
    /// RFC3339 (millis) event time, for sorting.
    pub occurred_at: Option<String>,
    /// `sms|mms`.
    pub kind: Option<String>,
    /// `inbox|sent` (direction).
    pub box_kind: Option<String>,
}

/// `sms_calls` — one row per phone call.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "sms_calls")]
pub struct SmsCallRow {
    pub id_and_payload: WirePayload,
    /// Channel key — the normalized other-party phone number; calls and
    /// texts with the same contact share a conversation.
    pub conversation_key: Option<String>,
    /// RFC3339 (millis) event time.
    pub occurred_at: Option<String>,
    /// `incoming|outgoing|missed|voicemail|rejected|blocked`.
    pub call_type: Option<String>,
}

/// `sms_attachments` — per-provider CAS edge for MMS part blobs.
/// `owner_id` is the message's id and `name` `{message_id}/{partname}`.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "sms_attachments")]
pub struct SmsAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "a message's read flag moves to read_marks",
        apply: |conn| Box::pin(move_read_flags_to_read_marks(conn)),
    },
    Migration {
        version: 2,
        name: "every backup is read again: a message's id hashes its text with blake3",
        apply: |conn| Box::pin(read_every_backup_again(conn)),
    },
    Migration {
        version: 3,
        name: "a message's or a call's time is occurred_at",
        apply: |conn| {
            Box::pin(async move {
                for table in ["sms_messages", "sms_calls"] {
                    dr::rename_columns(conn, table, &[("when_ts", "occurred_at")]).await?;
                }
                Ok(())
            })
        },
    },
    Migration {
        version: 4,
        name: "a message the person sent has no read mark",
        apply: |conn| Box::pin(dr::run_statements(conn, &NO_MARK_ON_SENT)),
    },
];

/// Rung 4.
const NO_MARK_ON_SENT: [dr::Statement; 1] = [dr::Statement {
    what: "deleting the read marks of sent messages",
    sql: "DELETE FROM read_marks \
          WHERE id IN (SELECT id FROM sms_messages WHERE box_kind = 'sent')",
}];

/// The store holds what the backups hold and nothing more, so the next
/// sync reading every file writes each message under its new id and
/// deletes it under the old one. Deleting the file stamps is what makes
/// it read every file.
async fn read_every_backup_again(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    let has_stamps: bool = sql!(
        "sms_backup_restore.rung_blake3_ids.has_ingested_files",
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ingested_files')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if has_stamps {
        sql!(
            "sms_backup_restore.rung_blake3_ids.forget_file_stamps",
            "DELETE FROM ingested_files WHERE scope LIKE 'sms_backup_restore/%'"
        )
        .query()
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// The table is created here rather than by the DDL, which would clear
/// the file cursors and leave it empty until every backup changed.
async fn move_read_flags_to_read_marks(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    for ddl in ReadMarkRow::all_ddl() {
        // Audited: the DDL is the derive's, from a `&'static` table name.
        Sql::dynamic(
            sql_id!("sms_backup_restore.rung_read_marks.create_read_marks"),
            ddl,
        )
        .query()
        .execute(&mut *conn)
        .await?;
    }
    let holds_messages: i64 = sql!(
        "sms_backup_restore.rung_read_marks.find_messages_table",
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'sms_messages'"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if holds_messages == 0 {
        return Ok(());
    }
    // `json_type` is SQL NULL where the key is absent and 'null' where
    // the backup said nothing; neither is a mark.
    sql!(
        "sms_backup_restore.rung_read_marks.copy_read_flags",
        "INSERT INTO read_marks (id, read_through, read) \
         SELECT id, NULL, json_extract(payload, '$.read') FROM sms_messages \
         WHERE json_type(payload, '$.read') IN ('true', 'false')"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    // Through text and back, so the stored bytes are the ones this
    // build's ingest writes for the same message and its next read
    // changes nothing.
    sql!(
        "sms_backup_restore.rung_read_marks.strip_read_flags",
        "UPDATE sms_messages SET payload = jsonb(json_remove(json(payload), '$.read')) \
         WHERE json_type(payload, '$.read') IS NOT NULL"
    )
    .query()
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub fn full_ddl() -> Vec<String> {
    use datalib_etl::blob_cas::CasEdgeRow as _;
    use datalib_etl::doltlite_raw::bookkeeping_ddl_for;
    let mut out: Vec<String> = vec![
        SmsMessageRow::ddl(),
        SmsCallRow::ddl(),
        datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string(),
    ];
    out.extend(SmsAttachmentRow::all_ddl());
    out.extend(ReadMarkRow::all_ddl());
    for table in DATA_TABLES.iter().chain(EDGE_TABLES.iter()) {
        out.push(bookkeeping_ddl_for(table));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ns_id_is_stable_and_distinct() {
        let a = ns_id("sms:+1555:1778277131098:1:abcd1234");
        assert_eq!(a, ns_id("sms:+1555:1778277131098:1:abcd1234"));
        assert_eq!(a.len(), 36);
        assert_ne!(a, ns_id("sms:+1555:1778277131099:1:abcd1234"));
    }

    #[test]
    fn hash8_is_the_first_8_hex_of_blake3() {
        assert_eq!(hash8(""), "af1349b9");
    }

    #[test]
    fn full_ddl_covers_every_table() {
        let blob = full_ddl().join("\n");
        for t in DATA_TABLES.iter().chain(EDGE_TABLES.iter()) {
            assert!(blob.contains(t), "missing DDL for {t}");
            assert!(
                blob.contains(&format!("{t}_bookkeeping")),
                "missing bookkeeping DDL for {t}",
            );
        }
        assert!(blob.contains("ingested_files"));
        assert!(blob.contains("read_marks"));
    }
}
