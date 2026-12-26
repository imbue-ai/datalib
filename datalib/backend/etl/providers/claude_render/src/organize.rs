//! Claude's conversations, Cowork tasks and projects as nodes: what each
//! is, and where it sits.

use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow as _};
use datalib_etl_chat_common::account_label;
use datalib_etl_chat_common::organize::{files_of, CHATS};
use datalib_etl_chat_common::people::stand_in_account;
use datalib_etl_chat_common::render::{chat_part, layout_params_with, InChat};
use datalib_etl_chat_common::types::{NormalizedChat, NormalizedChatItem};
use datalib_etl_claude::ids;
use datalib_etl_claude::ingest::cowork;
use datalib_etl_claude::ingest::schema_raw::{
    ConversationAttachmentRow, PROJECT_DOCS_LISTINGS, REMOTE_MEDIA,
};
use datalib_etl_organize::{Function, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::providers::Provider;
use serde_json::{json, Value};

use crate::raw::{
    ATTACHMENTS, CONVERSATIONS, COWORK_EVENTS, COWORK_SESSIONS, ORGS, PROJECTS, PROJECT_DOCS, USERS,
};
use crate::render::{self, RENDER_VERSION, SOURCE_LABEL};

static FUNCTIONS: &[Function] = &[
    // Each is one raw row, or one log, that holds everything said in it.
    // One in a project says so in its payload alone, which nothing can look
    // it up by: hence `CHATS`.
    Function::new("messages", Units::Rows(&CONVERSATIONS))
        .and(Units::Rows(&COWORK_SESSIONS))
        .writes(&CHATS),
    Function::new("conversation", Units::Rows(&CONVERSATIONS)).and(Units::Rows(&COWORK_SESSIONS)),
    // A project's description and its instructions.
    Function::new("about", Units::Rows(&PROJECTS)),
    Function::new("doc", Units::Rows(&PROJECT_DOCS)),
    Function::new("project", Units::Rows(&PROJECTS)).and(Units::Values(&CHATS, "place")),
    Function::new("organization", Units::Values(&CONVERSATIONS, "org_uuid"))
        .and(Units::Values(&COWORK_SESSIONS, "org_uuid"))
        .and(Units::Values(&PROJECTS, "org_uuid")),
];

pub struct Claude {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
    /// See `ClaudeRenderConfig::max_project_doc_bytes`.
    pub max_project_doc_bytes: Option<usize>,
}

/// A conversation in the shape an export gives it, a Cowork task's made
/// from its log.
struct Conversation {
    payload: Value,
    org: Option<String>,
    source_url: String,
}

#[async_trait]
impl Source for Claude {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        let own = json!({
            "files_in": self.files_in,
            "max_project_doc_bytes": self.max_project_doc_bytes,
        });
        layout_params_with(own).to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &USERS,
            &ORGS,
            &CONVERSATIONS,
            &COWORK_SESSIONS,
            &COWORK_EVENTS,
            &PROJECTS,
            &PROJECT_DOCS,
            &ATTACHMENTS,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "messages" => self.messages(unit, read).await,
            "conversation" => self.conversation(unit, read).await,
            "about" => self.about(unit, read).await,
            "doc" => self.doc(unit, read).await,
            "project" => self.project(unit, read).await,
            "organization" => self.organization(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let source = &self.source_id;
        let node = if [CONVERSATIONS.name, COWORK_SESSIONS.name].contains(&table) {
            Some(ids::conversation(source, record))
        } else if [ATTACHMENTS.name, REMOTE_MEDIA].contains(&table) {
            ConversationAttachmentRow::owner_id_of(record).map(|c| ids::conversation(source, c))
        } else if [PROJECTS.name, PROJECT_DOCS_LISTINGS].contains(&table) {
            Some(ids::project(source, record))
        } else {
            None
        };
        node.map(NodeName::from).into_iter().collect()
    }
}

/// The conversation or the task `id`; one that does not read is reported.
/// Only what is said in a task needs its log.
async fn conversation(
    id: &str,
    with_log: bool,
    read: &Reader,
) -> anyhow::Result<Option<Conversation>> {
    let chat = read.get(&CONVERSATIONS, id).await?;
    let task = read.get(&COWORK_SESSIONS, id).await?;
    let Some(row) = chat.as_ref().or(task.as_ref()) else {
        return Ok(None);
    };
    let Some(payload) = read.json(row, "payload") else {
        return Ok(None);
    };
    let org = row.get("org_uuid").map(String::from);
    if chat.is_some() {
        if !payload.is_object() {
            read.report_unread(&CONVERSATIONS, id, &payload.to_string());
            return Ok(None);
        }
        return Ok(Some(Conversation {
            payload,
            org,
            source_url: format!("https://claude.ai/chat/{id}"),
        }));
    }
    let log = match with_log {
        true => read.list(&COWORK_EVENTS, "session_id", id).await?,
        false => Vec::new(),
    };
    let events = log.iter().filter_map(|event| read.json(event, "payload"));
    let events: Vec<Value> = events.collect();
    Ok(Some(Conversation {
        payload: cowork::to_export_shape(&payload, &events),
        org,
        source_url: cowork::url_of(id),
    }))
}

/// The account the mirror is of, or the one `named`: an export says whose
/// each conversation is.
async fn account(named: Option<&str>, read: &Reader) -> anyhow::Result<Vec<Handle>> {
    let users = read.whole(&USERS).await?;
    let user = users.iter().find(|u| named.is_none_or(|id| u.key() == id));
    let said = |column| user.and_then(|u| u.get(column));
    let id = named.or(user.map(|u| u.key())).unwrap_or("");
    let label = account_label(id, said("email"), said("full_name"));
    Ok(stand_in_account(label.as_deref()))
}

impl Claude {
    async fn messages(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(of) = conversation(unit, true, read).await? else {
            return Ok(Output::default());
        };
        let items = render::items(&self.source_id, &of.payload);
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
        let project = render::project_of(&of.payload);
        let document_uuid = ids::conversation(&self.source_id, unit).uuid;
        let org = of.org.as_deref();
        let place = project
            .map(|p| ids::project(&self.source_id, p))
            .or_else(|| org.map(|o| ids::organization(&self.source_id, o)));
        let chat = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: place.map_or_else(|| document_uuid.clone(), |p| p.uuid),
            document_uuid,
            upstream_account: None,
        };
        let mut nodes = Vec::new();
        for (i, item) in items.into_iter().enumerate() {
            nodes.extend(chat.message(item, OrderKey::position(i), &files)?);
        }
        let row = project.map(|project| {
            let row = CHATS.row(unit).set("place", project.to_string());
            row.set("place_in", of.org.clone())
        });
        Ok(Output {
            rows: row.into_iter().collect(),
            nodes,
        })
    }

    async fn conversation(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(of) = conversation(unit, false, read).await? else {
            return Ok(Output::default());
        };
        let whose = of.payload.pointer("/account/uuid").and_then(Value::as_str);
        let chat = NormalizedChat {
            account_handles: account(whose, read).await?,
            source_url: Some(of.source_url),
            ..render::chat(&self.source_id, unit, &of.payload, of.org.as_deref())
        };
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    /// `items` as sections of the page of `project`, by date.
    fn sections(
        &self,
        project: &str,
        items: Vec<(OrderKey, NormalizedChatItem)>,
    ) -> anyhow::Result<Output> {
        let page = ids::project(&self.source_id, project).uuid;
        let page = InChat {
            profile: &render::project_profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: page.clone(),
            document_uuid: page,
            upstream_account: None,
        };
        let mut nodes = Vec::new();
        for (within, item) in items {
            nodes.extend(page.message(item, within, &BlobBundle::default())?);
        }
        Ok(Output::nodes(nodes))
    }

    async fn about(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some((_, project)) = project(unit, read).await? else {
            return Ok(Output::default());
        };
        let about = render::about(&self.source_id, unit, &project).into_iter();
        let about = about.enumerate();
        let about = about.map(|(i, item)| (by_date(&item).number(i as i64), item));
        self.sections(unit, about.collect())
    }

    async fn doc(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&PROJECT_DOCS, unit).await?;
        let Some((of, doc)) = row
            .as_ref()
            .and_then(|r| Some((r.get("project_uuid")?, read.json(r, "payload")?)))
        else {
            return Ok(Output::default());
        };
        let Some((_, project)) = project(of, read).await? else {
            return Ok(Output::default());
        };
        let max = self.max_project_doc_bytes;
        let doc = render::doc(&self.source_id, unit, &doc, &project, max);
        // After what the project says of itself at the same moment.
        let order = by_date(&doc).number(2);
        self.sections(of, vec![(order, doc)])
    }

    async fn project(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        if let Some((org, payload)) = project(unit, read).await? {
            let page = render::project(&self.source_id, unit, &payload, org.as_deref());
            let sum = read.adds_up(&page.chat_uuid).await?;
            let own = chat_part(&render::project_profile(), &self.source_id, &page, sum)?;
            return Ok(Output::nodes([own]));
        }
        let inside = read.list(&CHATS, "place", unit).await?;
        let Some(one) = inside.first() else {
            return Ok(Output::default());
        };
        let org = one.get("place_in");
        let org = org.map(|org| render::org_node(&self.source_id, org, None));
        let at = org.map_or_else(Lineage::top, |org| Lineage::top().below(&org));
        place(render::project_node(&self.source_id, unit).under(&at))
    }

    async fn organization(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&ORGS, unit).await?;
        let mut name = row.and_then(|row| row.get("name").map(String::from));
        if name.is_none() {
            // An export names an organization on its projects alone.
            let projects = read.list(&PROJECTS, "org_uuid", unit).await?;
            let named = projects.iter().find_map(|p| p.get("org_name"));
            name = named.map(String::from);
        }
        place(render::org_node(&self.source_id, unit, name.as_deref()))
    }
}

/// The organization and the payload of a project the store holds.
async fn project(id: &str, read: &Reader) -> anyhow::Result<Option<(Option<String>, Value)>> {
    let row = read.get(&PROJECTS, id).await?;
    let of = |row: datalib_etl_organize::Row| {
        let org = row.get("org_uuid").map(String::from);
        Some((org, read.json(&row, "payload")?))
    };
    Ok(row.and_then(of))
}

/// Undated sections come first.
fn by_date(section: &NormalizedChatItem) -> OrderKey {
    OrderKey::default().number(section.date_ms.unwrap_or(0))
}

fn place(node: DataNodeRow) -> anyhow::Result<Output> {
    let place = NodeParts::place(&node, Provider::Claude, SOURCE_LABEL)?;
    Ok(Output::nodes([place]))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A download's problem about a conversation or one of its
    /// attachments reaches the conversation's node.
    #[test]
    fn an_attachment_is_its_conversations() {
        let claude = Claude {
            source_id: "src".into(),
            files_in: "src/ingest".into(),
            max_project_doc_bytes: None,
        };
        let node = |table, id| claude.nodes_of_record(table, id).pop();
        let of = |id| Some(NodeName::from(ids::conversation("src", id)));
        let attachment = ConversationAttachmentRow::pk_recipe("c1", "f1");
        assert_eq!(node("claude_attachments", &attachment), of("c1"));
        assert_eq!(node("conversations", "c1"), of("c1"));
        assert_eq!(node("cowork_sessions", "cse_1"), of("cse_1"));
        assert_eq!(node("project_docs", "d1"), None);
        assert_eq!(node("claude_attachments", "no-separator"), None);
    }
}
