//! A phone's texts and calls as nodes: each on its own, and each
//! conversation, which no row of a backup is.

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl_chat_common::organize::files_of;
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat};
use datalib_etl_organize::{text, Function, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_sms_backup_restore::ingest::schema_raw::SmsAttachmentRow;

use crate::ids;
use crate::raw::{ATTACHMENTS, CALLS, MESSAGES, READ_MARKS};
use crate::render::{self, Says, RENDER_VERSION};

/// What each text or call says of its conversation, which nothing else
/// does: its name, a group's members, the account's own number.
static SAID: Table = Table {
    name: "organize_sms_said",
    // The raw row that says it.
    key: "row",
    // A `Says`, as JSON.
    columns: &[text("says").indexed()],
};

/// Each different thing said of a conversation, once: its rows repeat the
/// same few, and one more of them builds it again without reading the rest.
static SAYINGS: Table = Table {
    name: "organize_sms_sayings",
    key: "says",
    columns: &[text("conversation").indexed()],
};

static FUNCTIONS: &[Function] = &[
    Function::new("item", Units::Rows(&MESSAGES))
        .and(Units::Rows(&CALLS))
        .writes(&SAID),
    Function::new("saying", Units::Values(&SAID, "says")).writes(&SAYINGS),
    Function::new("conversation", Units::Values(&SAYINGS, "conversation")),
];

pub struct Sms {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Sms {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!("{} files in {}", layout_params(), self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&MESSAGES, &CALLS, &ATTACHMENTS, &READ_MARKS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "item" => self.item(unit, read).await,
            "saying" => {
                let conversation = Says::parse(unit)?.conversation;
                let row = SAYINGS.row(unit).set("conversation", conversation);
                Ok(Output::rows([row]))
            }
            "conversation" => self.conversation(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

impl Sms {
    async fn item(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let text = read.get(&MESSAGES, unit).await?;
        let is_call = text.is_none();
        let row = match text {
            Some(row) => row,
            None => match read.get(&CALLS, unit).await? {
                Some(row) => row,
                None => return Ok(Output::default()),
            },
        };
        let Some(payload) = read.json(&row, "payload") else {
            return Ok(Output::default());
        };
        let key = row.get("conversation_key").unwrap_or("unknown");
        let item = if is_call {
            render::call(&self.source_id, unit, &payload)
        } else {
            let mark = read.get(&READ_MARKS, unit).await?;
            let unread = mark.is_some_and(|mark| mark.get("read") == Some("0"));
            render::message(&self.source_id, unit, &payload, unread)
        };
        let items = [item];
        let files = read
            .settle(|known| {
                let files = &self.files_in;
                Ok(files_of::<SmsAttachmentRow>(
                    &items,
                    &ATTACHMENTS,
                    unit,
                    files,
                    known,
                ))
            })
            .await?;
        let [item] = items;
        let conversation = ids::conversation(&self.source_id, key).uuid;
        let conversation = InChat {
            profile: &render::profile(),
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: conversation.clone(),
            document_uuid: conversation,
            upstream_account: None,
        };
        // One with no date comes first.
        let order = OrderKey::default().number(item.date_ms.unwrap_or(i64::MIN));
        let says = Says::of(key, &payload).to_text();
        Ok(Output {
            nodes: conversation.message(item, order, &files)?,
            rows: vec![SAID.row(unit).set("says", says)],
        })
    }

    async fn conversation(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let said = read.list(&SAYINGS, "conversation", unit).await?;
        let said: Vec<Says> = said
            .iter()
            .map(|row| Says::parse(row.key()))
            .collect::<Result<_, _>>()
            .context("what is said of it")?;
        let conversation = render::conversation(&self.source_id, unit, &said);
        let sum = read.adds_up(&conversation.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &conversation, sum)?;
        Ok(Output::nodes([own]))
    }
}
