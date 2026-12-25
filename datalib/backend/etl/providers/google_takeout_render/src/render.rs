//! What the products are drawn with: their pages, and an item and a node by
//! the account the export is of.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, FileKey, ItemKind, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem,
};
use datalib_etl_chat_common::Layout;
use datalib_etl_doc_common::record_page::Node;
use datalib_etl_doc_common::Inline;
use datalib_etl_render::blocks::{self, Block};
use datalib_etl_render::order_key::OrderKey;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::Problem;
use datalib_schema::providers::Provider;
use datalib_time::record_stamp_from_unix_millis_at;
use serde_json::Value;

use crate::raw::Record;
use crate::{ids, kinds};

/// Bump when what this crate writes for a row changes.
pub const RENDER_VERSION: u32 = 25;

/// What a product's own node is labelled with.
pub const SOURCE_LABEL: &str = "Google Takeout";

/// Who the account's own items are by.
pub const ME: &str = "Me";

// ── Pages ───────────────────────────────────────────────────────────

/// A document many raw rows are on, by how its key starts. The rest of the
/// key tells it from others of its kind; a key with no `:` at its end is
/// whole.
pub struct PageKind {
    pub key: &'static str,
    /// The product it is under, and its source label.
    pub product: &'static str,
    entity: &'static str,
    pub drawn: Drawn,
}

#[derive(Clone, Copy)]
pub enum Drawn {
    /// Messages: the kinds of the chat, of a message and of a reaction.
    Chat(Layout, [Kind; 3]),
    /// Things under headings.
    List,
}

const fn page(key: &'static str, product: &'static str, drawn: Drawn) -> PageKind {
    PageKind {
        key,
        product,
        entity: ids::KIND_FEED,
        drawn,
    }
}

const fn feed(kinds: [Kind; 3]) -> Drawn {
    Drawn::Chat(Layout::Conversation, kinds)
}

pub const SPACE: &str = "space:";
pub const VOICE: &str = "voice:";
pub const GEMINI: &str = "feed:gemini";
pub const YOUTUBE_HISTORY: &str = "feed:youtube_history";
pub const YOUTUBE_SUBSCRIPTIONS: &str = "feed:youtube_subscriptions";
pub const PHOTOS: &str = "feed:maps";
pub const MY_MAP: &str = "feed:my_map:";
pub const PLAY_BOOK: &str = "feed:play_book:";
pub const STARRED: &str = "feed:maps_starred";
pub const SAVED_LIST: &str = "feed:saved_list:";
pub const ACTIVITY: &str = "export:my_activity:";
pub const NOTEBOOK: &str = "export:notebook:";
pub const PLAY_LIST: &str = "export:play_list:";
pub const MEET_CALLS: &str = "export:meet_calls:";

pub const GOOGLE_CHAT: &str = "Google Chat";
pub const MAPS: &str = "Google Maps";
pub const NOTEBOOKLM: &str = "NotebookLM";

pub static PAGES: [PageKind; 14] = [
    PageKind {
        entity: ids::KIND_SPACE,
        ..page(
            SPACE,
            GOOGLE_CHAT,
            Drawn::Chat(
                Layout::Chat,
                [
                    kinds::GOOGLE_CHAT,
                    kinds::GOOGLE_CHAT_MESSAGE,
                    kinds::GOOGLE_CHAT_REACTION,
                ],
            ),
        )
    },
    PageKind {
        entity: ids::KIND_VOICE_CONVERSATION,
        ..page(
            VOICE,
            "Google Voice",
            Drawn::Chat(
                Layout::Chat,
                [
                    kinds::GOOGLE_VOICE_CONVERSATION,
                    kinds::GOOGLE_VOICE_MESSAGE,
                    kinds::GOOGLE_VOICE_REACTION,
                ],
            ),
        )
    },
    page(
        GEMINI,
        "Gemini",
        feed([
            kinds::GEMINI_ACTIVITY,
            kinds::GEMINI_PROMPT,
            kinds::GEMINI_REACTION,
        ]),
    ),
    page(
        YOUTUBE_HISTORY,
        "YouTube",
        feed([
            kinds::YOUTUBE_HISTORY,
            kinds::YOUTUBE_WATCH,
            kinds::YOUTUBE_REACTION,
        ]),
    ),
    page(
        YOUTUBE_SUBSCRIPTIONS,
        "YouTube",
        feed([
            kinds::YOUTUBE_SUBSCRIPTIONS,
            kinds::YOUTUBE_SUBSCRIPTION,
            kinds::YOUTUBE_REACTION,
        ]),
    ),
    page(
        PHOTOS,
        MAPS,
        feed([
            kinds::GOOGLE_MAPS_PHOTOS,
            kinds::GOOGLE_MAPS_PHOTO,
            kinds::GOOGLE_MAPS_REACTION,
        ]),
    ),
    page(
        MY_MAP,
        "My Maps",
        feed([
            kinds::MY_MAPS_MAP,
            kinds::MY_MAPS_PLACEMARK,
            kinds::MY_MAPS_REACTION,
        ]),
    ),
    page(
        PLAY_BOOK,
        "Play Books",
        feed([
            kinds::PLAY_BOOKS_BOOK,
            kinds::PLAY_BOOKS_ENTRY,
            kinds::PLAY_BOOKS_REACTION,
        ]),
    ),
    page(STARRED, MAPS, Drawn::List),
    page(SAVED_LIST, MAPS, Drawn::List),
    page(ACTIVITY, "My Activity", Drawn::List),
    page(NOTEBOOK, NOTEBOOKLM, Drawn::List),
    page(PLAY_LIST, "Google Play", Drawn::List),
    page(MEET_CALLS, "Google Meet", Drawn::List),
];

impl PageKind {
    /// The kind of the page `key` names, and which of that kind it is.
    pub fn of(key: &str) -> Option<(&'static Self, &str)> {
        PAGES.iter().find_map(|page| {
            let rest = key.strip_prefix(page.key)?;
            (rest.is_empty() || page.key.ends_with(':')).then_some((page, rest))
        })
    }

    /// The page `key` as a node, `key` being of this kind.
    pub fn identity(&self, source_id: &str, key: &str) -> Identity {
        let named = match self.key {
            SPACE => &key[SPACE.len()..],
            _ => key,
        };
        ids::feed_item(source_id, self.entity, named, None)
    }

    pub fn profile(&self) -> Option<RenderProfile> {
        let Drawn::Chat(layout, [chat_kind, message_kind, reaction_kind]) = self.drawn else {
            return None;
        };
        Some(RenderProfile {
            stamp_precision: ids::STAMP_PRECISION,
            provider: Provider::GoogleTakeout,
            source_label: self.product.to_string(),
            chat_kind,
            message_kind,
            reaction_kind,
            chat_entity_kind: self.entity,
            render_version: RENDER_VERSION,
            layout,
            remote_media: None,
        })
    }
}

/// One of Google's products, as the export's folders are: a place a person
/// opens.
pub fn product_node(source_id: &str, name: &str) -> DataNodeRow {
    let id = ids::product(source_id, name);
    DataNodeRow::new(id.uuid, source_id, kinds::GOOGLE_PRODUCT)
        .named(Some(name.to_string()))
        .upstream(id.entity_kind, id.natural_key, None)
        .place()
}

/// A page of the account's own doings, called `display`.
pub fn feed_chat(id: Identity, display: &str) -> NormalizedChat {
    NormalizedChat {
        author: Some(ME.to_string()),
        ..NormalizedChat::new(id, display.to_string())
    }
}

// ── Items ───────────────────────────────────────────────────────────

/// One of the account's own.
pub fn own_item(id: Identity, date_ms: Option<i64>, kind: Kind) -> NormalizedChatItem {
    NormalizedChatItem {
        author_kind: AuthorKind::Account,
        ..item(id, ME, date_ms, kind)
    }
}

pub fn item(id: Identity, author: &str, date_ms: Option<i64>, kind: Kind) -> NormalizedChatItem {
    NormalizedChatItem {
        author_kind: AuthorKind::Named,
        author_display: author.to_string(),
        kind_label: Some(kind),
        ..NormalizedChatItem::new(id, date_ms)
    }
}

/// Oldest first, then those with no date.
pub fn by_date(date_ms: Option<i64>, id: &str) -> OrderKey {
    let at = date_ms.unwrap_or(i64::MAX);
    OrderKey::default().number(at).text(id)
}

pub fn with_files(
    mut item: NormalizedChatItem,
    files: Vec<NormalizedAttachment>,
) -> NormalizedChatItem {
    if !files.is_empty() {
        item.kind = ItemKind::Attachment;
    }
    item.attachments = files;
    item
}

/// The file whose row of its edge table is `edge`, shown as `name` and
/// linked by `key`; its type is read off `file`, the name in the export.
pub fn attachment(edge: String, name: &str, file: &str, key: FileKey) -> NormalizedAttachment {
    NormalizedAttachment {
        href: None,
        file_name: Some(name.to_string()),
        mime_type: mime_of(file),
        byte_len: None,
        source_url: None,
        ref_id: Some(edge),
        key: Some(key),
    }
}

fn mime_of(name: &str) -> Option<String> {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    let ct = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "mp3" => "audio/mpeg",
        "amr" => "audio/amr",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "3gp" | "3gpp" => "video/3gpp",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "heic" => "image/heic",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        _ => return None,
    };
    Some(ct.to_string())
}

// ── Nodes of a page of things under headings ────────────────────────

/// The account's own, and saying nothing yet.
pub fn own_node(id: Identity, kind: Kind) -> Node {
    Node {
        by: Some((ME.to_string(), Some(Handle::me()))),
        ..Node::new(id, kind)
    }
}

/// The node of `record`, whose uuid carries its date.
pub fn dated_node(source_id: &str, entity: &'static str, record: &Record, kind: Kind) -> Node {
    let mut problems = Vec::new();
    let ms = stamp_ms(record.when(), &mut problems);
    Node {
        created_at: stamp(ms),
        problems,
        ..own_node(ids::feed_item(source_id, entity, record.id(), ms), kind)
    }
}

pub fn para(s: impl AsRef<str>) -> datalib_etl_doc_common::Block {
    datalib_etl_doc_common::Block::Para(vec![Inline::plain(s.as_ref())])
}

/// Text as a person typed it, or nothing.
pub fn typed(value: Option<&str>) -> Vec<datalib_etl_doc_common::Block> {
    let said = words(value).into_iter();
    said.map(datalib_etl_doc_common::Block::Page).collect()
}

// ── Reading a payload ───────────────────────────────────────────────

pub fn str_at<'a>(v: &'a Value, pointer: &str) -> Option<&'a str> {
    let said = v.pointer(pointer).and_then(Value::as_str);
    said.map(str::trim).filter(|s| !s.is_empty())
}

pub fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// `written` as unix millis; one that does not read is said in `problems`.
pub fn stamp_ms(written: Option<&str>, problems: &mut Vec<Problem>) -> Option<i64> {
    own_stamp_ms(written, "occurred_at", rfc_3339_ms, problems)
}

pub fn rfc_3339_ms(s: &str) -> Option<i64> {
    let at = datalib_time::parse_strict(s).ok()?;
    Some(at.to_unix_millis())
}

pub fn stamp(ms: Option<i64>) -> Option<String> {
    record_stamp_from_unix_millis_at(ms, None, ids::STAMP_PRECISION)
}

/// `value` as a person typed it, or nothing.
pub fn words(value: Option<&str>) -> Vec<Block> {
    value.map(blocks::typed).unwrap_or_default()
}

/// A link named by what it opens, under a mark for what that is.
pub fn marked_link(mark: &str, url: &str, title: &str) -> Block {
    let link = blocks::link(url, vec![blocks::text(title)]);
    Block::Para(vec![blocks::text(format!("{mark} ")), link])
}

/// HTML someone wrote: a pin's description, Gemini's answer. Pictures
/// are left to the attachments that carry them. HTML nested too deep to
/// convert is left out, and said in `problems`.
pub fn html(html: &str, problems: &mut Vec<Problem>) -> Vec<Block> {
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "img"])
        .build();
    match datalib_etl_chat_common::html::markdown(&converter, html) {
        Ok(md) => blocks::markdown(md.trim()),
        Err(too_deep) => {
            problems.push(Problem::lossy_explained(
                datalib_etl_chat_common::html::RULE,
                None,
                &too_deep.to_string(),
            ));
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::WATCHES;
    use serde_json::json;

    fn when(at: Option<&str>, payload: Value) -> (Option<i64>, Vec<Problem>) {
        let row = WATCHES.row("r").set("occurred_at", at.map(String::from));
        let mut problems = Vec::new();
        let ms = stamp_ms(Record::holding(row, payload).when(), &mut problems);
        (ms, problems)
    }

    #[test]
    fn a_stamp_reads_as_rfc_3339() {
        let (ms, problems) = when(Some("2364-03-01T09:00:00Z"), Value::Null);
        assert_eq!(ms, Some(12_438_608_400_000));
        assert!(problems.is_empty());
        let (ms, problems) = when(Some("stardate 41153.7"), Value::Null);
        assert_eq!(ms, None);
        assert_eq!(problems.len(), 1, "a stamp that will not read is said");
    }

    /// A YouTube watch whose date the ingest could not read was stored with
    /// no `occurred_at`, and rendered undated with nothing said.
    #[test]
    fn a_date_the_ingest_could_not_read_is_said() {
        let (ms, problems) = when(None, json!({"whenStr": "Mar 1, 2364, 9:00:00 AM IST"}));
        assert_eq!(ms, None);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].sample.contains("IST"), "{problems:?}");

        let (ms, problems) = when(None, json!({"channelTitle": "Starfleet Academy"}));
        assert_eq!(ms, None);
        assert!(problems.is_empty(), "a row with no date has nothing to say");
    }

    #[test]
    fn a_key_names_one_kind_of_page() {
        let kind = |key| PageKind::of(key).map(|(page, rest)| (page.key, rest));
        assert_eq!(kind("feed:maps"), Some((PHOTOS, "")));
        assert_eq!(kind("feed:maps_starred"), Some((STARRED, "")));
        assert_eq!(kind("voice:+1701"), Some((VOICE, "+1701")));
        assert_eq!(kind("export:meet_calls:"), Some((MEET_CALLS, "")));
        assert_eq!(kind("feed:warp"), None);
    }
}
