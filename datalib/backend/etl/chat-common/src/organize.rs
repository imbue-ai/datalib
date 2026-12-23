//! What a chat provider's `organize` functions share: a chat as its
//! documents, and a message as the nodes it makes.

use anyhow::Result;
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::progress::Progress;
use datalib_etl_organize::{Node, Row};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_time::record_stamp_from_unix_millis_at;

use crate::render::{ChatRenderer, RenderProfile};
use crate::types::{NormalizedChat, NormalizedChatItem};

/// `chat` drawn, with the files it carries; `files_in` is the step whose
/// blob store holds them.
pub fn chat_documents(
    profile: &RenderProfile,
    source_id: &str,
    files_in: &str,
    chat: &NormalizedChat,
    files: &BlobBundle,
) -> Result<Vec<RenderedDocument>> {
    let mut out = Vec::new();
    let mut keep = |md| {
        out.push(md);
        Ok(())
    };
    let progress = Progress::noop();
    ChatRenderer::new(profile, source_id, files_in, 1, &progress, &mut keep)
        .render_chat(chat, files)?;
    Ok(out)
}

/// `item` under `parent_uuid`, each of its reactions under it; `raw` is
/// the row it is drawn from.
pub fn message_nodes(
    profile: &RenderProfile,
    item: &NormalizedChatItem,
    parent_uuid: &str,
    raw: (&'static str, &str),
) -> Vec<Row> {
    let raw = Some((raw.0, raw.1.to_string()));
    let stamp = |ms, offset| record_stamp_from_unix_millis_at(ms, offset, profile.stamp_precision);
    let upstream = |r: &Option<crate::types::UpstreamRef>| {
        r.as_ref()
            .map(|r| (r.entity_kind.clone(), r.native_id.clone()))
            .unwrap_or_default()
    };
    let kind = item.kind_label.unwrap_or(profile.message_kind);
    let (entity_kind, upstream_id) = upstream(&item.source_ref);
    let mut out = vec![Node {
        uuid: item.message_uuid.clone(),
        kind: kind.label().to_string(),
        parent_uuid: Some(parent_uuid.to_string()),
        created_at: stamp(item.date_ms, item.date_offset_secs),
        author_handle: item.author_handle.as_ref().map(|h| h.as_str().to_string()),
        entity_kind,
        upstream_id,
        raw: raw.clone(),
        ..Node::default()
    }
    .row()];
    out.extend(item.reactions.iter().map(|r| {
        let (entity_kind, upstream_id) = upstream(&r.source_ref);
        Node {
            uuid: r.reaction_uuid.clone(),
            kind: profile.reaction_kind.label().to_string(),
            parent_uuid: Some(item.message_uuid.clone()),
            // A reaction names no clock of its own.
            created_at: stamp(r.date_ms, None),
            author_handle: r.reactor_handle.as_ref().map(|h| h.as_str().to_string()),
            entity_kind,
            upstream_id,
            raw: raw.clone(),
            ..Node::default()
        }
        .row()
    }));
    out
}
