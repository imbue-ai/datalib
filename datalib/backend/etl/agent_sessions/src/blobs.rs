//! The bytes a session file carries inline — a pasted screenshot, an
//! image a tool read — kept in the blob store beside the raw store
//! rather than in the record that named them. The record keeps a ref to
//! them, and `record_blobs` maps that ref to the bytes' hash, filed
//! under the record's transcript so that a render's diff finds the
//! document an edge belongs to the way it finds a record's
//! (`datalib/backend/etl/README.md` §"Blob CAS and per-provider edge
//! tables").

use std::collections::HashMap;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::{BlobCas, CasEdgeRow as _, CasInsert};
use datalib_etl_macros::CasEdgeRow;
use datalib_sql::sql;
use sqlx::SqliteConnection;

/// One run of bytes a record carried, by the ref the record now names
/// it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBlob {
    pub transcript_id: String,
    pub ref_id: String,
    pub bytes: Vec<u8>,
    /// What the record said the bytes are; the CAS trusts the bytes'
    /// own signature over it.
    pub content_type: Option<String>,
}

/// `record_blobs`: a record's ref to bytes in the blob store, and their
/// hash, by the transcript the record is in. The ref names the record.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "record_blobs")]
pub struct RecordBlobRow {
    pub id: String,
    pub transcript_id: String,
    pub ref_id: String,
    pub blake3: Option<String>,
}

/// What `render` reads a batch of transcripts' refs through
/// (`BlobBundle::load_many`).
pub const RECORD_BLOBS_PROJECTION: &str = "
    SELECT ref_id, blake3, NULL AS content_type, NULL AS upstream_name
      FROM record_blobs INDEXED BY record_blobs_by_ref_id
     WHERE ref_id IN ({placeholders}) AND blake3 IS NOT NULL";

/// Puts `blobs`' bytes in `cas`, which commits them at once, then
/// writes their edges on `conn`, whose transaction commits them with the
/// records that name them: the bytes land before any row does.
pub async fn store(
    cas: &BlobCas,
    conn: &mut SqliteConnection,
    blobs: &[SessionBlob],
) -> Result<()> {
    if blobs.is_empty() {
        return Ok(());
    }
    let inserts: Vec<CasInsert<'_, usize>> = blobs
        .iter()
        .enumerate()
        .map(|(i, b)| CasInsert {
            id: i,
            bytes: &b.bytes,
            content_type: b.content_type.as_deref(),
        })
        .collect();
    let keys: HashMap<usize, String> = cas
        .put_many(inserts)
        .await
        .context("put a session's images in the blob store")?;
    for (i, b) in blobs.iter().enumerate() {
        let row = RecordBlobRow {
            id: RecordBlobRow::pk_recipe(&b.transcript_id, &b.ref_id),
            transcript_id: b.transcript_id.clone(),
            ref_id: b.ref_id.clone(),
            blake3: keys.get(&i).cloned(),
        };
        sql!(
            "etl.agent_sessions.upsert_record_blob",
            "INSERT INTO record_blobs (id, transcript_id, ref_id, blake3) VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET blake3 = excluded.blake3
             WHERE blake3 IS NOT excluded.blake3"
        )
        .query()
        .bind(&row.id)
        .bind(&row.transcript_id)
        .bind(&row.ref_id)
        .bind(&row.blake3)
        .execute(&mut *conn)
        .await
        .context("write a record's blob edge")?;
    }
    Ok(())
}
