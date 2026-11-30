//! The bytes a session file carries inline — a pasted screenshot, an
//! image a tool read — kept in the blob store beside the raw store
//! rather than in the record that named them. The record keeps a ref to
//! them, and `record_blobs` maps that ref to the bytes' hash, filed
//! under the record's transcript so that a render's diff finds the
//! document an edge belongs to the way it finds a record's
//! (`datalib/backend/etl/README.md` §"Blob CAS and per-provider edge
//! tables").

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine as _;
use datalib_etl::blob_cas::{self, BlobCas, CasEdgeRow as _, CasInsert, Edge};
use datalib_etl_macros::CasEdgeRow;
use datalib_sql::{sql, Sql};
use serde_json::Value;
use sqlx::SqliteConnection;

/// The key a moved image's ref is written under, where its base64 was.
pub const REF_KEY: &str = "datalib_ref";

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

/// What moving the images out of a record found.
#[derive(Debug, Default)]
pub struct MovedImages {
    pub blobs: Vec<SessionBlob>,
    /// Images left as written: their base64 did not decode.
    pub undecodable: usize,
}

impl MovedImages {
    /// Decodes `encoded`, one image of the record `record_id`, and keeps
    /// its bytes under the ref returned: `<record_id>/image<n>`, counting
    /// the record's images in order. `None`, and the image counted as
    /// undecodable, when the base64 does not decode.
    pub fn take(
        &mut self,
        transcript_id: &str,
        record_id: &str,
        encoded: &str,
        media_type: Option<&str>,
    ) -> Option<String> {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            self.undecodable += 1;
            return None;
        };
        let ref_id = format!("{record_id}/image{}", self.blobs.len());
        self.blobs.push(SessionBlob {
            transcript_id: transcript_id.to_string(),
            ref_id: ref_id.clone(),
            bytes,
            content_type: media_type.map(str::to_string),
        });
        Some(ref_id)
    }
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

/// What a store's ladder rung needs to know to move the images its
/// records still carry into the blob store: everything else about the
/// move is the same for every agent-session store.
pub struct ImageRung {
    /// Text every record carrying an image's base64 has in its JSON, and
    /// few others do.
    pub marker: &'static str,
    /// `(transcript_id, id, json(payload))` of the records whose ids are
    /// the JSON array bound first.
    pub load_records: Sql,
    /// Sets the payload of the record whose id is bound second to the
    /// JSON bound first.
    pub rewrite_record: Sql,
    /// What the download does to a record: `(transcript_id, record_id,
    /// record)`.
    pub move_out: fn(&str, &str, &mut Value) -> MovedImages,
}

/// Records a rung rewrites per round trip: a page of a few hundred
/// screenshots at most, rather than every one the store holds.
const IMAGE_RECORDS_PER_PASS: usize = 200;

/// Every record still carrying an image's base64 gets what a download
/// writes now. A rung is handed the store's connection alone, so this
/// finds the blob store beside the file that connection has open; the
/// bytes commit there before the rung's transaction commits the records
/// that name them.
pub async fn move_stored_images(conn: &mut SqliteConnection, rung: &ImageRung) -> Result<()> {
    for ddl in RecordBlobRow::all_ddl() {
        // Audited: the derive's DDL, from a `&'static` table name.
        Sql::dynamic(
            datalib_sql::sql_id!("etl.agent_sessions.rung_images.create_record_blobs"),
            ddl,
        )
        .query()
        .execute(&mut *conn)
        .await
        .context("create record_blobs")?;
    }
    let ids: Vec<String> = sql!(
        "etl.agent_sessions.rung_images.list_records_with_marker",
        "SELECT id FROM records WHERE instr(json(payload), ?) > 0"
    )
    .query_scalar()
    .bind(rung.marker)
    .fetch_all(&mut *conn)
    .await
    .context("find the records that carry an image")?;
    if ids.is_empty() {
        return Ok(());
    }
    let main: String = sql!(
        "etl.agent_sessions.rung_images.locate_store_file",
        "SELECT file FROM pragma_database_list WHERE name = 'main'"
    )
    .query_scalar()
    .fetch_one(&mut *conn)
    .await
    .context("find the file this store is")?;
    let cas = BlobCas::open(&blob_cas::cas_path_for(Path::new(&main))).await?;
    let moved = move_images_of(conn, &cas, rung, &ids).await;
    cas.close().await;
    moved
}

async fn move_images_of(
    conn: &mut SqliteConnection,
    cas: &BlobCas,
    rung: &ImageRung,
    ids: &[String],
) -> Result<()> {
    for chunk in ids.chunks(IMAGE_RECORDS_PER_PASS) {
        let rows: Vec<(String, String, String)> = rung
            .load_records
            .query_as()
            .bind(serde_json::to_string(chunk)?)
            .fetch_all(&mut *conn)
            .await
            .context("load the records that carry an image")?;
        let mut rewritten = Vec::new();
        let mut found = Vec::new();
        for (transcript_id, id, payload) in rows {
            let mut record: Value = serde_json::from_str(&payload)
                .with_context(|| format!("record {id} is not JSON"))?;
            let moved = (rung.move_out)(&transcript_id, &id, &mut record);
            if !moved.blobs.is_empty() {
                found.extend(moved.blobs);
                rewritten.push((id, record.to_string()));
            }
        }
        store(cas, &mut *conn, &found).await?;
        for (id, payload) in rewritten {
            rung.rewrite_record
                .query()
                .bind(payload)
                .bind(&id)
                .execute(&mut *conn)
                .await
                .with_context(|| format!("rewrite record {id}"))?;
        }
    }
    Ok(())
}

/// The CAS edge tables whose keys this download's blob store resolves
/// (`datalib_etl::blob_cas::sync_refs`).
pub const EDGES: &[Edge] = &[Edge::of::<RecordBlobRow>()];
