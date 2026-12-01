//! Render stage: read the raw store [`datalib_etl_gitlab::ingest`]
//! writes into the forge model, and render one document per MR through
//! `datalib_etl_forge_render_common`.

pub mod ids;
pub mod parse;

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_forge_render_common::{render_all, ForgeProfile};
use datalib_etl_render::grid_index::RenderedMarkdown;
use datalib_schema::providers::Provider;

pub use datalib_etl_forge_render_common::{Parsed, RenderSummary, Section};
pub use parse::parse_api_dir;

/// v2: ids are minted through `datalib_id` under `Upstream(project)`,
///     every row carries its backpointer, and an id carries the
///     record's `created_at` in its leading bits (`datalib_id`'s v8
///     layout). Every uuid moved.
/// v6: a comment's time is a `<time>` stamp.
/// v7: an author with an account is a chip, and the row carries their
///     handle.
/// v8: a change request the signed-in user took part in marks their
///     handle as the account's own, so search reads it as `me`.
/// v9: the description and each comment are a message of their own, and
///     their HTML goes in as written.
/// v10: a comment's time keeps the forge's `Z`: its clock is unknown.
/// v11: the description and each comment open with the one message
///      header every renderer writes, the review's state and `reply` as
///      tags in it.
/// v12: the repository or project is emitted once, not copied into every
///      change request.
pub const RENDER_VERSION: u32 = 12;

pub const PROFILE: ForgeProfile = ForgeProfile {
    provider: Provider::Gitlab,
    tag: "gitlab",
    source_label: "GitLab",
    doc_kind: crate::kinds::GITLAB_MR,
    doc_entity_kind: ids::KIND_MR,
    table: "merge_requests",
    container_key: "project",
    number_key: "mr_iid",
    from_ref_key: "source_branch",
    to_ref_key: "target_branch",
    number_sigil: '!',
    reviews: false,
    render_version: RENDER_VERSION,
};

pub fn render_gitlab(
    parsed: &Parsed,
    stanza: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedMarkdown) -> Result<()>,
) -> Result<RenderSummary> {
    render_all(&PROFILE, parsed, stanza, progress, on_doc_complete)
}
