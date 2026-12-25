//! ChatGPT's conversations as nodes: what each is, and where it sits.

use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_chat_common::account_label;
use datalib_etl_chat_common::organize::{files_of, CHATS};
use datalib_etl_chat_common::people::stand_in_account;
use datalib_etl_chat_common::render::{chat_part, layout_params_with, InChat};
use datalib_etl_chat_common::types::NormalizedChat;
use datalib_etl_chatgpt::ids;
use datalib_etl_chatgpt::ingest::schema_raw::{ConversationAttachmentRow, REMOTE_MEDIA};
use datalib_etl_organize::{Function, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_schema::providers::Provider;
use serde_json::{json, Value};

use crate::content::field;
use crate::raw::{ACCOUNT, ATTACHMENTS, CONVERSATIONS};
use crate::render::{self, RENDER_VERSION, SOURCE_LABEL};

static FUNCTIONS: &[Function] = &[
    // Each is one raw row that holds everything said in it, and what it was
    // held in, which nothing can look it up by: hence `CHATS`.
    Function::new("messages", Units::Rows(&CONVERSATIONS)).writes(&CHATS),
    Function::new("conversation", Units::Rows(&CONVERSATIONS)),
    // A project or a custom GPT.
    Function::new("gizmo", Units::Values(&CHATS, "place")),
];

pub struct Chatgpt {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Chatgpt {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        layout_params_with(json!({ "files_in": self.files_in })).to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&ACCOUNT, &CONVERSATIONS, &ATTACHMENTS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "messages" => self.messages(unit, read).await,
            "conversation" => self.conversation(unit, read).await,
            "gizmo" => {
                let node = render::gizmo_node(&self.source_id, unit);
                let place = NodeParts::place(&node, Provider::Chatgpt, SOURCE_LABEL)?;
                Ok(Output::nodes([place]))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let conversation = if table == CONVERSATIONS.name {
            Some(record)
        } else if [ATTACHMENTS.name, REMOTE_MEDIA].contains(&table) {
            ConversationAttachmentRow::owner_id_of(record)
        } else {
            None
        };
        let node = conversation.map(|c| ids::conversation(&self.source_id, c).into());
        node.into_iter().collect()
    }
}

/// The payload of the conversation `id`; one that does not read is reported.
async fn conversation(id: &str, read: &Reader) -> anyhow::Result<Option<Value>> {
    let row = read.get(&CONVERSATIONS, id).await?;
    let payload = row.and_then(|row| read.json(&row, "payload"));
    if let Some(unread) = payload.as_ref().filter(|p| !p.is_object()) {
        read.report_unread(&CONVERSATIONS, id, &unread.to_string());
        return Ok(None);
    }
    Ok(payload)
}

impl Chatgpt {
    async fn messages(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(payload) = conversation(unit, read).await? else {
            return Ok(Output::default());
        };
        let items = render::items(&self.source_id, unit, &payload);
        let files = read
            .settle(|known| {
                Ok(files_of(
                    &items,
                    &ATTACHMENTS,
                    |file| ConversationAttachmentRow::pk_recipe(unit, file),
                    &self.files_in,
                    known,
                ))
            })
            .await?;
        let document_uuid = ids::conversation(&self.source_id, unit).uuid;
        let gizmo = render::gizmo_of(&payload);
        let place = gizmo.map(|gizmo| ids::gizmo(&self.source_id, gizmo).uuid);
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: place.unwrap_or_else(|| document_uuid.clone()),
            document_uuid,
            upstream_account: None,
        };
        let mut nodes = Vec::new();
        for (i, item) in items.into_iter().enumerate() {
            nodes.extend(chat.message(item, OrderKey::position(i), &files)?);
        }
        let row = gizmo.map(|gizmo| CHATS.row(unit).set("place", gizmo.to_string()));
        Ok(Output {
            rows: row.into_iter().collect(),
            nodes,
        })
    }

    async fn conversation(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(payload) = conversation(unit, read).await? else {
            return Ok(Output::default());
        };
        let accounts = read.whole(&ACCOUNT).await?;
        let account = accounts.first().and_then(|account| {
            let said = read.json(account, "payload")?;
            account_label(account.key(), field(&said, "email"), field(&said, "name"))
        });
        let chat = NormalizedChat {
            account_handles: stand_in_account(account.as_deref()),
            ..render::chat(&self.source_id, unit, &payload)
        };
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A download's problem about a conversation or one of its
    /// attachments reaches the conversation's node.
    #[test]
    fn an_attachment_is_its_conversations() {
        let chatgpt = Chatgpt {
            source_id: "src".into(),
            files_in: "src/ingest".into(),
        };
        let node = |table, id| chatgpt.nodes_of_record(table, id).pop();
        let of = |id| Some(NodeName::from(ids::conversation("src", id)));
        let attachment = ConversationAttachmentRow::pk_recipe("c1", "file-1");
        assert_eq!(node("chatgpt_attachments", &attachment), of("c1"));
        assert_eq!(node("conversations", "c1"), of("c1"));
        assert_eq!(node("account", "u1"), None);
        assert_eq!(node("chatgpt_attachments", "no-separator"), None);
    }
}
