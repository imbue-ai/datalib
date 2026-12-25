//! A Google Takeout's rows as nodes: each thing on its own, each page many
//! of them are on, and the products those are under.

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl::blob_cas::{BlobBundle, CasEdgeRow as _};
use datalib_etl_chat_common::organize::files_of;
use datalib_etl_chat_common::render::{chat_part, layout_params, InChat, RenderProfile};
use datalib_etl_chat_common::types::NormalizedChatItem;
use datalib_etl_doc_common::record_page::{Node, PageSource};
use datalib_etl_google_takeout::ingest::google_voice::schema_raw::VoiceAttachmentRow;
use datalib_etl_google_takeout::ingest::schema_raw::{
    ChatAttachmentRow, GeminiAttachmentRow, KeepAttachmentRow, MapsPhotoFileRow,
};
use datalib_etl_organize::{text, Function, NodeParts, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::processor::NodeName;
use datalib_id::Identity;
use datalib_schema::problems::{ProblemRow, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use serde_json::{json, Value};

use crate::exports::{self, Export};
use crate::maps::{self, SamePlace};
use crate::raw::{
    Record, BOOK_ENTRIES, CHAT_FILES, CHAT_GROUPS, CHAT_MESSAGES, CHAT_USERS, EXPORTS, FILES,
    GEMINI, GEMINI_FILES, ITEMS, PHOTOS, PHOTO_FILES, PLACEMARKS, REVIEWS, SAVED_LISTS,
    STARRED_PLACES, SUBSCRIPTIONS, VOICE_FILES, VOICE_MESSAGES, WATCHES,
};
use crate::render::{self, by_date, feed_chat, str_at, PageKind, RENDER_VERSION, SOURCE_LABEL};
use crate::{chat, gemini, ids, maps_photos, pages, voice, youtube};

/// Every message the account starred, which only its `user_info.json` says.
static STARRED: Table = Table {
    name: "organize_starred",
    // The row of `chat_users`, `|`, and the message.
    key: "star",
    columns: &[text("message").indexed()],
};

/// What another row finds a row by, where only a link or a file's name in it
/// says so.
static FOUND_BY: Table = Table {
    name: "organize_found_by",
    // The raw row.
    key: "row",
    columns: &[
        // `place:` and Google's number for it, of a review or a starred
        // place; `notebook:` and its folder, of a notebook's own record.
        text("found_by").indexed(),
    ],
};

/// What each row says of the page it is on, which nothing else does: a
/// list's name, a book's author, who a conversation is with.
static SAID: Table = Table {
    name: "organize_takeout_said",
    // The raw row that says it.
    key: "row",
    // `{"page", "product", "about"}`. No page, for a row that is one.
    columns: &[text("says").indexed()],
};

/// Each different thing said of a page, once: its rows repeat the same few,
/// and one more of them builds it again without reading the rest.
static SAYINGS: Table = Table {
    name: "organize_takeout_sayings",
    key: "says",
    columns: &[
        // As `render::PAGES` spells it.
        text("page").indexed(),
        text("product").indexed(),
    ],
};

static FUNCTIONS: &[Function] = &[
    Function::new("starred", Units::Rows(&CHAT_USERS)).writes(&STARRED),
    Function::new("found_by", Units::Rows(&REVIEWS))
        .and(Units::Rows(&STARRED_PLACES))
        .and(Units::Rows(&EXPORTS))
        .writes(&FOUND_BY),
    // A message, a video watched, a place on a list; or a whole page, where
    // a row is one: a review, a note, a list of tasks.
    Function::new("item", Units::Rows(&CHAT_MESSAGES))
        .and(Units::Rows(&VOICE_MESSAGES))
        .and(Units::Rows(&GEMINI))
        .and(Units::Rows(&WATCHES))
        .and(Units::Rows(&SUBSCRIPTIONS))
        .and(Units::Rows(&REVIEWS))
        .and(Units::Rows(&STARRED_PLACES))
        .and(Units::Rows(&PHOTOS))
        .and(Units::Rows(&SAVED_LISTS))
        .and(Units::Rows(&PLACEMARKS))
        .and(Units::Rows(&BOOK_ENTRIES))
        .and(Units::Rows(&EXPORTS))
        .writes(&SAID),
    // With it, what a map or a book says of itself at the top of its page.
    Function::new("saying", Units::Values(&SAID, "says")).writes(&SAYINGS),
    Function::new("page", Units::Values(&SAYINGS, "page")),
    // The place a product's pages are in.
    Function::new("product", Units::Values(&SAYINGS, "product")),
];

pub struct Takeout {
    pub source_id: String,
    /// The step whose blob store holds the files.
    pub files_in: String,
}

/// The nodes of one raw row, and what it says of the page they are on.
struct Made {
    nodes: Vec<NodeParts>,
    says: String,
}

impl Made {
    fn new(page: Option<&str>, product: &str, about: Value, nodes: Vec<NodeParts>) -> Self {
        let says = json!({"page": page, "product": product, "about": about});
        Made {
            nodes,
            says: says.to_string(),
        }
    }
}

#[async_trait]
impl Source for Takeout {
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
        let looked_up = [&CHAT_GROUPS, &CHAT_USERS];
        ITEMS.into_iter().chain(looked_up).chain(FILES).collect()
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "starred" => starred(unit, read).await,
            "found_by" => found_by(unit, read).await,
            "item" => self.item(unit, read).await,
            "saying" => self.saying(unit),
            "page" => self.page(unit, read).await,
            "product" => {
                let product = render::product_node(&self.source_id, unit);
                let provider = Provider::GoogleTakeout;
                let product = NodeParts::place(&product, provider, SOURCE_LABEL)?;
                Ok(Output::nodes([product]))
            }
            other => anyhow::bail!("no function {other}"),
        }
    }

    /// Looked up rather than minted: an item's uuid carries its date, which
    /// the raw key does not.
    fn nodes_of_record(&self, table: &str, id: &str) -> Vec<NodeName> {
        let (kind, record) = match table {
            "chat_messages" => (ids::KIND_MESSAGE, Some(id)),
            "chat_attachments" => (ids::KIND_MESSAGE, ChatAttachmentRow::owner_id_of(id)),
            // What it says is of every conversation.
            "chat_users" => (ids::KIND_PRODUCT, Some(render::GOOGLE_CHAT)),
            "chat_groups" => (ids::KIND_SPACE, Some(chat::space_of_dir(id))),
            "voice_messages" => (ids::KIND_VOICE_MESSAGE, Some(id)),
            "voice_attachments" => (ids::KIND_VOICE_MESSAGE, VoiceAttachmentRow::owner_id_of(id)),
            "gemini_activity" => (ids::KIND_GEMINI_PROMPT, Some(id)),
            "gemini_attachments" => (
                ids::KIND_GEMINI_PROMPT,
                GeminiAttachmentRow::owner_id_of(id),
            ),
            "youtube_watch_history" => (ids::KIND_YOUTUBE_WATCH, Some(id)),
            "youtube_subscriptions" => (ids::KIND_YOUTUBE_SUBSCRIPTION, Some(id)),
            "maps_reviews" => (ids::KIND_MAPS_REVIEW, Some(id)),
            "maps_saved_places" => (ids::KIND_MAPS_SAVED_PLACE, Some(id)),
            "maps_saved_lists" => (ids::KIND_SAVED_LIST_ITEM, Some(id)),
            "maps_photos" => (ids::KIND_MAPS_PHOTO, Some(id)),
            "maps_photo_files" => (ids::KIND_MAPS_PHOTO, MapsPhotoFileRow::owner_id_of(id)),
            "my_maps_placemarks" => (ids::KIND_MY_MAPS_PLACEMARK, Some(id)),
            "play_books_annotations" => (ids::KIND_PLAY_BOOKS_ENTRY, Some(id)),
            "export_records" => (ids::KIND_EXPORT_RECORD, Some(id)),
            "keep_attachments" => (ids::KIND_EXPORT_RECORD, KeepAttachmentRow::owner_id_of(id)),
            _ => return Vec::new(),
        };
        let named = record.map(|record| NodeName::Upstream(kind, record.to_string()));
        named.into_iter().collect()
    }
}

async fn record(table: &'static Table, id: &str, read: &Reader) -> anyhow::Result<Option<Record>> {
    let row = read.get(table, id).await?;
    Ok(row.and_then(|row| Record::of(row, read)))
}

async fn starred(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let Some(user) = record(&CHAT_USERS, unit, read).await? else {
        return Ok(Output::default());
    };
    for problem in chat::user_findings(&user.payload) {
        read.report_row(&CHAT_USERS, unit, Severity::Warning, problem);
    }
    let stars = chat::starred(&user.payload).map(|message| {
        let row = STARRED.row(format!("{unit}|{message}"));
        row.set("message", message.to_string())
    });
    Ok(Output::rows(stars))
}

async fn found_by(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let mut found_by = None;
    for table in [&REVIEWS, &STARRED_PLACES] {
        if let Some(place) = record(table, unit, read).await? {
            found_by = maps::number_of(&place.payload).map(place_numbered);
        }
    }
    if let Some(export) = record(&EXPORTS, unit, read).await? {
        found_by = exports::notebook_described(&export).map(notebook_in);
    }
    let row = found_by.map(|by| FOUND_BY.row(unit).set("found_by", by));
    Ok(Output::rows(row))
}

fn place_numbered(cid: u64) -> String {
    format!("place:{cid}")
}

fn notebook_in(folder: &str) -> String {
    format!("notebook:{folder}")
}

/// The records of `table` found by `name`.
async fn found(table: &'static Table, name: &str, read: &Reader) -> anyhow::Result<Vec<Record>> {
    let mut out = Vec::new();
    for row in read.list(&FOUND_BY, "found_by", name).await? {
        out.extend(record(table, row.key(), read).await?);
    }
    Ok(out)
}

impl Takeout {
    async fn item(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let mut out = Output::default();
        for table in ITEMS {
            let Some(record) = record(table, unit, read).await? else {
                continue;
            };
            let Some(made) = self.made_of(table, &record, read).await? else {
                continue;
            };
            out.nodes.extend(made.nodes);
            out.rows.push(SAID.row(unit).set("says", made.says));
        }
        Ok(out)
    }

    /// None for a record no page has a place for.
    async fn made_of(
        &self,
        table: &Table,
        record: &Record,
        read: &Reader,
    ) -> anyhow::Result<Option<Made>> {
        let source = self.source_id.as_str();
        let (id, says) = (record.id(), &record.payload);
        let none = Value::Null;
        let dated = |item: NormalizedChatItem| vec![(by_date(item.date_ms, id), item)];
        let made = match table.name {
            "chat_messages" => self.chat_message(record, read).await?,
            "voice_messages" => {
                let item = voice::item(source, record);
                let at = item.date_ms.unwrap_or(i64::MIN);
                let items = vec![(OrderKey::default().number(at).text(id), item)];
                let (page, about) = (voice::page(says), voice::about(says));
                self.on_chat(&page, false, about, items, Some(&VOICE_FILES), read)
                    .await?
            }
            "gemini_activity" => {
                let items = gemini::entry(source, record).into_iter().enumerate();
                let items = items.map(|(n, item)| {
                    let order = by_date(item.date_ms, id).number(n as i64);
                    (order, item)
                });
                let files = Some(&GEMINI_FILES);
                self.on_chat(render::GEMINI, false, none, items.collect(), files, read)
                    .await?
            }
            "youtube_watch_history" => {
                let items = dated(youtube::watch(source, record));
                self.on_chat(render::YOUTUBE_HISTORY, false, none, items, None, read)
                    .await?
            }
            "youtube_subscriptions" => {
                let items = vec![youtube::subscription(source, record)];
                self.on_chat(
                    render::YOUTUBE_SUBSCRIPTIONS,
                    false,
                    none,
                    items,
                    None,
                    read,
                )
                .await?
            }
            "maps_photos" => {
                let items = dated(maps_photos::photo(source, record));
                self.on_chat(render::PHOTOS, false, none, items, Some(&PHOTO_FILES), read)
                    .await?
            }
            "my_maps_placemarks" => {
                let page = format!("{}{}", render::MY_MAP, record.file());
                let items = vec![pages::placemark(source, record)];
                self.on_chat(&page, false, json!({"map": says["map"]}), items, None, read)
                    .await?
            }
            "play_books_annotations" => {
                let page = format!("{}{}", render::PLAY_BOOK, record.file());
                let items = vec![pages::book_entry(source, record)];
                self.on_chat(
                    &page,
                    false,
                    json!({"book": says["book"]}),
                    items,
                    None,
                    read,
                )
                .await?
            }
            "maps_reviews" => self.whole(render::MAPS, maps::review(source, record), Vec::new())?,
            "maps_saved_places" => {
                let node = maps::starred_place(source, record);
                let at = render::rfc_3339_ms(record.when().unwrap_or_default());
                let parts = vec![(by_date(at, id), node)];
                self.on_list(render::STARRED, none, parts, read).await?
            }
            "maps_saved_lists" => {
                let page = format!("{}{}", render::SAVED_LIST, record.file());
                let about = json!({"list": says["list"], "description": says["description"]});
                let same = match maps::number_listed(says).map(place_numbered) {
                    Some(place) => SamePlace {
                        starred: found(&STARRED_PLACES, &place, read).await?,
                        reviewed: found(&REVIEWS, &place, read).await?,
                    },
                    None => SamePlace::default(),
                };
                let parts = vec![maps::list_entry(source, record, &same)];
                self.on_list(&page, about, parts, read).await?
            }
            "export_records" => {
                let of = |known: &_| Ok(exports::export(source, record, &self.files_in, known));
                match read.settle(of).await? {
                    None => return Ok(None),
                    Some(Export::Parts { on, parts }) => {
                        self.on_list(&on, none, parts, read).await?
                    }
                    Some(Export::Whole {
                        product,
                        itself,
                        parts,
                    }) => self.whole(product, *itself, parts)?,
                }
            }
            other => anyhow::bail!("no way to draw a row of {other}"),
        };
        Ok(Some(made))
    }

    async fn chat_message(&self, record: &Record, read: &Reader) -> anyhow::Result<Made> {
        let (id, m) = (record.id(), &record.payload);
        let stars = read.list(&STARRED, "message", id).await?;
        let starter = chat::starter(id, m);
        let said = read.settle(|known| {
            let starter = starter.as_deref();
            let first = starter.and_then(|id| known.json(&CHAT_MESSAGES, id, "payload"));
            Ok((first, known.json(&CHAT_GROUPS, record.group(), "payload")))
        });
        let (first, group) = said.await?;
        let group = group.as_deref();
        let around = chat::Around {
            starred: !stars.is_empty(),
            starter: starter.as_deref().zip(first.as_deref()),
            group,
        };
        let items = chat::message(&self.source_id, id, m, &around);
        let page = format!("{}{}", render::SPACE, chat::space_of(id));
        let is_place = group.is_some_and(chat::is_space);
        let about = json!({ "group": record.group() });
        self.on_chat(&page, is_place, about, items, Some(&CHAT_FILES), read)
            .await
    }

    /// Messages on `page`, whose files are rows of `files`.
    async fn on_chat(
        &self,
        page: &str,
        is_place: bool,
        about: Value,
        items: Vec<(OrderKey, NormalizedChatItem)>,
        files: Option<&'static Table>,
        read: &Reader,
    ) -> anyhow::Result<Made> {
        let (kind, profile) = chat_kind(page)?;
        let chat = self.in_chat(page, kind, &profile, is_place);
        let mut nodes = Vec::new();
        for (order, item) in items {
            let carried = std::slice::from_ref(&item);
            let bundle = match files {
                Some(edges) => {
                    let id_of = |file: &str| file.to_string();
                    let of = |known: &_| Ok(files_of(carried, edges, id_of, &self.files_in, known));
                    read.settle(of).await?
                }
                None => BlobBundle::default(),
            };
            nodes.extend(chat.message(item, order, &bundle)?);
        }
        Ok(Made::new(Some(page), kind.product, about, nodes))
    }

    fn in_chat<'a>(
        &'a self,
        page: &str,
        kind: &PageKind,
        profile: &'a RenderProfile,
        is_place: bool,
    ) -> InChat<'a> {
        let document_uuid = kind.identity(&self.source_id, page).uuid;
        let place_uuid = match is_place {
            true => document_uuid.clone(),
            false => ids::product(&self.source_id, kind.product).uuid,
        };
        InChat {
            profile,
            source_id: &self.source_id,
            files_in: &self.files_in,
            document_uuid,
            place_uuid,
            upstream_account: None,
        }
    }

    fn pages_of<'a>(&'a self, product: &'a str) -> PageSource<'a> {
        PageSource {
            source_id: &self.source_id,
            provider: Provider::GoogleTakeout,
            source_label: product,
            render_version: RENDER_VERSION,
        }
    }

    /// Things on `page`.
    async fn on_list(
        &self,
        page: &str,
        about: Value,
        parts: Vec<(OrderKey, Node)>,
        read: &Reader,
    ) -> anyhow::Result<Made> {
        let (kind, _) = PageKind::of(page).with_context(|| format!("no page {page}"))?;
        let (document, _) = self.page_id(kind, page, read).await?;
        let product = render::product_node(&self.source_id, kind.product);
        let pages = self.pages_of(kind.product);
        let nodes = parts
            .into_iter()
            .map(|(order, node)| pages.part(node, &product, &document.uuid, order));
        let nodes = nodes.collect::<anyhow::Result<_>>()?;
        Ok(Made::new(Some(page), kind.product, about, nodes))
    }

    /// A page one row holds all of.
    fn whole(&self, product: &str, itself: Node, parts: Vec<Node>) -> anyhow::Result<Made> {
        let folder = render::product_node(&self.source_id, product);
        let pages = self.pages_of(product);
        let document = itself.id.uuid.clone();
        let mut nodes = vec![pages.page(itself, &folder, parts.len() as i64)?];
        for (nth, part) in parts.into_iter().enumerate() {
            let order = OrderKey::position(nth);
            nodes.push(pages.part(part, &folder, &document, order)?);
        }
        Ok(Made::new(None, product, Value::Null, nodes))
    }

    /// The node of `page`; for a notebook its own record's, where that is
    /// held, and the record.
    async fn page_id(
        &self,
        kind: &PageKind,
        page: &str,
        read: &Reader,
    ) -> anyhow::Result<(Identity, Option<Record>)> {
        if let Some(folder) = page.strip_prefix(render::NOTEBOOK) {
            let own = found(&EXPORTS, &notebook_in(folder), read).await?;
            if let Some(own) = own.into_iter().next() {
                return Ok((exports::notebook_id(&self.source_id, &own), Some(own)));
            }
        }
        Ok((kind.identity(&self.source_id, page), None))
    }

    fn saying(&self, unit: &str) -> anyhow::Result<Output> {
        let says: Value = serde_json::from_str(unit).context("what a row says")?;
        let text = |key: &str| says[key].as_str().map(String::from);
        let row = SAYINGS.row(unit).set("page", text("page"));
        let mut nodes = Vec::new();
        if let Some(page) = says["page"].as_str() {
            if let Some((order, note)) = pages::note(&self.source_id, page, &says["about"]) {
                let (kind, profile) = chat_kind(page)?;
                let chat = self.in_chat(page, kind, &profile, false);
                nodes = chat.message(note, order, &BlobBundle::default())?;
            }
        }
        Ok(Output {
            nodes,
            rows: vec![row.set("product", text("product"))],
        })
    }

    async fn page(&self, page: &str, read: &Reader) -> anyhow::Result<Output> {
        let (kind, of) = PageKind::of(page).with_context(|| format!("no page {page}"))?;
        let mut about = Vec::new();
        for said in read.list(&SAYINGS, "page", page).await? {
            let mut says: Value = serde_json::from_str(said.key()).context("what a row says")?;
            about.push(says["about"].take());
        }
        let first = about.first().context("no row is on it")?;
        let (id, notebook) = self.page_id(kind, page, read).await?;
        let sum = read.adds_up(&id.uuid).await?;
        let product = render::product_node(&self.source_id, kind.product);

        let Some(profile) = kind.profile() else {
            let ranges = |node: Node| Node {
                created_at: sum.first.clone(),
                modified_at: sum.last.clone(),
                ..node
            };
            let itself = match kind.key {
                render::STARRED => ranges(maps::list_page(id, "Starred places", None)),
                render::SAVED_LIST => {
                    let name = str_at(first, "/list").unwrap_or("Saved list");
                    maps::list_page(id, name, str_at(first, "/description"))
                }
                render::NOTEBOOK => exports::notebook(id, of, notebook.as_ref()),
                kind => ranges(exports::records_page(id, kind, of)),
            };
            let pages = self.pages_of(kind.product);
            let own = pages.page(itself, &product, sum.item_count)?;
            return Ok(Output::nodes([own]));
        };

        let (mut chat, findings) = match kind.key {
            render::SPACE => {
                let mut group = None;
                for said in about.iter().filter_map(|a| str_at(a, "/group")) {
                    if group.is_none() {
                        group = record(&CHAT_GROUPS, said, read).await?;
                    }
                }
                let users = read.whole(&CHAT_USERS).await?;
                let users = users.into_iter().filter_map(|row| Record::of(row, read));
                let me = users.filter_map(|user| chat::address(&user.payload)).next();
                let group = group.as_ref().map(|group| &group.payload);
                chat::space(id, group, me.into_iter().collect())
            }
            render::VOICE => (voice::conversation(id, of, &about), Vec::new()),
            render::MY_MAP => pages::map(id, first),
            render::PLAY_BOOK => pages::book(id, first),
            render::GEMINI => (feed_chat(id, "Gemini"), Vec::new()),
            render::YOUTUBE_HISTORY => (feed_chat(id, "YouTube history"), Vec::new()),
            render::YOUTUBE_SUBSCRIPTIONS => (feed_chat(id, "YouTube subscriptions"), Vec::new()),
            render::PHOTOS => (feed_chat(id, "Photos and videos"), Vec::new()),
            other => anyhow::bail!("no way to draw the page {other}"),
        };
        chat.containers = vec![product];
        let mut own = chat_part(&profile, &self.source_id, &chat, sum)?;
        let uuid = own.uuid().to_string();
        own.problems.extend(findings.into_iter().map(|problem| {
            ProblemRow::new(
                &self.source_id,
                Stage::Parse,
                Scope::Markdown(&uuid),
                Some(&uuid),
                Severity::Warning,
                problem,
            )
        }));
        Ok(Output::nodes([own]))
    }
}

/// `page`, which is drawn as a chat, and how.
fn chat_kind(page: &str) -> anyhow::Result<(&'static PageKind, RenderProfile)> {
    let kind = PageKind::of(page).map(|(kind, _)| kind);
    let drawn = kind.and_then(|kind| Some((kind, kind.profile()?)));
    drawn.with_context(|| format!("{page} is no chat"))
}
