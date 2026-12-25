//! Notion's raw rows as nodes: each page with its headings, the databases
//! and unmirrored pages above them, each comment, its thread, and a card
//! for each person.

use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_contact_common::directory_parts;
use datalib_etl_notion::ingest::ids::{self, KIND_COMMENT, KIND_PAGE};
use datalib_etl_notion::ingest::schema_raw::{self as raw, remote_urls, TreeKind};
use datalib_etl_organize::{
    json, text, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::processor::NodeName;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::render::comments::{self, Thread};
use crate::render::render::{self, RENDER_VERSION, SOURCE_LABEL};
use crate::render::tree::{self, Entry};
use crate::render::{enhanced, people};

static PAGES: Table = Table {
    name: raw::PAGES,
    key: "id",
    columns: &[json("payload")],
};
/// By the page each is of.
static PAGE_MARKDOWN: Table = Table {
    name: raw::PAGE_MARKDOWN,
    key: "id",
    columns: &[text("markdown")],
};
static COMMENTS: Table = Table {
    name: raw::COMMENTS,
    key: "id",
    columns: &[
        text("discussion_id"),
        text("page_id"),
        text("parent_type"),
        text("parent_id"),
        text("created_time"),
        text("last_edited_time"),
        json("payload"),
    ],
};
/// By the block some comment hangs off.
static COMMENT_ANCHORS: Table = Table {
    name: raw::COMMENT_ANCHORS,
    key: "id",
    columns: &[text("plain_text")],
};
/// Every page, database and block above or at a page, by its Notion id.
pub static TREE: Table = Table {
    name: raw::TREE,
    key: "id",
    columns: &[
        text("kind"),
        text("title"),
        text("parent_type"),
        text("parent_id"),
        text("created_time"),
    ],
};
pub static USERS: Table = Table {
    name: raw::USERS,
    key: "id",
    columns: &[text("name"), json("payload")],
};
/// The one row of the token the download signs in with.
static ACCOUNT: Table = Table {
    name: datalib_etl::account::TABLE,
    key: "id",
    columns: &[json("payload")],
};

/// Which databases and unmirrored pages some mirrored page is under, at
/// any depth: in roots mode the raw `tree` names others too.
static ABOVE: Table = Table {
    name: "organize_above",
    // `<page> <container>`.
    key: "page_and_container",
    columns: &[
        // A `tree.id` of the raw store.
        text("container").indexed(),
    ],
};
/// Who has a card, and what it is found by.
pub static PEOPLE: Table = Table {
    name: "organize_people",
    // A Notion user id, or `<token> account` for whoever the token acts for.
    key: "person",
    columns: &[
        // Their name is not here, so that renaming someone builds nothing
        // they wrote again.
        text("handle").indexed(),
    ],
};
const ME: &str = " account";

static FUNCTIONS: &[Function] = &[
    Function::new("person", Units::Rows(&USERS))
        .and(Units::Rows(&ACCOUNT))
        .writes(&PEOPLE),
    // The page, a node for each heading in it, and what it is under.
    Function::new("page", Units::Rows(&PAGES)).writes(&ABOVE),
    Function::new("container", Units::Values(&ABOVE, "container")),
    Function::new("comment", Units::Rows(&COMMENTS)),
    Function::new("thread", Units::Values(&COMMENTS, "discussion_id")),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    Function::new("card", Units::Values(&PEOPLE, "handle")),
];

pub struct Notion {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

#[async_trait]
impl Source for Notion {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        format!("files in {}", self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &PAGES,
            &PAGE_MARKDOWN,
            &COMMENTS,
            &COMMENT_ANCHORS,
            &TREE,
            &USERS,
            &ACCOUNT,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "person" => person(unit, read).await,
            "page" => self.page(unit, read).await,
            "container" => self.container(unit, read).await,
            "comment" => self.comment(unit, read).await,
            "thread" => self.thread(unit, read).await,
            "people" => self.people(read).await,
            "card" => self.card(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let named = match table {
            raw::PAGES | raw::PAGE_MARKDOWN | raw::PAGE_COMMENTS => Some((KIND_PAGE, record)),
            raw::ATTACHMENTS | raw::REMOTE_MEDIA => {
                let page = raw::NotionAttachmentRow::owner_id_of(record);
                page.map(|page| (KIND_PAGE, page))
            }
            raw::COMMENTS => Some((KIND_COMMENT, record)),
            _ => None,
        };
        let named = named.map(|(kind, id)| NodeName::Upstream(kind, id.to_string()));
        named.into_iter().collect()
    }
}

async fn person(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let user = match read.get(&USERS, unit).await? {
        Some(user) => {
            let said = read.json(&user, "payload");
            // Only its id is held of one Notion no longer has.
            let known = said.is_some() || user.get("name").is_some();
            people::user(unit, said.as_ref()).filter(|_| known)
        }
        None => None,
    };
    let me = match read.get(&ACCOUNT, unit).await? {
        Some(me) => read.json(&me, "payload"),
        None => None,
    };
    let me = me.and_then(|me| people::account_of(&me));
    let found_by = |key: String, h: Handle| PEOPLE.row(key).set("handle", h.as_str().to_string());
    let user = user.map(|handle| found_by(unit.to_string(), handle));
    let me = me.map(|me| found_by(format!("{unit}{ME}"), me.handle));
    Ok(Output::rows(user.into_iter().chain(me)))
}

/// The uuid of the page a comment is on; none where the page is not held,
/// as a comment outlives its page.
async fn page_of(comment: &Row, source_id: &str, read: &Reader) -> anyhow::Result<Option<String>> {
    let Some(page) = comment.get("page_id") else {
        return Ok(None);
    };
    // Not `pages`, whose row changes with every edit.
    let page = read.get(&TREE, page).await?;
    let page = page.as_ref().map(Entry::of);
    let held = page.filter(|p| p.kind == Some(TreeKind::Page));
    Ok(held.and_then(|p| p.node(source_id)).map(|node| node.uuid))
}

/// Who `by`, a user object, is, and what to call them: `called`, where they
/// have no card to say.
async fn author(
    by: &Value,
    called: Option<&str>,
    read: &Reader,
) -> anyhow::Result<(Option<Handle>, Option<String>)> {
    let Some(user) = by["id"].as_str() else {
        return Ok((None, called.map(String::from)));
    };
    let card = read.get(&PEOPLE, user).await?;
    let called = called.filter(|_| card.is_none());
    Ok((
        people::handle(user, card.as_ref()),
        called.map(String::from),
    ))
}

/// The block a comment hangs off, when it hangs off one.
fn block_of(comment: &Row) -> Option<&str> {
    let on_a_block = comment.get("parent_type") == Some("block_id");
    comment.get("parent_id").filter(|_| on_a_block)
}

impl Notion {
    async fn page(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&PAGES, unit).await?;
        let Some(page) = row.and_then(|row| read.json(&row, "payload")) else {
            return Ok(Output::default());
        };
        let above = read.settle(|known| Ok(tree::above(unit, known))).await?;
        let by = page
            .get("last_edited_by")
            .or_else(|| page.get("created_by"));
        let (author, _) = author(by.unwrap_or(&Value::Null), None, read).await?;
        let body = read.get(&PAGE_MARKDOWN, unit).await?;
        let body = body.as_ref().and_then(|row| row.get("markdown"));
        let body = body.unwrap_or_default();
        let remote = remote_urls(body);
        let body = read
            .settle(|known| {
                let cx = enhanced::Context {
                    source_id: &self.source_id,
                    files_in: &self.files_in,
                    remote: &remote,
                    known,
                };
                Ok(enhanced::to_blocks(body, &cx))
            })
            .await?;
        let containers = above
            .iter()
            .filter(|e| matches!(e.kind, Some(TreeKind::Database | TreeKind::UnmirroredPage)));
        let rows = containers.map(|e| {
            let row = ABOVE.row(format!("{unit} {}", e.id));
            row.set("container", e.id.clone())
        });
        Ok(Output {
            rows: rows.collect(),
            nodes: render::page(&self.source_id, unit, &page, &above, author, body)?,
        })
    }

    async fn container(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&TREE, unit).await? else {
            return Ok(Output::default());
        };
        let entry = Entry::of(&row);
        let above = read.settle(|known| Ok(tree::above(unit, known))).await?;
        let node = match entry.kind {
            Some(TreeKind::UnmirroredPage) => {
                Some(render::unmirrored_page(&self.source_id, &entry, &above)?)
            }
            Some(TreeKind::Database) => {
                let node = entry.node(&self.source_id);
                let node = node.map(|n| n.under(&tree::below(&self.source_id, &above)));
                let place = |n| NodeParts::place(&n, Provider::Notion, SOURCE_LABEL);
                node.map(place).transpose()?
            }
            Some(TreeKind::Page | TreeKind::Block) | None => None,
        };
        Ok(Output::nodes(node))
    }

    async fn comment(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&COMMENTS, unit).await? else {
            return Ok(Output::default());
        };
        let page = page_of(&row, &self.source_id, read).await?;
        let (Some(page), Some(discussion), Some(said)) =
            (page, row.get("discussion_id"), read.json(&row, "payload"))
        else {
            return Ok(Output::default());
        };
        let author = author(&said["created_by"], comments::called(&said), read).await?;
        let url = thread_url(&row, discussion);
        let node = comments::comment(&self.source_id, unit, &said, discussion, &page, author, url)?;
        Ok(Output::nodes([node]))
    }

    async fn thread(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut rows = read.list(&COMMENTS, "discussion_id", unit).await?;
        rows.sort_by(|a, b| {
            let at = |row: &Row| {
                (
                    row.get("created_time").map(String::from),
                    row.key().to_string(),
                )
            };
            at(a).cmp(&at(b))
        });
        let Some(first) = rows.first() else {
            return Ok(Output::default());
        };
        let Some(page) = page_of(first, &self.source_id, read).await? else {
            return Ok(Output::default());
        };
        let anchor = match block_of(first) {
            Some(block) => read.get(&COMMENT_ANCHORS, block).await?,
            None => None,
        };
        let said: Vec<Value> = rows
            .iter()
            .map(|row| read.json(row, "payload").unwrap_or_default())
            .collect();
        let edited = rows
            .iter()
            .filter_map(|row| row.get("last_edited_time").or(row.get("created_time")));
        let author = author(&said[0]["created_by"], comments::called(&said[0]), read).await?;
        let sum = read
            .adds_up(&ids::discussion(&self.source_id, unit).uuid)
            .await?;
        let thread = Thread {
            discussion: unit,
            page: &page,
            said: &said,
            quotes: anchor.as_ref().and_then(|row| row.get("plain_text")),
            edited: edited.max().map(String::from),
            author,
            url: thread_url(first, unit),
        };
        Ok(Output::nodes([comments::thread(
            &self.source_id,
            thread,
            sum,
        )?]))
    }

    async fn people(&self, read: &Reader) -> anyhow::Result<Output> {
        if read.whole(&PEOPLE).await?.is_empty() {
            return Ok(Output::default());
        }
        let node = people::place(&self.source_id);
        let node = NodeParts::place(&node, Provider::Notion, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (mut names, mut is_me) = (Vec::new(), false);
        for row in read.list(&PEOPLE, "handle", unit).await? {
            let name = if let Some(token) = row.key().strip_suffix(ME) {
                is_me = true;
                let me = read.get(&ACCOUNT, token).await?;
                let me = me.and_then(|me| read.json(&me, "payload"));
                me.and_then(|me| people::account_of(&me)?.name)
            } else {
                let user = read.get(&USERS, row.key()).await?;
                user.and_then(|user| user.get("name").map(String::from))
            };
            names.extend(name.filter(|name| !names.contains(name)));
        }
        let card = people::card(&self.source_id, unit, names, is_me);
        let profile = people::profile();
        let nodes = directory_parts(&profile, &[], &[card], &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}

fn thread_url(comment: &Row, discussion: &str) -> String {
    let page = comment.get("page_id").unwrap_or_default();
    render::notion_thread_url(page, discussion, block_of(comment))
}
