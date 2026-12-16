//! Render stage: read the raw store [`datalib_etl_github::ingest`]
//! writes into the forge model, and render one document per PR through
//! `datalib_etl_forge_render_common`.

pub use datalib_etl_github::ids;
pub mod parse;

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_forge_render_common::{render_all, ForgeProfile};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_schema::providers::Provider;

pub use datalib_etl_forge_render_common::{Parsed, RenderSummary, Section};
pub use parse::parse_api_dir;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 19;

pub const PROFILE: ForgeProfile = ForgeProfile {
    provider: Provider::Github,
    tag: "github",
    source_label: "GitHub",
    doc_kind: crate::kinds::GITHUB_PR,
    doc_entity_kind: ids::KIND_PR,
    user_entity_kind: ids::KIND_USER,
    table: "pull_requests",
    container_key: "repo",
    number_key: "pr_number",
    from_ref_key: "head_ref",
    to_ref_key: "base_ref",
    number_sigil: '#',
    reviews: true,
    hosts: &datalib_etl_github::ingest::uploads::HOSTS,
    attachments: datalib_etl_github::ingest::schema_raw::ATTACHMENTS,
    remote_media: datalib_etl_github::ingest::schema_raw::REMOTE_MEDIA,
    part_kind: crate::kinds::GITHUB_PR_PART,
    part_id: ids::part,
    render_version: RENDER_VERSION,
};

/// `blob_step` is the step whose blob store holds the bodies' images.
pub fn render_github(
    parsed: &Parsed,
    stanza: &str,
    blob_step: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    render_all(
        &PROFILE,
        parsed,
        stanza,
        blob_step,
        progress,
        on_doc_complete,
    )
}
