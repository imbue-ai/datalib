//! A whole chat at once, for the samples and the tests, which have no raw
//! store to build one message at a time from. No source is built this way.

use anyhow::Result;
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::indexed_markdown::DocumentSum;
use datalib_etl_render::node_parts::NodeParts;
use datalib_etl_render::order_key::OrderKey;
use datalib_id::Identity;

use crate::render::{chat_node, chat_part, InChat, RenderProfile};
use crate::types::{NormalizedChat, NormalizedChatItem, OrphanReactions};

#[derive(Debug, Clone)]
pub struct WholeChat {
    pub chat: NormalizedChat,
    /// In the order they are read.
    pub items: Vec<NormalizedChatItem>,
    pub absent: Vec<OrphanReactions>,
}

impl WholeChat {
    /// The nodes of what is said in it. Its files are held by the step
    /// `files_in`, as `bundle` says.
    pub fn said(
        &self,
        profile: &RenderProfile,
        source_id: &str,
        files_in: &str,
        bundle: &BlobBundle,
    ) -> Result<Vec<NodeParts>> {
        let own = chat_node(profile, source_id, &self.chat);
        let above = self.chat.containers.iter().rfind(|c| c.is_place);
        let place = match above {
            Some(above) if !own.is_place => &above.uuid,
            _ => &self.chat.chat_uuid,
        };
        let chat = InChat {
            profile,
            source_id,
            files_in,
            document_uuid: self.chat.chat_uuid.clone(),
            place_uuid: place.clone(),
            upstream_account: self.chat.upstream_account.clone(),
        };
        let items = self.items.iter().enumerate().map(|(i, item)| {
            let order = OrderKey::default().number(i as i64);
            chat.message(item.clone(), order, bundle)
        });
        let absent = self.absent.iter().map(|a| chat.absent(a.clone()));
        let nodes = items.chain(absent).collect::<Result<Vec<_>>>()?;
        Ok(nodes.into_iter().flatten().collect())
    }

    /// `said` and the chat's own node, which adds up to `sum`.
    pub fn document(
        &self,
        profile: &RenderProfile,
        source_id: &str,
        said: Vec<NodeParts>,
        sum: DocumentSum,
    ) -> Result<RenderedDocument> {
        let own = chat_part(profile, source_id, &self.chat, sum)?;
        let parts = std::iter::once(own).chain(said);
        RenderedDocument::of_parts(&self.chat.chat_uuid, profile.render_version, parts)
    }
}

/// The identity of something made up, by a `uuid` a reader knows it by.
pub fn made_up(uuid: &str) -> Identity {
    Identity {
        uuid: uuid.to_string(),
        natural_key: uuid.to_string(),
        entity_kind: "sample",
        at: None,
    }
}
