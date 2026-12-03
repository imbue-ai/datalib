//! Raw-store schema for the `codex` provider: one row per rollout file
//! and one per line in it. Neither table has a bookkeeping sidecar: a
//! live thread's file is re-read whole on every sync, and stamping
//! thousands of unchanged rows each time would churn the store for
//! nothing (the same call `claude_code` made).

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::{Migration, WirePayload, WirePayloadRow};
use datalib_etl_agent_sessions::{move_stored_images, ImageRung, RecordBlobRow};
use datalib_etl_macros::WirePayloadRow;
use datalib_sql::sql;

use super::images;

pub use datalib_etl_agent_sessions::DATA_TABLES;

/// The file-cursor scopes this provider owns: one per directory under
/// the Codex home that holds rollouts.
pub const CURSOR_SCOPE_PREFIX: &str = "codex/";

pub fn cursor_scope(dir: &str) -> String {
    format!("{CURSOR_SCOPE_PREFIX}{dir}")
}

/// `transcripts` — one row per rollout file, which is one thread: a
/// session, or a sub-agent thread Codex spawned from one. The id is the
/// thread id Codex minted (a UUIDv7). The payload is what the file says
/// about itself as a whole: where it ran, which models spoke, the
/// parent thread, the counts by line type.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "transcripts")]
pub struct TranscriptRow {
    pub id_and_payload: WirePayload,
    /// The thread this one was spawned from, for a sub-agent thread.
    pub parent_thread_id: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub title: Option<String>,
    /// First and last line timestamps, as Codex wrote them (RFC 3339,
    /// UTC).
    pub started_at: Option<String>,
    pub updated_at: Option<String>,
    /// Path relative to the Codex home, so a reader can find the file.
    pub rel_path: String,
}

/// `records` — one row per line of a rollout, keyed `<thread_id>#<line>`
/// because Codex gives a line no id of its own; a rollout only ever
/// grows, so a line's number is as stable as its content. The payload
/// is the line as written: `session_meta`, `turn_context`,
/// `response_item`, `event_msg`, `compacted`. Query the type as
/// `payload->>'$.type'` and the item's as `payload->>'$.payload.type'`.
///
/// `transcript_id` and `line_no` are the promoted columns: the render's
/// diff groups its render units by the first and orders on the second.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "records")]
pub struct RecordRow {
    pub id_and_payload: WirePayload,
    pub transcript_id: String,
    pub line_no: i64,
}

pub fn full_ddl() -> Vec<String> {
    let mut ddl = datalib_etl_agent_sessions::raw_ddl(
        TranscriptRow::ddl(),
        RecordRow::ddl(),
        vec![datalib_etl_agent_sessions::RECORDS_BY_TRANSCRIPT.to_string()],
    );
    ddl.extend(RecordBlobRow::all_ddl());
    ddl
}

/// The store's rungs (`datalib/backend/etl/README.md` § "The migration
/// ladder").
pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "a line's images move to the blob store",
        apply: |conn| Box::pin(move_stored_images(conn, &IMAGE_RUNG)),
    },
    Migration {
        version: 2,
        name: "the remote media each thread's lines load",
        apply: |conn| Box::pin(datalib_etl_agent_sessions::remote_media::list_stored(conn)),
    },
];

/// Where a line's images are, for rung 1: every `data:` URL Codex writes
/// an image as says `;base64,`.
static IMAGE_RUNG: ImageRung = ImageRung {
    marker: ";base64,",
    load_records: sql!(
        "codex.rung_images.load_records_by_id",
        "SELECT transcript_id, id, json(payload) FROM records
          WHERE id IN (SELECT value FROM json_each(?))"
    ),
    rewrite_record: sql!(
        "codex.rung_images.rewrite_record",
        "UPDATE records SET payload = jsonb(?) WHERE id = ?"
    ),
    move_out: images::move_out,
};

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
