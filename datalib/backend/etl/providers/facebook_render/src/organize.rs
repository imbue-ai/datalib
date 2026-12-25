//! A Facebook export's records as nodes: each post, photo, comment,
//! reaction, message and friend on its own, and each document they are in.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl_chat_common::organize::{files_of, CHATS};
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat, RenderProfile};
use datalib_etl_chat_common::types::{NormalizedChat, NormalizedChatItem};
use datalib_etl_contact_common::{directory_parts, people_node};
use datalib_etl_facebook::ingest::schema_raw::{MediaBlobRow, CHUNK_SCOPE};
use datalib_etl_organize::{text, Function, NodeParts, Output, Reader, Row, Source, Table, Units};
use datalib_etl_render::indexed_markdown::blocking;
use datalib_etl_render::not_read::tables_not_read_row;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::common::{ts_ms, RENDER_VERSION, SOURCE_LABEL};
use crate::edits::{self, Edited, Target, Version};
use crate::ids;
use crate::messenger::{self, People};
use crate::owner::Owner;
use crate::pages::{self, Media, PageFile};
use crate::places::Place;
use crate::posts::{self, Post};
use crate::raw::{
    other_files, OtherFile, ALBUMS, COMMENTS, COMMENT_EDITS, FILES, FRIENDS, GROUPS_JOINED,
    GROUP_COMMENTS, GROUP_POSTS, MEDIA, MESSAGES, NAMED, OTHER_POSTS, POSTS, POST_EDITS, PROFILE,
    REACTIONS, THREADS,
};
use crate::{activity, albums, friends};

/// What each saved version of a post or a comment is a version of, which no
/// record says: it takes every version and every post to tell.
static VERSIONS: Table = Table {
    name: "organize_facebook_versions",
    // Whether of a post or of a comment, and the row of the edit.
    key: "edit",
    columns: &[
        // The post or comment, by its row; for one the export no longer has,
        // the last edit of it.
        text("of"),
        // The first edit of those folded together above the text they
        // became. NULL for the one that is the text now, which is not shown
        // twice, and for the last one of something gone.
        text("fold"),
    ],
};

/// Which reaction each record is of: the export has some twice, in two
/// files, with half of what it knows in each.
static REACTED: Table = Table {
    name: "organize_facebook_reactions",
    // The row of the record.
    key: "record",
    // When it was made and which it is, all the two share.
    columns: &[text("event").indexed()],
};

static FUNCTIONS: &[Function] = &[
    // The inbox a conversation is in, the group a post, the folder a file.
    Function::new("placed", Units::Rows(&THREADS))
        .and(Units::Rows(&GROUP_POSTS))
        .and(Units::Values(&FILES, "scope"))
        .writes(&CHATS),
    Function::new("place", Units::Values(&CHATS, "place")),
    // Of every post there is, and of every comment.
    Function::new("edited", Units::One(OF_POSTS))
        .and(Units::One(OF_COMMENTS))
        .writes(&VERSIONS),
    Function::new("version", Units::Rows(&VERSIONS)),
    Function::new("post", Units::Rows(&POSTS))
        .and(Units::Rows(&OTHER_POSTS))
        .and(Units::Rows(&GROUP_POSTS)),
    Function::new("post_page", Units::Rows(&POSTS))
        .and(Units::Rows(&OTHER_POSTS))
        .and(Units::Rows(&GROUP_POSTS)),
    // A post the export no longer has, by the last edit of it.
    Function::new("gone_post_page", Units::Rows(&VERSIONS)),
    Function::new("comment", Units::Rows(&COMMENTS)).and(Units::Rows(&GROUP_COMMENTS)),
    Function::new("reacted", Units::Rows(&REACTIONS)).writes(&REACTED),
    Function::new("reaction", Units::Values(&REACTED, "event")),
    // The page of all comments, and the page of all reactions.
    Function::new("feed", Units::One(COMMENTS_FEED)).and(Units::One(REACTIONS_FEED)),
    Function::new("photos", Units::Rows(&ALBUMS)),
    Function::new("album", Units::Rows(&ALBUMS)),
    Function::new("message", Units::Rows(&MESSAGES)),
    Function::new("conversation", Units::Rows(&THREADS)),
    // The place every friend is in.
    Function::new("people", Units::One("people")),
    Function::new("friend", Units::Rows(&FRIENDS)),
    // A page for each file no function above draws.
    Function::new("file", Units::Values(&FILES, "scope")),
    // What is in none of them.
    Function::new("unshown", Units::One("unshown")),
];

static POST_TABLES: &[&Table] = &[&POSTS, &OTHER_POSTS, &GROUP_POSTS];
static COMMENT_TABLES: &[&Table] = &[&COMMENTS, &GROUP_COMMENTS];

const OF_POSTS: &str = "post";
const OF_COMMENTS: &str = "comment";
const COMMENTS_FEED: &str = "comments";
const REACTIONS_FEED: &str = "reactions";

pub struct Facebook {
    source_id: String,
    /// The step whose blob store holds the files.
    files_in: String,
    /// The files of the export no function names.
    others: Vec<OtherFile>,
}

/// A raw record, and the table it is in.
struct Record {
    table: &'static Table,
    said: Value,
}

/// `row`'s record; one that is not JSON is reported, and is none.
fn record(row: &Row, read: &Reader) -> Option<Value> {
    read.json(row, "payload")
}

/// The record `id` of the first of `tables` that has it.
async fn find(
    tables: &[&'static Table],
    id: &str,
    read: &Reader,
) -> anyhow::Result<Option<Record>> {
    for table in tables {
        if let Some(row) = read.get(table, id).await? {
            let said = record(&row, read);
            return Ok(said.map(|said| Record { table, said }));
        }
    }
    Ok(None)
}

impl Edited {
    /// Of the first word of an edit's key in [`VERSIONS`].
    fn parse(said: &str) -> anyhow::Result<Self> {
        match said {
            OF_POSTS => Ok(Edited::Post),
            OF_COMMENTS => Ok(Edited::Comment),
            other => anyhow::bail!("no edits of a {other}"),
        }
    }

    fn edits(self) -> &'static Table {
        match self {
            Edited::Post => &POST_EDITS,
            Edited::Comment => &COMMENT_EDITS,
        }
    }

    /// Where what it is a version of is.
    fn tables(self) -> &'static [&'static Table] {
        match self {
            Edited::Post => POST_TABLES,
            Edited::Comment => COMMENT_TABLES,
        }
    }

    fn profile(self) -> RenderProfile {
        match self {
            Edited::Post => posts::posts_profile(),
            Edited::Comment => activity::comments_profile(),
        }
    }

    /// The words of the record `said` of `table`, which its edits are
    /// versions of.
    fn words(self, table: &Table, said: &Value) -> String {
        match self {
            Edited::Post if std::ptr::eq(table, &OTHER_POSTS) => {
                posts::other_page_text(said).to_string()
            }
            Edited::Post => posts::timeline_text(said),
            Edited::Comment => activity::comment_text(said).to_string(),
        }
    }

    /// The document the post or comment `row_id` is in.
    fn document(self, source_id: &str, row_id: &str) -> String {
        match self {
            Edited::Post => ids::post(source_id, row_id).uuid,
            Edited::Comment => ids::feed(source_id, COMMENTS_FEED).uuid,
        }
    }

    fn item(self, source_id: &str, row_id: &str, at_ms: Option<i64>) -> String {
        match self {
            Edited::Post => ids::post_text(source_id, row_id, at_ms).uuid,
            Edited::Comment => ids::comment(source_id, row_id, at_ms).uuid,
        }
    }

    /// Where `row_id`, made at `at_ms`, comes in its document, and its
    /// versions just above it: a post is alone in its own.
    fn order(self, row_id: &str, at_ms: Option<i64>, version: Option<&Version>) -> OrderKey {
        let its = match self {
            Edited::Post => OrderKey::default(),
            // One with no date comes last.
            Edited::Comment => OrderKey::default()
                .number(at_ms.unwrap_or(i64::MAX))
                .text(row_id),
        };
        match version {
            Some(v) => its.number(0).number(v.date_ms.unwrap_or(i64::MIN)),
            None => its.number(1),
        }
    }
}

#[async_trait]
impl Source for Facebook {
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
        let others = self.others.iter().map(|o| o.records);
        [&MEDIA, &FILES]
            .into_iter()
            .chain(NAMED.iter().copied())
            .chain(others)
            .collect()
    }
    /// An export has a table for each file Facebook put in it.
    fn optional(&self) -> Vec<&'static Table> {
        let others = self.others.iter().map(|o| o.records);
        NAMED.iter().copied().chain(others).collect()
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "placed" => self.placed(unit, read).await,
            "place" => self.place(unit),
            "edited" => edited(unit, read).await,
            "version" => self.version(unit, read).await,
            "post" => self.post(unit, read).await,
            "post_page" => self.post_page(unit, read).await,
            "gone_post_page" => self.gone_post_page(unit, read).await,
            "comment" => self.comment(unit, read).await,
            "reacted" => reacted(unit, read).await,
            "reaction" => self.reaction(unit, read).await,
            "feed" => self.feed(unit, read).await,
            "photos" => self.photos(unit, read).await,
            "album" => self.album(unit, read).await,
            "message" => self.message(unit, read).await,
            "conversation" => self.conversation(unit, read).await,
            "people" => self.people(read).await,
            "friend" => self.friend(unit, read).await,
            "file" => self.file(unit, read).await,
            "unshown" => self.unshown(read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        let owner = (table == MEDIA.name).then(|| MediaBlobRow::owner_id_of(record));
        let Some(record) = owner.flatten() else {
            return Vec::new();
        };
        vec![
            ids::post(&self.source_id, record).into(),
            ids::album(&self.source_id, record).into(),
            NodeName::Upstream(ids::KIND_MESSAGE, record.to_string()),
            NodeName::Upstream(ids::KIND_COMMENT, record.to_string()),
        ]
    }
}

/// Which post or comment each edit of one is a version of. A new edit may
/// be any one's, so where there are edits it reads every one of them.
async fn edited(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let of = Edited::parse(unit)?;
    let mut versions = Vec::new();
    for row in read.whole(of.edits()).await? {
        let said = record(&row, read);
        versions.extend(said.and_then(|v| Version::from_record(row.key(), &v)));
    }
    if versions.is_empty() {
        return Ok(Output::default());
    }
    let mut targets = Vec::new();
    for table in of.tables() {
        for row in read.whole(table).await? {
            targets.extend(record(&row, read).map(|said| Target {
                row_id: row.key().to_string(),
                date_ms: ts_ms(&said, "timestamp"),
                text: of.words(table, &said),
            }));
        }
    }
    let tied = edits::tied(versions, &targets).into_iter();
    Ok(Output::rows(tied.map(|t| {
        let row = VERSIONS.row(format!("{unit} {}", t.edit));
        row.set("of", t.of).set("fold", t.fold)
    })))
}

/// The saved version the row `edit` holds, where it has a text.
async fn version_of(of: Edited, edit: &str, read: &Reader) -> anyhow::Result<Option<Version>> {
    let found = find(&[of.edits()], edit, read).await?;
    Ok(found.and_then(|e| Version::from_record(edit, &e.said)))
}

async fn reacted(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let found = find(&[&REACTIONS], unit, read).await?;
    let row = found.map(|r| REACTED.row(unit).set("event", activity::event(&r.said)));
    Ok(Output::rows(row))
}

impl Facebook {
    /// `raw_db` is asked which files the export has: a table is named for
    /// its file, so no list here can hold them all.
    pub fn of_store(source_id: String, files_in: String, raw_db: &Path) -> anyhow::Result<Self> {
        let others = blocking(other_files(raw_db))
            .with_context(|| format!("list the files in {}", raw_db.display()))?;
        Ok(Facebook::of(source_id, files_in, others))
    }

    pub fn of(source_id: String, files_in: String, others: Vec<OtherFile>) -> Self {
        Facebook {
            source_id,
            files_in,
            others,
        }
    }

    async fn owner(&self, read: &Reader) -> anyhow::Result<Arc<Owner>> {
        let rows = read.whole(&PROFILE).await?;
        Ok(match rows.first() {
            Some(row) => read.once(row, || {
                Owner::from_profile(&self.source_id, record(row, read).as_ref())
            }),
            None => Arc::new(Owner::from_profile(&self.source_id, None)),
        })
    }

    /// The table of the file a page is made of, whose records no function
    /// draws. The profile and the groups joined are read for names alone.
    fn page_table(&self, scope: &str) -> Option<&'static Table> {
        let name = scope.strip_prefix(CHUNK_SCOPE)?;
        let others = self.others.iter().map(|o| o.records);
        let mut tables = [&PROFILE, &GROUPS_JOINED].into_iter().chain(others);
        tables.find(|t| t.name == name)
    }

    /// The file `scope` was read from, where a page is made of it.
    async fn page_file(&self, scope: &str, read: &Reader) -> anyhow::Result<Option<PageFile>> {
        let Some(table) = self.page_table(scope) else {
            return Ok(None);
        };
        // The first of its parts, by name.
        let parts = read.list(&FILES, "scope", scope).await?;
        Ok(parts
            .first()
            .and_then(|p| PageFile::of(table.name, p.key())))
    }

    async fn placed(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let place = if let Some(thread) = find(&[&THREADS], unit, read).await? {
            Place::Inbox(messenger::folder_of(&thread.said)).to_string()
        } else if let Some(post) = find(&[&GROUP_POSTS], unit, read).await? {
            let joined = read.whole(&GROUPS_JOINED).await?;
            let joined: Vec<Value> = joined.iter().filter_map(|r| record(r, read)).collect();
            match posts::group_of(&post.said, &posts::group_names(&joined)) {
                Some(name) => Place::Group(name).to_string(),
                None => {
                    let of = Edited::Post;
                    let at_ms = ts_ms(&post.said, "timestamp");
                    let document = of.document(&self.source_id, unit);
                    let item = of.item(&self.source_id, unit, at_ms);
                    read.report(self.problem_in(&document, Some(&item), posts::in_no_group()));
                    return Ok(Output::default());
                }
            }
        } else if let Some(file) = self.page_file(unit, read).await? {
            file.folder().to_string()
        } else {
            return Ok(Output::default());
        };
        Ok(Output::rows([CHATS.row(unit).set("place", place)]))
    }

    fn place(&self, unit: &str) -> anyhow::Result<Output> {
        let place = Place::parse(unit).with_context(|| format!("{unit} is no place"))?;
        let node = place.node(&self.source_id);
        let node = NodeParts::place(&node, Provider::Facebook, SOURCE_LABEL)?;
        Ok(Output::nodes([node]))
    }

    fn problem_in(&self, document: &str, item: Option<&str>, problem: Problem) -> ProblemRow {
        let scope = Scope::Markdown(document);
        let severity = Severity::Warning;
        ProblemRow::new(
            &self.source_id,
            Stage::Parse,
            scope,
            item,
            severity,
            problem,
        )
    }

    /// `item`, of the record `row_id`, in the document `document`.
    async fn item(
        &self,
        (profile, document, place): (RenderProfile, String, Option<String>),
        row_id: &str,
        item: NormalizedChatItem,
        order: OrderKey,
        read: &Reader,
    ) -> anyhow::Result<Output> {
        let items = [item];
        let bundle = read
            .settle(|known| {
                let files_in = &self.files_in;
                Ok(files_of::<MediaBlobRow>(
                    &items, &MEDIA, row_id, files_in, known,
                ))
            })
            .await?;
        let [item] = items;
        let place = place.as_deref().and_then(Place::parse);
        let place = place.map(|p| p.id(&self.source_id).uuid);
        let inside = InChat {
            profile: &profile,
            source_id: &self.source_id,
            files_in: &self.files_in,
            place_uuid: place.unwrap_or_else(|| document.clone()),
            document_uuid: document,
            upstream_account: None,
        };
        Ok(Output::nodes(inside.message(item, order, &bundle)?))
    }

    /// The node of the document `chat`, with what its items add up to and
    /// what is not read of the record it is.
    async fn page(
        &self,
        profile: &RenderProfile,
        mut chat: NormalizedChat,
        place: Option<String>,
        unread: Vec<Problem>,
        read: &Reader,
    ) -> anyhow::Result<Output> {
        let place = place.as_deref().and_then(Place::parse);
        chat.containers = place.map(|p| p.node(&self.source_id)).into_iter().collect();
        let sum = read.adds_up(&chat.chat_uuid).await?;
        let mut own = chat_part(profile, &self.source_id, &chat, sum)?;
        let unread = unread.into_iter();
        own.problems
            .extend(unread.map(|p| self.problem_in(&chat.chat_uuid, None, p)));
        Ok(Output::nodes([own]))
    }

    async fn version(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let tied = read.get(&VERSIONS, unit).await?.context("no version")?;
        let what = tied.get("of").context("a version of nothing")?;
        let fold = tied.get("fold");
        let (of, edit) = unit.split_once(' ').context("an edit of nothing")?;
        let of = Edited::parse(of)?;
        let version = version_of(of, edit, read).await?;
        let version = version.context("an edit with no text")?;
        let at_ms = match what == edit {
            true => version.date_ms,
            false => {
                let tables = [of.tables(), &[of.edits()]].concat();
                let made = find(&tables, what, read).await?;
                made.and_then(|m| ts_ms(&m.said, "timestamp"))
            }
        };
        let document = of.document(&self.source_id, what);
        if fold.is_none() && what != edit {
            let item = of.item(&self.source_id, what, at_ms);
            for problem in version.problems {
                read.report(self.problem_in(&document, Some(&item), problem));
            }
            return Ok(Output::default());
        }
        let owner = self.owner(read).await?;
        let item = edits::version_item(&version, of, fold, &owner);
        let order = of.order(what, at_ms, fold.map(|_| &version));
        let place = place_of(what, read).await?;
        let inside = (of.profile(), document, place);
        self.item(inside, unit, item, order, read).await
    }

    async fn read_post(&self, unit: &str, read: &Reader) -> anyhow::Result<Option<Post>> {
        let Some(post) = find(Edited::Post.tables(), unit, read).await? else {
            return Ok(None);
        };
        let owner = self.owner(read).await?;
        Ok(Some(match std::ptr::eq(post.table, &OTHER_POSTS) {
            true => posts::other_page_post(unit, &post.said, &owner),
            false => posts::timeline_post(unit, &post.said, &owner),
        }))
    }

    async fn post(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(post) = self.read_post(unit, read).await? else {
            return Ok(Output::default());
        };
        let of = Edited::Post;
        let order = of.order(unit, post.item.date_ms, None);
        let document = of.document(&self.source_id, unit);
        let inside = (of.profile(), document, place_of(unit, read).await?);
        self.item(inside, unit, post.item, order, read).await
    }

    async fn post_page(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(post) = self.read_post(unit, read).await? else {
            return Ok(Output::default());
        };
        let page = post.document(unit, &*self.owner(read).await?);
        let place = place_of(unit, read).await?;
        let profile = posts::posts_profile();
        self.page(&profile, page, place, Vec::new(), read).await
    }

    async fn gone_post_page(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(edit) = unit.strip_prefix(OF_POSTS).map(str::trim_start) else {
            return Ok(Output::default());
        };
        let tied = read.get(&VERSIONS, unit).await?;
        if tied.is_none_or(|t| t.get("of") != Some(edit)) {
            return Ok(Output::default());
        }
        let Some(last) = version_of(Edited::Post, edit, read).await? else {
            return Ok(Output::default());
        };
        let page = posts::post_not_in_export(&last, &*self.owner(read).await?);
        let profile = posts::posts_profile();
        self.page(&profile, page, None, Vec::new(), read).await
    }

    async fn comment(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let of = Edited::Comment;
        let Some(comment) = find(of.tables(), unit, read).await? else {
            return Ok(Output::default());
        };
        let item = activity::comment(unit, &comment.said, &*self.owner(read).await?);
        let order = of.order(unit, item.date_ms, None);
        let inside = (of.profile(), of.document(&self.source_id, unit), None);
        self.item(inside, unit, item, order, read).await
    }

    async fn reaction(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut records = Vec::new();
        for row in read.list(&REACTED, "event", unit).await? {
            let found = find(&[&REACTIONS], row.key(), read).await?;
            records.extend(found.map(|r| r.said));
        }
        let Some(item) = activity::reaction(&records, &*self.owner(read).await?) else {
            return Ok(Output::default());
        };
        // One with no date comes last.
        let order = OrderKey::default().number(item.date_ms.unwrap_or(i64::MAX));
        let document = ids::feed(&self.source_id, REACTIONS_FEED).uuid;
        let inside = (activity::reactions_profile(), document, None);
        self.item(inside, unit, item, order, read).await
    }

    async fn feed(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let (display, profile) = match unit {
            COMMENTS_FEED => ("Comments", activity::comments_profile()),
            REACTIONS_FEED => ("Reactions", activity::reactions_profile()),
            other => anyhow::bail!("no feed {other}"),
        };
        let feed = activity::feed(unit, display, &*self.owner(read).await?);
        let sum = read.adds_up(&feed.chat_uuid).await?;
        if sum.item_count == 0 {
            return Ok(Output::default());
        }
        let own = chat_part(&profile, &self.source_id, &feed, sum)?;
        Ok(Output::nodes([own]))
    }

    async fn photos(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(album) = find(&[&ALBUMS], unit, read).await? else {
            return Ok(Output::default());
        };
        let document = ids::album(&self.source_id, unit).uuid;
        let items = albums::album_items(unit, &album.said, &*self.owner(read).await?);
        let mut nodes = Vec::new();
        for (nth, item) in items.into_iter().enumerate() {
            let inside = (albums::albums_profile(), document.clone(), None);
            let order = OrderKey::position(nth);
            nodes.extend(self.item(inside, unit, item, order, read).await?.nodes);
        }
        Ok(Output::nodes(nodes))
    }

    async fn album(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(album) = find(&[&ALBUMS], unit, read).await? else {
            return Ok(Output::default());
        };
        let page = albums::album(unit, &album.said, &*self.owner(read).await?);
        let unread = albums::album_unread(&album.said);
        self.page(&albums::albums_profile(), page, None, unread, read)
            .await
    }

    async fn message(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = find(&[&MESSAGES], unit, read).await? else {
            return Ok(Output::default());
        };
        let thread_id = row.said.get("thread_id").and_then(Value::as_str);
        let thread_id = thread_id.unwrap_or_default();
        let Some(place) = place_of(thread_id, read).await? else {
            let what = "the export has no conversation this message is of";
            let what = Problem::explained(Reason::NotFound, Some("thread_id".into()), what);
            read.report_row(&MESSAGES, unit, Severity::Error, what);
            return Ok(Output::default());
        };
        let said = row.said.get("message").unwrap_or(&Value::Null);
        let thread = match messenger::names_a_deleted_account(said) {
            true => find(&[&THREADS], thread_id, read).await?.map(|t| t.said),
            false => None,
        };
        let people = People::of(thread_id, thread.as_ref().unwrap_or(&Value::Null));
        let item = messenger::message(&self.source_id, unit, said, &people);
        let (ms, nth) = messenger::order_in_thread(unit);
        let order = OrderKey::default().number(ms).number(nth);
        let document = ids::conversation(&self.source_id, thread_id).uuid;
        let inside = (messenger::messenger_profile(), document, Some(place));
        self.item(inside, unit, item, order, read).await
    }

    async fn conversation(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(thread) = find(&[&THREADS], unit, read).await? else {
            return Ok(Output::default());
        };
        let page = messenger::conversation(unit, &thread.said, &*self.owner(read).await?);
        let unread = messenger::conversation_unread(&thread.said);
        let place = place_of(unit, read).await?;
        self.page(&messenger::messenger_profile(), page, place, unread, read)
            .await
    }

    async fn people(&self, read: &Reader) -> anyhow::Result<Output> {
        if read.whole(&FRIENDS).await?.is_empty() {
            return Ok(Output::default());
        }
        let people = people_node(&self.source_id, ids::people(&self.source_id).uuid);
        let people = NodeParts::place(&people, Provider::Facebook, SOURCE_LABEL)?;
        Ok(Output::nodes([people]))
    }

    async fn friend(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let friend = find(&[&FRIENDS], unit, read).await?;
        let cards: Vec<_> = friend
            .map(|f| friends::friend(&self.source_id, unit, &f.said))
            .into_iter()
            .collect();
        let profile = friends::friends_profile();
        let nodes = directory_parts(&profile, &[], &cards, &self.source_id)?;
        Ok(Output::nodes(nodes))
    }

    /// The page of the file `unit` and a node for each of its records, all
    /// from one unit: a record has no id, and is told from those like it by
    /// how many come before it.
    async fn file(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let table = self.page_table(unit);
        let (Some(table), Some(file)) = (table, self.page_file(unit, read).await?) else {
            return Ok(Output::default());
        };
        let rows = read.whole(table).await?;
        let records = rows
            .iter()
            .filter_map(|r| Some((r.key(), record(r, read)?)));
        let records: Vec<(&str, Value)> = records.collect();
        if records.is_empty() {
            return Ok(Output::default());
        }
        let owner = self.owner(read).await?;
        let nodes = read
            .settle(|known| {
                let files_in = &self.files_in;
                pages::nodes(&owner, &file, &records, Media { files_in, known })
            })
            .await?;
        Ok(Output::nodes(nodes))
    }

    /// One problem for every file that has no page.
    async fn unshown(&self, read: &Reader) -> anyhow::Result<Output> {
        let mut unshown = Vec::new();
        for other in &self.others {
            let name = other.records.name;
            if place_of(&format!("{CHUNK_SCOPE}{name}"), read)
                .await?
                .is_none()
            {
                let held = read.whole(other.counted).await?.len();
                unshown.push((name.to_string(), held as i64));
            }
        }
        unshown.retain(|(_, held)| *held > 0);
        if let Some(problem) = tables_not_read_row(&self.source_id, &unshown) {
            read.report(problem);
        }
        Ok(Output::default())
    }
}

/// The place `what` is in, as [`CHATS`] has it.
async fn place_of(what: &str, read: &Reader) -> anyhow::Result<Option<String>> {
    let row = read.get(&CHATS, what).await?;
    Ok(row.and_then(|r| r.get("place").map(String::from)))
}
