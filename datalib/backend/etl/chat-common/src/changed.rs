//! The incremental half of a chat-shaped render: which of a source's
//! chats this run renders, which render units it names empty first, and the
//! outcome the processor declares.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_render::grid_index::RenderedMarkdown;
use datalib_etl_render::inputs::{RawRange, RenderUnit, RenderUnits};

use crate::types::NormalizedChat;

/// The chats one pass renders, and the render units it names before it
/// renders any.
#[derive(Debug, Default)]
pub struct ChangedChats {
    /// Every chat the run looked at, and every stale render unit whose rows
    /// are gone, with no inputs: a chat with nothing left builds no
    /// documents, and chat-common never sees it, so this is what deletes
    /// its old ones. The rendered chats' render units follow and replace
    /// these.
    pub render_units: RenderUnits,
    pub chats: Vec<NormalizedChat>,
    /// Chats built but left alone: nothing they read changed.
    pub skipped: usize,
}

/// Cut `all` down to the chats this run renders: those the provider's
/// diff names in `changed`, by chat id, and those the driver found stale
/// by chat uuid. `uuid_of` mints the render unit key for a chat id no chat
/// was built for — one whose rows are all gone.
pub fn changed_chats(
    all: Vec<NormalizedChat>,
    range: RawRange<'_>,
    changed: Option<&HashSet<String>>,
    uuid_of: impl Fn(&str) -> String,
) -> ChangedChats {
    let id_by_uuid: HashMap<&str, &str> = all
        .iter()
        .map(|c| (c.chat_uuid.as_str(), c.id.as_str()))
        .collect();
    let narrowed = range.narrow_by(changed, |key| id_by_uuid.get(key).map(|id| id.to_string()));
    let uuid_by_id: HashMap<&str, &str> = all
        .iter()
        .map(|c| (c.id.as_str(), c.chat_uuid.as_str()))
        .collect();
    let render_units = narrowed
        .render
        .iter()
        .flatten()
        .map(|id| match uuid_by_id.get(id.as_str()) {
            Some(uuid) => uuid.to_string(),
            None => uuid_of(id),
        })
        .chain(narrowed.gone.iter().cloned())
        .map(|key| RenderUnit {
            key,
            inputs: Vec::new(),
        })
        .collect();
    let Some(render) = narrowed.render else {
        return ChangedChats {
            render_units,
            chats: all,
            skipped: 0,
        };
    };
    let before = all.len();
    let chats: Vec<NormalizedChat> = all.into_iter().filter(|c| render.contains(&c.id)).collect();
    ChangedChats {
        render_units,
        skipped: before - chats.len(),
        chats,
    }
}

/// What one render pass of a chat-shaped source did, and what its
/// processor acts on: the render units to declare and the commit to stamp.
#[derive(Debug, Clone, Default)]
pub struct RenderOutcome {
    pub rendered: usize,
    pub skipped: usize,
    pub new_head: Option<String>,
    pub scan_elapsed: Option<std::time::Duration>,
    pub render_units: RenderUnits,
}

/// Which source a pass renders and what it tells the step as it goes.
pub struct RenderTarget<'a> {
    pub source_id: &'a str,
    /// See [`crate::render::ChatRenderer::new`].
    pub blob_step: &'a str,
    pub progress: &'a Progress,
    pub on_doc_complete: &'a mut dyn FnMut(RenderedMarkdown) -> Result<()>,
}
