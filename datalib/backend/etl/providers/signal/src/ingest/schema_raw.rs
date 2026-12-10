//! Raw-store schema for the Signal provider.

use datalib_etl::account::{self, AccountRow};
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl::read_marks::ReadMarkRow;
use datalib_etl_macros::{CasEdgeRow, WirePayloadRow};
use datalib_sql::{sql, sql_id, Sql};

/// Names of the entity tables, in the order they should be iterated
/// for full-table operations (truncate, full-DDL composition, etc.).
pub const DATA_TABLES: &[&str] = &[
    account::TABLE,
    "recipients",
    "chats",
    "chat_items",
    "chat_item_attachments",
];

/// `recipients` — one row per Signal recipient (peer / group), keyed by
/// [`keys::recipient_key`](super::keys::recipient_key). The payload is
/// the frame as the backup wrote it, its own numbering included.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "recipients")]
pub struct RecipientRow {
    pub id_and_payload: WirePayload,
    /// The name the backup gives a contact or a group; none for the
    /// account itself, whose key is [`keys::ACCOUNT`](super::keys::ACCOUNT).
    pub display_name: Option<String>,
    /// A contact's number, `+` and its digits, when the backup has one.
    pub phone: Option<String>,
}

/// `chats` — one row per Signal chat (DM or group thread), keyed like
/// its recipient.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "chats")]
pub struct ChatRow {
    pub id_and_payload: WirePayload,
    pub recipient_id: String,
}

/// `chat_items` — one row per Signal message / call / system event
/// inside a chat.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "chat_items")]
pub struct ChatItemRow {
    pub id_and_payload: WirePayload,
    pub chat_id: String,
    pub author_id: String,
    pub date_sent: i64,
}

/// Index on `chat_items(chat_id, date_sent)` — supports the
/// "all messages in a chat, ordered by time" query that render
/// uses to materialize one document per chat.
pub const CHAT_ITEMS_BY_CHAT_INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS chat_items_by_chat ON chat_items(chat_id, date_sent)";

/// `chat_item_attachments` — one attachment slot of a chat item:
/// `owner_id` is the `chat_items.id`, `name` Signal's `media_name`.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "chat_item_attachments")]
pub struct ChatItemAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

/// Signal-specific PK recipe: `"{chat_item_id}#{slot}"`. The trait's
/// default `pk_recipe` doesn't apply here (see the type-level
/// doc-comment).
pub fn chat_item_attachment_id_recipe(chat_item_id: &str, slot: usize) -> String {
    format!("{chat_item_id}#{slot}")
}

/// `ingested_backups` — Signal's resume cursor, one row per snapshot already
/// processed.
///
/// Walking every frame in `main` is idempotent, but still decrypts and decodes
/// tens of MB of protobuf for nothing. This lets fetch short-circuit before
/// any of that work.
///
/// PK choice: `fingerprint`, the blake3 of each of `metadata`, `main` and
/// `files`, joined with `:` in that order and read through the host-wide
/// cache, so an unchanged
/// snapshot costs three `stat()`s and no reads. `blake3` is the digest of the
/// three concatenated, computed only once the skip misses and kept purely so
/// someone inspecting the table can verify which bytes these were — never read
/// on the hot path. `snapshot_dir` and `size_bytes` are informational.
///
/// A row exists only once ingestion finished successfully; a reset
/// empties the table so the next run re-processes even a snapshot
/// already seen.
pub const INGESTED_BACKUPS_DDL: &str = "CREATE TABLE IF NOT EXISTS ingested_backups (
    fingerprint TEXT PRIMARY KEY,
    blake3 TEXT NOT NULL,
    snapshot_dir TEXT NULL,
    size_bytes INTEGER NULL,
    ingested_at_utc TEXT NOT NULL,
    tz_offset TEXT NULL
)";

/// Documentation-only: the recipe for [`INGESTED_BACKUPS_DDL`]'s
/// forensic `blake3` column. Kept as a const string rather than a
/// function because the actual hashing happens in `ingest/mod.rs`
/// with streaming I/O — the recipe is a one-line invariant rather
/// than a callable helper.
pub const SNAPSHOT_BLAKE3_RECIPE_DOC: &str =
    "blake3.hex(snapshot_dir/metadata || snapshot_dir/main || snapshot_dir/files)";

/// A content fingerprint for one Signal snapshot: the blake3 of each of its
/// three files, joined in `(metadata, main, files)` order.
///
/// The digests come from this host's shared fingerprint cache, so a snapshot
/// another scan already walked costs three stat calls.
///
/// Errors if any of the three is missing or unreadable — the same condition
/// that would later fail the decrypt pass, so failing fast here is correct.
pub async fn snapshot_fingerprint(
    cache: &datalib_etl_files::fingerprint_cache::FingerprintCache,
    snapshot_dir: &std::path::Path,
) -> anyhow::Result<String> {
    use anyhow::Context;
    const PARTS: [&str; 3] = ["metadata", "main", "files"];
    for name in PARTS {
        datalib_etl_files::export_files::refuse_links_below(snapshot_dir, name)?;
    }

    let scan = datalib_etl_files::file_changes_scan::scan(
        cache,
        snapshot_dir,
        &datalib_etl_files::file_changes_scan::ScanOptions::default(),
        |p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| PARTS.contains(&n))
        },
    )
    .await
    .with_context(|| format!("scan snapshot {}", snapshot_dir.display()))?;

    let mut parts = Vec::with_capacity(PARTS.len());
    for name in PARTS {
        let f = scan
            .files
            .iter()
            .find(|f| f.rel == name)
            .with_context(|| format!("snapshot {} has no {name}", snapshot_dir.display()))?;
        parts.push(datalib_etl_files::fswalk::to_hex(&f.blake3));
    }
    Ok(parts.join(":"))
}

/// Recipe for the synthesized [`ChatItemRow`] primary key, over the
/// chat's and the author's [`keys`](super::keys), never the backup's own
/// numbers for them.
pub fn chat_item_id_recipe(chat_id: &str, author_id: &str, date_sent: i64) -> String {
    format!("{chat_id}#{author_id}#{date_sent}")
}

/// Where an incoming message's read flag sat in its stored frame.
const READ_IN_FRAME: &str = "$.directional_details.Incoming.read";

/// The raw store's migration ladder (etl/README.md §"The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "an incoming message's read flag moves to read_marks",
        apply: |conn| Box::pin(move_read_flags_to_read_marks(conn)),
    },
    Migration {
        version: 2,
        name: "chats lose their recipient index, which nothing reads",
        apply: |conn| {
            Box::pin(async move {
                sql!(
                    "signal.migrate_drop_chats_by_recipient",
                    "DROP INDEX IF EXISTS chats_by_recipient"
                )
                .query()
                .execute(&mut *conn)
                .await?;
                Ok(())
            })
        },
    },
    Migration {
        version: 3,
        name: "ingested_backups.total_byte_size is size_bytes",
        apply: |conn| {
            Box::pin(dr::rename_columns(
                conn,
                "ingested_backups",
                &[("total_byte_size", "size_bytes")],
            ))
        },
    },
    Migration {
        version: 4,
        name: "recipients.identifier is phone, and the account has no made-up name",
        apply: |conn| Box::pin(identifier_to_phone(conn)),
    },
];

/// Rung 4. `identifier` held `+` and a number, a bare ACI or PNI in hex,
/// or `me` for the account, whose key says so already; the ACI and PNI
/// are in the payload, which keeps the frame whole.
const RECIPIENT_COLUMNS: [dr::Statement; 3] = [
    dr::Statement {
        what: "adding recipients.phone",
        sql: "ALTER TABLE recipients ADD COLUMN phone TEXT NULL",
    },
    dr::Statement {
        what: "filling phone from identifier, and clearing the account's name",
        sql: "UPDATE recipients
                 SET phone = CASE WHEN identifier LIKE '+%' THEN identifier END,
                     display_name = CASE WHEN identifier IS 'me' THEN NULL ELSE display_name END",
    },
    dr::Statement {
        what: "dropping recipients.identifier",
        sql: "ALTER TABLE recipients DROP COLUMN identifier",
    },
];

/// Rung 4, on a store that still has `identifier`; a store made in this
/// shape has `phone` already.
async fn identifier_to_phone(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    let has_identifier: bool = sql!(
        "signal.rung_phone.has_identifier",
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('recipients') WHERE name = 'identifier')"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if has_identifier {
        dr::run_statements(conn, &RECIPIENT_COLUMNS).await?;
    }
    Ok(())
}

/// The table is created here rather than by the DDL, which would leave
/// it empty until the next backup that changes.
async fn move_read_flags_to_read_marks(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    for ddl in ReadMarkRow::all_ddl() {
        // Audited: the DDL is the derive's, from a `&'static` table name.
        Sql::dynamic(sql_id!("signal.rung_read_marks.create_read_marks"), ddl)
            .query()
            .execute(&mut *conn)
            .await?;
    }
    let holds_items: i64 = sql!(
        "signal.rung_read_marks.find_chat_items_table",
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'chat_items'"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await?;
    if holds_items == 0 {
        return Ok(());
    }
    sql!(
        "signal.rung_read_marks.copy_read_flags",
        "INSERT INTO read_marks (id, read_through, read) \
         SELECT id, NULL, json_extract(payload, ?1) FROM chat_items \
         WHERE json_type(payload, ?1) IN ('true', 'false')"
    )
    .query()
    .bind(READ_IN_FRAME)
    .execute(&mut *conn)
    .await?;
    // Through text and back, so the stored bytes are the ones this
    // build's ingest writes for the same frame and the next backup
    // changes nothing.
    sql!(
        "signal.rung_read_marks.strip_read_flags",
        "UPDATE chat_items SET payload = jsonb(json_remove(json(payload), ?1)) \
         WHERE json_type(payload, ?1) IS NOT NULL"
    )
    .query()
    .bind(READ_IN_FRAME)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Compose the full DDL list passed to
/// [`datalib_etl::doltlite_raw::open`]: every entity table DDL,
/// each entity's CREATE-INDEX statements, and the paired
/// `<table>_bookkeeping` DDL produced by the shared layer.
pub fn full_ddl() -> Vec<String> {
    let mut out: Vec<String> = vec![
        AccountRow::ddl(),
        RecipientRow::ddl(),
        ChatRow::ddl(),
        ChatItemRow::ddl(),
        CHAT_ITEMS_BY_CHAT_INDEX_DDL.to_string(),
        // Resume cursor — see INGESTED_BACKUPS_DDL. Not in
        // DATA_TABLES because it has no upstream-id / bookkeeping
        // shape.
        INGESTED_BACKUPS_DDL.to_string(),
    ];
    out.extend(ChatItemAttachmentRow::all_ddl());
    out.extend(ReadMarkRow::all_ddl());
    for table in DATA_TABLES {
        out.push(dr::bookkeeping_ddl_for(table));
    }
    out
}
