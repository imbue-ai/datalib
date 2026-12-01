//! Beeper's render stage: normalize, then hand off to `chat-common`.
//!
//! Everything about *how* a Beeper message looks is in
//! `datalib_etl_chat_common`. What is here is the stage plumbing: it
//! loads each render unit's attachment bytes out of the blob CAS a batch
//! at a time, and calls chat-common once per bridged network, because
//! the `grid_rows` taxonomy and the `source_label` are per-network.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};

use datalib_contact_schema::is_drawable_photo;
use datalib_etl::blob_cas::{self, BlobBundle};
use datalib_etl::progress::Progress;
use datalib_etl_beeper::ingest::MEDIA_FILES;
use datalib_etl_chat_common::render::{ChatRenderer, RenderUnits};
use datalib_etl_chat_common::NormalizedChat;
use datalib_etl_render::grid_index::RenderedMarkdown;
use datalib_etl_render::pages::batches;
use datalib_etl_render::photo;

use super::normalize::{bundle_key, to_networks, Avatars, Unrendered};
use super::parse::{DocRenderUnit, ParsedBeeper};

/// Bump when Beeper's own contribution to the rendered output changes.
/// The shared layout has its own number — see
/// `datalib_etl_chat_common::LAYOUT_VERSION`.
/// v3: ids are minted through `datalib_id` under the configured source,
///     every row carries its backpointer, and an event's id carries its
///     `timestamp_ms` in its leading bits (`datalib_id`'s v8 layout).
///     The raw store keys rooms, users and events by their Matrix ids,
///     so an existing root resets and downloads again; every uuid
///     moved, `chat_uuid` among them.
/// v5: rendered from the mirrored `index.db` tables; a Slack room links
///     to its channel.
/// v6: people are written by their handles and are source contacts,
///     with their avatars; a chat with no name is called by its people.
/// v7: an avatar is linked where the blob store holds it.
/// v8: the account's own person is marked as the account, so search
///     reads their handles as `me`.
/// v9: chats on an account no bridge here reads get a `problems` row.
/// v10: a room is one document, under the room's own uuid; a reply is a
///      reply edge to the message it answers.
/// v11: an attachment is linked by its key, its path under `media/`.
/// v12: so is an avatar.
pub const RENDER_VERSION: u32 = 12;

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub docs_total: usize,
    pub docs_rendered: usize,
    pub blobs_materialized: usize,
    /// Every room rendered, with what it read — what the processor
    /// declares through `RenderCtx::declare_render_unit`.
    pub render_units: RenderUnits,
    pub unrendered: Vec<Unrendered>,
}

/// Entry point. Renders every room the parser
/// produced, calling `on_doc_complete` once per document, its
/// attachment bytes read a batch of at most `blob_bytes` at a time.
pub fn render_all(
    parsed: &ParsedBeeper,
    source_id: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedMarkdown) -> Result<()>,
    raw_db_path: &Path,
    blob_bytes: u64,
) -> Result<RenderSummary> {
    progress.set_length(Some(parsed.docs.len() as u64));
    let cas = block_on(blob_cas::BlobCas::open_for_render(raw_db_path))
        .with_context(|| format!("open the blob store beside {}", raw_db_path.display()))?;
    let rendered = render_open(
        parsed,
        source_id,
        &blob_cas::step_of_store(raw_db_path),
        progress,
        on_doc_complete,
        cas.as_ref(),
        blob_bytes,
    );
    // Closed, not dropped: the next open of this store is a second
    // connection until this one is actually gone.
    if let Some(cas) = cas {
        block_on(cas.close());
    }
    rendered
}

fn render_open(
    parsed: &ParsedBeeper,
    source_id: &str,
    blob_step: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedMarkdown) -> Result<()>,
    cas: Option<&blob_cas::BlobCas>,
    blob_bytes: u64,
) -> Result<RenderSummary> {
    let avatars = match cas {
        Some(cas) => block_on(load_avatars(parsed, cas))?,
        None => Avatars::new(),
    };
    let docs: HashMap<String, &DocRenderUnit> =
        parsed.docs.iter().map(|d| (bundle_key(d), d)).collect();
    let mut summary = RenderSummary {
        docs_total: parsed.docs.len(),
        ..Default::default()
    };
    let empty = BlobBundle::default();
    let (networks, unrendered) = to_networks(parsed, source_id, &avatars);
    summary.unrendered = unrendered;
    for network in networks {
        let mut renderer = ChatRenderer::new(
            &network.profile,
            source_id,
            blob_step,
            network.chats.len(),
            progress,
            &mut *on_doc_complete,
        );
        let doc_of = |chat: &NormalizedChat| docs.get(&chat.id).copied();
        let weights: Vec<u64> = network
            .chats
            .iter()
            .map(|chat| doc_of(chat).map_or(0, blob_bytes_of))
            .collect();
        for range in batches(&weights, blob_bytes) {
            let batch = &network.chats[range];
            let bundles = match cas {
                Some(cas) => block_on(load_bundles(batch.iter().filter_map(doc_of), cas))?,
                None => HashMap::new(),
            };
            summary.blobs_materialized += bundles.values().map(BlobBundle::len).sum::<usize>();
            for chat in batch {
                renderer.render_chat(chat, bundles.get(&chat.id).unwrap_or(&empty))?;
            }
        }
        let s = renderer.finish();
        summary.docs_rendered += s.docs_rendered;
        summary.render_units.extend(s.render_units);
    }
    Ok(summary)
}

/// The bytes a render unit's attachments take, as the parse found them.
fn blob_bytes_of(doc: &DocRenderUnit) -> u64 {
    doc.messages
        .iter()
        .flat_map(|m| &m.blobs)
        .filter(|b| b.blake3.is_some())
        .map(|b| b.byte_len.unwrap_or(0).max(0) as u64)
        .sum()
}

/// Each render unit's attachment bytes, keyed the way `chat-common` looks
/// them up.
///
/// Beeper's parse resolves a blob's `blake3` but not its bytes, so this
/// is the one place that reads the CAS. `blake3` doubles as the
/// `ref_id`: it is what the normalized attachment carries, and what the
/// bundle is keyed on.
async fn load_bundles<'d>(
    docs: impl Iterator<Item = &'d DocRenderUnit>,
    cas: &blob_cas::BlobCas,
) -> Result<HashMap<String, BlobBundle>> {
    let mut out: HashMap<String, BlobBundle> = HashMap::new();
    for doc in docs {
        let mut bundle = BlobBundle::new();
        for m in &doc.messages {
            for b in &m.blobs {
                let Some(hash) = b.blake3.as_deref() else {
                    continue;
                };
                let Some(mut described) = cas.describe(hash).await? else {
                    bundle.mark_missing(hash);
                    continue;
                };
                described.content_type = described.content_type.or_else(|| b.content_type.clone());
                bundle.add_stored(hash, cas.step(), described, Some(b.slot.clone()));
            }
        }
        if !bundle.is_empty() || bundle.has_missing() {
            out.insert(bundle_key(doc), bundle);
        }
    }
    Ok(out)
}

/// Every loaded person's avatar the blob store holds as an image, by its
/// path, linked by its key: the type is the store's, which the download
/// took from the bytes, since the app caches avatars under names with no
/// extension. One the store lacks is left out, so no page draws it.
async fn load_avatars(parsed: &ParsedBeeper, cas: &blob_cas::BlobCas) -> Result<Avatars> {
    let avatars: Vec<&(String, String)> = parsed
        .people
        .values()
        .flatten()
        .filter_map(|p| p.avatar.as_ref())
        .collect();
    let mut wanted: Vec<&str> = avatars.iter().map(|(_, hash)| hash.as_str()).collect();
    wanted.sort_unstable();
    wanted.dedup();
    let held: HashMap<String, blob_cas::Described> = cas
        .describe_many(&wanted)
        .await?
        .into_iter()
        .filter(|(_, held)| held.content_type.as_deref().is_some_and(is_drawable_photo))
        .collect();
    Ok(avatars
        .into_iter()
        .filter_map(|(path, hash)| {
            let held = held.get(hash)?;
            Some((
                path.clone(),
                photo::keyed(cas.step(), MEDIA_FILES, path, held),
            ))
        })
        .collect())
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(f))
}
