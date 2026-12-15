//! Signal's render stage: normalize, then hand off to `chat-common`.
//!
//! Everything about *how* a Signal message looks lives in
//! `datalib_etl_chat_common`. What is here is the stage plumbing —
//! the progress accounting parse's skip-load needs, and the render
//! cursor.

use anyhow::Result;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow as _};
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::render::{ChatRenderer, RenderUnits};
use datalib_etl_chat_common::TextFormat;
use datalib_etl_chat_common::{render_batched_at, NormalizedChat};
use datalib_etl_chat_common::{RenderProfile, RenderSummary as ChatSummary};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_signal::ingest::schema_raw::ChatItemAttachmentRow;
use datalib_schema::providers::Provider;

use super::normalize::{to_chats, Unrendered};
use super::parse::ParsedSignal;

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 17;

pub(crate) const SOURCE_LABEL: &str = "Signal";
pub(crate) const PROVIDER: Provider = Provider::Signal;

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub docs_total: usize,
    pub docs_rendered: usize,
    pub docs_skipped: usize,
    pub messages_rendered: usize,
    /// Every chat rendered, by uuid — what the processor declares
    /// through `RenderCtx::declare_render_unit`.
    pub render_units: RenderUnits,
    pub unrendered: Vec<Unrendered>,
}

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: super::ids::STAMP_PRECISION,
        provider: PROVIDER,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::SIGNAL_CHAT,
        message_kind: crate::kinds::SIGNAL_MESSAGE,
        // Signal Android backups carry reactions, but this provider's
        // parse does not read them yet, so nothing is ever tagged with
        // this. Named for when it does.
        reaction_kind: crate::kinds::SIGNAL_REACTION,
        chat_entity_kind: super::ids::KIND_CHAT,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Plain,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

pub fn render_all(
    parsed: &ParsedSignal,
    source_id: &str,
    blob_step: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    blob_bytes: u64,
) -> Result<RenderSummary> {
    // Log how long the dolt_diff scan took. Logged on every render
    // (including cold start with `None`) so the timing shows up in
    // sync output without the user having to crack the cursor open.
    tracing::info!(
        source = source_id,
        scan_elapsed_ms = parsed.scan.scan_elapsed.map(|d| d.as_millis() as u64),
        chats_to_render = parsed
            .scan
            .render
            .as_ref()
            .map(|s| s.len() as i64)
            .unwrap_or(-1),
        cold_start = parsed.scan.render.is_none(),
        "[render] signal dolt_diff scan"
    );

    // The parse-side skip-load has already filtered out unchanged
    // render units; report them all up front so the progress bar accounts
    // for them too.
    progress.set_length(Some((parsed.docs.len() + parsed.docs_skipped) as u64));
    progress.inc(parsed.docs_skipped as u64);

    let (chats, unrendered) = to_chats(parsed, source_id);
    let profile = profile();
    let mut renderer = ChatRenderer::new(
        &profile,
        source_id,
        blob_step,
        chats.len(),
        progress,
        on_doc_complete,
    );
    match &parsed.blobs_at {
        Some(at) => render_batched_at(
            at,
            &|_: &NormalizedChat| ChatItemAttachmentRow::BLOB_PROJECTION,
            &mut renderer,
            &chats,
            blob_bytes,
        )?,
        None => {
            for chat in &chats {
                renderer.render_chat(chat, &BlobBundle::default())?;
            }
        }
    }
    let ChatSummary {
        docs_rendered,
        items_rendered,
        render_units,
        ..
    } = renderer.finish();

    Ok(RenderSummary {
        docs_total: parsed.docs.len() + parsed.docs_skipped,
        docs_rendered,
        docs_skipped: parsed.docs_skipped,
        messages_rendered: items_rendered,
        render_units,
        unrendered,
    })
}
