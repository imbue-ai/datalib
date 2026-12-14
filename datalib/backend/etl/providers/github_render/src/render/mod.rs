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

/// v2: ids are minted through `datalib_id` under `Upstream(repo)`,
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
/// v13: an image a body loads is named by its key: an upload to GitHub on
///      `github_attachments`, one on another host on `github_remote_media`.
/// v14: a review not yet submitted has no time, where it had an empty
///      one the grid row refused.
/// v15: a change request carries no record of the account; its own row
///      names the account's handle.
/// v16: the account is one card under the source's `People`, and a
///      change request names it nowhere: a change to the profile
///      renders that card alone.
/// v18: a PR and a comment are keyed by GitHub's own `id`, not by the
///      repository's name, so renaming or transferring the repository
///      keeps every id in it.
pub const RENDER_VERSION: u32 = 18;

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
