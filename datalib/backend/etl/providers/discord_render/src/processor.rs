//! The render step for the discord source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas::{self, CasEdgeRow};
use datalib_etl::processor::PlanContext;
use datalib_etl_discord::ingest::schema_raw::{
    split_message_key, DiscordAttachmentRow, ATTACHMENTS, MESSAGES,
};
use datalib_etl_discord_config::DiscordRenderConfig;
use datalib_etl_organize::Source;
use datalib_etl_render::processor::NodeName;

use crate::ids;
use crate::organize::Discord;

pub fn plan_render(ctx: PlanContext, config: DiscordRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Discord {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}

/// The nodes a raw record is, or is in: its message, then where that was
/// said.
pub(crate) fn nodes_of_record(source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
    let key = match table {
        MESSAGES => Some(id),
        ATTACHMENTS => DiscordAttachmentRow::owner_id_of(id),
        _ => None,
    };
    let Some((channel, message)) = key.and_then(split_message_key) else {
        return Vec::new();
    };
    vec![
        ids::message(source_id, &message).into(),
        ids::conversation(source_id, channel).into(),
        ids::channel(source_id, channel).into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_discord::ingest::schema_raw::message_key;

    /// A download's problem about a file reaches the node of its
    /// message.
    #[test]
    fn a_file_is_its_messages_row() {
        let key = message_key("71", 175_928_847_299_117_063);
        let message = NodeName::from(ids::message("src", "175928847299117063"));
        let item = |table, id: &str| nodes_of_record("src", table, id).into_iter().next();
        assert_eq!(item(MESSAGES, &key), Some(message.clone()));
        let edge = DiscordAttachmentRow::pk_recipe(&key, "5");
        assert_eq!(item(ATTACHMENTS, &edge), Some(message));
        assert_eq!(item("users", "1701"), None);
        assert_eq!(item(MESSAGES, "no-separator"), None);
    }
}
