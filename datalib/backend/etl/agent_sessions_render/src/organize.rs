//! What an agent-session source makes of a transcript as a whole, the same
//! in each: its document, the project over it, and the session a sub-agent
//! ran in.

use anyhow::Result;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow as _};
use datalib_etl_agent_sessions::blobs::RecordBlobRow;
use datalib_etl_chat_common::organize::CHATS;
use datalib_etl_chat_common::render::{chat_part, InChat, RenderProfile};
use datalib_etl_chat_common::types::{NormalizedChat, NormalizedChatItem};
use datalib_etl_organize::{text, NodeParts, Output, Reader, Table};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::title::first_line_name_before;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::kinds::Kind;

use crate::{parent_session_node, project_node};

/// What a sub-agent's document says of the session it ran in, apart from the
/// raw `transcripts` row, which is another after every turn of it.
pub static SESSIONS: Table = Table {
    name: "organize_sessions",
    // The raw store's id of the transcript.
    key: "transcript",
    columns: &[
        // For a sub-agent's, the transcript of the session it ran in, which
        // the raw store may not hold.
        text("ran_in").indexed(),
        text("title"),
    ],
};

/// Which blob each image of a record is.
pub static RECORD_BLOBS: Table = Table {
    name: "record_blobs",
    key: "id",
    columns: &[text("blake3")],
};

/// What a raw `transcripts` row says of its document.
#[derive(Debug, Default)]
pub struct Transcript {
    pub id: String,
    pub title: Option<String>,
    /// The directory it ran in, which is its project.
    pub cwd: Option<String>,
    /// For a sub-agent's, the transcript of the session it ran in.
    pub ran_in: Option<String>,
    pub source_url: Option<String>,
}

/// One agent-session source, by what tells it from another.
pub struct Sessions {
    pub source_id: String,
    /// The step whose blob store holds the images.
    pub files_in: String,
    pub profile: RenderProfile,
    pub project_kind: Kind,
    /// The ids of a directory's project and of a transcript's document.
    pub project_id: fn(&str, &str) -> Identity,
    pub document_id: fn(&str, &str) -> Identity,
    /// What it calls a sub-agent.
    pub sub_agent: &'static str,
}

impl Sessions {
    /// `t`'s row of `organize_chats`: its place is its project.
    pub fn place(&self, t: Transcript) -> Output {
        Output::rows([CHATS.row(t.id).set("place", t.cwd)])
    }

    /// `t`'s row of `organize_sessions`.
    pub fn session(&self, t: Transcript) -> Output {
        let row = SESSIONS.row(t.id).set("ran_in", t.ran_in);
        Output::rows([row.set("title", t.title)])
    }

    fn project_node(&self, cwd: &str) -> DataNodeRow {
        let id = (self.project_id)(&self.source_id, cwd);
        project_node(&self.source_id, self.project_kind, id)
    }

    fn session_node(&self, transcript: &str) -> DataNodeRow {
        let id = (self.document_id)(&self.source_id, transcript);
        parent_session_node(&self.source_id, self.profile.chat_kind, id, None)
    }

    fn node(&self, node: &DataNodeRow) -> Result<Output> {
        let RenderProfile {
            provider,
            source_label,
            ..
        } = &self.profile;
        Ok(Output::nodes([NodeParts::place(
            node,
            *provider,
            source_label,
        )?]))
    }

    /// The project of the transcripts that ran in `cwd`.
    pub fn project(&self, cwd: &str) -> Result<Output> {
        self.node(&self.project_node(cwd))
    }

    /// The session `unit`, which sub-agents ran in, where the raw store
    /// holds no transcript to be its document.
    pub async fn lost_session(&self, unit: &str, read: &Reader) -> Result<Output> {
        let ran_in_it = read.list(&SESSIONS, "ran_in", unit).await?;
        let held = read.get(&SESSIONS, unit).await?.is_some();
        let Some(agent) = ran_in_it.first().filter(|_| !held) else {
            return Ok(Output::default());
        };
        let placed = read.get(&CHATS, agent.key()).await?;
        let cwd = placed.as_ref().and_then(|p| p.get("place"));
        let at = cwd.map_or(Lineage::top(), |cwd| {
            Lineage::top().below(&self.project_node(cwd))
        });
        self.node(&self.session_node(unit).under(&at))
    }

    /// `t`'s own document.
    pub async fn document(&self, t: Transcript, read: &Reader) -> Result<Output> {
        let id = (self.document_id)(&self.source_id, &t.id);
        let profile = RenderProfile {
            chat_entity_kind: id.entity_kind,
            ..self.profile.clone()
        };
        let title = t.title.unwrap_or_else(|| "(untitled)".to_string());
        let name = match &t.ran_in {
            None => title.clone(),
            Some(session) => {
                let session = read.get(&SESSIONS, session).await?;
                let of = session.as_ref().and_then(|s| s.get("title"));
                let of = of.map(|title| format!(" of {title}")).unwrap_or_default();
                let after = format!(" — {}{of}", self.sub_agent);
                let own = first_line_name_before(&title, &after).unwrap_or(title.clone());
                format!("{own}{after}")
            }
        };
        let project = t.cwd.map(|cwd| self.project_node(&cwd));
        let session = t.ran_in.map(|session| self.session_node(&session));
        let sum = read.adds_up(&id.uuid).await?;
        let chat = NormalizedChat {
            containers: project.into_iter().chain(session).collect(),
            title: Some(title),
            source_url: t.source_url,
            ..NormalizedChat::new(id, name)
        };
        let own = chat_part(&profile, &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    /// `items` as nodes of the document of `transcript`, each at its key:
    /// none where the raw store holds no such transcript. Their images are
    /// filed under `file`, the transcript whose file they are in.
    pub async fn placed(
        &self,
        transcript: &str,
        file: &str,
        items: Vec<(OrderKey, NormalizedChatItem)>,
        read: &Reader,
    ) -> Result<Output> {
        let Some(placed) = read.get(&CHATS, transcript).await? else {
            return Ok(Output::default());
        };
        let document = (self.document_id)(&self.source_id, transcript).uuid;
        let project = placed.get("place").map(|cwd| self.project_node(cwd).uuid);
        let chat = InChat {
            profile: &self.profile,
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: project.unwrap_or_else(|| document.clone()),
            document_uuid: document,
            upstream_account: None,
        };
        let mut nodes = Vec::new();
        for (order, item) in items {
            let files = self.files(file, &item, read).await?;
            nodes.extend(chat.message(item, order, &files)?);
        }
        Ok(Output::nodes(nodes))
    }

    /// The bytes of `item`'s images. One the blob store has lost is said to
    /// be missing.
    async fn files(
        &self,
        file: &str,
        item: &NormalizedChatItem,
        read: &Reader,
    ) -> Result<BlobBundle> {
        read.settle(|known| {
            let mut held = BlobBundle::default();
            for image in item.attachments.iter().filter_map(|a| a.ref_id.as_deref()) {
                let edge = known.get(&RECORD_BLOBS, &RecordBlobRow::pk_recipe(file, image));
                let Some(hash) = edge.and_then(|e| e.get("blake3")) else {
                    continue;
                };
                match known.blob(hash) {
                    Some(blob) => held.add_stored(image, &self.files_in, blob, None),
                    None => held.mark_missing(image),
                }
            }
            Ok(held)
        })
        .await
    }
}
