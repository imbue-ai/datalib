//! The render step for the slack source, as its planner gives it.

use anyhow::Result;
use datalib_etl::blob_cas::{self, CasEdgeRow};
use datalib_etl::processor::PlanContext;
use datalib_etl_organize::Source;
use datalib_etl_render::processor::NodeName;
use datalib_etl_slack::ingest::schema_raw::{split_key, SlackAttachmentRow, THREADS};
use datalib_etl_slack_config::SlackRenderConfig;

use crate::ids;
use crate::organize::Slack;
use crate::raw::{ATTACHMENTS, MESSAGES};

pub fn plan_render(ctx: PlanContext, config: SlackRenderConfig) -> Result<Box<dyn Source>> {
    Ok(Box::new(Slack {
        files_in: blob_cas::step_of_tree(config.common.raw_path()),
        source_id: ctx.name,
    }))
}

/// The nodes a raw record is, or is in: its message, then where that was
/// said.
pub(crate) fn nodes_of_record(source_id: &str, table: &str, id: &str) -> Vec<NodeName> {
    let key = match table {
        t if t == MESSAGES.name || t == THREADS => Some(id),
        t if t == ATTACHMENTS.name => SlackAttachmentRow::owner_id_of(id),
        _ => None,
    };
    let Some((team, channel, ts)) = key.and_then(split_key) else {
        return Vec::new();
    };
    vec![
        ids::message(source_id, team, channel, ts).into(),
        ids::thread(source_id, team, channel, ts).into(),
        ids::channel(source_id, team, channel).into(),
        ids::workspace(source_id, team).into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_slack::ingest::schema_raw::slack_message_key;

    /// A download's problem about an attachment reaches the node of
    /// its message: the key the download wrote, taken apart, mints the id
    /// the render gives that message.
    #[test]
    fn an_attachment_is_its_messages_row() {
        let ts = "1700000000.000100";
        let message_key = slack_message_key("T1", "C1", ts);
        let attachment = SlackAttachmentRow::pk_recipe(&message_key, "F1");
        let message = NodeName::from(ids::message("src", "T1", "C1", ts));
        let item = |table, id| nodes_of_record("src", table, id).into_iter().next();
        assert_eq!(
            item("slack_attachments", &attachment),
            Some(message.clone())
        );
        assert_eq!(item("messages", &message_key), Some(message.clone()));
        // A thread whose replies could not be read is its root's row.
        assert_eq!(item("threads", &message_key), Some(message));
        assert_eq!(item("users", "U1"), None);
        assert_eq!(item("slack_attachments", "no-separator"), None);
    }
}
