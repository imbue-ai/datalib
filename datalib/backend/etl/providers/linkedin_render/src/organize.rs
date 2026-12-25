//! A LinkedIn export's rows as nodes: each message in its conversation,
//! what the account posted and commented by post, a card for each
//! connection, and the skills on its profile.

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat, RenderProfile};
use datalib_etl_chat_common::types::NormalizedChatItem;
use datalib_etl_contact_common::directory_parts;
use datalib_etl_organize::{text, Function, NodeParts, Output, Reader, Row, Source, Table, Units};
use datalib_etl_render::not_read::tables_not_read_row;
use datalib_etl_render::order_key::OrderKey;
use datalib_handle::Handle;
use datalib_schema::problems::{Problem, Reason, Severity};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::raw::{
    self, field, parse_date_ms, COMMENTS, CONNECTIONS, EMAILS, MESSAGES, NOT_SHOWN, SHARES,
    SKILLS,
};
use crate::render::{self, RENDER_VERSION, SOURCE_LABEL};
use crate::{connections, ids, posts, skills};

/// Which post each share is and each comment is on.
static ON_POSTS: Table = Table {
    name: "organize_on_posts",
    // The raw row.
    key: "said",
    columns: &[
        // The post, by the URN in the link on the raw row, else the link.
        text("post").indexed(),
        // `shares`, which is the post itself, or `comments`.
        text("raw_table"),
        // As the raw row writes it.
        text("date"),
    ],
};

/// Which conversation each message is in.
static IN_CHATS: Table = Table {
    name: "organize_linkedin_messages",
    // The raw row, then the CSV it is in.
    key: "message",
    // The CSV, then its `CONVERSATION ID`.
    columns: &[text("chat").indexed()],
};

static FUNCTIONS: &[Function] = &[
    Function::new("message", Units::Rows(&MESSAGES[0]))
        .and(Units::Rows(&MESSAGES[1]))
        .and(Units::Rows(&MESSAGES[2]))
        .and(Units::Rows(&MESSAGES[3]))
        .and(Units::Rows(&MESSAGES[4]))
        .writes(&IN_CHATS),
    Function::new("chat", Units::Values(&IN_CHATS, "chat")),
    // A post of the account's, or a comment it left on one.
    Function::new("said", Units::Rows(&SHARES))
        .and(Units::Rows(&COMMENTS))
        .writes(&ON_POSTS),
    // What stands for a post that is only commented on.
    Function::new("left_out", Units::Values(&ON_POSTS, "post")),
    Function::new("post", Units::Values(&ON_POSTS, "post")),
    Function::new("connection", Units::Rows(&CONNECTIONS)),
    // The place every connection is in.
    Function::new("people", Units::One("people")),
    Function::new("skill", Units::Rows(&SKILLS)),
    Function::new("skills", Units::One("skills")),
    // How much of the export no page shows.
    Function::new("not_shown", Units::One("not_shown")),
];

pub struct Linkedin {
    pub source_id: String,
}

#[async_trait]
impl Source for Linkedin {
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
        raw::shown().chain(&*NOT_SHOWN).collect()
    }
    /// A store has a table for each CSV its exports held.
    fn optional(&self) -> Vec<&'static Table> {
        self.raw()
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "message" => self.message(unit, read).await,
            "chat" => self.chat(unit, read).await,
            "said" => self.said(unit, read).await,
            "left_out" => self.left_out(unit, read).await,
            "post" => self.post(unit, read).await,
            "connection" => self.connection(unit, read).await,
            "people" => self.people(read).await,
            "skill" => self.skill(unit, read).await,
            "skills" => self.skills(read).await,
            "not_shown" => self.not_shown(read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

async fn row(table: &'static Table, id: &str, read: &Reader) -> anyhow::Result<Option<Value>> {
    let row = read.get(table, id).await?;
    Ok(row.and_then(|row| read.json(&row, "payload")))
}

async fn owner(read: &Reader) -> anyhow::Result<Option<Handle>> {
    let rows = read.whole(&EMAILS).await?;
    let emails: Vec<Value> = rows
        .iter()
        .filter_map(|row| read.json(row, "payload"))
        .collect();
    Ok(raw::owner(&emails))
}

/// The rows of [`ON_POSTS`] of one post.
struct OnPost {
    shares: Vec<Row>,
    comments: Vec<Row>,
}

impl OnPost {
    async fn read(post: &str, read: &Reader) -> anyhow::Result<Self> {
        let rows = read.list(&ON_POSTS, "post", post).await?;
        let is_share = |row: &Row| row.get("raw_table") == Some(SHARES.name);
        let (shares, comments) = rows.into_iter().partition(is_share);
        Ok(OnPost { shares, comments })
    }

    /// What the first share says.
    async fn share(&self, read: &Reader) -> anyhow::Result<Option<Value>> {
        first(&SHARES, &self.shares, read).await
    }

    async fn comment(&self, read: &Reader) -> anyhow::Result<Option<Value>> {
        first(&COMMENTS, &self.comments, read).await
    }
}

/// What the first of `rows` in `table` says.
async fn first(
    table: &'static Table,
    rows: &[Row],
    read: &Reader,
) -> anyhow::Result<Option<Value>> {
    match rows.first() {
        Some(first) => row(table, first.key(), read).await,
        None => Ok(None),
    }
}

/// By date, those with none first.
fn by_date(date_ms: Option<i64>, id: &str) -> OrderKey {
    after_the_post()
        .number(date_ms.unwrap_or(i64::MIN))
        .text(id)
}

fn after_the_post() -> OrderKey {
    OrderKey::default().number(1)
}

fn the_post(id: &str) -> OrderKey {
    OrderKey::default().number(0).text(id)
}

impl Linkedin {
    fn placed(
        &self,
        profile: &RenderProfile,
        document: String,
        order: OrderKey,
        item: NormalizedChatItem,
    ) -> anyhow::Result<Vec<NodeParts>> {
        let chat = InChat {
            profile,
            source_id: &self.source_id,
            // An export holds no file.
            files_in: "",
            place_uuid: document.clone(),
            document_uuid: document,
            upstream_account: None,
        };
        chat.message(item, order, &BlobBundle::default())
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut out = Output::default();
        for table in &MESSAGES {
            let Some(said) = row(table, unit, read).await? else {
                continue;
            };
            let csv = table.name;
            let chat = said["CONVERSATION ID"].as_str().unwrap_or("");
            let document = ids::conversation(&self.source_id, csv, chat).uuid;
            let item = render::message(&self.source_id, csv, unit, &said);
            let order = by_date(item.date_ms, unit);
            let nodes = self.placed(&render::profile(), document, order, item)?;
            out.nodes.extend(nodes);
            let row = IN_CHATS.row(format!("{unit} {csv}"));
            out.rows.push(row.set("chat", format!("{csv} {chat}")));
        }
        Ok(out)
    }

    /// Any message of a conversation says what it is called and lists
    /// everyone in it, so the first by key does.
    async fn chat(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (csv, chat) = unit.split_once(' ').context("no CSV is named")?;
        let table = MESSAGES.iter().find(|t| t.name == csv);
        let table = table.with_context(|| format!("no messages are in {csv}"))?;
        let messages = read.list(&IN_CHATS, "chat", unit).await?;
        let first = messages.first().context("no message is in it")?;
        let (first, _) = first.key().rsplit_once(' ').context("no row is named")?;
        let first = row(table, first, read).await?;
        let first = first.context("its first message does not read")?;
        let chat = render::chat(&self.source_id, csv, chat, &first);
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let own = chat_part(&render::profile(), &self.source_id, &chat, sum)?;
        Ok(Output::nodes([own]))
    }

    async fn said(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut out = Output::default();
        for (table, link) in [(&SHARES, "ShareLink"), (&COMMENTS, "Link")] {
            let Some(said) = row(table, unit, read).await? else {
                continue;
            };
            let me = owner(read).await?;
            let (item, order) = if table.name == SHARES.name {
                let item = posts::share(&self.source_id, unit, &said, me);
                (item, the_post(unit))
            } else {
                let item = posts::comment(&self.source_id, unit, &said, me);
                let order = by_date(item.date_ms, unit);
                (item, order)
            };
            let post = posts::post_of(field(&said, link), table.name, unit);
            let document = ids::post(&self.source_id, &post).uuid;
            let nodes = self.placed(&posts::profile(), document, order, item)?;
            out.nodes.extend(nodes);
            let row = ON_POSTS.row(unit).set("post", post);
            let row = row.set("raw_table", table.name.to_string());
            let date = field(&said, "Date").map(String::from);
            out.rows.push(row.set("date", date));
        }
        Ok(out)
    }

    async fn left_out(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let on_post = OnPost::read(unit, read).await?;
        if !on_post.shares.is_empty() {
            return Ok(Output::default());
        }
        let dates = on_post.comments.iter().filter_map(|c| c.get("date"));
        let first = dates.filter_map(parse_date_ms).min();
        let comment = on_post.comment(read).await?;
        let url = comment.as_ref().and_then(|c| field(c, "Link"));
        let item = posts::left_out(&self.source_id, unit, first, url);
        let document = ids::post(&self.source_id, unit).uuid;
        let nodes = self.placed(&posts::profile(), document, the_post(unit), item)?;
        Ok(Output::nodes(nodes))
    }

    async fn post(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let on_post = OnPost::read(unit, read).await?;
        let (share, comment) = (on_post.share(read).await?, on_post.comment(read).await?);
        let me = owner(read).await?;
        let post = posts::post(&self.source_id, unit, share.as_ref(), comment.as_ref(), me);
        let sum = read.adds_up(&post.chat_uuid).await?;
        let own = chat_part(&posts::profile(), &self.source_id, &post, sum)?;
        Ok(Output::nodes([own]))
    }

    async fn connection(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = row(&CONNECTIONS, unit, read).await? else {
            return Ok(Output::default());
        };
        let card = connections::card(&self.source_id, &row);
        let nodes = directory_parts(&connections::profile(), &[], &[card], &self.source_id)?;
        Ok(Output::nodes(nodes))
    }

    async fn people(&self, read: &Reader) -> anyhow::Result<Output> {
        if read.whole(&CONNECTIONS).await?.is_empty() {
            return Ok(Output::default());
        }
        let node = connections::people(&self.source_id);
        let node = NodeParts::place(&node, Provider::Linkedin, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }

    async fn skill(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = row(&SKILLS, unit, read).await? else {
            return Ok(Output::default());
        };
        let Some(name) = field(&row, "Name") else {
            let why = "a row of Skills.csv with no name";
            let what = Problem::explained(Reason::NoIdentity, Some("Name".to_string()), why);
            read.report_row(&SKILLS, unit, Severity::Error, what);
            return Ok(Output::default());
        };
        Ok(Output::nodes([skills::skill(&self.source_id, unit, name)?]))
    }

    async fn skills(&self, read: &Reader) -> anyhow::Result<Output> {
        let sum = read.adds_up(&ids::skills(&self.source_id).uuid).await?;
        if sum.item_count == 0 {
            return Ok(Output::default());
        }
        Ok(Output::nodes([skills::skills(&self.source_id, sum)?]))
    }

    async fn not_shown(&self, read: &Reader) -> anyhow::Result<Output> {
        let mut held = Vec::new();
        for table in NOT_SHOWN.iter() {
            let rows = read.whole(table).await?.len();
            if rows > 0 {
                held.push((table.name.to_string(), i64::try_from(rows)?));
            }
        }
        if let Some(problem) = tables_not_read_row(&self.source_id, &held) {
            read.report(problem);
        }
        Ok(Output::default())
    }
}
