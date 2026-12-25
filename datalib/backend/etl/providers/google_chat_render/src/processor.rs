//! The render step for the google_chat source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas::{self, CasEdgeRow};
use datalib_etl::processor::PlanContext;
use datalib_etl_google_chat::ingest::schema_raw::{split_message_key, GoogleChatAttachmentRow};
use datalib_etl_google_chat_config::GoogleChatRenderConfig;
use datalib_etl_organize::Source;
use datalib_etl_render::processor::NodeName;

use crate::ids;
use crate::organize::GoogleChat;
use crate::raw::{ATTACHMENTS, MESSAGES};

pub fn plan_render(ctx: PlanContext, config: GoogleChatRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(GoogleChat {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}

/// The nodes a raw record is, or is in: its message, then its space.
pub(crate) fn nodes_of_record(source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
    let key = match table {
        t if t == MESSAGES.name => Some(id),
        t if t == ATTACHMENTS.name => GoogleChatAttachmentRow::owner_id_of(id),
        _ => None,
    };
    let Some((space, created, message)) = key.and_then(split_message_key) else {
        return Vec::new();
    };
    let name = format!("{space}/messages/{message}");
    let ms = i64::try_from(created / 1000).ok();
    vec![
        ids::message(source_id, &name, ms).into(),
        ids::space(source_id, space).into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_google_chat::ingest::schema_raw::message_key;

    /// A download's problem about a file reaches the node of its
    /// message.
    #[test]
    fn a_file_is_its_messages_row() {
        let key = message_key("spaces/AAAA", 1_000_000, "m1.m1");
        let id = ids::message("src", "spaces/AAAA/messages/m1.m1", Some(1_000));
        let message = NodeName::from(id);
        let item = |table, id: &str| nodes_of_record("src", table, id).into_iter().next();
        assert_eq!(item("messages", &key), Some(message.clone()));
        let edge = GoogleChatAttachmentRow::pk_recipe(&key, "AAAA/log-txt");
        assert_eq!(item("google_chat_attachments", &edge), Some(message));
        assert_eq!(item("users", "users/1701"), None);
        assert_eq!(item("messages", "no-separator"), None);
    }
}
