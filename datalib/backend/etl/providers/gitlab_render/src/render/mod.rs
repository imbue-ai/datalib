//! Render stage: read the raw store [`datalib_etl_gitlab::ingest`]
//! writes into the forge model, and render one document per MR through
//! `datalib_etl_forge_render_common`.

pub use datalib_etl_gitlab::ids;
pub mod parse;

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_forge_render_common::{render_all, ForgeProfile};
use datalib_etl_render::grid_index::RenderedDocument;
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
/// v13: an image a body loads is named by its key: an upload to GitLab,
///      its `/uploads/…` path under the project, on `gitlab_attachments`,
///      one on another host on `gitlab_remote_media`.
/// v14: a change request carries no record of the account; its own row
///      names the account's handle.
/// v15: the account is one card under the source's `People`, and a
///      change request names it nowhere: a change to the profile
///      renders that card alone.
/// v17: an MR and a note are keyed by GitLab's own `id`, not by the
///      project's path, so renaming or moving the project keeps every id
///      in it.
pub const RENDER_VERSION: u32 = 17;

pub const PROFILE: ForgeProfile = ForgeProfile {
    provider: Provider::Gitlab,
    tag: "gitlab",
    source_label: "GitLab",
    doc_kind: crate::kinds::GITLAB_MR,
    doc_entity_kind: ids::KIND_MR,
    user_entity_kind: ids::KIND_USER,
    table: "merge_requests",
    container_key: "project",
    number_key: "mr_iid",
    from_ref_key: "source_branch",
    to_ref_key: "target_branch",
    number_sigil: '!',
    reviews: false,
    hosts: &datalib_etl_gitlab::ingest::uploads::HOSTS,
    attachments: datalib_etl_gitlab::ingest::schema_raw::ATTACHMENTS,
    remote_media: datalib_etl_gitlab::ingest::schema_raw::REMOTE_MEDIA,
    render_version: RENDER_VERSION,
};

/// `blob_step` is the step whose blob store holds the bodies' images.
pub fn render_gitlab(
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
