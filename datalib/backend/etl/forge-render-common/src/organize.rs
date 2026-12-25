//! A forge's raw rows as nodes: each change request, each comment, the
//! parts of a page they sit in, and the repositories over them.

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl_contact_common::kinds::CONTACT;
use datalib_etl_contact_common::{
    account_directory, directory_parts, AccountIds, ContactRenderProfile,
};
use datalib_etl_forge_ingest_common::split_item_key;
use datalib_etl_organize::{
    json, text, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::problem::NodeName;
use datalib_id::{edge_id, Identity};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::edges::{EdgeKind, EdgeRow};

use crate::page::{Page, Part};
use crate::{ChangeRequest, Comment, ForgeProfile};

/// The account the download is signed in as.
static ACCOUNT: Table = Table {
    name: datalib_etl::account::TABLE,
    key: "id",
    columns: &[json("payload")],
};
/// What each comment is on. A comparison of two raw commits starts from the
/// rows that differ, and where that is a comment, this is what names its page
/// and the repository over it.
static ON: Table = Table {
    name: "organize_on",
    // `<raw row> <raw table>`.
    key: "id",
    columns: &[text("change_request").indexed()],
};
/// What a comment needs of the change request it is on, apart from its raw
/// row, which is another after every comment.
static CHANGE_REQUESTS: Table = Table {
    name: "organize_change_requests",
    // The raw store's, `<repository>#<number>`.
    key: "id",
    columns: &[
        text("uuid"),
        // The forge's own numeric `id`.
        text("forge_id"),
        // The repository: a JSON array of the forge's id for it and its
        // name.
        text("container").indexed(),
        text("url"),
    ],
};
/// Each name a repository goes by, one for each until a rename has reached
/// all its change requests.
static CONTAINERS: Table = Table {
    name: "organize_containers",
    // As `container` is above.
    key: "container",
    columns: &[text("forge_id").indexed()],
};
/// Where each comment sits.
static PLACED: Table = Table {
    name: "organize_comments",
    // `<raw row> <raw table> <n>`, for the nth comment of a raw row.
    key: "id",
    columns: &[
        // The part of a page it is in, as a unit of `part`: a JSON array of
        // the change request, the list, and for a list that has threads the
        // file and line one is at, NULL here and in `thread`.
        text("list").indexed(),
        text("thread").indexed(),
    ],
};

/// A forge's functions, over the raw tables of a [`ForgeProfile`].
pub const fn functions(
    change_requests: &'static Table,
    comments: &'static [&'static Table],
) -> [Function; 9] {
    let change_requests = Units::Rows(change_requests);
    let mut on = Function::new("on", Units::Rows(comments[0]));
    let mut comment = Function::new("comment", Units::Rows(comments[0]));
    let mut n = 1;
    while n < comments.len() {
        on = on.and(Units::Rows(comments[n]));
        comment = comment.and(Units::Rows(comments[n]));
        n += 1;
    }
    [
        on.writes(&ON),
        Function::new("placed", change_requests)
            .and(Units::Values(&ON, "change_request"))
            .writes(&CHANGE_REQUESTS),
        Function::new("named", Units::Values(&CHANGE_REQUESTS, "container")).writes(&CONTAINERS),
        comment.writes(&PLACED),
        // What it was opened with.
        Function::new("description", change_requests),
        Function::new("part", Units::Values(&PLACED, "list")).and(Units::Values(&PLACED, "thread")),
        Function::new("change_request", change_requests).and(Units::Rows(&CHANGE_REQUESTS)),
        Function::new("container", Units::Values(&CONTAINERS, "forge_id")),
        // The account's card, and the place it is in.
        Function::new("account", Units::One("account")),
    ]
}

/// A source of change requests.
pub struct Forge {
    pub profile: &'static ForgeProfile,
    pub source_id: String,
    /// The step whose blob store holds the bodies' images.
    pub files_in: String,
}

#[async_trait]
impl Source for Forge {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        self.profile.render_version
    }
    fn params(&self) -> String {
        format!("files in {}", self.files_in)
    }
    fn raw(&self) -> Vec<&'static Table> {
        let own = [&ACCOUNT, self.profile.change_requests];
        own.into_iter()
            .chain(self.profile.comments.iter().copied())
            .collect()
    }
    fn functions(&self) -> &'static [Function] {
        self.profile.functions
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "on" => self.on(unit, read).await,
            "placed" => self.placed(unit, read).await,
            "named" => named(unit),
            "comment" => self.comment(unit, read).await,
            "description" => self.description(unit, read).await,
            "change_request" => self.change_request(unit, read).await,
            "part" => self.part(unit, read).await,
            "container" => self.container(unit, read).await,
            "account" => self.account(read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    /// The change request a record is, or is a file of: a file's key names
    /// its owner before the last `#`.
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let files = [self.profile.attachments, self.profile.remote_media];
        let unit = if table == self.profile.change_requests.name {
            Some(record)
        } else if files.contains(&table) {
            record.rsplit_once('#').map(|(owner, _)| owner)
        } else {
            None
        };
        let made = unit.map(|unit| NodeName::MadeFor("change_request", unit.to_string()));
        made.into_iter().collect()
    }
}

fn named(container: &str) -> anyhow::Result<Output> {
    let (id, _): (String, String) = serde_json::from_str(container)?;
    Ok(Output::rows([CONTAINERS
        .row(container.to_string())
        .set("forge_id", id)]))
}

impl Forge {
    /// What the change request `unit` says, and its repository's name and
    /// its number.
    async fn says(
        &self,
        unit: &str,
        read: &Reader,
    ) -> anyhow::Result<Option<(ChangeRequest, String, u32)>> {
        let row = read.get(self.profile.change_requests, unit).await?;
        let payload = row.and_then(|row| read.json(&row, "payload"));
        let says = payload.and_then(|p| (self.profile.change_request)(&self.source_id, &p));
        let of = split_item_key(unit, self.profile.number_sigil);
        Ok(says
            .zip(of)
            .map(|(says, (container, number))| (says, container, number)))
    }

    async fn on(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut rows = Vec::new();
        for table in self.profile.comments.iter().copied() {
            if let Some(row) = read.get(table, unit).await? {
                let on = row.get("change_request").map(str::to_string);
                let key = format!("{unit} {}", table.name);
                rows.push(ON.row(key).set("change_request", on));
            }
        }
        Ok(Output::rows(rows))
    }

    async fn placed(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some((says, name, _)) = self.says(unit, read).await? else {
            return Ok(Output::default());
        };
        let forge_id = says.container.map_or(name.clone(), |id| id.to_string());
        let row = CHANGE_REQUESTS
            .row(unit.to_string())
            .set("uuid", says.id.uuid)
            .set("forge_id", says.id.natural_key)
            .set("container", serde_json::to_string(&(forge_id, name))?)
            .set("url", says.url);
        Ok(Output::rows([row]))
    }

    /// The page of the change request `id`; none for one the raw store does
    /// not hold.
    async fn page(&self, id: &str, read: &Reader) -> anyhow::Result<Option<Page<'_>>> {
        let Some(row) = read.get(&CHANGE_REQUESTS, id).await? else {
            return Ok(None);
        };
        let of = |column| row.get(column).map(str::to_string);
        let container = row.get("container").context("it is in no repository")?;
        let (container, _): (String, String) = serde_json::from_str(container)?;
        Ok(Some(Page {
            forge: self,
            raw_id: id.to_string(),
            uuid: of("uuid").context("no uuid")?,
            forge_id: of("forge_id").context("no forge_id")?,
            container_uuid: (self.profile.container_id)(&self.source_id, &container).uuid,
            url: of("url"),
        }))
    }

    async fn comment(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut out = Output::default();
        for table in self.profile.comments.iter().copied() {
            let Some(row) = read.get(table, unit).await? else {
                continue;
            };
            let on = row.get("change_request").context("it is on nothing")?;
            let Some(page) = self.page(on, read).await? else {
                continue;
            };
            let said = self.comments(table, &row, &page, read);
            for (n, c) in said.iter().enumerate() {
                let first = match &c.in_reply_to {
                    None => None,
                    Some(id) => match said.iter().find(|c| c.id.natural_key == *id) {
                        Some(held) => Some(held.clone()),
                        None => self.first(table, id, &page, read).await?,
                    },
                };
                let part = Part::of(c, first.as_ref().unwrap_or(c));
                let mut node = page.comment(c, &part)?;
                node.edges
                    .extend(first.map(|to| reply(&page.uuid, &c.id, &to.id)));
                out.nodes.push(node);
                let list = part.list().unit(on);
                let thread = part.is_thread().then(|| part.unit(on));
                let key = format!("{unit} {} {n:04}", table.name);
                out.rows
                    .push(PLACED.row(key).set("list", list).set("thread", thread));
            }
        }
        Ok(out)
    }

    fn comments(&self, table: &Table, row: &Row, on: &Page, read: &Reader) -> Vec<Comment> {
        let payload = read.json(row, "payload").unwrap_or_default();
        (self.profile.comments_of)(&self.source_id, table.name, &payload, on.url.as_deref())
    }

    /// The comment of `table` a thread began with.
    async fn first(
        &self,
        table: &'static Table,
        id: &str,
        on: &Page<'_>,
        read: &Reader,
    ) -> anyhow::Result<Option<Comment>> {
        let row = read.get(table, id).await?;
        Ok(row.and_then(|row| self.comments(table, &row, on, read).into_iter().next()))
    }

    async fn description(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (says, page) = (self.says(unit, read).await?, self.page(unit, read).await?);
        let made = says
            .zip(page)
            .map(|((says, ..), page)| page.description(&says));
        Ok(Output::nodes(made.transpose()?.flatten()))
    }

    async fn change_request(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (says, page) = (self.says(unit, read).await?, self.page(unit, read).await?);
        let (Some((says, container, number)), Some(page)) = (says, page) else {
            return Ok(Output::default());
        };
        let sum = read.adds_up(&page.uuid).await?;
        let own = page.own(&says, &container, number, sum.item_count)?;
        Ok(Output::nodes([own]))
    }

    async fn part(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (on, part) = Part::of_unit(unit)?;
        let page = self.page(&on, read).await?;
        let page = page.context("a comment is on a change request that is not there")?;
        Ok(Output::nodes([page.part(&part)?]))
    }

    async fn container(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let names = read.list(&CONTAINERS, "forge_id", unit).await?;
        let last = names.last().context("a repository with no name")?;
        let (_, name): (String, String) = serde_json::from_str(last.key())?;
        let id = (self.profile.container_id)(&self.source_id, unit);
        let node = DataNodeRow::new(id.uuid, &self.source_id, self.profile.container_kind)
            .named(name)
            .upstream(id.entity_kind, id.natural_key, None)
            .place();
        let ForgeProfile {
            provider,
            source_label,
            ..
        } = self.profile;
        Ok(Output::nodes([NodeParts::place(
            &node,
            *provider,
            source_label,
        )?]))
    }

    async fn account(&self, read: &Reader) -> anyhow::Result<Output> {
        let rows = read.whole(&ACCOUNT).await?;
        let payload = rows.first().and_then(|row| read.json(row, "payload"));
        let account = payload.and_then(|p| (self.profile.account)(&p));
        let (source_id, forge) = (&self.source_id, self.profile);
        let (places, cards) = account_directory(account.as_ref(), source_id, |h| AccountIds {
            people: (forge.people_id)(source_id).uuid,
            card: (forge.user_id)(source_id, h.as_str()).uuid,
        });
        let profile = ContactRenderProfile {
            provider: forge.provider,
            source_label: forge.source_label.to_string(),
            contact_kind: CONTACT,
            contact_entity_kind: (forge.user_id)(source_id, "").entity_kind,
            render_version: forge.render_version,
        };
        Ok(Output::nodes(directory_parts(
            &profile, &places, &cards, source_id,
        )?))
    }
}

/// An edge from the comment `from` to the one it replies to.
fn reply(document: &str, from: &Identity, to: &Identity) -> EdgeRow {
    EdgeRow {
        kind: EdgeKind::ReplyTo.as_i64(),
        edge_uuid: edge_id(document, Some(&from.uuid), document, Some(&to.uuid), None),
        src_document_uuid: document.to_string(),
        src_anchor_uuid: Some(from.uuid.clone()),
        dst_document_uuid: document.to_string(),
        dst_anchor_uuid: Some(to.uuid.clone()),
        label: None,
    }
}
