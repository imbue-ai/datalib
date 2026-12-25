//! Granola's meetings as nodes: what each is, who was invited, its summary,
//! your notes, and each turn of its transcript.

use async_trait::async_trait;
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat, RenderProfile};
use datalib_etl_chat_common::types::NormalizedChatItem;
use datalib_etl_granola::ingest::schema_raw as raw;
use datalib_etl_organize::{json, Function, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;

use crate::ids;
use crate::meeting::{lines, Meeting};
use crate::render::{self, RENDER_VERSION};

/// The one row of who the mirror is of, by its address.
static ACCOUNT: Table = Table {
    name: raw::ACCOUNT.table,
    key: "id",
    columns: &[],
};
static MEETINGS: Table = Table {
    name: raw::MEETINGS.table,
    key: "id",
    columns: &[json("payload")],
};
/// By the meeting each is of.
static TRANSCRIPTS: Table = Table {
    name: raw::TRANSCRIPTS.table,
    key: "id",
    columns: &[json("payload")],
};

static FUNCTIONS: &[Function] = &[
    // Its invitation, its summary and the notes on it.
    Function::new("parts", Units::Rows(&MEETINGS)),
    Function::new("turns", Units::Rows(&TRANSCRIPTS)),
    Function::new("meeting", Units::Rows(&MEETINGS)),
];

pub struct Granola {
    pub source_id: String,
    /// The step the raw store is of.
    pub files_in: String,
}

#[async_trait]
impl Source for Granola {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        layout_params().to_string()
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&ACCOUNT, &MEETINGS, &TRANSCRIPTS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(meeting) = meeting(unit, read).await? else {
            return Ok(Output::default());
        };
        match name {
            "parts" => self.parts(&meeting, read).await,
            "turns" => self.turns(&meeting, unit, read).await,
            "meeting" => self.meeting(&meeting, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        if table != MEETINGS.name && table != TRANSCRIPTS.name {
            return Vec::new();
        }
        vec![ids::meeting(&self.source_id, record).into()]
    }
}

async fn meeting(id: &str, read: &Reader) -> anyhow::Result<Option<Meeting>> {
    let row = read.get(&MEETINGS, id).await?;
    let payload = row.and_then(|row| read.json(&row, "payload"));
    let meeting = payload.map(|p| Meeting::from_payload(&p)).transpose();
    Ok(meeting.unwrap_or_else(|e| {
        read.report_unread(&MEETINGS, id, &format!("{e:#}"));
        None
    }))
}

/// The address the account signs in as.
async fn account(read: &Reader) -> anyhow::Result<Option<Handle>> {
    let rows = read.whole(&ACCOUNT).await?;
    Ok(rows.first().and_then(|row| Handle::email(row.key())))
}

impl Granola {
    /// `items` as nodes of the document of `meeting`, the first at `from`.
    fn placed(
        &self,
        profile: &RenderProfile,
        meeting: &Meeting,
        from: OrderKey,
        items: Vec<NormalizedChatItem>,
    ) -> anyhow::Result<Vec<NodeParts>> {
        let document = ids::meeting(&self.source_id, &meeting.id).uuid;
        let chat = InChat {
            profile,
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: document.clone(),
            document_uuid: document,
            upstream_account: None,
        };
        let mut nodes = Vec::new();
        for (i, item) in items.into_iter().enumerate() {
            let order = from.clone().number(i as i64);
            nodes.extend(chat.message(item, order, &BlobBundle::default())?);
        }
        Ok(nodes)
    }

    async fn parts(&self, meeting: &Meeting, read: &Reader) -> anyhow::Result<Output> {
        let account = account(read).await?;
        let parts = render::parts(&self.source_id, meeting, account.as_ref());
        let before_turns = OrderKey::default().number(0);
        let nodes = self.placed(&render::profile(), meeting, before_turns, parts)?;
        Ok(Output::nodes(nodes))
    }

    async fn turns(&self, of: &Meeting, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&TRANSCRIPTS, unit).await?;
        let Some(payload) = row.and_then(|row| read.json(&row, "payload")) else {
            return Ok(Output::default());
        };
        let lines = match lines(&payload) {
            Ok(lines) => lines,
            Err(e) => {
                read.report_unread(&TRANSCRIPTS, unit, &format!("{e:#}"));
                return Ok(Output::default());
            }
        };
        let turns = lines.iter().enumerate();
        let turns = turns.map(|(i, line)| render::turn(&self.source_id, of, i, line));
        let after_parts = OrderKey::default().number(1);
        let nodes = self.placed(&render::profile(), of, after_parts, turns.collect())?;
        Ok(Output::nodes(nodes))
    }

    async fn meeting(&self, meeting: &Meeting, read: &Reader) -> anyhow::Result<Output> {
        let account = account(read).await?;
        let chat = render::chat(&self.source_id, meeting, account.as_ref());
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }
}
