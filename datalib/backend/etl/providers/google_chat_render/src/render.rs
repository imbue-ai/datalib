//! A Google Chat space as the shared chat model: one document per space,
//! group chat or direct message, its messages in time order. A reply in
//! a thread points at the thread's first message.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl::blob_cas::BlobBundle;
use datalib_etl::progress::Progress;
use datalib_etl_chat_common::mrkdwn::{to_commonmark, Dialect, Named};
use datalib_etl_chat_common::render::{ChatRenderer, RenderProfile};
use datalib_etl_chat_common::types::{
    AuthorKind, ItemKind, NamedPerson, NormalizedAttachment, NormalizedChat, NormalizedChatItem,
    NormalizedDoc, NormalizedReaction, UpstreamRef,
};
use datalib_etl_chat_common::{render_paged, FileKey, Page, PageEnd, PagedChats, TextFormat};
use datalib_etl_contact_common::{people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_google_chat::ingest::schema_raw::{
    GoogleChatAttachmentRow, ACCOUNT, MEMBERS, SPACES, USERS,
};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::html::{escape_md_block, escape_md_inline, escape_name_inline};
use datalib_etl_render::indexed_markdown::WHOLE_TABLE;
use datalib_etl_render::inputs::Inputs;
use datalib_etl_render::message::chip_link;
use datalib_etl_render::pages::{PageSize, RenderUnitPages};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::formatted::{as_mrkdwn, mentioned_user};
use crate::ids;
use crate::store::{text, Conversation, Member, Message, Shared, Space, Store};

/// Bump when the rendered output changes in a way that must invalidate
/// stale documents.
pub const RENDER_VERSION: u32 = 3;

/// Spaces read at once: a busy space is a great many messages, so far
/// fewer than the shared page of render units.
const SPACES_PER_PAGE: usize = 20;

pub const SOURCE_LABEL: &str = "Google Chat";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::GoogleChat,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: datalib_etl_chat_common::kinds::GOOGLE_CHAT,
        message_kind: datalib_etl_chat_common::kinds::GOOGLE_CHAT_MESSAGE,
        reaction_kind: datalib_etl_chat_common::kinds::GOOGLE_CHAT_REACTION,
        chat_entity_kind: ids::KIND_SPACE,
        render_version: RENDER_VERSION,
        text_format: TextFormat::Markdown,
        layout: datalib_etl_chat_common::Layout::Chat,
        remote_media: None,
    }
}

/// Renders every space `store` hands out, a page at a time; `on_page` is
/// called with how each page ended before the next is read.
pub fn render_store(
    store: &Store,
    source_id: &str,
    size: PageSize,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
    on_page: &mut dyn FnMut(PageEnd) -> Result<()>,
) -> Result<()> {
    tracing::info!(
        source = source_id,
        spaces = store.conversations,
        cold_start = store.render.is_none(),
        "[render] google_chat dolt_diff scan"
    );
    let profile = profile();
    let mut renderer = ChatRenderer::new(
        &profile,
        source_id,
        &store.blob_step,
        store.conversations,
        progress,
        on_doc_complete,
    );
    let pages = store.pages(size.render_units.min(SPACES_PER_PAGE));
    let chats = Chats { store, source_id };
    render_paged(&chats, pages, size.bytes, &mut renderer, on_page).context("google_chat render")
}

struct Chats<'a> {
    store: &'a Store,
    source_id: &'a str,
}

impl PagedChats for Chats<'_> {
    type Conversation = Conversation;

    fn next_page(&self, pages: &mut RenderUnitPages) -> Result<Option<Page<Conversation>>> {
        self.store.next_page(pages)
    }

    fn attachment_bytes(&self, c: &Conversation) -> u64 {
        c.attachment_bytes()
    }

    fn load_blobs(&self, batch: &[&Conversation]) -> Result<Vec<Conversation>> {
        self.store.load_blobs(batch)
    }

    fn chat(&self, c: &Conversation) -> NormalizedChat {
        build_chat(&self.store.shared, c, self.source_id)
    }

    fn blobs<'c>(&self, c: &'c Conversation) -> &'c BlobBundle {
        &c.blobs
    }
}

/// Where a space opens in Google Chat on the web.
fn link(space: &Space) -> Option<String> {
    let id = space.name.strip_prefix("spaces/")?;
    let kind = if space.direct { "dm" } else { "room" };
    Some(format!("https://chat.google.com/{kind}/{id}"))
}

fn ms(created: u64) -> Option<i64> {
    i64::try_from(created / 1000).ok()
}

/// What building one space's messages looks up.
struct Building<'a> {
    source_id: &'a str,
    /// The space's members, by user name.
    members: HashMap<&'a str, &'a Member>,
    anywhere: &'a BTreeMap<String, Member>,
    users: &'a BTreeMap<String, String>,
    inputs: &'a Inputs,
    /// The first message of each thread, by the thread's name.
    starters: HashMap<&'a str, &'a Message>,
}

fn thread_of(m: &Message) -> Option<&str> {
    m.raw.pointer("/thread/name").and_then(Value::as_str)
}

fn is_reply(m: &Message) -> bool {
    m.raw.get("threadReply").and_then(Value::as_bool) == Some(true)
}

fn build_chat(shared: &Shared, c: &Conversation, source_id: &str) -> NormalizedChat {
    let space = shared.spaces.get(&c.space).cloned().unwrap_or(Space {
        name: c.space.clone(),
        ..Default::default()
    });
    let members: HashMap<&str, &Member> = shared
        .members
        .get(&c.space)
        .into_iter()
        .flatten()
        .map(|m| (m.user.as_str(), m))
        .collect();
    let mut starters: HashMap<&str, &Message> = HashMap::new();
    for m in &c.messages {
        if let Some(thread) = thread_of(m).filter(|_| !is_reply(m)) {
            starters.entry(thread).or_insert(m);
        }
    }
    let b = Building {
        source_id,
        members,
        anywhere: &shared.anywhere,
        users: &shared.users,
        inputs: &c.inputs,
        starters,
    };
    c.inputs.read(SPACES, &c.space);
    for member in b.members.values() {
        c.inputs.read(MEMBERS, &member.id);
    }
    for m in &c.messages {
        if let Some(user) = m.raw.pointer("/sender/name").and_then(Value::as_str) {
            c.inputs.read(USERS, user);
        }
    }
    let named_after = match &space.display {
        Some(_) => Vec::new(),
        None => b.named_after(&c.messages),
    };
    let display = match (&space.display, named_after.is_empty()) {
        (Some(name), _) => name.clone(),
        (None, false) => {
            let names: Vec<&str> = named_after.iter().map(|p| p.shown.as_str()).collect();
            names.join(", ")
        }
        (None, true) => c.space.clone(),
    };
    let id = ids::space(source_id, &c.space);
    NormalizedChat {
        named_after,
        id: c.space.clone(),
        containers: Vec::new(),
        filed_under: Vec::new(),
        chat_uuid: id.uuid.clone(),
        display,
        title: space.display.clone(),
        author: None,
        external_id: Some(id.natural_key),
        source_url: link(&space),
        upstream_account: None,
        render_units: vec![NormalizedDoc {
            orphan_reactions: Vec::new(),
            document_uuid: id.uuid,
            source_ref: None,
            items: c.messages.iter().map(|m| b.item(m)).collect(),
        }],
        // Each member's card is under `People` ([`directory`]).
        account_handles: Vec::new(),
        inputs: c.inputs.declared(),
    }
}

impl Building<'_> {
    /// Who a person is: their membership's name and address where the
    /// space lists them, or another space does; else the name Google gave
    /// the sender, which for a deleted account is "Deleted User" with no
    /// address. A space that refuses its members (a direct message with a
    /// deleted account) lists nobody.
    fn person(&self, user: &str) -> (String, Option<Handle>) {
        let member = self.members.get(user).copied().or_else(|| {
            let found = self.anywhere.get(user);
            // Not found, they may join a space later: any membership is
            // then an input.
            let row = found.map_or(WHOLE_TABLE, |m| m.id.as_str());
            self.inputs.read(MEMBERS, row);
            found
        });
        let handle = member
            .and_then(|m| m.email.as_deref())
            .and_then(Handle::email);
        let shown = member
            .and_then(|m| m.display.clone())
            .or_else(|| self.users.get(user).cloned())
            .unwrap_or_else(|| user.to_string());
        (shown, handle)
    }

    /// The people a space with no name is named after: its members, or
    /// where it lists none (a direct message with a deleted account
    /// refuses to), whoever sent its messages.
    fn named_after(&self, messages: &[Message]) -> Vec<NamedPerson> {
        let senders = messages
            .iter()
            .filter_map(|m| m.raw.pointer("/sender/name")?.as_str());
        let users: std::collections::BTreeSet<&str> = match self.members.is_empty() {
            true => senders.collect(),
            false => self.members.keys().copied().collect(),
        };
        let mut out: Vec<NamedPerson> = users
            .into_iter()
            .map(|user| {
                let (shown, handle) = self.person(user);
                NamedPerson { shown, handle }
            })
            .collect();
        out.sort_by(|a, b| a.shown.cmp(&b.shown));
        out
    }

    fn author(&self, raw: &Value) -> (String, AuthorKind, Option<Handle>) {
        match raw.pointer("/sender/name").and_then(Value::as_str) {
            Some(user) => {
                let (shown, handle) = self.person(user);
                (shown, AuthorKind::Named, handle)
            }
            None => ("Unknown".to_string(), AuthorKind::Unknown, None),
        }
    }

    fn item(&self, m: &Message) -> NormalizedChatItem {
        let raw = &m.raw;
        let name = m.name();
        let date_ms = ms(m.created);
        let id = ids::message(self.source_id, name, date_ms);
        let (author_display, author_kind, author_handle) = self.author(raw);
        let starter = thread_of(m)
            .filter(|_| is_reply(m))
            .and_then(|t| self.starters.get(t))
            .copied();
        let mut parts: Vec<String> = Vec::new();
        if let Some(first) = starter {
            let (who, _, _) = self.author(&first.raw);
            parts.push(format!(
                "↪ *In the thread {} started*",
                escape_md_inline(&who)
            ));
        }
        parts.extend(self.body(raw));
        let body = parts.join("\n\n");
        let attachments: Vec<NormalizedAttachment> = raw
            .get("attachment")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(attachment)
            .collect();
        let kind = match attachments.is_empty() {
            true => ItemKind::Text,
            false => ItemKind::Attachment,
        };
        NormalizedChatItem {
            message_uuid: id.uuid.clone(),
            reply_to: starter.map(|s| ids::message(self.source_id, s.name(), ms(s.created)).uuid),
            recipients: Vec::new(),
            mentions: self.mentions(raw),
            author_handle,
            author_display,
            author_kind,
            date_ms,
            // Google writes every time in UTC, naming no clock.
            date_offset_secs: None,
            text: (!body.is_empty()).then_some(body),
            kind,
            attachments,
            reactions: self.reactions(name, date_ms, raw),
            labels: Vec::new(),
            system_note: None,
            source_url: None,
            kind_label: None,
            source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
            is_aside: false,
            branch: Vec::new(),
            unread: false,
            replies: None,
            problems: Vec::new(),
        }
    }

    /// The message's text as markdown, from its `formattedText`, which
    /// says how Google draws it; a message without one, from its plain
    /// `text`.
    fn body(&self, raw: &Value) -> Option<String> {
        let Some(formatted) = text(raw, "/formattedText") else {
            return text(raw, "/text").map(|t| escape_md_block(&t));
        };
        let plain = raw.get("text").and_then(Value::as_str).unwrap_or("");
        Some(to_commonmark(&as_mrkdwn(&formatted, plain), self)).filter(|b| !b.is_empty())
    }

    /// The people the text mentions, where the space says who they are.
    fn mentions(&self, raw: &Value) -> Vec<Handle> {
        let listed = raw.get("annotations").and_then(Value::as_array);
        let mut out: Vec<Handle> = listed
            .into_iter()
            .flatten()
            .filter_map(|a| a.pointer("/userMention/user/name")?.as_str())
            .filter_map(|user| self.person(user).1)
            .collect();
        out.dedup();
        out
    }

    /// One reaction for each emoji, everyone's together: Google counts who
    /// reacted and names nobody.
    fn reactions(&self, name: &str, date_ms: Option<i64>, raw: &Value) -> Vec<NormalizedReaction> {
        let listed = raw.get("emojiReactionSummaries").and_then(Value::as_array);
        listed
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let emoji = text(r, "/emoji/unicode")
                    .or_else(|| text(r, "/emoji/customEmoji/emojiName"))
                    .or_else(|| text(r, "/emoji/customEmoji/uid"))?;
                let count = r.get("reactionCount").and_then(Value::as_u64).unwrap_or(1);
                let id = ids::reaction(self.source_id, name, &emoji, date_ms);
                Some(NormalizedReaction {
                    reaction_uuid: id.uuid,
                    reactor_handle: None,
                    reactor_display: match count {
                        1 => "1 person".to_string(),
                        n => format!("{n} people"),
                    },
                    reactor_kind: AuthorKind::NoAuthor,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                    emoji,
                    image: None,
                    date_ms,
                    source_ref: Some(UpstreamRef::new(id.entity_kind, id.natural_key)),
                })
            })
            .collect()
    }
}

/// A `<users/{id}>` is the person, a chip where Google gives their
/// address; Google draws a custom emoji's `:name:` as an image this
/// source does not hold, so it stays text.
impl Dialect for Building<'_> {
    fn named(&self, inner: &str) -> Option<Named> {
        let user = mentioned_user(inner)?;
        let (name, handle) = match user {
            "users/all" => ("all".to_string(), None),
            _ => self.person(user),
        };
        let shown = format!("@{name}");
        let markdown = match &handle {
            Some(handle) => chip_link(&shown, handle),
            None => escape_name_inline(&shown),
        };
        Some(Named {
            markdown,
            text: shown,
        })
    }

    fn emojize(&self, text: &str) -> String {
        text.to_string()
    }
}

/// A file a person uploaded is kept, by its resource name; a Drive file
/// is a link to it.
fn attachment(file: &Value) -> NormalizedAttachment {
    let uploaded = text(file, "/attachmentDataRef/resourceName");
    let drive = text(file, "/driveDataRef/driveFileId")
        .map(|id| format!("https://drive.google.com/open?id={id}"));
    NormalizedAttachment {
        href: None,
        file_name: text(file, "/contentName"),
        mime_type: text(file, "/contentType"),
        byte_len: None,
        source_url: drive,
        ref_id: uploaded.clone(),
        key: uploaded.map(FileKey::of::<GoogleChatAttachmentRow>),
    }
}

/// What the directory reads, whole.
pub const PEOPLE_READ: &[&str] = &[MEMBERS, ACCOUNT];

fn card(source_id: &str, handle: &Handle) -> NormalizedContact {
    let mut c = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
    c.handles.push(ContactHandle::of(handle.clone()));
    c
}

fn add_name(contact: &mut NormalizedContact, name: Option<&String>) {
    if let Some(name) = name.filter(|n| !contact.names.contains(n)) {
        contact.names.push(name.clone());
    }
}

/// The source's `People`, and a card there for every member with an
/// address: the name and the address their memberships give. The card
/// of the account's memberships is marked as the account and carries the
/// address the account signed in with; one is made from that address
/// when no membership names it.
pub fn directory(source_id: &str, shared: &Shared) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let people = people_node(source_id, ids::people(source_id).uuid);
    let account = shared.account.as_ref();
    let mut by_handle: BTreeMap<String, NormalizedContact> = BTreeMap::new();
    let mut mine: Option<String> = None;
    for member in shared.members.values().flatten() {
        let Some(handle) = member.email.as_deref().and_then(Handle::email) else {
            continue;
        };
        if account.is_some_and(|a| a.user == member.user) {
            mine.get_or_insert_with(|| handle.as_str().to_string());
        }
        let contact = by_handle
            .entry(handle.as_str().to_string())
            .or_insert_with(|| card(source_id, &handle));
        add_name(contact, member.display.as_ref());
    }
    if let Some(account) = account {
        let address = account.email.as_deref().and_then(Handle::email);
        if let (None, Some(address)) = (&mine, &address) {
            let key = address.as_str().to_string();
            let contact = by_handle
                .entry(key.clone())
                .or_insert_with(|| card(source_id, address));
            add_name(contact, account.name.as_ref());
            mine = Some(key);
        }
        if let Some(contact) = mine.and_then(|key| by_handle.get_mut(&key)) {
            contact.account = true;
            if let Some(address) = address {
                if !contact
                    .handles
                    .iter()
                    .any(|h| h.handle.as_ref() == Some(&address))
                {
                    contact.handles.push(ContactHandle::of(address));
                }
            }
        }
    }
    let cards = by_handle
        .into_values()
        .map(|contact| ContactDoc {
            doc_uuid: ids::user(source_id, &contact.key).uuid,
            contact,
            group_label: "People".to_string(),
            address_book: Some(people.clone()),
            groups: Vec::new(),
            member_handles: Vec::new(),
            upstream_account: None,
            inputs: Vec::new(),
            problems: Vec::new(),
        })
        .collect();
    (vec![people], cards)
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::GoogleChat,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: datalib_etl_contact_common::kinds::CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BRIDGE: &str = "spaces/AAAABridge";
    const DM: &str = "spaces/YarDM0001";

    fn member(user: &str, name: &str, email: &str) -> Member {
        Member {
            id: format!("spaces/AAAA/members/{user}"),
            user: user.to_string(),
            display: Some(name.to_string()),
            email: Some(email.to_string()),
        }
    }

    fn shared() -> Shared {
        let mut s = Shared::default();
        s.spaces.insert(
            BRIDGE.into(),
            Space {
                name: BRIDGE.into(),
                display: Some("Bridge Officers".into()),
                direct: false,
            },
        );
        s.spaces.insert(
            DM.into(),
            Space {
                name: DM.into(),
                display: None,
                direct: true,
            },
        );
        s.members.insert(
            BRIDGE.into(),
            vec![
                member(
                    "users/1701",
                    "Jean-Luc Picard",
                    "picard@enterprise.starfleet",
                ),
                member("users/1702", "William Riker", "riker@enterprise.starfleet"),
            ],
        );
        s.users.insert("users/1705".into(), "Deleted User".into());
        s.index_people();
        s
    }

    fn message(space: &str, n: u64, user: &str, text: &str, thread: &str) -> Message {
        let name = format!("{space}/messages/m{n}.m{n}");
        Message {
            key: format!("{space}#{n:020}#m{n}.m{n}"),
            created: n * 1_000_000,
            raw: json!({"name": name, "sender": {"name": user, "type": "HUMAN"}, "text": text,
                        "thread": {"name": format!("{space}/threads/{thread}")}}),
        }
    }

    fn chat(space: &str, messages: Vec<Message>) -> NormalizedChat {
        let c = Conversation {
            space: space.to_string(),
            messages,
            blobs: BlobBundle::default(),
            inputs: Inputs::default(),
        };
        build_chat(&shared(), &c, "src")
    }

    fn account(user: &str, email: &str) -> crate::store::Account {
        crate::store::Account {
            user: user.into(),
            email: Some(email.into()),
            name: Some("Jean-Luc Picard".into()),
        }
    }

    /// Whether each card is the account, by its first address, and the
    /// addresses of the one that is.
    fn marked(shared: &Shared) -> (Vec<(String, bool)>, Vec<String>) {
        let (_, cards) = directory("src", shared);
        let mut mine = Vec::new();
        let marks = cards
            .iter()
            .map(|c| {
                if c.contact.account {
                    mine = c.contact.handles.iter().map(|h| h.value.clone()).collect();
                }
                (c.contact.handles[0].value.clone(), c.contact.account)
            })
            .collect();
        (marks, mine)
    }

    /// The card of the account's memberships is the account, so `me`
    /// finds its messages; nobody else's is. With no account stored, no
    /// card is.
    #[test]
    fn the_accounts_card_is_marked_by_its_chat_id() {
        let mut s = shared();
        assert!(marked(&s).0.iter().all(|(_, account)| !account));

        s.account = Some(account("users/1701", "picard@enterprise.starfleet"));
        let (marks, mine) = marked(&s);
        assert_eq!(
            marks,
            [
                ("picard@enterprise.starfleet".to_string(), true),
                ("riker@enterprise.starfleet".to_string(), false),
            ]
        );
        assert_eq!(mine, ["picard@enterprise.starfleet"]);

        // Signed in by another of the account's addresses: the card keeps
        // the one its memberships give and gains that one.
        s.account = Some(account("users/1701", "captain@enterprise.starfleet"));
        let (_, mine) = marked(&s);
        assert_eq!(
            mine,
            [
                "picard@enterprise.starfleet",
                "captain@enterprise.starfleet"
            ]
        );
    }

    /// An account no stored membership names, as when its only space
    /// refuses its members, still has its card, from what userinfo says.
    #[test]
    fn an_account_no_membership_names_has_a_card_of_its_own() {
        let mut s = shared();
        s.account = Some(account("users/1709", "picard@starbase.starfleet"));
        let (marks, mine) = marked(&s);
        assert_eq!(marks.len(), 3);
        assert_eq!(mine, ["picard@starbase.starfleet"]);
        let (_, cards) = directory("src", &s);
        let card = cards.iter().find(|c| c.contact.account).unwrap();
        assert_eq!(card.contact.names, ["Jean-Luc Picard"]);
    }

    #[test]
    fn a_reply_in_a_thread_points_at_its_first_message() {
        let mut reply = message(BRIDGE, 2, "users/1702", "Aye.", "t1");
        reply.raw["threadReply"] = json!(true);
        let c = chat(
            BRIDGE,
            vec![message(BRIDGE, 1, "users/1701", "Engage.", "t1"), reply],
        );
        assert_eq!(c.display, "Bridge Officers");
        let items = &c.render_units[0].items;
        assert_eq!(items[1].reply_to.as_ref(), Some(&items[0].message_uuid));
        assert!(items[1]
            .text
            .as_deref()
            .unwrap()
            .starts_with("↪ *In the thread Jean-Luc Picard started*"));
        let riker = Handle::email("riker@enterprise.starfleet");
        assert_eq!(items[1].author_handle, riker);
    }

    /// A deleted account keeps the name Google gives it and no address,
    /// so it never becomes anyone's contact. The account's own messages
    /// there keep their address, from its membership of another space,
    /// though the space lists nobody.
    #[test]
    fn a_deleted_account_is_named_as_google_names_it_and_linked_to_nobody() {
        let c = chat(
            DM,
            vec![
                message(DM, 1, "users/1705", "Drill at 0800.", "t9"),
                message(DM, 2, "users/1701", "Make it a surprise.", "t10"),
            ],
        );
        let items = &c.render_units[0].items;
        assert_eq!(items[0].author_display, "Deleted User");
        assert_eq!(items[0].author_handle, None);
        assert_eq!(items[1].author_display, "Jean-Luc Picard");
        let picard = Handle::email("picard@enterprise.starfleet");
        assert_eq!(items[1].author_handle, picard);
        assert_eq!(
            c.display, "Deleted User, Jean-Luc Picard",
            "named after who wrote in it"
        );
        let inputs: Vec<(String, String)> = c
            .inputs
            .iter()
            .filter(|i| i.table == MEMBERS)
            .map(|i| (i.table.clone(), i.id.clone()))
            .collect();
        assert_eq!(
            inputs,
            [
                (MEMBERS.to_string(), "*".to_string()),
                (
                    MEMBERS.to_string(),
                    "spaces/AAAA/members/users/1701".to_string()
                ),
            ],
            "the membership it read, and every one for the person found in none"
        );
        let (_, cards) = directory("src", &shared());
        assert_eq!(cards.len(), 2);
    }

    /// Google's `*bold*` showed as italic, a mention as the plain text
    /// `@Name` and an app's link as its brackets and address.
    #[test]
    fn formatted_text_is_drawn_as_google_draws_it() {
        let mut m = message(
            BRIDGE,
            1,
            "users/1701",
            "Number One, engage the plan.",
            "t1",
        );
        m.raw["formattedText"] =
            json!("<users/1702>, *engage* ~the~ [plan](https://e.test/p) and <users/9>.\n");
        let c = chat(BRIDGE, vec![m]);
        assert_eq!(
            c.render_units[0].items[0].text.as_deref(),
            Some(
                "[@William Riker](mailto:riker@enterprise.starfleet \
                 \"@William Riker <riker@enterprise.starfleet>\"), **engage** ~~the~~ \
                 [plan](https://e.test/p) and @users/9."
            )
        );
    }

    #[test]
    fn reactions_are_counted_and_drive_files_are_links() {
        let mut m = message(BRIDGE, 1, "users/1701", "Look.", "t1");
        m.raw["emojiReactionSummaries"] = json!([{"emoji": {"unicode": "🖖"}, "reactionCount": 2}]);
        m.raw["attachment"] = json!([
            {"contentName": "log.txt", "contentType": "text/plain",
             "attachmentDataRef": {"resourceName": "AAAABridge/log-txt"}},
            {"contentName": "Schematics", "driveDataRef": {"driveFileId": "1Warp"}}]);
        let c = chat(BRIDGE, vec![m]);
        let item = &c.render_units[0].items[0];
        assert_eq!(item.reactions[0].reactor_display, "2 people");
        assert_eq!(item.reactions[0].count, 2);
        assert_eq!(
            item.attachments[0].key.as_ref().unwrap().file,
            "AAAABridge/log-txt"
        );
        assert_eq!(
            item.attachments[1].source_url.as_deref(),
            Some("https://drive.google.com/open?id=1Warp")
        );
        assert!(item.attachments[1].key.is_none());
    }
}
