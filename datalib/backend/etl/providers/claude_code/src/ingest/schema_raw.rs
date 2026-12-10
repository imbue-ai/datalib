//! Raw-store schema for the `claude_code` provider: one row per
//! transcript file and one per record in it. Neither table has a
//! bookkeeping sidecar: a live session's file is re-read whole on every
//! sync, and stamping thousands of unchanged rows each time would churn
//! the store for nothing (the same call `airvisual` and `file_inventory` made).

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{self as dr, Migration, WirePayload, WirePayloadRow};
use datalib_etl_agent_sessions::{move_stored_images, ImageRung, RecordBlobRow};
use datalib_etl_macros::WirePayloadRow;
use datalib_sql::sql;

use super::images;

pub use datalib_etl_agent_sessions::DATA_TABLES;

/// The one file-cursor scope this provider owns.
pub const CURSOR_SCOPE: &str = "claude_code/sessions";
pub const CURSOR_SCOPE_PREFIX: &str = "claude_code/";

/// `transcripts` — one row per `.jsonl` file: a session, or one of its
/// subagents. The id is the session id Claude Code minted, or
/// `<session_id>#<agent_id>` for a subagent, whose records carry the
/// parent's `sessionId` and their own `agentId`. The payload is what
/// the file says about itself as a whole: the title records, the
/// cloud-session link, the PR links, the versions and models seen.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "transcripts")]
pub struct TranscriptRow {
    pub id_and_payload: WirePayload,
    pub session_id: String,
    pub agent_id: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub title: Option<String>,
    /// First and last record timestamps, as Claude Code wrote them
    /// (RFC 3339, UTC).
    pub started_at: Option<String>,
    pub updated_at: Option<String>,
    /// Path relative to the scanned root, so a reader can find the file.
    pub rel_path: String,
}

/// `records` — one row per content-bearing line of a transcript, its id
/// the `uuid` Claude Code gave it. The payload is the line as written.
/// Only `user`, `assistant` and `system` records land here; the rest are
/// bookkeeping and fold into the transcript row.
///
/// `transcript_id` is the one promoted column: the writer composes it
/// (`<session_id>#<agent_id>` for a subagent) and the render's diff
/// groups its render units by it. It leads the key, so a transcript's
/// records are one range of the store, read together rather than by
/// one random read each.
/// Everything else a reader wants — `sessionId`, `type`, `timestamp`,
/// `parentUuid`, `isSidechain` — is in the payload; query it as
/// `payload->>'$.type'`.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "records", cluster_by = "transcript_id")]
pub struct RecordRow {
    pub id_and_payload: WirePayload,
    pub transcript_id: String,
}

pub fn full_ddl() -> Vec<String> {
    let mut ddl = datalib_etl_agent_sessions::raw_ddl(
        TranscriptRow::ddl(),
        RecordRow::ddl(),
        RecordRow::index_ddls(),
    );
    ddl.extend(RecordBlobRow::all_ddl());
    ddl
}

/// The store's rungs (`datalib/backend/etl/README.md` § "The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "records are keyed by their transcript",
        apply: |conn| {
            Box::pin(async move { dr::run_statements(&mut *conn, &RECORDS_BY_TRANSCRIPT).await })
        },
    },
    Migration {
        version: 2,
        name: "a record's images move to the blob store",
        apply: |conn| Box::pin(move_stored_images(conn, &IMAGE_RUNG)),
    },
    Migration {
        version: 3,
        name: "the remote media each transcript's records load",
        apply: |conn| Box::pin(datalib_etl_agent_sessions::remote_media::list_stored(conn)),
    },
];

/// Where a record's images are, for rung 2. `"base64"` unescaped is a
/// key or a value of the JSON itself: a message that says the word has
/// it escaped in its text.
static IMAGE_RUNG: ImageRung = ImageRung {
    marker: "\"base64\"",
    load_records: sql!(
        "claude_code.rung_images.load_records_by_id",
        "SELECT transcript_id, id, json(payload) FROM records INDEXED BY records_by_id
          WHERE id IN (SELECT value FROM json_each(?))"
    ),
    rewrite_record: sql!(
        "claude_code.rung_images.rewrite_record",
        "UPDATE records INDEXED BY records_by_id SET payload = jsonb(?) WHERE id = ?"
    ),
    move_out: images::move_out,
};

/// The records go into a table keyed `(transcript_id, id)` as
/// [`RecordRow`] declares it, then take the old one's name. The rows
/// are copied in key order, so the new tree is written front to back.
const RECORDS_BY_TRANSCRIPT: [dr::Statement; 6] = [
    dr::Statement {
        what: "a records table keyed by transcript",
        sql: "CREATE TABLE records_by_transcript (
    id             TEXT NOT NULL,
    payload        BLOB NULL,
    transcript_id  TEXT NOT NULL,
    PRIMARY KEY (transcript_id, id)
)",
    },
    dr::Statement {
        what: "copying every record into it",
        sql: "INSERT INTO records_by_transcript (id, payload, transcript_id)
     SELECT id, payload, transcript_id FROM records ORDER BY transcript_id, id",
    },
    dr::Statement {
        what: "dropping the old transcript index",
        sql: "DROP INDEX IF EXISTS records_transcript",
    },
    dr::Statement {
        what: "dropping the old records table",
        sql: "DROP TABLE records",
    },
    dr::Statement {
        what: "naming the new table records",
        sql: "ALTER TABLE records_by_transcript RENAME TO records",
    },
    dr::Statement {
        what: "indexing the records by id",
        sql: "CREATE UNIQUE INDEX IF NOT EXISTS records_by_id ON records (id)",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_ddl_covers_every_table_and_a_sidecar_only_for_remote_media() {
        let blob = full_ddl().join("\n");
        for t in DATA_TABLES {
            assert!(blob.contains(t), "missing DDL for {t}");
        }
        assert!(
            !blob
                .replace("record_remote_media_bookkeeping", "")
                .contains("_bookkeeping"),
            "a local file keeps no sidecar; a remote image fetched does"
        );
        assert!(blob.contains("ingested_files"));
    }
}
