// One row per rendered document: what only the render knows of it, such
// as the `renderer_version` that produced it and the hash of its text.
// What the grid shows of a document (its kind, title, times, provider,
// item count) is on its own grid row, the one with `is_document = 1`;
// `grid_rows.markdown_uuid` points here, and many rows share a document.
//
// TODO: rename `markdown_uuid` to `document_uuid` here and everywhere it
// is spelled (grid_rows, edges, sections, the search index, the UI).

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One row in the `documents` table. Nothing here is stamped per run: a
/// re-render that produces the same document writes the same row, and
/// doltlite's content-addressed tables then carry no diff for it, which
/// is the whole of how "unchanged" is decided downstream.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "documents", primary_key = "markdown_uuid")]
pub struct DocumentRow {
    /// Stable identifier for one rendered document. For providers
    /// whose native id maps 1:1 to a rendered document (Anthropic
    /// conversation_uuid, Notion page_id) we reuse it verbatim; for
    /// sharded renders (Beeper per-period documents) or ts-keyed providers
    /// (Slack threads) we synthesize a UUIDv5 from the canonical tuple
    /// `grid_rows.uuid` uses. Must be deterministic so re-ingest is
    /// idempotent.
    #[col(sql = "VARCHAR(96)")]
    pub markdown_uuid: String,
    /// The id of the source that produced this document — its group,
    /// which is the first segment of the producing step's artifact
    /// paths. Never the display name a person gave that group; a name
    /// is mutable and two groups may share one.
    #[col(sql = "VARCHAR(64)")]
    pub source_id: String,
    /// Optional provider-defined cheap-probe value, consulted *before*
    /// loading payloads to decide whether a document has changed.
    /// Slack stamps each thread's `MAX(fetched_at_utc)` here so the next run
    /// can skip untouched threads without reading them. NULL for
    /// providers with no such signal.
    #[col(sql = "VARCHAR(64)")]
    pub upstream_cursor: Option<String>,
    /// Opaque version string for the renderer that produced the document.
    /// Bumping this value (typically when the markdown layout or
    /// templating changes) forces a global re-render on the next run.
    #[col(sql = "VARCHAR(32)")]
    pub renderer_version: Option<String>,
    /// The render unit this document was rendered from — the unit the
    /// provider loads, a conversation or a thread or a page — so a
    /// render unit that re-renders to fewer documents can drop the extras.
    /// Every provider's renderer sets it.
    #[col(sql = "VARCHAR(256)")]
    pub render_unit_key: Option<String>,
    /// blake3 of the document's text, its sections end to end, as hex: what
    /// the search index compares to learn whether it holds this rendering.
    /// NULL from a renderer that declares no sections.
    #[col(sql = "VARCHAR(64)")]
    pub text_hash_blake3: Option<String>,
    /// The document's front matter as its renderer handed it, as JSON:
    /// its keys in order, each with its value
    /// (`datalib_etl_render::front_matter::Front`). NULL from a store an
    /// older build wrote.
    #[col(sql = "TEXT")]
    pub front: Option<String>,
}
